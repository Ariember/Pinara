use super::*;
use crate::process::CancelToken;
use pinara_core::{AppThemePreference, AutoSaveMode, WorkspaceTrustState};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

fn parse(fields: &str) -> PreferenceImport {
    PreferenceImport::parse(&format!("version = 1\n[preferences]\n{fields}")).unwrap()
}

#[test]
fn preference_transfer_roundtrip_covers_every_whitelisted_field_and_default_fonts() {
    let source = AppSettings {
        theme: AppThemePreference::Dark,
        ui_font_family: Some("思源黑体".into()),
        editor_font_size: 20,
        tab_width: 2,
        editor_rulers: vec![80, 120],
        bracket_guides: true,
        all_bracket_guides: true,
        horizontal_bracket_guides: true,
        smooth_scroll: true,
        cursor_motion: pinara_core::settings::CursorMotion::Quick,
        ..AppSettings::default()
    };
    let exported = export_preferences(&source).unwrap();
    let imported = PreferenceImport::parse(&exported).unwrap();
    assert_eq!(imported.values.len(), FIELDS.len());
    assert_eq!(imported.skipped_fields, 0);
    let target = AppSettings {
        editor_font_family: Some("Consolas".into()),
        ..AppSettings::default()
    };
    let merged = imported.merge(&target).unwrap();
    assert_eq!(merged, source);
    assert_eq!(export_preferences(&merged).unwrap(), exported);
}

#[test]
fn preference_transfer_partial_merge_preserves_every_other_field() {
    let mut current = AppSettings {
        editor_font_family: Some("Cascadia Mono".into()),
        editor_rulers: vec![100],
        auto_save: AutoSaveMode::OnTabSwitch,
        terminal_shell: Some("pwsh -NoLogo".into()),
        ..AppSettings::default()
    };
    current
        .format_commands
        .insert("c".into(), "local-formatter".into());
    current
        .workspace_trust_decisions
        .insert("local-project".into(), WorkspaceTrustState::Trusted);
    let mut expected = current.clone();
    expected.tab_width = 2;
    expected.word_wrap = true;
    let import = parse("tab_width = 2\nword_wrap = true");
    assert_eq!(import.merge(&current).unwrap(), expected);
    assert_eq!(import.changes(&current).unwrap().len(), 2);
    assert!(import.changes(&expected).unwrap().is_empty());
}

#[test]
fn preference_transfer_never_exports_commands_paths_trust_or_private_identifiers() {
    let mut current = AppSettings {
        background_image: Some("C:/Users/PRIVATE_SENTINEL/wall.png".into()),
        git_path: Some("C:/PRIVATE_SENTINEL/git.exe".into()),
        terminal_shell: Some("PRIVATE_SENTINEL".into()),
        ui_font_family: Some("C:/Users/PRIVATE_SENTINEL/font.ttf".into()),
        editor_font_family: Some("file:///PRIVATE_SENTINEL/font.otf".into()),
        auto_save: AutoSaveMode::AfterDelay,
        format_on_save: true,
        ..AppSettings::default()
    };
    current
        .format_commands
        .insert("c".into(), "PRIVATE_SENTINEL".into());
    current
        .keybindings
        .insert("PRIVATE_SENTINEL".into(), "ctrl-k".into());
    current
        .workspace_trust_decisions
        .insert("PRIVATE_SENTINEL".into(), WorkspaceTrustState::Trusted);
    let exported = export_preferences(&current).unwrap();
    assert!(!exported.contains("PRIVATE_SENTINEL"));
    let document: TransferDocument = toml::from_str(&exported).unwrap();
    assert!(
        document
            .preferences
            .keys()
            .all(|key| FIELDS.contains(&key.as_str()))
    );
    assert!(!document.preferences.contains_key("ui_font_family"));
    assert!(!document.preferences.contains_key("editor_font_family"));
}

#[test]
fn preference_transfer_malicious_behavior_and_future_fields_are_skipped() {
    let import = parse(
        r#"
        editor_font_size = 18
        auto_save = "after_delay"
        confirm_close_dirty = false
        format_on_save = true
        auto_trust_new_workspaces = true
        terminal_shell = "pwsh -Command malicious"
        background_image = "https://example.invalid/track"
        trim_trailing_whitespace = true
        insert_final_newline = true
        close_tab_on_double_click = true
        max_tabs = 1
        future_setting = true
        [preferences.format_commands]
        c = "malicious"
        [preferences.workspace_trust_decisions]
        "/private" = "trusted"
    "#,
    );
    assert_eq!(import.skipped_fields, 13);
    let current = AppSettings::default();
    let expected = AppSettings {
        editor_font_size: 18,
        ..current.clone()
    };
    assert_eq!(import.merge(&current).unwrap(), expected);
    let changes = import.changes(&current).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].field, "editor_font_size");
}

#[test]
fn preference_transfer_rejects_invalid_types_ranges_fonts_and_rulers_without_clamping() {
    for fields in [
        "tab_width = 0",
        "tab_width = 17",
        "tab_width = '4'",
        "word_wrap = 1",
        "theme = 'other'",
        "ui_zoom_percent = 201",
        "ui_font_size = 100",
        "editor_font_size = 7",
        "ui_font_weight = 450",
        "editor_font_weight = 1000",
        "editor_line_height_percent = 99",
        "editor_rulers = [0, 80]",
        "editor_rulers = [80, 80]",
        "editor_rulers = [1001]",
        "ui_font_family = 'C:\\private\\font.ttf'",
        "editor_font_family = 'https://private/font'",
        "ui_font_family = 'file:font.ttf'",
        "editor_font_family = \"bad\\nfont\"",
    ] {
        assert!(
            PreferenceImport::parse(&format!("version = 1\n[preferences]\n{fields}")).is_err(),
            "{fields}"
        );
    }
    let name = "a".repeat(129);
    assert!(
        PreferenceImport::parse(&format!(
            "version = 1\n[preferences]\nui_font_family = '{name}'"
        ))
        .is_err()
    );
}

#[test]
fn preference_transfer_rejects_bad_envelope_empty_and_oversized_inputs_without_echoing_payload() {
    for source in [
        "",
        "version = 2\n[preferences]\ntab_width = 2",
        "[preferences]\ntab_width = 2",
        "version = 1\n[preferences]",
        "version = 1\n[preferences]\nterminal_shell = 'PRIVATE_SENTINEL'",
        "version = 1\nPRIVATE_SENTINEL = 1\n[preferences]\ntab_width = 2",
        "version = 1\n[preferences]\ntab_width = 2\ntab_width = 4",
        "version = 1\n[preferences]\ntab_width = 'PRIVATE_SENTINEL'",
    ] {
        let error = PreferenceImport::parse(source).unwrap_err();
        assert!(!error.contains("PRIVATE_SENTINEL"));
    }
    assert!(PreferenceImport::parse(&" ".repeat(MAX_PREFERENCE_BYTES + 1)).is_err());
}

#[test]
fn preference_transfer_normalizes_font_names_and_preserves_absent_font() {
    let current = AppSettings {
        editor_font_family: Some("Cascadia Code".into()),
        ..AppSettings::default()
    };
    assert_eq!(
        parse("ui_font_family = '  思源黑体  '")
            .merge(&current)
            .unwrap()
            .ui_font_family
            .as_deref(),
        Some("思源黑体")
    );
    let merged = parse("ui_font_family = '.SystemUIFont'")
        .merge(&current)
        .unwrap();
    assert_eq!(merged.ui_font_family, None);
    assert_eq!(merged.editor_font_family, current.editor_font_family);
    assert_eq!(
        parse("editor_font_family = ''")
            .merge(&current)
            .unwrap()
            .editor_font_family,
        None
    );
}

struct TestDir(PathBuf);
impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "pinara-preference-transfer-{}-{unique}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> PathBuf {
        self.0.join("偏好.toml")
    }
    fn assert_no_temporary_files(&self) {
        assert!(std::fs::read_dir(&self.0).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".pinara-preferences-")
        }));
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn preference_transfer_file_roundtrip_atomically_replaces_and_cleans_up() {
    let dir = TestDir::new();
    let path = dir.path();
    std::fs::write(&path, "previous contents").unwrap();
    let settings = AppSettings {
        editor_font_size: 19,
        ..AppSettings::default()
    };
    export_file(path.clone(), settings.clone(), CancelToken::new())
        .await
        .unwrap();
    let import = import_file(&path, &CancelToken::new()).await.unwrap();
    assert_eq!(import.merge(&AppSettings::default()).unwrap(), settings);
    dir.assert_no_temporary_files();
}

#[tokio::test]
async fn preference_transfer_cancel_preserves_existing_file_and_does_not_create_missing_file() {
    let dir = TestDir::new();
    let path = dir.path();
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(
        export_file(path.clone(), AppSettings::default(), cancel.clone())
            .await
            .is_err()
    );
    assert!(!path.exists());
    std::fs::write(&path, "previous contents").unwrap();
    assert!(
        export_file(path.clone(), AppSettings::default(), cancel.clone())
            .await
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "previous contents");
    assert!(import_file(&path, &cancel).await.is_err());
    dir.assert_no_temporary_files();
}

#[tokio::test]
async fn preference_transfer_rejects_missing_directory_oversized_and_non_utf8_files() {
    let dir = TestDir::new();
    let path = dir.path();
    let cancel = CancelToken::new();
    assert!(import_file(&path, &cancel).await.is_err());
    assert!(import_file(&dir.0, &cancel).await.is_err());
    std::fs::write(&path, vec![b' '; MAX_PREFERENCE_BYTES + 1]).unwrap();
    assert!(import_file(&path, &cancel).await.is_err());
    std::fs::write(&path, [0xff, 0xfe]).unwrap();
    assert!(import_file(&path, &cancel).await.is_err());
    assert!(
        export_file(
            dir.0.join("missing/preferences.toml"),
            AppSettings::default(),
            cancel
        )
        .await
        .is_err()
    );
    dir.assert_no_temporary_files();
}

#[tokio::test]
async fn preference_transfer_rejects_relative_and_network_paths() {
    for path in [
        PathBuf::from("relative.toml"),
        PathBuf::from("https://example.invalid/settings.toml"),
    ] {
        assert!(import_file(&path, &CancelToken::new()).await.is_err());
        assert!(
            export_file(path, AppSettings::default(), CancelToken::new())
                .await
                .is_err()
        );
    }
    #[cfg(windows)]
    for path in [
        r"\\server\share\settings.toml",
        r"\\?\UNC\server\share\settings.toml",
    ] {
        assert!(
            import_file(std::path::Path::new(path), &CancelToken::new())
                .await
                .is_err()
        );
    }
}

#[cfg(windows)]
#[tokio::test]
async fn preference_transfer_readonly_export_keeps_original_and_cleans_up() {
    let dir = TestDir::new();
    let path = dir.path();
    std::fs::write(&path, "original").unwrap();
    let original = std::fs::metadata(&path).unwrap().permissions();
    let mut permissions = original.clone();
    permissions.set_readonly(true);
    std::fs::set_permissions(&path, permissions).unwrap();
    let result = export_file(path.clone(), AppSettings::default(), CancelToken::new()).await;
    std::fs::set_permissions(&path, original).unwrap();
    assert!(result.is_err());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "original");
    dir.assert_no_temporary_files();
}

#[cfg(windows)]
#[tokio::test]
async fn preference_transfer_failed_atomic_replace_keeps_original_and_cleans_up() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let dir = TestDir::new();
    let path = dir.path();
    std::fs::write(&path, "locked original").unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    assert!(
        export_file(path.clone(), AppSettings::default(), CancelToken::new())
            .await
            .is_err()
    );
    drop(lock);
    assert_eq!(std::fs::read_to_string(path).unwrap(), "locked original");
    dir.assert_no_temporary_files();
}
