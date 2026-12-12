//! Explicit exit copies only. Callers must obtain consent for the exact text being written.
//! One bounded package is retained until explicit clearing. No original file path is persisted.

mod io;
mod private;
#[cfg(test)]
mod tests;

use pinara_core::{LineEnding, TextEncoding, tr};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub use io::WriteReceipt;
pub const MAX_DOCUMENTS: usize = 32;
pub const MAX_DOCUMENT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_TEXT_BYTES: usize = 32 * 1024 * 1024;
const MAX_PACKAGE_BYTES: u64 = 64 * 1024 * 1024;
const IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    /// Display hint only, never interpreted as a destination path.
    pub name: String,
    pub text: String,
    pub encoding: TextEncoding,
    pub line_ending: LineEnding,
    /// Zero-based Unicode scalar coordinates.
    pub cursor: Option<(u32, u32)>,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftPackage {
    pub version: u32,
    pub documents: Vec<Draft>,
}
impl DraftPackage {
    pub fn validate(&self) -> Result<(), String> {
        if self.version != 1 || self.documents.is_empty() {
            return Err(tr!("workbench.drafts.invalid").into());
        }
        if self.documents.len() > MAX_DOCUMENTS {
            return Err(tr!("workbench.drafts.too_large").into());
        }
        let mut total = 0usize;
        for document in &self.documents {
            if document.name.is_empty()
                || document.name.len() > 1024
                || matches!(document.name.as_str(), "." | "..")
                || document
                    .name
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':'))
            {
                return Err(tr!("workbench.drafts.invalid").into());
            }
            total = total.saturating_add(document.text.len());
            if document.text.len() > MAX_DOCUMENT_BYTES || total > MAX_TEXT_BYTES {
                return Err(tr!("workbench.drafts.too_large").into());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Presence {
    ready: Option<Stamp>,
    pending: Option<Stamp>,
}
impl Presence {
    pub fn exists(&self) -> bool {
        self.ready.is_some() || self.pending.is_some()
    }
}

#[derive(Clone)]
pub struct DraftStore {
    root: PathBuf,
}
impl DraftStore {
    pub fn for_config_dir(config_dir: Option<&Path>) -> Self {
        Self {
            root: config_dir
                .map(|path| path.join("state"))
                .unwrap_or_else(super::platform_state_dir)
                .join("exit-drafts"),
        }
    }
    fn ready(&self) -> PathBuf {
        self.root.join("drafts.json")
    }
    fn pending(&self) -> PathBuf {
        self.root.join(".pending.json")
    }
}
