use super::*;
use crate::process::CancelToken;
use std::fs::{File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::time::Instant;
use tokio::runtime::Handle;

#[cfg(test)]
#[path = "tests/deadline.rs"]
mod tests;

fn failed() -> String {
    tr!("workbench.drafts.io_failed").into()
}
fn invalid() -> String {
    tr!("workbench.drafts.invalid").into()
}
fn check(cancel: &CancelToken, deadline: Instant) -> Result<(), String> {
    if cancel.is_cancelled() || Instant::now() >= deadline {
        Err(tr!("workbench.drafts.cancelled").into())
    } else {
        Ok(())
    }
}
fn ordinary(path: &Path, directory: bool) -> Result<Option<std::fs::Metadata>, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt as _;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err(invalid());
                }
            }
            if meta.file_type().is_symlink()
                || (directory && !meta.is_dir())
                || (!directory && !meta.is_file())
            {
                return Err(invalid());
            }
            Ok(Some(meta))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(failed()),
    }
}
fn stamp(path: &Path) -> Result<Option<Stamp>, String> {
    ordinary(path, false)?
        .map(|meta| {
            Ok(Stamp {
                len: meta.len(),
                modified: meta.modified().map_err(|_| failed())?,
            })
        })
        .transpose()
}
fn inspect(store: &DraftStore) -> Result<Presence, String> {
    if ordinary(&store.root, true)?.is_none() {
        return Ok(Presence {
            ready: None,
            pending: None,
        });
    }
    Ok(Presence {
        ready: stamp(&store.ready())?,
        pending: stamp(&store.pending())?,
    })
}
fn lock(store: &DraftStore) -> Result<File, String> {
    std::fs::create_dir_all(store.root.parent().ok_or_else(failed)?).map_err(|_| failed())?;
    match private::create_dir(&store.root) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(failed()),
    }
    ordinary(&store.root, true)?.ok_or_else(failed)?;
    let path = store.root.join(".lock");
    let file = match private::create_file(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            ordinary(&path, false)?.ok_or_else(failed)?;
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .map_err(|_| failed())?
        }
        Err(_) => return Err(failed()),
    };
    file.try_lock().map_err(|_| failed())?;
    Ok(file)
}

/// Dropping an unaccepted receipt removes only this transaction's new copy.
/// Cleanup runs on the blocking pool, including when its UI receiver has gone away.
pub struct WriteReceipt {
    runtime: Handle,
    cleanup: Option<(DraftStore, File, bool)>,
}
impl WriteReceipt {
    pub fn retain(mut self) -> tokio::task::JoinHandle<()> {
        let cleanup = self.cleanup.take();
        self.runtime.spawn_blocking(move || drop(cleanup))
    }
}
impl Drop for WriteReceipt {
    fn drop(&mut self) {
        if let Some((store, lock, published)) = self.cleanup.take() {
            self.runtime.spawn_blocking(move || {
                if published {
                    let _ = std::fs::remove_file(store.ready());
                }
                let _ = std::fs::remove_file(store.pending());
                drop(lock);
            });
        }
    }
}

async fn run<T: Send + 'static>(
    cancel: CancelToken,
    operation: impl FnOnce(CancelToken, Instant) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let deadline = Instant::now() + IO_TIMEOUT;
    let worker_cancel = cancel.clone();
    let task = tokio::task::spawn_blocking(move || operation(worker_cancel, deadline));
    match tokio::time::timeout(IO_TIMEOUT, task).await {
        Ok(result) => result.map_err(|_| failed())?,
        Err(_) => {
            cancel.cancel();
            Err(tr!("workbench.drafts.cancelled").into())
        }
    }
}

impl DraftStore {
    /// Checks metadata only. Startup does not read document bodies.
    pub async fn inspect(&self, cancel: CancelToken) -> Result<Presence, String> {
        let store = self.clone();
        run(cancel, move |cancel, deadline| {
            check(&cancel, deadline)?;
            let presence = inspect(&store)?;
            check(&cancel, deadline)?;
            Ok(presence)
        })
        .await
    }

    pub async fn write(
        &self,
        package: DraftPackage,
        cancel: CancelToken,
    ) -> Result<WriteReceipt, String> {
        let store = self.clone();
        let runtime = Handle::current();
        run(cancel, move |cancel, deadline| {
            check(&cancel, deadline)?;
            package.validate()?;
            let lock = lock(&store)?;
            if inspect(&store)?.exists() {
                return Err(tr!("workbench.drafts.exists").into());
            }
            let bytes = serde_json::to_vec(&package).map_err(|_| invalid())?;
            if bytes.len() as u64 > MAX_PACKAGE_BYTES {
                return Err(tr!("workbench.drafts.too_large").into());
            }
            check(&cancel, deadline)?;
            let mut file = private::create_file(&store.pending()).map_err(|_| failed())?;
            let mut receipt = WriteReceipt {
                runtime,
                cleanup: Some((store.clone(), lock, false)),
            };
            for chunk in bytes.chunks(64 * 1024) {
                check(&cancel, deadline)?;
                file.write_all(chunk).map_err(|_| failed())?;
            }
            file.sync_all().map_err(|_| failed())?;
            drop(file);
            check(&cancel, deadline)?;
            // A hard link publishes complete bytes without replacing an existing copy.
            std::fs::hard_link(store.pending(), store.ready()).map_err(|_| failed())?;
            receipt.cleanup.as_mut().expect("active receipt").2 = true;
            std::fs::remove_file(store.pending()).map_err(|_| failed())?;
            check(&cancel, deadline)?;
            Ok(receipt)
        })
        .await
    }

    pub async fn load(
        &self,
        expected: Presence,
        cancel: CancelToken,
    ) -> Result<DraftPackage, String> {
        let store = self.clone();
        run(cancel, move |cancel, deadline| {
            check(&cancel, deadline)?;
            let _lock = lock(&store)?;
            if inspect(&store)? != expected {
                return Err(tr!("workbench.drafts.changed").into());
            }
            let Some(stamp) = expected.ready else {
                return Err(invalid());
            };
            if stamp.len > MAX_PACKAGE_BYTES {
                return Err(invalid());
            }
            let mut bytes = Vec::new();
            File::open(store.ready())
                .map_err(|_| failed())?
                .take(MAX_PACKAGE_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| failed())?;
            check(&cancel, deadline)?;
            if bytes.len() as u64 > MAX_PACKAGE_BYTES {
                return Err(invalid());
            }
            let package: DraftPackage = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
            package.validate()?;
            check(&cancel, deadline)?;
            Ok(package)
        })
        .await
    }

    /// Requires the exact package metadata that the user chose to clear.
    pub async fn clear(&self, expected: Presence, cancel: CancelToken) -> Result<(), String> {
        let store = self.clone();
        run(cancel, move |cancel, deadline| {
            check(&cancel, deadline)?;
            let _lock = lock(&store)?;
            if inspect(&store)? != expected {
                return Err(tr!("workbench.drafts.changed").into());
            }
            check(&cancel, deadline)?;
            if expected.ready.is_some() {
                std::fs::remove_file(store.ready()).map_err(|_| failed())?;
            }
            if expected.pending.is_some() {
                std::fs::remove_file(store.pending()).map_err(|_| failed())?;
            }
            Ok(())
        })
        .await
    }
}
