use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use pinara_core::PinaraError;
use tokio::runtime::Handle;
use tokio::sync::oneshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersistenceWriteOutcome {
    Written,
    /// A newer request replaced this operation before its I/O started.
    Superseded,
}

type WriteResult = Result<PersistenceWriteOutcome, PinaraError>;

struct PendingWrite {
    operation: Pin<Box<dyn Future<Output = Result<(), PinaraError>> + Send>>,
    completion: oneshot::Sender<WriteResult>,
}

/// One active operation and at most one pending operation per destination.
#[derive(Clone, Default)]
pub(super) struct WriteQueue {
    pending: Arc<Mutex<HashMap<PathBuf, Option<PendingWrite>>>>,
}

impl std::fmt::Debug for WriteQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriteQueue").finish_non_exhaustive()
    }
}

impl WriteQueue {
    /// Registers ordering on the calling thread, before dispatching any I/O.
    pub fn enqueue<F>(
        &self,
        path: PathBuf,
        handle: &Handle,
        operation: F,
    ) -> impl Future<Output = WriteResult> + Send + use<F>
    where
        F: Future<Output = Result<(), PinaraError>> + Send + 'static,
    {
        let (completion, receiver) = oneshot::channel();
        let next = PendingWrite {
            operation: Box::pin(operation),
            completion,
        };
        let mut pending = self.pending.lock().unwrap();
        if let Some(slot) = pending.get_mut(&path) {
            if let Some(replaced) = slot.replace(next) {
                let _ = replaced
                    .completion
                    .send(Ok(PersistenceWriteOutcome::Superseded));
            }
        } else {
            pending.insert(path.clone(), None);
            let queue = self.clone();
            handle.spawn(async move {
                let mut current = next;
                loop {
                    let result = current.operation.await;
                    let _ = current
                        .completion
                        .send(result.map(|()| PersistenceWriteOutcome::Written));
                    let mut pending = queue.pending.lock().unwrap();
                    match pending.get_mut(&path).and_then(Option::take) {
                        Some(next) => current = next,
                        None => {
                            pending.remove(&path);
                            break;
                        }
                    }
                }
            });
        }
        async move {
            receiver.await.map_err(|_| {
                PinaraError::InvalidState(
                    pinara_core::tr!("engine.io.write_queue_aborted").to_string(),
                )
            })?
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn a_delayed_failure_does_not_block_other_paths_or_pending_writes() {
        let queue = WriteQueue::default();
        let handle = Handle::current();
        let path = PathBuf::from("first");
        let (release_tx, release_rx) = oneshot::channel();
        let failed = queue.enqueue(path.clone(), &handle, async move {
            release_rx.await.unwrap();
            Err(PinaraError::InvalidState("delayed I/O failure".into()))
        });
        let independent = queue.enqueue(PathBuf::from("second"), &handle, async { Ok(()) });
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), independent)
                .await
                .unwrap()
                .unwrap(),
            PersistenceWriteOutcome::Written
        );
        let pending = queue.enqueue(path.clone(), &handle, async { Ok(()) });
        release_tx.send(()).unwrap();
        assert!(failed.await.is_err());
        assert_eq!(pending.await.unwrap(), PersistenceWriteOutcome::Written);
        let after_idle = queue.enqueue(path, &handle, async { Ok(()) });
        assert_eq!(after_idle.await.unwrap(), PersistenceWriteOutcome::Written);
    }
}
