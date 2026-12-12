use super::*;

#[tokio::test]
async fn timeout_and_cancellation_stop_the_worker_without_returning_a_partial_preview() {
    for timeout in [false, true] {
        let cancel = CancelToken::new();
        let check = cancel.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (stopped_tx, stopped_rx) = tokio::sync::oneshot::channel();
        let worker = tokio::task::spawn_blocking(move || {
            let _ = started_tx.send(());
            while !check.is_cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = stopped_tx.send(());
            Err(cancelled_error())
        });
        started_rx.await.unwrap();
        if !timeout {
            cancel.cancel();
        }
        let result = wait_for_preview(worker, cancel.clone(), Duration::ZERO).await;
        if timeout {
            assert!(
                matches!(result, Err(PinaraError::InvalidState(message)) if message == tr!("workbench.search_options.preview_timeout"))
            );
        } else {
            assert!(matches!(result, Err(PinaraError::Cancelled(_))));
        }
        assert!(cancel.is_cancelled());
        tokio::time::timeout(Duration::from_secs(2), stopped_rx)
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn dropping_the_supervisor_cancels_running_computation() {
    let cancel = CancelToken::new();
    let check = cancel.clone();
    let worker = tokio::task::spawn_blocking(move || {
        while !check.is_cancelled() {
            std::thread::sleep(Duration::from_millis(1));
        }
        Err(cancelled_error())
    });
    let (tx, rx) = tokio::sync::oneshot::channel();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let token = cancel.clone();
    let task = tokio::spawn(async move {
        let future = wait_for_preview(worker, token, Duration::from_secs(30));
        tokio::pin!(future);
        tokio::select! {
            biased;
            _ = &mut future => panic!("worker should remain pending"),
            _ = async { let _ = started_tx.send(()); let _ = rx.await; } => {}
        }
    });
    started_rx.await.unwrap();
    tx.send(()).unwrap();
    task.await.unwrap();
    assert!(cancel.is_cancelled());
}
