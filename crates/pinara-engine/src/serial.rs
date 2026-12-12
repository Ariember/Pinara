use std::time::{Instant, SystemTime};

use pinara_core::serial::{SerialConfig, SerialPortInfo};
use tokio::sync::mpsc;

use crate::process::CancelToken;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SerialErrorKind {
    InvalidConfig,
    Busy,
    Disconnected,
    Cancelled,
    Timeout,
    QueueFull,
    Io,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SerialError {
    pub kind: SerialErrorKind,
    pub message: String,
}

impl std::fmt::Display for SerialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SerialError {}

#[derive(Debug)]
pub enum SerialEvent {
    Received {
        bytes: Vec<u8>,
        received_at: SystemTime,
        monotonic: Instant,
    },
    Gap {
        dropped_bytes: u64,
    },
    Disconnected(SerialError),
}

mod session;
#[cfg(windows)]
mod windows;
pub use session::{MAX_SERIAL_WRITE_BYTES, SerialSession};

/// Enumerates currently present COM interfaces without opening their ports.
pub async fn enumerate_serial_ports(
    cancel: CancelToken,
) -> Result<Vec<SerialPortInfo>, SerialError> {
    session::enumerate(cancel).await
}

/// Opens the selected instance exclusively. Each open gets its own command and event queues.
pub async fn open_serial(
    port: SerialPortInfo,
    config: SerialConfig,
    cancel: CancelToken,
) -> Result<(SerialSession, mpsc::Receiver<SerialEvent>), SerialError> {
    session::open(port, config, cancel).await
}
