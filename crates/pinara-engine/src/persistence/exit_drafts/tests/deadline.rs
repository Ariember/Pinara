use super::*;

#[test]
fn expired_or_cancelled_operation_is_rejected_before_next_io() {
    let cancel = CancelToken::new();
    assert!(
        check(
            &cancel,
            Instant::now() - std::time::Duration::from_millis(1)
        )
        .is_err()
    );
    let future = Instant::now() + IO_TIMEOUT;
    assert!(check(&cancel, future).is_ok());
    cancel.cancel();
    assert!(check(&cancel, future).is_err());
}

#[tokio::test]
async fn deadline_cancels_worker_and_never_returns_success() {
    let cancel = CancelToken::new();
    let result = run(cancel.clone(), |worker_cancel, deadline| {
        while Instant::now() <= deadline + std::time::Duration::from_millis(50) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        check(&worker_cancel, deadline)
    })
    .await;
    assert!(result.is_err());
    assert!(cancel.is_cancelled());
}
