use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use pinara_core::{AppSettings, tr};
use tokio::io::AsyncReadExt as _;

use super::{MAX_PREFERENCE_BYTES, PreferenceImport, export_preferences};
use crate::document_io::replace_file;
use crate::process::CancelToken;

const TIMEOUT: Duration = Duration::from_secs(5);
static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);

fn failed() -> String {
    tr!("settings.transfer.io_failed").into()
}
fn cancelled() -> String {
    tr!("settings.transfer.cancelled").into()
}

fn check_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
    {
        return Err(tr!("settings.transfer.path").into());
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(std::path::Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err(tr!("settings.transfer.path").into());
    }
    Ok(())
}

pub async fn import_file(path: &Path, cancel: &CancelToken) -> Result<PreferenceImport, String> {
    check_path(path)?;
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(cancelled()),
        result = tokio::time::timeout(TIMEOUT, async {
            let metadata = tokio::fs::symlink_metadata(path).await.map_err(|_| failed())?;
            if !metadata.is_file() { return Err(failed()); }
            if metadata.len() > MAX_PREFERENCE_BYTES as u64 {
                return Err(tr!("settings.transfer.too_large").into());
            }
            let file = tokio::fs::File::open(path).await.map_err(|_| failed())?;
            let mut bytes = Vec::new();
            file.take(MAX_PREFERENCE_BYTES as u64 + 1).read_to_end(&mut bytes).await.map_err(|_| failed())?;
            if bytes.len() > MAX_PREFERENCE_BYTES {
                return Err(tr!("settings.transfer.too_large").into());
            }
            let source = std::str::from_utf8(&bytes).map_err(|_| super::invalid())?;
            PreferenceImport::parse(source)
        }) => result.map_err(|_| tr!("settings.transfer.timeout").to_owned())?,
    }
}

struct TemporaryFile(PathBuf);
impl Drop for TemporaryFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A cancelled/timed-out staging write cannot reach the atomic replacement checkpoint.
pub async fn export_file(
    path: PathBuf,
    settings: AppSettings,
    cancel: CancelToken,
) -> Result<(), String> {
    check_path(&path)?;
    if cancel.is_cancelled() {
        return Err(cancelled());
    }
    let deadline = Instant::now() + TIMEOUT;
    let worker_cancel = cancel.clone();
    let worker = tokio::task::spawn_blocking(move || {
        let source = export_preferences(&settings)?;
        let parent = path.parent().ok_or_else(failed)?;
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.is_file() || metadata.permissions().readonly() => {
                return Err(failed());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(failed()),
        }
        let seq = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(
            ".pinara-preferences-{}-{seq}.tmp",
            std::process::id()
        ));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|_| failed())?;
        let temp = TemporaryFile(temp);
        let written = file
            .write_all(source.as_bytes())
            .and_then(|_| file.sync_all());
        drop(file);
        written.map_err(|_| failed())?;
        if worker_cancel.is_cancelled() {
            return Err(cancelled());
        }
        if Instant::now() >= deadline {
            return Err(tr!("settings.transfer.timeout").into());
        }
        // The atomic rename is the commit boundary, matching the settings store's primitive.
        replace_file(&temp.0, &path).map_err(|_| failed())
    });
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(cancelled()),
        result = tokio::time::timeout(TIMEOUT, worker) => match result {
            Ok(result) => result.map_err(|_| failed())?,
            Err(_) => { cancel.cancel(); Err(tr!("settings.transfer.timeout").into()) }
        },
    }
}
