mod app_settings;
mod artifact_store;
mod debug_inspection_store;
pub mod editor_session;
pub mod exit_drafts;
mod flash_store;
mod local_config;
pub mod preference_transfer;
mod project_config;
mod tools_config;
mod workspace_session;
mod write_queue;

pub use app_settings::{AppSettingsStore, LoadedAppSettings};
pub use artifact_store::{
    ArtifactCaptureInput, ArtifactPin, ArtifactStore, DEFAULT_MAX_ARTIFACT_RECORDS,
    FlashImageCaptureInput, MAX_ARTIFACT_ELF_BYTES, MAX_FLASH_IMAGE_BYTES, ProgramImageInput,
    locate_firmware_symbol_source_sync, locate_firmware_symbol_source_with_kind_sync,
    read_file_bounded_sync,
};
pub use debug_inspection_store::{
    DEBUG_INSPECTION_STATE_SCHEMA_VERSION, DEFAULT_LIVE_WATCH_INTERVAL_MS,
    DEFAULT_MEMORY_PAGE_SIZE, DEFAULT_RTT_POLLING_MS, DEFAULT_RTT_SEARCH_SIZE,
    DebugInspectionStore, MAX_LIVE_WATCH_INTERVAL_MS, MAX_WATCH_EXPRESSIONS,
    MIN_LIVE_WATCH_INTERVAL_MS, PersistedMemoryViewMode, PersistedRttConfig,
    WorkspaceDebugInspectionState,
};
pub use flash_store::{DEFAULT_MAX_FLASH_RECORDS, FlashRecordStore};
pub use local_config::{
    LoadedLocalProjectConfig, LoadedProjectLocalConfig, LocalProjectConfigStore,
    ProjectLocalConfigStore,
};
pub use project_config::{LoadedProjectConfig, ProjectConfigStore};
pub use tools_config::{LoadedToolsConfig, ToolsConfigStore};
pub use workspace_session::WorkspaceSessionStore;
pub use write_queue::PersistenceWriteOutcome;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use pinara_core::{
    PinaraError, TextDiffSummary, TextEncoding, decode_document_auto,
    decode_document_with_encoding, summarize_text_diff,
};

use crate::document_io::replace_file;
fn platform_config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("PINARA_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        return dir.into();
    }
    dirs::config_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(|| std::env::temp_dir().join("pinara-config"))
        .join("Pinara")
        .join("config")
}

async fn read_config<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<Option<T>, PinaraError> {
    let raw = match tokio::fs::read_to_string(path).await {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(PinaraError::FileIo {
                path: path.to_owned(),
                source,
            });
        }
    };
    toml::from_str(&raw)
        .map(Some)
        .map_err(|err| PinaraError::ConfigCorrupted {
            path: path.to_owned(),
            message: err.to_string(),
        })
}

fn platform_state_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("PINARA_STATE_DIR").filter(|dir| !dir.is_empty()) {
        return dir.into();
    }
    dirs::data_local_dir()
        .or_else(dirs::state_dir)
        .unwrap_or_else(|| std::env::temp_dir().join("pinara-state"))
        .join("Pinara")
        .join("state")
}

fn write_atomic(dir: &Path, dest: &Path, bytes: &[u8]) -> Result<(), PinaraError> {
    use std::io::Write as _;
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);
    std::fs::create_dir_all(dir).map_err(|source| PinaraError::FileIo {
        path: dir.to_path_buf(),
        source,
    })?;
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".pinara-tmp-{}-{seq}", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp)
        .map_err(|source| PinaraError::FileIo {
            path: tmp.clone(),
            source,
        })?;
    let result = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    result
        .and_then(|_| replace_file(&tmp, dest))
        .map_err(|source| {
            let _ = std::fs::remove_file(&tmp);
            PinaraError::FileIo {
                path: dest.to_path_buf(),
                source,
            }
        })
}

/// Computes a bounded line diff summary between the current disk file at `path` and `buffer_text`.
pub async fn diff_buffer_against_disk(
    path: &Path,
    encoding: TextEncoding,
    buffer_text: &str,
    max_preview_lines: usize,
) -> Result<TextDiffSummary, PinaraError> {
    Ok(summarize_text_diff(
        &read_disk_text_for_comparison(path, encoding).await?,
        buffer_text,
        max_preview_lines,
    ))
}

/// Reads the normalized disk snapshot used by both comparison views and summaries.
pub async fn read_disk_text_for_comparison(
    path: &Path,
    encoding: TextEncoding,
) -> Result<String, PinaraError> {
    let raw = tokio::fs::read(path)
        .await
        .map_err(|source| PinaraError::FileIo {
            path: path.to_path_buf(),
            source,
        })?;
    let loaded = decode_document_with_encoding(
        pinara_core::DocumentId(0),
        path.to_path_buf(),
        &raw,
        encoding,
    )
    .or_else(|_| decode_document_auto(pinara_core::DocumentId(0), path.to_path_buf(), &raw))?;

    Ok(loaded.normalized_text)
}

pub fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}
