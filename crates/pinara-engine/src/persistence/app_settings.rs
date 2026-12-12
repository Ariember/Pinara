use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use pinara_core::{AppSettings, PinaraError};
use tokio::io::AsyncWriteExt as _;
use tokio::runtime::Handle;

use super::write_queue::{PersistenceWriteOutcome, WriteQueue};
use crate::document_io::replace_file;

static SETTINGS_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

const APP_SETTINGS_FILENAME: &str = "settings.toml";

/// Result of loading `settings.toml` from the user application config directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedAppSettings {
    pub settings: AppSettings,
    /// `false` when no `settings.toml` existed yet (fresh defaults returned without writing).
    pub existed_on_disk: bool,
    pub path: PathBuf,
}

/// Manages user-level workbench settings (`settings.toml`) in the platform config directory.
///
/// Stored alongside `tools.toml` (`%APPDATA%\Pinara\config\settings.toml` on Windows,
/// overridable via `PINARA_CONFIG_DIR`). Corrupted or unsupported-schema files return structured
/// errors and are never silently overwritten.
#[derive(Debug, Clone)]
pub struct AppSettingsStore {
    root_dir: PathBuf,
    writes: WriteQueue,
}

impl AppSettingsStore {
    pub fn new(root_dir: PathBuf) -> Self {
        Self {
            root_dir,
            writes: WriteQueue::default(),
        }
    }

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
        self.root_dir.join(APP_SETTINGS_FILENAME)
    }

    pub async fn load(&self) -> Result<LoadedAppSettings, PinaraError> {
        let path = self.config_path();
        let raw = match tokio::fs::read_to_string(&path).await {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(LoadedAppSettings {
                    settings: AppSettings::default(),
                    existed_on_disk: false,
                    path,
                });
            }
            Err(source) => {
                return Err(PinaraError::FileIo { path, source });
            }
        };

        let mut settings: AppSettings =
            toml::from_str(&raw).map_err(|err| PinaraError::ConfigCorrupted {
                path: path.clone(),
                message: err.to_string(),
            })?;
        settings.validate()?;

        Ok(LoadedAppSettings {
            settings,
            existed_on_disk: true,
            path,
        })
    }

    /// Queues settings in request order, replacing any older pending copy.
    pub fn save(
        &self,
        handle: &Handle,
        settings: &AppSettings,
    ) -> impl Future<Output = Result<PersistenceWriteOutcome, PinaraError>> + Send + use<> {
        let store = self.clone();
        let settings = settings.clone();
        self.writes.enqueue(self.config_path(), handle, async move {
            store.save_now(&settings).await.map(|_| ())
        })
    }

    async fn save_now(&self, settings: &AppSettings) -> Result<PathBuf, PinaraError> {
        let mut validated = settings.clone();
        validated.validate()?;

        tokio::fs::create_dir_all(&self.root_dir)
            .await
            .map_err(|source| PinaraError::FileIo {
                path: self.root_dir.clone(),
                source,
            })?;

        let body = toml::to_string_pretty(&validated).map_err(|err| {
            PinaraError::InvalidState(pinara_core::tr!(
                "engine.io.app_settings_serialize_failed",
                err = err
            ))
        })?;
        let payload = pinara_core::tr!("engine.io.app_settings_header", body = body);

        let dest = self.config_path();
        let seq = SETTINGS_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = self.root_dir.join(format!(
            ".{APP_SETTINGS_FILENAME}.pinara-tmp-{}-{seq}",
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
    use pinara_core::settings::{
        MAX_TERMINAL_LINE_HEIGHT_PERCENT, MIN_TERMINAL_LINE_HEIGHT_PERCENT, TerminalCursorStyle,
    };
    use pinara_core::{APP_SETTINGS_SCHEMA_VERSION, AppThemePreference, UnsavedFilesPolicy};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pinara-settings-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp settings dir");
        dir
    }

    #[tokio::test]
    async fn missing_settings_returns_defaults_and_round_trips_atomically() {
        let dir = unique_dir("roundtrip");
        let store = AppSettingsStore::new(dir.clone());

        let loaded = store.load().await.expect("load missing settings");
        assert!(!loaded.existed_on_disk);
        assert!(!store.config_path().exists());
        assert_eq!(loaded.settings, AppSettings::default());

        let mut cfg = loaded.settings;
        cfg.network_proxy = pinara_core::settings::NetworkProxy::Custom {
            host: "127.0.0.1".into(),
            port: 7890,
        };
        cfg.language = pinara_core::LanguagePreference::English;
        assert!(!cfg.auto_update);
        assert!(cfg.installer_auto_update);
        cfg.installer_auto_update = false;
        cfg.auto_update = true;
        cfg.theme = AppThemePreference::Dark;
        cfg.editor_font_size = 15;
        cfg.tab_width = 2;
        cfg.word_wrap = true;
        cfg.compact_folders = false;
        cfg.unsaved_files_policy = UnsavedFilesPolicy::SkipSave;
        cfg.build_parallel_jobs = 6;
        cfg.lsp_auto_start = false;
        cfg.terminal_cursor_style = TerminalCursorStyle::Block;
        cfg.terminal_right_click_menu = false;
        cfg.terminal_line_height_percent = 250;
        cfg.auto_trust_new_workspaces = true;
        cfg.record_workspace_trust_decision(
            Path::new(r"E:\Projects\MotorCtrl"),
            pinara_core::WorkspaceTrustState::Trusted,
        );
        cfg.record_workspace_trust_decision(
            Path::new(r"E:\Projects\ThirdParty"),
            pinara_core::WorkspaceTrustState::Untrusted,
        );

        store
            .save(&Handle::current(), &cfg)
            .await
            .expect("save settings");
        let reloaded = store.load().await.expect("reload settings");
        assert!(reloaded.existed_on_disk);
        cfg.terminal_line_height_percent = MAX_TERMINAL_LINE_HEIGHT_PERCENT;
        assert_eq!(reloaded.settings, cfg);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn proxy_settings_reject_invalid_hosts_and_ports_before_saving() {
        use pinara_core::settings::NetworkProxy;
        let dir = tempfile::tempdir().unwrap();
        let store = AppSettingsStore::new(dir.path().to_owned());
        for (host, port) in [
            ("", 8080),
            ("user@proxy", 80),
            ("proxy:80", 80),
            ("proxy/path", 80),
            ("999.0.0.1", 80),
            ("localhost", 0),
        ] {
            let settings = AppSettings {
                network_proxy: NetworkProxy::Custom {
                    host: host.into(),
                    port,
                },
                ..AppSettings::default()
            };
            assert!(store.save(&Handle::current(), &settings).await.is_err());
            assert!(!store.config_path().exists());
        }
    }

    #[tokio::test]
    async fn existing_settings_without_language_follow_the_system() {
        let dir = unique_dir("legacy-language");
        let store = AppSettingsStore::new(dir.clone());
        std::fs::write(store.config_path(), "theme = \"dark\"\n").unwrap();
        let settings = store.load().await.unwrap().settings;
        assert_eq!(settings.language, pinara_core::LanguagePreference::System);
        assert_eq!(
            settings.network_proxy,
            pinara_core::settings::NetworkProxy::System
        );
        assert_eq!(settings.theme, AppThemePreference::Dark);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn delayed_settings_write_keeps_latest_pending_changes() {
        let dir = unique_dir("ordered-save");
        let store = AppSettingsStore::new(dir.clone());
        let handle = Handle::current();
        let first = AppSettings {
            theme: AppThemePreference::Dark,
            ..AppSettings::default()
        };
        let old_store = store.clone();
        let old_settings = first.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let old = store
            .writes
            .enqueue(store.config_path(), &handle, async move {
                started_tx.send(()).unwrap();
                release_rx.await.unwrap();
                old_store.save_now(&old_settings).await.map(|_| ())
            });
        started_rx.await.unwrap();
        let mut second = first;
        second.tab_width = 2;
        let replaced = store.save(&handle, &second);
        let mut latest = second;
        latest.editor_font_size = 18;
        let last = store.clone().save(&handle, &latest);
        assert_eq!(replaced.await.unwrap(), PersistenceWriteOutcome::Superseded);
        assert!(!store.config_path().exists());
        release_tx.send(()).unwrap();
        old.await.unwrap();
        last.await.unwrap();
        assert_eq!(store.load().await.unwrap().settings, latest);
        tokio::fs::remove_dir_all(dir).await.unwrap();
    }

    #[tokio::test]
    async fn ui_font_family_and_weight_round_trip_in_toml() {
        let dir = unique_dir("ui-font-roundtrip");
        let store = AppSettingsStore::new(dir.clone());
        let handle = Handle::current();

        let mut cfg = AppSettings {
            ui_font_family: Some("Microsoft YaHei UI".to_string()),
            ui_font_size: 16,
            ui_font_weight: 500,
            ..AppSettings::default()
        };
        cfg.record_workspace_trust_decision(
            Path::new(r"E:\Projects\MotorCtrl"),
            pinara_core::WorkspaceTrustState::Trusted,
        );

        store.save(&handle, &cfg).await.expect("save font settings");

        let raw = std::fs::read_to_string(store.config_path()).expect("read settings.toml");
        assert!(raw.contains("schema_version = 1"));
        assert!(raw.contains("ui_font_family = \"Microsoft YaHei UI\""));
        assert!(raw.contains("ui_font_weight = 500"));

        let reloaded = store.load().await.expect("reload font settings");
        assert!(reloaded.existed_on_disk);
        assert_eq!(reloaded.settings, cfg);

        // Saving `.SystemUIFont` normalizes back to `None` (system default) on disk.
        let system_alias_cfg = AppSettings {
            ui_font_family: Some("  .SystemUIFont  ".to_string()),
            ui_font_weight: 560,
            ..cfg
        };
        store
            .save(&handle, &system_alias_cfg)
            .await
            .expect("save normalized font settings");
        let normalized = store.load().await.expect("reload normalized font settings");
        assert_eq!(normalized.settings.ui_font_family, None);
        assert_eq!(normalized.settings.ui_font_weight, 600);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn legacy_v1_settings_fill_missing_font_and_terminal_preferences() {
        let dir = unique_dir("legacy-v1-font");
        let store = AppSettingsStore::new(dir.clone());

        let legacy_toml = "\
schema_version = 1
language = \"zh-CN\"
theme = \"dark\"
ui_font_size = 15
show_status_bar = true
editor_font_size = 14
terminal_font_size = 15
";
        std::fs::write(store.config_path(), legacy_toml).expect("write legacy v1 settings.toml");

        let loaded = store.load().await.expect("load legacy v1 settings.toml");
        assert!(loaded.existed_on_disk);
        assert_eq!(loaded.settings.schema_version, APP_SETTINGS_SCHEMA_VERSION);
        assert_eq!(loaded.settings.theme, AppThemePreference::Dark);
        assert_eq!(loaded.settings.ui_font_size, 15);
        assert_eq!(loaded.settings.ui_font_family, None);
        assert_eq!(
            loaded.settings.ui_font_weight,
            pinara_core::DEFAULT_UI_FONT_WEIGHT
        );
        assert_eq!(loaded.settings.terminal_font_size, 15);
        assert_eq!(
            loaded.settings.terminal_cursor_style,
            TerminalCursorStyle::Bar
        );
        assert_eq!(loaded.settings.terminal_line_height_percent, 148);
        assert!(loaded.settings.terminal_right_click_menu);

        std::fs::write(
            store.config_path(),
            "schema_version = 1\nterminal_line_height_percent = 90\n",
        )
        .unwrap();
        let low = store.load().await.unwrap();
        assert_eq!(
            low.settings.terminal_line_height_percent,
            MIN_TERMINAL_LINE_HEIGHT_PERCENT
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn corrupted_and_future_schema_settings_return_errors_without_overwriting() {
        let dir = unique_dir("corrupt");
        let store = AppSettingsStore::new(dir.clone());

        std::fs::write(store.config_path(), "not = [valid toml").expect("write broken");
        let err = store.load().await.expect_err("must reject invalid toml");
        assert!(matches!(err, PinaraError::ConfigCorrupted { .. }));

        std::fs::write(
            store.config_path(),
            format!("schema_version = {}\n", APP_SETTINGS_SCHEMA_VERSION + 9),
        )
        .expect("write future schema");
        let err = store.load().await.expect_err("must reject future schema");
        assert!(matches!(err, PinaraError::UnsupportedSchemaVersion { .. }));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
