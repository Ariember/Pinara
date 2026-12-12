use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};

use pinara_core::{FilePathKey, PinaraError, TextEncoding};
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;

use super::write_queue::{PersistenceWriteOutcome, WriteQueue};

mod window_placement;
pub use window_placement::WindowPlacement;

pub const MAX_RECENT_PATHS: usize = 50;
pub const MAX_SESSION_TABS: usize = 200;
const MAX_STATE_BYTES: u64 = 1024 * 1024;

/// No document contents, project configuration or trust decisions are persisted here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditorTab {
    pub path: PathBuf,
    pub encoding: Option<TextEncoding>,
    #[serde(default)]
    pub readonly: bool,
    pub line: u32,
    /// Zero-based Unicode scalar column, matching the editor adapter.
    pub column: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditorState {
    pub schema_version: u32,
    pub workspace: Option<PathBuf>,
    pub tabs: Vec<EditorTab>,
    pub active_path: Option<PathBuf>,
    pub recent_files: Vec<PathBuf>,
    pub recent_folders: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowPlacement>,
}

impl Default for EditorState {
    fn default() -> Self {
        Self {
            schema_version: 1,
            workspace: None,
            tabs: Vec::new(),
            active_path: None,
            recent_files: Vec::new(),
            recent_folders: Vec::new(),
            window: None,
        }
    }
}

impl EditorState {
    pub fn apply_preferences(&mut self, restore_tabs: bool, files: bool, folders: bool) {
        if !restore_tabs {
            self.workspace = None;
            self.tabs.clear();
            self.active_path = None;
        }
        if !files {
            self.recent_files.clear();
        }
        if !folders {
            self.recent_folders.clear();
        }
    }

    pub fn remember(&mut self, path: PathBuf, folder: bool) {
        if !path.is_absolute() {
            return;
        }
        let entries = if folder {
            &mut self.recent_folders
        } else {
            &mut self.recent_files
        };
        let key = FilePathKey::from_path(&path);
        entries.retain(|entry| FilePathKey::from_path(entry) != key);
        entries.insert(0, path);
        entries.truncate(MAX_RECENT_PATHS);
    }

    fn validate(&mut self, path: &Path) -> Result<(), PinaraError> {
        if self.schema_version != 1
            || self
                .window
                .as_ref()
                .is_some_and(|window| !window.is_valid())
            || self.tabs.len() > MAX_SESSION_TABS
            || self.recent_files.len() > MAX_RECENT_PATHS
            || self.recent_folders.len() > MAX_RECENT_PATHS
            || self
                .workspace
                .iter()
                .chain(self.active_path.iter())
                .chain(self.tabs.iter().map(|tab| &tab.path))
                .chain(self.recent_files.iter())
                .chain(self.recent_folders.iter())
                .any(|path| !path.is_absolute())
            || (self.workspace.is_none() && (!self.tabs.is_empty() || self.active_path.is_some()))
        {
            return Err(corrupted(path));
        }
        let mut seen = HashSet::new();
        self.tabs
            .retain(|tab| seen.insert(FilePathKey::from_path(&tab.path)));
        if self
            .active_path
            .as_ref()
            .is_some_and(|active| !seen.contains(&FilePathKey::from_path(active)))
        {
            self.active_path = None;
        }
        for entries in [&mut self.recent_files, &mut self.recent_folders] {
            seen.clear();
            entries.retain(|entry| seen.insert(FilePathKey::from_path(entry)));
        }
        Ok(())
    }
}

fn corrupted(path: &Path) -> PinaraError {
    PinaraError::ConfigCorrupted {
        path: path.to_path_buf(),
        message: pinara_core::tr!("workbench.editor_session.invalid_state").to_string(),
    }
}

#[derive(Clone)]
pub struct EditorSessionStore {
    state_dir: PathBuf,
    writes: WriteQueue,
}

impl EditorSessionStore {
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            state_dir,
            writes: WriteQueue::default(),
        }
    }

    /// Explicit config directories also isolate state, including workbench tests.
    pub fn for_config_dir(config_dir: Option<&Path>) -> Self {
        Self::new(
            config_dir
                .map(|path| path.join("state"))
                .unwrap_or_else(super::platform_state_dir),
        )
    }

    pub fn path(&self) -> PathBuf {
        self.state_dir.join("editor-session.json")
    }

    pub async fn load(&self) -> Result<EditorState, PinaraError> {
        use tokio::io::AsyncReadExt as _;
        let path = self.path();
        let file = match tokio::fs::File::open(&path).await {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(EditorState::default());
            }
            Err(source) => return Err(PinaraError::FileIo { path, source }),
        };
        let mut bytes = Vec::new();
        file.take(MAX_STATE_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|source| PinaraError::FileIo {
                path: path.clone(),
                source,
            })?;
        if bytes.len() as u64 > MAX_STATE_BYTES {
            return Err(corrupted(&path));
        }
        let mut state: EditorState =
            serde_json::from_slice(&bytes).map_err(|_| corrupted(&path))?;
        state.validate(&path)?;
        Ok(state)
    }

    /// Registers the request before dispatch, so clearing cannot race an older pending save.
    pub fn save(
        &self,
        handle: &Handle,
        state: &EditorState,
    ) -> impl Future<Output = Result<PersistenceWriteOutcome, PinaraError>> + Send + use<> {
        let store = self.clone();
        let mut state = state.clone();
        self.writes.enqueue(self.path(), handle, async move {
            state.validate(&store.path())?;
            let bytes = serde_json::to_vec(&state).map_err(|_| corrupted(&store.path()))?;
            if bytes.len() as u64 > MAX_STATE_BYTES {
                return Err(corrupted(&store.path()));
            }
            // The shared atomic writer completes its replace and temporary-file cleanup together.
            tokio::task::spawn_blocking(move || {
                super::write_atomic(&store.state_dir, &store.path(), &bytes)
            })
            .await
            .map_err(|error| PinaraError::InvalidState(error.to_string()))?
        })
    }
}

#[cfg(test)]
mod tests;
