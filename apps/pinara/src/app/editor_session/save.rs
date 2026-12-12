use super::*;

const RETRY_DELAY: Duration = Duration::from_secs(30);

impl EditorSession {
    pub(super) fn complete_save(&mut self, snapshot: Option<EditorState>, written: bool) -> bool {
        if written {
            if let Some(snapshot) = snapshot {
                self.persisted = Some(snapshot);
            }
            self.retry_after = None;
            self.save_error_reported = false;
            self.close_failed = false;
            false
        } else {
            // An older queued write may have changed the file before this failure.
            self.persisted = None;
            self.retry_after = Some(Instant::now() + RETRY_DELAY);
            !std::mem::replace(&mut self.save_error_reported, true)
        }
    }

    pub(super) fn poll_save(&mut self) -> bool {
        use tokio::sync::oneshot::error::TryRecvError;

        let outcome = self
            .pending_save
            .borrow_mut()
            .as_mut()
            .map(|receiver| receiver.try_recv());
        let written = match outcome {
            None | Some(Err(TryRecvError::Empty)) => return false,
            Some(Ok(Ok(PersistenceWriteOutcome::Written))) => true,
            Some(Ok(_)) | Some(Err(TryRecvError::Closed)) => false,
        };
        self.pending_save.borrow_mut().take();
        let snapshot = self.pending_state.take();
        self.complete_save(snapshot, written)
    }

    pub(super) fn save(&mut self, handle: &tokio::runtime::Handle, explicit: bool) {
        // Compare the newest queued snapshot even when the state returns to the last disk value.
        if self.pending_state.as_ref().or(self.persisted.as_ref()) == Some(&self.state)
            || (!explicit && self.retry_after.is_some_and(|retry| Instant::now() < retry))
        {
            return;
        }
        let save = self.store.save(handle, &self.state);
        self.pending_state = Some(self.state.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle.spawn(async move {
            let result = tokio::time::timeout(IO_TIMEOUT, save)
                .await
                .unwrap_or_else(|_| {
                    Err(PinaraError::InvalidState(
                        tr!("workbench.editor_session.save_failed").into(),
                    ))
                });
            let _ = tx.send(result);
        });
        *self.pending_save.borrow_mut() = Some(rx);
    }
}
