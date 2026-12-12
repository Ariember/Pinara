use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use pinara_core::{PinaraError, UserToolsConfig};
use tokio::io::AsyncWriteExt as _;

use crate::document_io::replace_file;

static CONFIG_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

const TOOLS_CONFIG_FILENAME: &str = "tools.toml";

/// Result of loading `tools.toml` from the user application config directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedToolsConfig {
    pub config: UserToolsConfig,
    /// `false` when no config file existed yet (fresh defaults returned without writing to disk).
    pub existed_on_disk: bool,
    /// Populated when a legacy schema (e.g. v1) was migrated in-memory to `USER_TOOLS_SCHEMA_VERSION`.
    pub migrated_from_schema: Option<u32>,
    pub path: PathBuf,
}

/// Manages user-level toolchain configuration (`tools.toml`) in the platform config directory.
///
/// Local machine tool paths are stored per-user (Windows `%APPDATA%\Pinara\config\tools.toml`,
/// overridable via `PINARA_CONFIG_DIR`) and are NEVER written into shared project files.
/// Corrupted or future-schema config files return structured errors and are never silently overwritten.
#[derive(Debug, Clone)]
pub struct ToolsConfigStore {
    root_dir: PathBuf,
}

impl ToolsConfigStore {
    /// Creates a store rooted at an explicit directory (ideal for tests or portable overrides).
    pub fn new(root_dir: PathBuf) -> Self {
        Self { root_dir }
    }

    /// Resolves the platform user config directory:
    /// - Honors `PINARA_CONFIG_DIR` if explicitly configured;
    /// - On Windows, uses `%APPDATA%\Pinara\config` via `dirs::config_dir()`;
    /// - Falls back to `<temp_dir>/pinara-config` only if platform dirs are unavailable.
    pub fn default_platform_store() -> Self {
        if let Some(override_dir) = std::env::var_os("PINARA_CONFIG_DIR")
            && !override_dir.is_empty()
        {
            return Self::new(PathBuf::from(override_dir));
        }

        let base = dirs::config_dir()
            .or_else(dirs::data_local_dir)
            .unwrap_or_else(|| std::env::temp_dir().join("pinara-config"));
        Self::new(base.join("Pinara").join("config"))
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn config_path(&self) -> PathBuf {
        self.root_dir.join(TOOLS_CONFIG_FILENAME)
    }

    /// Loads `tools.toml` asynchronously.
    ///
    /// - Missing file -> returns `UserToolsConfig::default()` with `existed_on_disk = false`
    ///   without creating or modifying any file.
    /// - Invalid TOML -> returns `PinaraError::ConfigCorrupted`.
    /// - Unknown `schema_version` -> returns `PinaraError::UnsupportedSchemaVersion`.
    pub async fn load(&self) -> Result<LoadedToolsConfig, PinaraError> {
        let path = self.config_path();
        let raw = match tokio::fs::read_to_string(&path).await {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(LoadedToolsConfig {
                    config: UserToolsConfig::default(),
                    existed_on_disk: false,
                    migrated_from_schema: None,
                    path,
                });
            }
            Err(source) => {
                return Err(PinaraError::FileIo { path, source });
            }
        };

        let mut config: UserToolsConfig =
            toml::from_str(&raw).map_err(|err| PinaraError::ConfigCorrupted {
                path: path.clone(),
                message: err.to_string(),
            })?;
        let migrated_from_schema = config.migrate_if_needed()?;

        Ok(LoadedToolsConfig {
            config,
            existed_on_disk: true,
            migrated_from_schema,
            path,
        })
    }

    /// Atomically persists `config` to `tools.toml` via temp file + `MoveFileExW`.
    pub async fn save(&self, config: &UserToolsConfig) -> Result<PathBuf, PinaraError> {
        config.validate()?;

        tokio::fs::create_dir_all(&self.root_dir)
            .await
            .map_err(|source| PinaraError::FileIo {
                path: self.root_dir.clone(),
                source,
            })?;

        let body = toml::to_string_pretty(config).map_err(|err| {
            PinaraError::InvalidState(pinara_core::tr!(
                "engine.io.tools_config_serialize_failed",
                err = err
            ))
        })?;
        let payload = pinara_core::tr!("engine.io.tools_config_header", body = body);

        let dest = self.config_path();
        let seq = CONFIG_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = self.root_dir.join(format!(
            ".{TOOLS_CONFIG_FILENAME}.pinara-tmp-{}-{seq}",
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
    use pinara_core::{ToolKind, USER_TOOLS_SCHEMA_VERSION};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_config_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pinara-cfg-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp config dir");
        dir
    }

    #[tokio::test]
    async fn missing_config_returns_defaults_without_creating_file_and_round_trips_atomically() {
        let dir = unique_config_dir("roundtrip");
        let store = ToolsConfigStore::new(dir.clone());

        let loaded = store.load().await.expect("load missing config");
        assert!(!loaded.existed_on_disk);
        assert!(!store.config_path().exists());
        assert_eq!(loaded.config, UserToolsConfig::default());

        let mut cfg = loaded.config;
        cfg.probe_timeout_secs = 8;
        cfg.esp_idf_installation = Some("esp-idf-test-6".into());
        cfg.extra_search_dirs.push(PathBuf::from(r"E:\Toolchains"));
        cfg.set_tool_path(
            ToolKind::Cmake,
            Some(PathBuf::from(r"C:\Program Files\CMake\bin\cmake.exe")),
        );
        cfg.record_verified_version(
            ToolKind::Cmake,
            Some("4.4.2".to_string()),
            Some("cmake version 4.4.2".to_string()),
        );

        let saved_path = store.save(&cfg).await.expect("save tools.toml");
        assert_eq!(saved_path, store.config_path());
        assert!(saved_path.is_file());

        let reloaded = store.load().await.expect("reload saved config");
        assert!(reloaded.existed_on_disk);
        assert_eq!(reloaded.config, cfg);

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn corrupted_and_future_schema_configs_return_errors_without_overwriting() {
        let dir = unique_config_dir("corrupt");
        let store = ToolsConfigStore::new(dir.clone());

        let corrupt_content = "schema_version = [not valid toml";
        tokio::fs::write(store.config_path(), corrupt_content)
            .await
            .unwrap();
        let err = store.load().await.unwrap_err();
        assert!(matches!(err, PinaraError::ConfigCorrupted { .. }));
        assert_eq!(
            tokio::fs::read_to_string(store.config_path())
                .await
                .unwrap(),
            corrupt_content
        );

        let future_content = format!("schema_version = {}\n", USER_TOOLS_SCHEMA_VERSION + 7);
        tokio::fs::write(store.config_path(), &future_content)
            .await
            .unwrap();
        let err = store.load().await.unwrap_err();
        assert!(matches!(
            err,
            PinaraError::UnsupportedSchemaVersion {
                found: 9,
                supported: 2,
                ..
            }
        ));
        assert_eq!(
            tokio::fs::read_to_string(store.config_path())
                .await
                .unwrap(),
            future_content
        );

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn loads_and_migrates_v1_tools_toml_without_silently_overwriting_disk() {
        let dir = unique_config_dir("migrate-v1");
        let store = ToolsConfigStore::new(dir.clone());

        let v1_raw = concat!(
            "schema_version = 1\n",
            "probe_timeout_secs = 7\n",
            "extra_search_dirs = [\"E:\\\\Toolchains\"]\n\n",
            "[tools.ninja]\n",
            "path = \"C:\\\\Ninja\\\\ninja.exe\"\n",
            "last_verified_version = \"1.13.2\"\n\n",
            "[tools.arm-none-eabi-gcc]\n",
            "path = \"D:\\\\Arm\\\\14.2\\\\bin\\\\arm-none-eabi-gcc.exe\"\n",
        );
        tokio::fs::write(store.config_path(), v1_raw).await.unwrap();

        let loaded = store.load().await.expect("load v1 tools.toml");
        assert!(loaded.existed_on_disk);
        assert_eq!(loaded.migrated_from_schema, Some(1));
        assert_eq!(loaded.config.schema_version, USER_TOOLS_SCHEMA_VERSION);
        assert_eq!(
            loaded.config.configured_path(ToolKind::Ninja),
            Some(Path::new(r"C:\Ninja\ninja.exe"))
        );
        assert_eq!(
            loaded.config.configured_path(ToolKind::ArmGcc),
            Some(Path::new(r"D:\Arm\14.2\bin\arm-none-eabi-gcc.exe"))
        );
        // Must NOT silently overwrite on-disk v1 file during read-only load (AGENTS.md Rule 10)
        assert_eq!(
            tokio::fs::read_to_string(store.config_path())
                .await
                .unwrap(),
            v1_raw
        );

        // Saving explicitly writes schema_version = 2
        store.save(&loaded.config).await.expect("save migrated v2");
        let reloaded = store.load().await.expect("reload v2");
        assert_eq!(reloaded.migrated_from_schema, None);
        assert_eq!(reloaded.config.schema_version, 2);

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
