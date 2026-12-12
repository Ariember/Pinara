//! Integrated terminal backend: host shell discovery and Windows ConPTY sessions
//! with Job Object process-tree cleanup.

pub mod conpty;
pub mod shells;

pub use conpty::{TerminalEvent, TerminalSession, TerminalSpawnRequest};
pub use shells::{
    detect_installed_shells, detect_installed_shells_async, resolve_shell_executable,
};
