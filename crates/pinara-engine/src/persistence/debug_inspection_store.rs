use std::future::Future;
use std::path::{Path, PathBuf};

use pinara_core::{FilePathKey, PinaraError, sha256_hex, strip_windows_verbatim_prefix};
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;

use super::write_queue::{PersistenceWriteOutcome, WriteQueue};
use super::{platform_state_dir, write_atomic};

pub const DEBUG_INSPECTION_STATE_SCHEMA_VERSION: u32 = 1;
pub const MAX_WATCH_EXPRESSIONS: usize = 64;
pub const DEFAULT_LIVE_WATCH_INTERVAL_MS: u64 = 250;
pub const MIN_LIVE_WATCH_INTERVAL_MS: u64 = 100;
pub const MAX_LIVE_WATCH_INTERVAL_MS: u64 = 2_000;
pub const DEFAULT_MEMORY_PAGE_SIZE: usize = 256;
pub const DEFAULT_RTT_SEARCH_SIZE: u32 = 0x5000;
pub const DEFAULT_RTT_POLLING_MS: u32 = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedMemoryViewMode {
    #[default]
    Hex16,
    Word32,
    Ascii,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedRttConfig {
    #[serde(default = "default_true")]
    pub auto_from_elf_symbol: bool,
    #[serde(default = "default_sram_base")]
    pub address_input: String,
    #[serde(default = "default_rtt_search_size")]
    pub search_size_bytes: u32,
    #[serde(default)]
    pub channel: u32,
    #[serde(default = "default_rtt_polling_ms")]
    pub polling_interval_ms: u32,
}

impl Default for PersistedRttConfig {
    fn default() -> Self {
        Self {
            auto_from_elf_symbol: true,
            address_input: default_sram_base(),
            search_size_bytes: DEFAULT_RTT_SEARCH_SIZE,
            channel: 0,
            polling_interval_ms: DEFAULT_RTT_POLLING_MS,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_sram_base() -> String {
    "0x20000000".to_owned()
}

fn default_rtt_search_size() -> u32 {
    DEFAULT_RTT_SEARCH_SIZE
}

fn default_rtt_polling_ms() -> u32 {
    DEFAULT_RTT_POLLING_MS
}

fn default_schema_version() -> u32 {
    DEBUG_INSPECTION_STATE_SCHEMA_VERSION
}

fn default_live_watch_interval_ms() -> u64 {
    DEFAULT_LIVE_WATCH_INTERVAL_MS
}

fn default_memory_page_size() -> usize {
    DEFAULT_MEMORY_PAGE_SIZE
}

/// Per-workspace local debug inspection session state (Watch list, Memory view preferences,
/// selected local SVD override, Live Watch & RTT configuration).
///
/// Stored strictly under Pinara's local state directory so it never pollutes the user's Git repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceDebugInspectionState {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub workspace_root: PathBuf,
    #[serde(default)]
    pub watch_expressions: Vec<String>,
    #[serde(default)]
    pub live_watch_expressions: Vec<String>,
    #[serde(default = "default_live_watch_interval_ms")]
    pub live_watch_interval_ms: u64,
    #[serde(default = "default_sram_base")]
    pub memory_expression: String,
    #[serde(default)]
    pub memory_view_mode: PersistedMemoryViewMode,
    #[serde(default = "default_memory_page_size")]
    pub memory_page_size: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub svd_override_path: Option<PathBuf>,
    #[serde(default)]
    pub rtt_config: PersistedRttConfig,
}

impl WorkspaceDebugInspectionState {
    pub fn for_workspace(workspace_root: &Path) -> Self {
        Self {
            schema_version: DEBUG_INSPECTION_STATE_SCHEMA_VERSION,
            workspace_root: strip_windows_verbatim_prefix(workspace_root),
            watch_expressions: Vec::new(),
            live_watch_expressions: Vec::new(),
            live_watch_interval_ms: DEFAULT_LIVE_WATCH_INTERVAL_MS,
            memory_expression: default_sram_base(),
            memory_view_mode: PersistedMemoryViewMode::Hex16,
            memory_page_size: DEFAULT_MEMORY_PAGE_SIZE,
            svd_override_path: None,
            rtt_config: PersistedRttConfig::default(),
        }
    }

    pub fn normalize_and_validate(&mut self) -> Result<(), PinaraError> {
        if self.schema_version != DEBUG_INSPECTION_STATE_SCHEMA_VERSION {
            return Err(PinaraError::UnsupportedSchemaVersion {
                kind: "debug_inspection".to_owned(),
                found: self.schema_version,
                supported: DEBUG_INSPECTION_STATE_SCHEMA_VERSION,
            });
        }
        self.workspace_root = strip_windows_verbatim_prefix(&self.workspace_root);
        self.watch_expressions = dedup_non_empty(&self.watch_expressions, MAX_WATCH_EXPRESSIONS);
        self.live_watch_expressions = dedup_non_empty(&self.live_watch_expressions, 16);
        self.live_watch_interval_ms = self
            .live_watch_interval_ms
            .clamp(MIN_LIVE_WATCH_INTERVAL_MS, MAX_LIVE_WATCH_INTERVAL_MS);
        self.memory_page_size = match self.memory_page_size {
            0..=384 => 256,
            385..=768 => 512,
            _ => 1024,
        };
        if self.memory_expression.trim().is_empty() {
            self.memory_expression = default_sram_base();
        }
        if self.rtt_config.auto_from_elf_symbol && self.rtt_config.address_input.trim().is_empty() {
            self.rtt_config.address_input = default_sram_base();
        }
        if self.rtt_config.search_size_bytes == 0 {
            self.rtt_config.search_size_bytes = DEFAULT_RTT_SEARCH_SIZE;
        }
        self.rtt_config.polling_interval_ms = self.rtt_config.polling_interval_ms.clamp(5, 1_000);
        Ok(())
    }
}

fn dedup_non_empty(items: &[String], max_items: usize) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if !trimmed.is_empty()
            && !out.iter().any(|existing: &String| existing == trimmed)
            && out.len() < max_items
        {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Atomic local store for per-workspace debug inspection state.
#[derive(Debug, Clone)]
pub struct DebugInspectionStore {
    root_dir: PathBuf,
    writes: WriteQueue,
}

impl DebugInspectionStore {
    pub fn new(root_dir: PathBuf) -> Self {
        Self {
            root_dir,
            writes: WriteQueue::default(),
        }
    }

    pub fn default_platform_store() -> Self {
        Self::new(platform_state_dir().join("debug_inspection"))
    }

    /// Uses `<config_dir>/debug_inspection` when an explicit `config_dir` override is configured
    /// (such as hermetic workbench tests), otherwise falls back to the platform state directory.
    pub fn for_config_or_platform(config_dir: Option<&Path>) -> Self {
        match config_dir {
            Some(dir) => Self::new(dir.join("debug_inspection")),
            None => Self::default_platform_store(),
        }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn state_path_for_workspace(&self, workspace_root: &Path) -> PathBuf {
        let clean = strip_windows_verbatim_prefix(workspace_root);
        let key = FilePathKey::from_path(&clean);
        let digest = sha256_hex(key.as_str().as_bytes());
        self.root_dir.join(format!("{}.json", &digest[..24]))
    }

    pub async fn load(
        &self,
        workspace_root: &Path,
    ) -> Result<WorkspaceDebugInspectionState, PinaraError> {
        let path = self.state_path_for_workspace(workspace_root);
        let bytes = match tokio::fs::read(&path).await {
            Ok(b) => b,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(WorkspaceDebugInspectionState::for_workspace(workspace_root));
            }
            Err(source) => return Err(PinaraError::FileIo { path, source }),
        };
        let mut state: WorkspaceDebugInspectionState =
            serde_json::from_slice(&bytes).map_err(|err| PinaraError::ConfigCorrupted {
                path: path.clone(),
                message: err.to_string(),
            })?;
        state.normalize_and_validate()?;
        Ok(state)
    }

    pub fn save(
        &self,
        handle: &Handle,
        state: &WorkspaceDebugInspectionState,
    ) -> impl Future<Output = Result<PersistenceWriteOutcome, PinaraError>> + Send + use<> {
        let root_dir = self.root_dir.clone();
        let dest = self.state_path_for_workspace(&state.workspace_root);
        let mut normalized = state.clone();
        self.writes.enqueue(dest.clone(), handle, async move {
            normalized.normalize_and_validate()?;
            let bytes = serde_json::to_vec_pretty(&normalized)
                .map_err(|err| PinaraError::InvalidState(err.to_string()))?;
            tokio::task::spawn_blocking(move || write_atomic(&root_dir, &dest, &bytes))
                .await
                .map_err(|err| PinaraError::InvalidState(err.to_string()))?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pinara-dbg-store-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn persists_watch_memory_svd_and_live_rtt_per_workspace_without_touching_repo() {
        let state_root = unique_dir("state");
        let ws_root = unique_dir("workspace");
        let store = DebugInspectionStore::new(state_root.clone());

        let initial = store.load(&ws_root).await.expect("load empty");
        assert!(initial.watch_expressions.is_empty());
        assert!(!ws_root.join(".pinara").exists());

        let mut updated = WorkspaceDebugInspectionState::for_workspace(&ws_root);
        updated.watch_expressions = vec![
            "g_tick_count".into(),
            "  g_tick_count  ".into(),
            "rx_buf".into(),
        ];
        updated.live_watch_expressions = vec!["g_tick_count".into()];
        updated.live_watch_interval_ms = 50; // clamped to 100
        updated.memory_expression = "0x20000010".into();
        updated.memory_view_mode = PersistedMemoryViewMode::Word32;
        updated.memory_page_size = 512;
        updated.svd_override_path = Some(ws_root.join("STM32F103xx.svd"));

        store
            .save(&Handle::current(), &updated)
            .await
            .expect("atomic save");

        assert!(
            !ws_root.join(".pinara").exists(),
            "local inspection state must not write inside workspace repo"
        );

        let reloaded = store.load(&ws_root).await.expect("reload");
        assert_eq!(reloaded.watch_expressions, ["g_tick_count", "rx_buf"]);
        assert_eq!(reloaded.live_watch_expressions, ["g_tick_count"]);
        assert_eq!(reloaded.live_watch_interval_ms, MIN_LIVE_WATCH_INTERVAL_MS);
        assert_eq!(reloaded.memory_expression, "0x20000010");
        assert_eq!(reloaded.memory_view_mode, PersistedMemoryViewMode::Word32);
        assert_eq!(reloaded.memory_page_size, 512);
        assert_eq!(
            reloaded.svd_override_path,
            Some(ws_root.join("STM32F103xx.svd"))
        );

        let _ = std::fs::remove_dir_all(&state_root);
        let _ = std::fs::remove_dir_all(&ws_root);
    }
}
