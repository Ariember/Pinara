use super::*;

#[test]
fn congestion_preserves_bytes_and_reports_a_gap_before_later_input() {
    let (tx, mut rx) = mpsc::channel(5);
    let mut dropped = 0;
    for bytes in [&[0, 0xff][..], &[2], &[3], &[4], &[5, 6]] {
        publish_read(&tx, &mut dropped, bytes);
    }
    assert_eq!(dropped, 3);
    for expected in [&[0, 0xff][..], &[2], &[3]] {
        assert!(
            matches!(rx.try_recv(), Ok(SerialEvent::Received { bytes, .. }) if bytes == expected)
        );
    }
    publish_read(&tx, &mut dropped, &[7]);
    assert!(matches!(
        rx.try_recv(),
        Ok(SerialEvent::Gap { dropped_bytes: 3 })
    ));
    assert!(matches!(rx.try_recv(), Ok(SerialEvent::Received { bytes, .. }) if bytes == [7]));
    assert_eq!(dropped, 0);
}

#[test]
fn expired_or_abandoned_request_is_rejected_before_write() {
    // A read-only file would give a different error if we reached WriteFile.
    let mut file = File::open(std::env::current_exe().unwrap()).unwrap();
    let (reply, receiver) = oneshot::channel();
    let mut request = WriteRequest {
        bytes: vec![1],
        offset: 0,
        deadline: Instant::now(),
        reply,
    };
    assert_eq!(
        write_chunk(&mut file, &mut request, &|| false)
            .unwrap_err()
            .kind,
        Kind::Timeout
    );
    request.deadline += OPERATION_TIMEOUT;
    assert_eq!(
        write_chunk(&mut file, &mut request, &|| true)
            .unwrap_err()
            .kind,
        Kind::Cancelled
    );
    drop(receiver);
    assert_eq!(
        write_chunk(&mut file, &mut request, &|| false)
            .unwrap_err()
            .kind,
        Kind::Cancelled
    );
}

fn channel_session() -> (SerialSession, mpsc::Receiver<WriteRequest>) {
    let (writes, commands) = mpsc::channel(1);
    let (_, finished) = watch::channel(Some(Ok(())));
    (
        SerialSession(Arc::new(SessionInner {
            writes,
            stop: CancelToken::new(),
            finished,
            worker: std::thread::spawn(|| {}),
        })),
        commands,
    )
}

#[tokio::test]
async fn old_clone_cannot_submit_to_reopened_session() {
    let (old, mut old_queue) = channel_session();
    let stale = old.clone();
    let outstanding = tokio::spawn(async move { old.write(vec![1]).await });
    let first = old_queue.recv().await.unwrap();
    stale.close().await.unwrap();
    assert_eq!(
        outstanding.await.unwrap().unwrap_err().kind,
        Kind::Cancelled
    );
    assert!(first.reply.is_closed());
    let (new, mut new_queue) = channel_session();
    assert_eq!(
        stale.write(vec![2]).await.unwrap_err().kind,
        Kind::Cancelled
    );
    let current = tokio::spawn(async move { new.write(vec![3]).await });
    let request = new_queue.recv().await.unwrap();
    assert_eq!(request.bytes, [3]);
    request.reply.send(Ok(())).unwrap();
    current.await.unwrap().unwrap();
    assert!(old_queue.try_recv().is_err());
}

#[tokio::test]
async fn bounds_write_size_and_queue_without_waiting_for_driver() {
    let (session, mut queue) = channel_session();
    assert_eq!(
        session
            .write(vec![0; MAX_SERIAL_WRITE_BYTES + 1])
            .await
            .unwrap_err()
            .kind,
        Kind::InvalidConfig
    );
    let mut waiting = Box::pin(session.write(vec![1]));
    tokio::select! {
        biased;
        result = &mut waiting => panic!("write completed before acknowledgement: {result:?}"),
        _ = std::future::ready(()) => {}
    }
    assert_eq!(
        session.write(vec![2]).await.unwrap_err().kind,
        Kind::QueueFull
    );
    drop(waiting);
    assert!(queue.recv().await.unwrap().reply.is_closed());
}
