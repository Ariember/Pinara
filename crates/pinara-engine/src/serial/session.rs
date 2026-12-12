use std::fs::File;
use std::io::{Read, Write};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;

#[cfg(test)]
mod tests;

#[cfg(windows)]
use super::windows as native;
use super::{
    CancelToken, SerialConfig, SerialError, SerialErrorKind as Kind, SerialEvent, SerialPortInfo,
};

const OPERATION_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum payload accepted by a single write request.
pub const MAX_SERIAL_WRITE_BYTES: usize = 64 * 1024;
const WRITE_QUEUE: usize = 16;
const EVENT_QUEUE: usize = 64;

impl SerialError {
    pub(super) fn new(kind: Kind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    fn cancelled() -> Self {
        Self::new(Kind::Cancelled, pinara_core::tr!("engine.serial.cancelled"))
    }

    fn timeout() -> Self {
        Self::new(Kind::Timeout, pinara_core::tr!("engine.serial.timeout"))
    }

    fn closed() -> Self {
        Self::new(
            Kind::Disconnected,
            pinara_core::tr!("engine.serial.session_ended"),
        )
    }
}

type WriteResult = Result<(), SerialError>;

struct WriteRequest {
    bytes: Vec<u8>,
    offset: usize,
    deadline: Instant,
    reply: oneshot::Sender<WriteResult>,
}

struct SessionInner {
    writes: mpsc::Sender<WriteRequest>,
    stop: CancelToken,
    finished: watch::Receiver<Option<Result<(), SerialError>>>,
    worker: JoinHandle<()>,
}

impl SessionInner {
    fn stop(&self) {
        if self.stop.is_cancelled() {
            return;
        }
        self.stop.cancel();
        if self.finished.borrow().is_none() {
            native::interrupt(&self.worker);
        }
    }
}

impl Drop for SessionInner {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A clone always refers to the original open handle, including after a reconnect.
#[derive(Clone)]
pub struct SerialSession(Arc<SessionInner>);

impl SerialSession {
    /// Completes only after the driver has accepted the entire payload. A failed
    /// or cancelled write can already have transmitted a prefix; never replay it.
    pub async fn write(&self, bytes: Vec<u8>) -> Result<(), SerialError> {
        if self.0.stop.is_cancelled() {
            return Err(SerialError::cancelled());
        }
        if bytes.len() > MAX_SERIAL_WRITE_BYTES {
            return Err(SerialError::new(
                Kind::InvalidConfig,
                pinara_core::tr!("engine.serial.write_limit_exceeded"),
            ));
        }
        let (reply, response) = oneshot::channel();
        self.0
            .writes
            .try_send(WriteRequest {
                bytes,
                offset: 0,
                deadline: Instant::now() + OPERATION_TIMEOUT,
                reply,
            })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => SerialError::new(
                    Kind::QueueFull,
                    pinara_core::tr!("engine.serial.write_queue_full"),
                ),
                mpsc::error::TrySendError::Closed(_) => SerialError::closed(),
            })?;
        tokio::select! {
            biased;
            _ = self.0.stop.cancelled() => Err(SerialError::cancelled()),
            result = timeout(OPERATION_TIMEOUT, response) =>
                result.map_err(|_| SerialError::timeout())?.map_err(|_| SerialError::closed())?,
        }
    }

    /// Invalidates every clone immediately and waits for the native handle to be released.
    pub async fn close(&self) -> Result<(), SerialError> {
        self.0.stop();
        let mut finished = self.0.finished.clone();
        let status = timeout(OPERATION_TIMEOUT, finished.wait_for(Option::is_some))
            .await
            .map_err(|_| SerialError::timeout())?
            .map_err(|_| {
                SerialError::new(Kind::Io, pinara_core::tr!("engine.serial.worker_exited"))
            })?;
        status.as_ref().expect("waited for close result").clone()
    }
}

pub(super) async fn enumerate(cancel: CancelToken) -> Result<Vec<SerialPortInfo>, SerialError> {
    if cancel.is_cancelled() {
        return Err(SerialError::cancelled());
    }
    let (reply, receive) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let result = native::ports(|| reply.is_closed())
            .map(|ports| ports.into_iter().map(|(info, _)| info).collect());
        let _ = reply.send(result);
    });
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(SerialError::cancelled()),
        result = timeout(OPERATION_TIMEOUT, receive) =>
            result.map_err(|_| SerialError::timeout())?
                .map_err(|_| {
                    SerialError::new(Kind::Io, pinara_core::tr!("engine.serial.enum_worker_exited"))
                })?,
    }
}

pub(super) async fn open(
    port: SerialPortInfo,
    config: SerialConfig,
    cancel: CancelToken,
) -> Result<(SerialSession, mpsc::Receiver<SerialEvent>), SerialError> {
    config
        .validate()
        .map_err(|message| SerialError::new(Kind::InvalidConfig, message))?;
    if cancel.is_cancelled() {
        return Err(SerialError::cancelled());
    }
    let (writes, commands) = mpsc::channel(WRITE_QUEUE);
    let (events, received) = mpsc::channel(EVENT_QUEUE);
    let (ready, opened) = oneshot::channel();
    let (done, finished) = watch::channel(None);
    let stop = CancelToken::new();
    let local = stop.clone();
    let external = cancel.clone();
    let worker = std::thread::Builder::new()
        .name("pinara-serial".into())
        .spawn(move || {
            let stopped = || local.is_cancelled() || external.is_cancelled() || events.is_closed();
            let cleanup = match native::open(&port, config, &stopped) {
                Err(error) => {
                    let _ = ready.send(Err(error));
                    Ok(())
                }
                Ok(mut file) => {
                    let result = if !stopped() && ready.send(Ok(())).is_ok() {
                        transfer(&mut file, commands, &events, &stopped)
                    } else {
                        Ok(())
                    };
                    let cleanup = native::discard_pending_output(&file);
                    drop(file);
                    if let Err(error) = result
                        && !stopped()
                    {
                        let _ = events.try_send(SerialEvent::Disconnected(error));
                    }
                    cleanup
                }
            };
            done.send_replace(Some(cleanup));
        })
        .map_err(|e| SerialError::new(Kind::Io, e.to_string()))?;
    // On timeout, cancellation or dropped open future, Drop also cancels native I/O.
    let session = SerialSession(Arc::new(SessionInner {
        writes,
        stop,
        finished,
        worker,
    }));
    tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(SerialError::cancelled()),
        result = timeout(OPERATION_TIMEOUT, opened) =>
            result.map_err(|_| SerialError::timeout())?.map_err(|_| SerialError::closed())??,
    };
    // Wake a synchronous driver call even if the caller only cancels its token.
    let weak = Arc::downgrade(&session.0);
    let mut finished = session.0.finished.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = cancel.cancelled() => {
                if let Some(inner) = weak.upgrade() { inner.stop(); }
            }
            _ = finished.wait_for(Option::is_some) => {}
        }
    });
    Ok((session, received))
}

fn transfer(
    file: &mut File,
    mut commands: mpsc::Receiver<WriteRequest>,
    events: &mpsc::Sender<SerialEvent>,
    stopped: &impl Fn() -> bool,
) -> Result<(), SerialError> {
    let mut buffer = [0u8; 8192];
    let mut dropped = 0u64;
    let mut active = None;
    let result = (|| {
        while !stopped() {
            if let Some(mut request) = active.take().or_else(|| commands.try_recv().ok()) {
                match write_chunk(file, &mut request, stopped) {
                    Ok(false) => active = Some(request),
                    Ok(true) => {
                        let _ = request.reply.send(Ok(()));
                    }
                    Err(error) => {
                        let terminal = matches!(error.kind, Kind::Disconnected | Kind::Io);
                        let _ = request.reply.send(Err(error.clone()));
                        if terminal {
                            return Err(error);
                        }
                    }
                }
            }
            if stopped() {
                break;
            }
            let len = file.read(&mut buffer).map_err(|e| {
                native::io_error(pinara_core::tr!("engine.serial.action_read"), e, false)
            })?;
            publish_read(events, &mut dropped, &buffer[..len]);
        }
        Ok(())
    })();
    // The single producer always leaves slots for a final gap and disconnect.
    if dropped != 0 {
        let _ = events.try_send(SerialEvent::Gap {
            dropped_bytes: dropped,
        });
    }
    result
}

fn publish_read(events: &mpsc::Sender<SerialEvent>, dropped: &mut u64, bytes: &[u8]) {
    if *dropped != 0 && events.capacity() > 2 {
        let _ = events.try_send(SerialEvent::Gap {
            dropped_bytes: std::mem::take(dropped),
        });
    }
    if !bytes.is_empty() {
        if events.capacity() > 2 {
            let _ = events.try_send(SerialEvent::Received {
                received_at: SystemTime::now(),
                monotonic: Instant::now(),
                bytes: bytes.to_vec(),
            });
        } else {
            *dropped = dropped.saturating_add(bytes.len() as u64);
        }
    }
}

// Service RX and cancellation between partial driver writes.
fn write_chunk(
    file: &mut File,
    request: &mut WriteRequest,
    stopped: &impl Fn() -> bool,
) -> Result<bool, SerialError> {
    if stopped() || request.reply.is_closed() {
        return Err(SerialError::cancelled());
    }
    if Instant::now() >= request.deadline {
        return Err(SerialError::timeout());
    }
    let remaining = &request.bytes[request.offset..];
    if !remaining.is_empty() {
        request.offset += file
            .write(&remaining[..remaining.len().min(4096)])
            .map_err(|e| {
                native::io_error(pinara_core::tr!("engine.serial.action_write"), e, false)
            })?;
    }
    Ok(request.offset == request.bytes.len())
}

#[cfg(not(windows))]
mod native {
    use super::*;
    use std::path::PathBuf;

    fn unsupported() -> SerialError {
        SerialError::new(Kind::Io, pinara_core::tr!("engine.serial.windows_only"))
    }
    pub(super) fn ports(
        _: impl Fn() -> bool,
    ) -> Result<Vec<(SerialPortInfo, PathBuf)>, SerialError> {
        Err(unsupported())
    }
    pub(super) fn open(
        _: &SerialPortInfo,
        _: SerialConfig,
        _: &impl Fn() -> bool,
    ) -> Result<File, SerialError> {
        Err(unsupported())
    }
    pub(super) fn interrupt(_: &JoinHandle<()>) {}
    pub(super) fn discard_pending_output(_: &File) -> Result<(), SerialError> {
        Ok(())
    }
    pub(super) fn io_error(_: &str, e: std::io::Error, _: bool) -> SerialError {
        SerialError::new(Kind::Io, e.to_string())
    }
}
