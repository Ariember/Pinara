use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{Context, Task, Window};
use pinara_core::tr;
use pinara_engine::process::CancelToken;
use tokio::sync::Semaphore;

use super::PinaraWorkbench;

const MAX_PATHS: usize = 64;
const CHECK_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) struct PathDrop {
    worker: Option<PathTask>,
    slot: Arc<Semaphore>,
    generation: u64,
}

impl Default for PathDrop {
    fn default() -> Self {
        Self {
            worker: None,
            slot: Arc::new(Semaphore::new(1)),
            generation: 0,
        }
    }
}

struct PathTask {
    cancel: CancelToken,
    _task: Task<()>,
}

impl Drop for PathTask {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl PathDrop {
    pub(super) fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.worker = None;
    }
}

#[derive(Debug, PartialEq, Eq)]
enum DroppedPaths {
    Files(Vec<PathBuf>),
    Folder(PathBuf),
}

#[derive(Debug, PartialEq, Eq)]
enum PathError {
    Count,
    Unsupported,
    Unavailable,
    Timeout,
    Cancelled,
}

impl PathError {
    fn message(&self) -> String {
        match self {
            Self::Count => tr!("editor.drag.path_count"),
            Self::Unsupported => tr!("editor.drag.path_type"),
            Self::Unavailable => tr!("editor.drag.path_unavailable"),
            Self::Timeout => tr!("editor.drag.path_timeout"),
            Self::Cancelled => tr!("editor.drag.path_cancelled"),
        }
        .into()
    }
}

impl PinaraWorkbench {
    pub(super) fn open_dropped_paths(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drag_edit.paths.cancel();
        if paths.is_empty() || paths.len() > MAX_PATHS {
            self.status_notice = PathError::Count.message();
            cx.notify();
            return;
        }
        let Ok(permit) = self.drag_edit.paths.slot.clone().try_acquire_owned() else {
            self.status_notice = tr!("editor.drag.path_busy").into();
            cx.notify();
            return;
        };
        let paths = paths.to_vec();
        let epoch = self.workspace_epoch;
        let generation = self.drag_edit.paths.generation;
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            let check_cancel = worker_cancel.clone();
            let (checked, job) = tokio::sync::oneshot::channel();
            // shortcut: an OS metadata call cannot be interrupted, so keep it off the runtime to allow shutdown.
            if std::thread::Builder::new()
                .name("pinara-drop-paths".into())
                .spawn(move || {
                    let result = classify_paths(paths, &check_cancel, Instant::now());
                    drop(permit);
                    let _ = checked.send(result);
                })
                .is_err()
            {
                let _ = tx.send(Err(PathError::Unavailable));
                return;
            }
            let result = tokio::select! {
                _ = worker_cancel.cancelled() => return,
                result = tokio::time::timeout(CHECK_TIMEOUT, job) => match result {
                    Ok(Ok(result)) => result,
                    Ok(Err(_)) => Err(PathError::Unavailable),
                    Err(_) => {
                        worker_cancel.cancel();
                        Err(PathError::Timeout)
                    }
                },
            };
            let _ = tx.send(result);
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.await else { return };
            let _ = this.update_in(cx, |wb, window, cx| {
                if wb.workspace_epoch != epoch || wb.drag_edit.paths.generation != generation {
                    return;
                }
                wb.drag_edit.paths.worker = None;
                if wb.editor_overlay_open(window, cx) {
                    return;
                }
                match result {
                    Ok(DroppedPaths::Folder(folder)) => wb.open_folder(folder, window, cx),
                    Ok(DroppedPaths::Files(paths)) => {
                        for path in paths {
                            wb.open_path(path, window, cx);
                        }
                    }
                    Err(error) => {
                        wb.status_notice = error.message();
                        cx.notify();
                    }
                }
            });
        });
        self.drag_edit.paths.worker = Some(PathTask {
            cancel,
            _task: task,
        });
    }
}

fn classify_paths(
    paths: Vec<PathBuf>,
    cancel: &CancelToken,
    started: Instant,
) -> Result<DroppedPaths, PathError> {
    if paths.is_empty() || paths.len() > MAX_PATHS {
        return Err(PathError::Count);
    }
    let mut files = Vec::new();
    for path in &paths {
        check_deadline(cancel, started)?;
        if !ordinary_path(path) {
            return Err(PathError::Unsupported);
        }
        let metadata = std::fs::symlink_metadata(path).map_err(|_| PathError::Unavailable)?;
        check_deadline(cancel, started)?;
        if metadata.file_type().is_symlink() {
            return Err(PathError::Unsupported);
        }
        if metadata.is_dir() && paths.len() == 1 {
            return Ok(DroppedPaths::Folder(path.clone()));
        }
        if !metadata.is_file() {
            return Err(PathError::Unsupported);
        }
        if !files.contains(path) {
            files.push(path.clone());
        }
    }
    Ok(DroppedPaths::Files(files))
}

fn check_deadline(cancel: &CancelToken, started: Instant) -> Result<(), PathError> {
    if cancel.is_cancelled() {
        Err(PathError::Cancelled)
    } else if started.elapsed() >= CHECK_TIMEOUT {
        Err(PathError::Timeout)
    } else {
        Ok(())
    }
}

fn ordinary_path(path: &Path) -> bool {
    if !path.is_absolute() || path.as_os_str().len() > 32_767 {
        return false;
    }
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next()
        && matches!(
            prefix.kind(),
            std::path::Prefix::DeviceNS(_) | std::path::Prefix::Verbatim(_)
        )
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests;
