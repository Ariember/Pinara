use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use pinara_core::{FilePathKey, LocalProjectConfig, PinaraError, strip_windows_verbatim_prefix};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::Mutex as AsyncMutex;

use crate::document_io::replace_file;

static LOCAL_CFG_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

const PINARA_DIR_NAME: &str = ".pinara";
const LOCAL_CONFIG_FILENAME: &str = "local.toml";

#[derive(Default)]
struct WorkspaceLocalQueueState {
    next_seq: u64,
    latest: Option<(u64, LocalProjectConfig)>,
    committed_seq: u64,
}

#[derive(Default)]
struct WorkspaceLocalSlot {
    io_lock: AsyncMutex<()>,
    queue: StdMutex<WorkspaceLocalQueueState>,
}

fn workspace_local_slot(config_path: &Path) -> Arc<WorkspaceLocalSlot> {
    static SLOTS: OnceLock<StdMutex<HashMap<FilePathKey, Arc<WorkspaceLocalSlot>>>> =
        OnceLock::new();
    let map = SLOTS.get_or_init(|| StdMutex::new(HashMap::new()));
    let key = FilePathKey::from_path(config_path);
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(key)
        .or_insert_with(|| Arc::new(WorkspaceLocalSlot::default()))
        .clone()
}

/// Result of loading `<workspace>/.pinara/local.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedLocalProjectConfig {
    pub config: LocalProjectConfig,
    /// `false` when `.pinara/local.toml` does not yet exist on disk.
    pub existed_on_disk: bool,
    pub path: PathBuf,
}

/// Manages machine-local workspace overrides (`<workspace>/.pinara/local.toml`, gitignored, §5.1).
///
/// Never creates `.pinara/local.toml` during read-only workspace inspection, and never overwrites
/// corrupted or future-schema files without explicit error reporting.
#[derive(Debug, Clone)]
pub struct LocalProjectConfigStore {
    workspace_root: PathBuf,
}

pub type ProjectLocalConfigStore = LocalProjectConfigStore;
pub type LoadedProjectLocalConfig = LoadedLocalProjectConfig;

impl LocalProjectConfigStore {
    pub fn for_workspace(workspace_root: &Path) -> Self {
        Self {
            workspace_root: strip_windows_verbatim_prefix(workspace_root),
        }
    }

    pub fn pinara_dir(&self) -> PathBuf {
        self.workspace_root.join(PINARA_DIR_NAME)
    }

    pub fn config_path(&self) -> PathBuf {
        self.pinara_dir().join(LOCAL_CONFIG_FILENAME)
    }

    /// Loads `<workspace>/.pinara/local.toml` read-only without touching the filesystem if absent.
    pub async fn load(&self) -> Result<LoadedLocalProjectConfig, PinaraError> {
        let path = self.config_path();
        let slot = workspace_local_slot(&path);
        let _io_guard = slot.io_lock.lock().await;
        Self::read_and_parse(&path).await
    }

    async fn read_and_parse(path: &Path) -> Result<LoadedLocalProjectConfig, PinaraError> {
        let raw = match tokio::fs::read_to_string(path).await {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(LoadedLocalProjectConfig {
                    config: LocalProjectConfig::default(),
                    existed_on_disk: false,
                    path: path.to_path_buf(),
                });
            }
            Err(source) => {
                return Err(PinaraError::FileIo {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };

        let config: LocalProjectConfig =
            toml::from_str(&raw).map_err(|err| PinaraError::ConfigCorrupted {
                path: path.to_path_buf(),
                message: err.to_string(),
            })?;
        config.validate()?;

        Ok(LoadedLocalProjectConfig {
            config,
            existed_on_disk: true,
            path: path.to_path_buf(),
        })
    }

    /// Synchronously records a newer desired `LocalProjectConfig` snapshot for this workspace
    /// before background tasks run, preventing out-of-order async tasks from dropping updates.
    pub fn enqueue_save(&self, config: LocalProjectConfig) -> u64 {
        let slot = workspace_local_slot(&self.config_path());
        let mut queue = slot.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.next_seq += 1;
        let seq = queue.next_seq;
        queue.latest = Some((seq, config));
        seq
    }

    /// Commits the latest enqueued configuration for this workspace if `seq` has not already been
    /// superseded by a completed newer commit. Never overwrites a corrupt or future-schema file.
    pub async fn flush_enqueued(&self, seq: u64) -> Result<Option<PathBuf>, PinaraError> {
        let dest = self.config_path();
        let slot = workspace_local_slot(&dest);
        let _io_guard = slot.io_lock.lock().await;

        let (target_seq, target_cfg) = {
            let queue = slot.queue.lock().unwrap_or_else(|e| e.into_inner());
            if queue.committed_seq >= seq {
                return Ok(None);
            }
            match &queue.latest {
                Some((latest_seq, latest_cfg)) => (*latest_seq, latest_cfg.clone()),
                None => return Ok(None),
            }
        };

        target_cfg.validate()?;
        let mut merged = Self::read_and_parse(&dest).await?.config;
        merged.probe = target_cfg.probe;
        merged.backend_override = target_cfg.backend_override;
        let written = self.write_under_io_lock(&merged).await?;
        {
            let mut queue = slot.queue.lock().unwrap_or_else(|e| e.into_inner());
            queue.committed_seq = queue.committed_seq.max(target_seq);
        }
        Ok(Some(written))
    }

    /// Atomically persists `<workspace>/.pinara/local.toml` via temp file + `MoveFileExW`.
    /// Serialized per workspace and refuses to overwrite corrupt or future-schema files on disk.
    pub async fn save(&self, config: &LocalProjectConfig) -> Result<PathBuf, PinaraError> {
        let dest = self.config_path();
        let slot = workspace_local_slot(&dest);
        let _io_guard = slot.io_lock.lock().await;
        let mut merged = Self::read_and_parse(&dest).await?.config;
        merged.extra_sections.extend(config.extra_sections.clone());
        self.write_under_io_lock(&LocalProjectConfig {
            extra_sections: merged.extra_sections,
            ..config.clone()
        })
        .await
    }

    pub async fn save_toolchain(
        &self,
        config: &LocalProjectConfig,
    ) -> Result<PathBuf, PinaraError> {
        config.validate()?;
        let dest = self.config_path();
        let slot = workspace_local_slot(&dest);
        let _io_guard = slot.io_lock.lock().await;
        let mut merged = Self::read_and_parse(&dest).await?.config;
        merged
            .toolchain_profile
            .clone_from(&config.toolchain_profile);
        merged
            .target_toolchain_profiles
            .clone_from(&config.target_toolchain_profiles);
        merged
            .compiler_path_overrides
            .clone_from(&config.compiler_path_overrides);
        merged.toolchains.clone_from(&config.toolchains);
        self.write_under_io_lock(&merged).await
    }

    async fn write_under_io_lock(
        &self,
        merged: &LocalProjectConfig,
    ) -> Result<PathBuf, PinaraError> {
        merged.validate()?;
        let dest = self.config_path();
        let dir = self.pinara_dir();
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|source| PinaraError::FileIo {
                path: dir.clone(),
                source,
            })?;

        let body = toml::to_string_pretty(&merged).map_err(|err| {
            PinaraError::InvalidState(pinara_core::tr!(
                "engine.io.local_config_serialize_failed",
                err = err
            ))
        })?;
        let payload = pinara_core::tr!("engine.io.local_config_header", body = body);

        let seq = LOCAL_CFG_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = dir.join(format!(
            ".{LOCAL_CONFIG_FILENAME}.pinara-tmp-{}-{seq}",
            std::process::id()
        ));

        let write_res: Result<(), std::io::Error> = async {
            let mut file = tokio::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&tmp_path)
                .await?;
            file.write_all(payload.as_bytes()).await?;
            file.sync_all().await?;
            drop(file);
            Ok(())
        }
        .await;

        if let Err(source) = write_res {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(PinaraError::FileIo {
                path: tmp_path,
                source,
            });
        }

        let replace_res = {
            let src = tmp_path.clone();
            let dst = dest.clone();
            tokio::task::spawn_blocking(move || replace_file(&src, &dst))
                .await
                .map_err(|err| std::io::Error::other(err.to_string()))
                .and_then(|inner| inner)
        };

        if let Err(source) = replace_res {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(PinaraError::FileIo { path: dest, source });
        }

        Ok(dest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinara_core::{ProbeKind, ProbeSelector};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_ws_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pinara-localcfg-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp ws dir");
        dir
    }

    #[tokio::test]
    async fn missing_local_config_stays_readonly_and_save_preserves_raw_serial_case() {
        let dir = unique_ws_dir("roundtrip");
        let store = LocalProjectConfigStore::for_workspace(&dir);

        let loaded = store.load().await.expect("load absent local.toml");
        assert!(!loaded.existed_on_disk);
        assert!(!store.pinara_dir().exists());

        let mut cfg = loaded.config;
        cfg.set_probe(&ProbeSelector::with_serial(
            ProbeKind::CmsisDap,
            "07000001066eff57Dap-aB",
        ));
        store.save(&cfg).await.expect("save local.toml");

        let reloaded = store.load().await.expect("reload local.toml");
        assert!(reloaded.existed_on_disk);
        let sel = reloaded.config.remembered_selector().expect("remembered");
        assert_eq!(sel.probe_kind, ProbeKind::CmsisDap);
        assert_eq!(sel.raw_serial_str(), Some("07000001066eff57Dap-aB"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn save_preserves_other_sections_in_local_toml() {
        let dir = unique_ws_dir("preserve-sections");
        let store = LocalProjectConfigStore::for_workspace(&dir);
        std::fs::create_dir_all(store.pinara_dir()).unwrap();
        std::fs::write(
            store.config_path(),
            r#"schema_version = 1
custom_note = "keep-me"

[toolchain]
active_profile = "arm-gnu-15.3"
keil_uv4_override = "C:/Keil_v5/UV4/UV4.exe"

[build]
derived_ninja = true
"#,
        )
        .unwrap();

        let loaded = store
            .load()
            .await
            .expect("load local.toml with extra sections");
        assert_eq!(
            loaded
                .config
                .extra_sections
                .get("toolchain")
                .and_then(|v| v.get("active_profile"))
                .and_then(|v| v.as_str()),
            Some("arm-gnu-15.3")
        );

        // Even saving a freshly constructed LocalProjectConfig merges against disk and keeps [toolchain] & [build]!
        let mut fresh = LocalProjectConfig::default();
        fresh.set_probe(&ProbeSelector::with_serial(ProbeKind::StLink, "37FF7106"));
        store.save(&fresh).await.expect("save probe update");

        let raw_after = std::fs::read_to_string(store.config_path()).unwrap();
        let table: toml::Table = toml::from_str(&raw_after).unwrap();
        assert_eq!(table["custom_note"].as_str(), Some("keep-me"));
        assert_eq!(
            table["toolchain"]["active_profile"].as_str(),
            Some("arm-gnu-15.3")
        );
        assert_eq!(
            table["toolchain"]["keil_uv4_override"].as_str(),
            Some("C:/Keil_v5/UV4/UV4.exe")
        );
        assert_eq!(table["build"]["derived_ninja"].as_bool(), Some(true));
        assert_eq!(table["probe"]["raw_serial"].as_str(), Some("37FF7106"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn delayed_first_save_never_clobbers_later_backend_update_and_preserves_corrupt_or_future_files()
     {
        use pinara_core::DeviceBackendPreference;
        use std::time::Duration;

        // 1. Out-of-order async flush: probe save enqueued first, backend override enqueued second,
        //    first flush delayed until after second flush completes -> both selections remain on disk!
        let dir = unique_ws_dir("ordered-queue");
        let store = LocalProjectConfigStore::for_workspace(&dir);

        let mut cfg1 = LocalProjectConfig::default();
        cfg1.set_probe(&ProbeSelector::with_serial(
            ProbeKind::CmsisDap,
            "DaP-FirstChoice",
        ));
        let seq1 = store.enqueue_save(cfg1.clone());

        let mut cfg2 = cfg1;
        cfg2.backend_override = Some(DeviceBackendPreference::PyOcdPack);
        let seq2 = store.enqueue_save(cfg2);

        let store_fast = store.clone();
        let fast = tokio::spawn(async move { store_fast.flush_enqueued(seq2).await });

        let store_slow = store.clone();
        let slow = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            store_slow.flush_enqueued(seq1).await
        });

        fast.await.unwrap().expect("second save flush");
        let slow_res = slow.await.unwrap().expect("delayed first save flush");
        assert!(
            slow_res.is_none(),
            "stale delayed flush must coalesce/skip instead of overwriting newer config"
        );

        let reopened = LocalProjectConfigStore::for_workspace(&dir)
            .load()
            .await
            .expect("reopen local.toml");
        assert_eq!(
            reopened
                .config
                .remembered_selector()
                .as_ref()
                .and_then(ProbeSelector::raw_serial_str),
            Some("DaP-FirstChoice")
        );
        assert_eq!(
            reopened.config.backend_override,
            Some(DeviceBackendPreference::PyOcdPack)
        );
        let _ = std::fs::remove_dir_all(&dir);

        // 2. Corrupted existing local.toml must NOT be overwritten by save().
        let dir_corrupt = unique_ws_dir("corrupt");
        let store_corrupt = LocalProjectConfigStore::for_workspace(&dir_corrupt);
        std::fs::create_dir_all(store_corrupt.pinara_dir()).unwrap();
        let raw_corrupt = "schema_version = [broken_toml_syntax\n# keep user content intact!\n";
        std::fs::write(store_corrupt.config_path(), raw_corrupt).unwrap();
        assert!(matches!(
            store_corrupt.load().await,
            Err(PinaraError::ConfigCorrupted { .. })
        ));
        assert!(matches!(
            store_corrupt.save(&LocalProjectConfig::default()).await,
            Err(PinaraError::ConfigCorrupted { .. })
        ));
        assert_eq!(
            std::fs::read_to_string(store_corrupt.config_path()).unwrap(),
            raw_corrupt
        );
        let _ = std::fs::remove_dir_all(&dir_corrupt);

        // 3. Future schema_version local.toml must NOT be overwritten by save().
        let dir_future = unique_ws_dir("future-schema");
        let store_future = LocalProjectConfigStore::for_workspace(&dir_future);
        std::fs::create_dir_all(store_future.pinara_dir()).unwrap();
        let raw_future = "schema_version = 99\nfuture_field = \"preserve-me\"\n";
        std::fs::write(store_future.config_path(), raw_future).unwrap();
        assert!(matches!(
            store_future.load().await,
            Err(PinaraError::UnsupportedSchemaVersion { found: 99, .. })
        ));
        let mut replacement = LocalProjectConfig::default();
        replacement.set_probe(&ProbeSelector::with_serial(ProbeKind::StLink, "37FF"));
        assert!(matches!(
            store_future.save(&replacement).await,
            Err(PinaraError::UnsupportedSchemaVersion { found: 99, .. })
        ));
        assert_eq!(
            std::fs::read_to_string(store_future.config_path()).unwrap(),
            raw_future
        );
        let _ = std::fs::remove_dir_all(&dir_future);
    }

    #[tokio::test]
    async fn local_config_loads_readonly_and_persists_per_target_profiles_atomically() {
        let dir = unique_ws_dir("toolchain");
        let store = LocalProjectConfigStore::for_workspace(&dir);
        let loaded = store.load().await.unwrap();
        assert!(!loaded.existed_on_disk);
        assert!(!store.pinara_dir().exists());
        let mut cfg = loaded.config;
        cfg.toolchain_profile = Some("arm-gnu-15.3.1".to_string());
        cfg.set_profile_for_target(Some("bootloader.elf"), Some("arm-gnu-14.2.1".to_string()));
        cfg.compiler_path_overrides.insert(
            "custom".to_string(),
            PathBuf::from(r"D:\Toolchains\arm-gnu\bin\arm-none-eabi-gcc.exe"),
        );

        let saved_path = store.save(&cfg).await.expect("save local.toml");
        assert!(saved_path.is_file());

        let reloaded = store.load().await.expect("reload local.toml");
        assert!(reloaded.existed_on_disk);
        assert_eq!(reloaded.config, cfg);
        let mut devices = LocalProjectConfig::default();
        devices.set_probe(&ProbeSelector::with_serial(ProbeKind::CmsisDap, "Dap-Ab"));
        let seq = store.enqueue_save(devices.clone());
        store.flush_enqueued(seq).await.unwrap();
        assert_eq!(
            store.load().await.unwrap().config.toolchain_profile,
            cfg.toolchain_profile
        );
        cfg.set_profile_for_target(None, Some("new-compiler".into()));
        cfg.toolchains.uv4_executable = Some(PathBuf::from("E:/Keil_v5/UV4/UV4.exe"));
        store.save_toolchain(&cfg).await.unwrap();
        let merged = store.load().await.unwrap().config;
        assert_eq!(merged.probe, devices.probe);
        assert_eq!(merged.toolchain_profile, cfg.toolchain_profile);
        devices.set_probe(&ProbeSelector::with_serial(ProbeKind::StLink, "ST-B"));
        store
            .flush_enqueued(store.enqueue_save(devices))
            .await
            .unwrap();
        assert_eq!(
            store.load().await.unwrap().config.toolchains,
            cfg.toolchains
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod provider_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_local_ws(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pinara-localcfg-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp local ws");
        dir
    }

    #[tokio::test]
    async fn local_config_loads_readonly_and_persists_all_sections_without_dropping_other_settings()
    {
        let dir = unique_local_ws("roundtrip");
        let store = LocalProjectConfigStore::for_workspace(&dir);

        let loaded = store.load().await.expect("load missing local.toml");
        assert!(!loaded.existed_on_disk);
        assert!(!store.pinara_dir().exists());

        // Pre-seed `.pinara/local.toml` with `[toolchains]`, `probe_serial`, AND an unknown `[device_local]` section!
        std::fs::create_dir_all(store.pinara_dir()).unwrap();
        std::fs::write(
            store.config_path(),
            "schema_version = 1\nprobe_serial = \"07000001abc\"\n\n[toolchains]\nuv4_executable = \"E:/Keil_v5/UV4/UV4.exe\"\n\n[device_local]\nswd_khz = 4000\n",
        )
        .unwrap();

        let mut cfg = store.load().await.expect("load seeded local.toml").config;
        assert_eq!(cfg.probe_serial.as_deref(), Some("07000001abc"));
        assert_eq!(
            cfg.toolchains.uv4_executable,
            Some(PathBuf::from("E:/Keil_v5/UV4/UV4.exe"))
        );

        // Update T2 target profile bindings and compiler path overrides atomically
        cfg.toolchain_profile = Some("arm-gnu-15.3.1".to_string());
        cfg.set_profile_for_target(Some("bootloader.elf"), Some("arm-gnu-14.2.1".to_string()));
        cfg.compiler_path_overrides.insert(
            "custom".to_string(),
            PathBuf::from(r"D:\Toolchains\arm-gnu\bin\arm-none-eabi-gcc.exe"),
        );

        let saved_path = store.save(&cfg).await.expect("save local.toml");
        assert!(saved_path.is_file());

        let reloaded = store.load().await.expect("reload local.toml");
        assert!(reloaded.existed_on_disk);
        assert_eq!(reloaded.config, cfg);
        assert_eq!(
            reloaded.config.toolchains.uv4_executable,
            Some(PathBuf::from("E:/Keil_v5/UV4/UV4.exe"))
        );
        assert_eq!(reloaded.config.probe_serial.as_deref(), Some("07000001abc"));

        let raw_saved = std::fs::read_to_string(&saved_path).unwrap();
        let table: toml::Table = toml::from_str(&raw_saved).unwrap();
        assert_eq!(
            table
                .get("device_local")
                .and_then(|v| v.get("swd_khz"))
                .and_then(toml::Value::as_integer),
            Some(4000),
            "atomic save must preserve unknown sections in local.toml"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
