use std::path::{Path, PathBuf};

use pinara_core::{
    FilePathKey, FlashRecord, PinaraError, strip_windows_verbatim_prefix, validate_flash_record,
};

use super::{platform_state_dir, write_atomic};

/// Default number of flash history records retained on disk.
pub const DEFAULT_MAX_FLASH_RECORDS: usize = 64;

/// Persists `FlashRecord` JSON files atomically under `<state_dir>/flash_records/`.
#[derive(Debug, Clone)]
pub struct FlashRecordStore {
    root_dir: PathBuf,
    max_records: usize,
}

impl FlashRecordStore {
    pub fn new(root_dir: PathBuf) -> Self {
        Self {
            root_dir,
            max_records: DEFAULT_MAX_FLASH_RECORDS,
        }
    }

    /// Default platform store: `<PINARA_STATE_DIR or %LOCALAPPDATA%\Pinara\state>\flash_records`.
    pub fn default_platform_store() -> Self {
        Self::new(platform_state_dir().join("flash_records"))
    }

    pub fn with_max_records(mut self, max_records: usize) -> Self {
        self.max_records = max_records.max(1);
        self
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn record_path(&self, record_id: &str) -> PathBuf {
        self.root_dir.join(format!("{record_id}.json"))
    }

    /// Atomically writes `record` and prunes excess oldest records.
    /// Blocking: call from `spawn_blocking`, never from the UI thread.
    pub fn save_sync(&self, record: &FlashRecord) -> Result<PathBuf, PinaraError> {
        validate_flash_record(record)?;
        let bytes = serde_json::to_vec_pretty(record).map_err(|err| {
            PinaraError::InvalidState(pinara_core::tr!(
                "engine.io.flash_record_serialize_failed",
                err = err
            ))
        })?;
        let dest = self.record_path(&record.record_id);
        write_atomic(&self.root_dir, &dest, &bytes)?;
        self.prune_sync();
        Ok(dest)
    }

    /// Lists all valid flash records sorted newest-first (`finished_at_ms` descending).
    pub fn list_all_sync(&self) -> Result<Vec<FlashRecord>, PinaraError> {
        let rd = match std::fs::read_dir(&self.root_dir) {
            Ok(rd) => rd,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => {
                return Err(PinaraError::FileIo {
                    path: self.root_dir.clone(),
                    source,
                });
            }
        };

        let mut records = Vec::new();
        for entry in rd.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.contains(".pinara-tmp-") || !name.ends_with(".json") {
                continue;
            }
            let Ok(raw) = std::fs::read(&path) else {
                continue;
            };
            let Ok(record) = serde_json::from_slice::<FlashRecord>(&raw) else {
                continue;
            };
            if validate_flash_record(&record).is_ok() {
                records.push(record);
            }
        }

        records.sort_by(|a, b| {
            b.finished_at_ms
                .cmp(&a.finished_at_ms)
                .then_with(|| b.started_at_ms.cmp(&a.started_at_ms))
                .then_with(|| b.record_id.cmp(&a.record_id))
        });
        Ok(records)
    }

    /// Lists valid flash records belonging to `workspace_root`, sorted newest-first.
    pub fn list_for_workspace_sync(
        &self,
        workspace_root: &Path,
    ) -> Result<Vec<FlashRecord>, PinaraError> {
        let target_key = FilePathKey::from_path(&strip_windows_verbatim_prefix(workspace_root));
        Ok(self
            .list_all_sync()?
            .into_iter()
            .filter(|rec| {
                FilePathKey::from_path(&strip_windows_verbatim_prefix(&rec.workspace_root))
                    == target_key
            })
            .collect())
    }

    /// Returns the most recent flash record for `workspace_root`, if any.
    pub fn latest_for_workspace_sync(
        &self,
        workspace_root: &Path,
    ) -> Result<Option<FlashRecord>, PinaraError> {
        Ok(self
            .list_for_workspace_sync(workspace_root)?
            .into_iter()
            .next())
    }

    fn prune_sync(&self) {
        let Ok(records) = self.list_all_sync() else {
            return;
        };
        if records.len() <= self.max_records {
            return;
        }
        for stale in records.into_iter().skip(self.max_records) {
            let _ = std::fs::remove_file(self.record_path(&stale.record_id));
        }
    }
}
