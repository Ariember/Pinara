use std::path::{Path, PathBuf};

use pinara_core::{PinaraError, ProjectConfig, strip_windows_verbatim_prefix};

use crate::document_io::{create_dir_all, write_bytes_atomic};

const PINARA_DIR_NAME: &str = ".pinara";
const PROJECT_CONFIG_FILENAME: &str = "project.toml";

/// Result of loading `<workspace>/.pinara/project.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedProjectConfig {
    pub config: ProjectConfig,
    pub has_build_provider: bool,
    /// `false` when `.pinara/project.toml` does not yet exist (returned defaults without writing).
    pub existed_on_disk: bool,
    pub path: PathBuf,
}

/// Manages shared project workflow configuration (`<workspace>/.pinara/project.toml`).
///
/// Never creates or overwrites `.pinara/project.toml` during read-only inspection; corrupted
/// or future-schema files return structured errors and leave on-disk bytes untouched.
#[derive(Debug, Clone)]
pub struct ProjectConfigStore {
    workspace_root: PathBuf,
}

impl ProjectConfigStore {
    pub fn for_workspace(workspace_root: &Path) -> Self {
        Self {
            workspace_root: strip_windows_verbatim_prefix(workspace_root),
        }
    }

    pub fn pinara_dir(&self) -> PathBuf {
        self.workspace_root.join(PINARA_DIR_NAME)
    }

    pub fn config_path(&self) -> PathBuf {
        self.pinara_dir().join(PROJECT_CONFIG_FILENAME)
    }

    fn default_project_name(&self) -> String {
        self.workspace_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "pinara-project".to_string())
    }

    /// Loads `<workspace>/.pinara/project.toml` without creating or modifying any files.
    pub async fn load(&self) -> Result<LoadedProjectConfig, PinaraError> {
        let path = self.config_path();
        let Some(table) = super::read_config::<toml::Table>(&path).await? else {
            return Ok(LoadedProjectConfig {
                config: ProjectConfig::for_workspace_name(self.default_project_name()),
                existed_on_disk: false,
                has_build_provider: false,
                path,
            });
        };
        let parse_error = |err: toml::de::Error| PinaraError::ConfigCorrupted {
            path: path.clone(),
            message: err.to_string(),
        };
        let has_build_provider = table
            .get("build")
            .and_then(|build| build.get("provider"))
            .is_some();
        let mut config: ProjectConfig = table.try_into().map_err(parse_error)?;
        config.validate()?;
        if config.name.trim().is_empty() {
            config.name = self.default_project_name();
        }

        Ok(LoadedProjectConfig {
            config,
            existed_on_disk: true,
            has_build_provider,
            path,
        })
    }

    /// Atomically writes `<workspace>/.pinara/project.toml` via temp file + `MoveFileExW`.
    pub async fn save(&self, config: &ProjectConfig) -> Result<PathBuf, PinaraError> {
        config.validate()?;

        let dir = self.pinara_dir();
        create_dir_all(&dir).await?;

        let body = toml::to_string_pretty(config).map_err(|err| {
            PinaraError::InvalidState(pinara_core::tr!(
                "engine.io.project_config_serialize_failed",
                err = err
            ))
        })?;
        let payload = pinara_core::tr!("engine.io.project_config_header", body = body);

        let dest = self.config_path();
        write_bytes_atomic(&dest, payload.as_bytes(), None).await?;
        Ok(dest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_ws_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pinara-projcfg-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp ws dir");
        dir
    }

    #[tokio::test]
    async fn missing_project_config_returns_defaults_without_creating_pinara_dir() {
        let dir = unique_ws_dir("missing");
        let store = ProjectConfigStore::for_workspace(&dir);

        let loaded = store.load().await.expect("load missing");
        assert!(!loaded.existed_on_disk);
        assert!(!store.pinara_dir().exists());
        assert_eq!(loaded.config.schema_version, 1);
        assert_eq!(loaded.config.build.provider, "cmake");

        let mut cfg = loaded.config;
        cfg.build.configure_preset = Some("Debug".to_string());
        cfg.build.target = Some("pinara_minimal.elf".to_string());
        store.save(&cfg).await.expect("save project config");

        let reloaded = store.load().await.expect("reload project config");
        assert!(reloaded.existed_on_disk);
        assert_eq!(
            reloaded.config.build.configure_preset.as_deref(),
            Some("Debug")
        );
        assert_eq!(
            reloaded.config.build.target.as_deref(),
            Some("pinara_minimal.elf")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn corrupted_and_future_project_configs_are_rejected_without_overwriting() {
        let dir = unique_ws_dir("corrupt");
        let store = ProjectConfigStore::for_workspace(&dir);
        std::fs::create_dir_all(store.pinara_dir()).unwrap();

        let bad_toml = "schema_version = 1\n[build\nbroken";
        std::fs::write(store.config_path(), bad_toml).unwrap();
        let err = store.load().await.expect_err("must reject invalid TOML");
        assert!(matches!(err, PinaraError::ConfigCorrupted { .. }));
        assert_eq!(
            std::fs::read_to_string(store.config_path()).unwrap(),
            bad_toml
        );

        let future_toml = "schema_version = 99\nname = \"future\"\n[build]\nprovider = \"cmake\"\n";
        std::fs::write(store.config_path(), future_toml).unwrap();
        let err = store.load().await.expect_err("must reject future schema");
        assert!(matches!(
            err,
            PinaraError::UnsupportedSchemaVersion { found: 99, .. }
        ));
        assert_eq!(
            std::fs::read_to_string(store.config_path()).unwrap(),
            future_toml
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
