use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

mod placement;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "pinara-editor-session-{}-{}-{}",
            std::process::id(),
            super::super::current_unix_ms(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn state(&self) -> EditorState {
        let source = self.0.join("源码 😀.c");
        EditorState {
            workspace: Some(self.0.clone()),
            tabs: vec![EditorTab {
                path: source.clone(),
                encoding: Some(TextEncoding::Utf8 { bom: false }),
                readonly: false,
                line: 4,
                column: 7,
            }],
            active_path: Some(source.clone()),
            recent_files: vec![source],
            recent_folders: vec![self.0.clone()],
            ..EditorState::default()
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn missing_record_does_not_write_and_roundtrip_contains_no_source_or_trust() {
    let fixture = Fixture::new();
    let store = EditorSessionStore::for_config_dir(Some(&fixture.0));
    assert_eq!(store.load().await.unwrap(), EditorState::default());
    assert!(!store.path().exists());
    let state = fixture.state();
    store.save(&Handle::current(), &state).await.unwrap();
    assert_eq!(store.load().await.unwrap(), state);
    assert!(
        !state.tabs[0].path.exists(),
        "saving a session must never create source files"
    );
    let value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(store.path()).unwrap()).unwrap();
    assert_eq!(value.as_object().unwrap().len(), 6);
    assert_eq!(value["tabs"][0].as_object().unwrap().len(), 5);
    assert!(
        std::fs::read_dir(store.path().parent().unwrap())
            .unwrap()
            .all(|entry| entry.unwrap().file_name() == "editor-session.json")
    );
}

#[tokio::test]
async fn corrupt_unsupported_relative_and_content_bearing_records_are_rejected_without_rewrite() {
    let fixture = Fixture::new();
    let store = EditorSessionStore::new(fixture.0.clone());
    let state = fixture.state();
    let mut future = serde_json::to_value(&state).unwrap();
    future["schema_version"] = 2.into();
    let mut relative = serde_json::to_value(&state).unwrap();
    relative["tabs"][0]["path"] = "relative.c".into();
    let mut contents = serde_json::to_value(&state).unwrap();
    contents["tabs"][0]["text"] = "must not restore this".into();
    for bytes in [
        b"{broken".to_vec(),
        serde_json::to_vec(&future).unwrap(),
        serde_json::to_vec(&relative).unwrap(),
        serde_json::to_vec(&contents).unwrap(),
    ] {
        std::fs::write(store.path(), &bytes).unwrap();
        assert!(matches!(
            store.load().await,
            Err(PinaraError::ConfigCorrupted { .. })
        ));
        assert_eq!(std::fs::read(store.path()).unwrap(), bytes);
    }
}

#[tokio::test]
async fn oversized_record_and_too_many_tabs_are_rejected() {
    let fixture = Fixture::new();
    let store = EditorSessionStore::new(fixture.0.clone());
    std::fs::write(store.path(), vec![b' '; MAX_STATE_BYTES as usize + 1]).unwrap();
    assert!(matches!(
        store.load().await,
        Err(PinaraError::ConfigCorrupted { .. })
    ));
    let mut state = fixture.state();
    state.tabs = vec![state.tabs[0].clone(); MAX_SESSION_TABS + 1];
    assert!(store.save(&Handle::current(), &state).await.is_err());
}

#[test]
fn preferences_erase_only_the_disabled_categories() {
    let fixture = Fixture::new();
    for restore in [false, true] {
        for files in [false, true] {
            for folders in [false, true] {
                let mut state = fixture.state();
                state.apply_preferences(restore, files, folders);
                assert_eq!(state.workspace.is_some(), restore);
                assert_eq!(!state.tabs.is_empty(), restore);
                assert_eq!(state.active_path.is_some(), restore);
                assert_eq!(!state.recent_files.is_empty(), files);
                assert_eq!(!state.recent_folders.is_empty(), folders);
            }
        }
    }
}

#[test]
fn recency_deduplicates_moves_to_front_and_is_bounded() {
    let fixture = Fixture::new();
    let mut state = EditorState::default();
    for index in 0..MAX_RECENT_PATHS + 5 {
        state.remember(fixture.0.join(format!("{index}.c")), false);
    }
    let existing = state.recent_files[10].clone();
    state.remember(existing.clone(), false);
    assert_eq!(state.recent_files.len(), MAX_RECENT_PATHS);
    assert_eq!(state.recent_files[0], existing);
    assert_eq!(
        state
            .recent_files
            .iter()
            .filter(|path| **path == existing)
            .count(),
        1
    );
    state.remember("relative.c".into(), false);
    assert_eq!(state.recent_files[0], existing);
}

#[cfg(windows)]
#[test]
fn windows_case_separators_verbatim_and_unc_paths_deduplicate() {
    let mut state = EditorState::default();
    for path in [r"C:\工程\Main.c", "c:/工程/main.c", r"\\?\C:\工程\MAIN.C"] {
        state.remember(PathBuf::from(path), false);
    }
    assert_eq!(state.recent_files.len(), 1);
    for path in [
        r"\\server\share\Project",
        r"\\?\UNC\SERVER\share\project",
        "//server/share/Project",
    ] {
        state.remember(PathBuf::from(path), true);
    }
    assert_eq!(state.recent_folders.len(), 1);
}

#[tokio::test]
async fn config_directories_are_isolated() {
    let fixture = Fixture::new();
    let first = EditorSessionStore::for_config_dir(Some(&fixture.0.join("first")));
    let second = EditorSessionStore::for_config_dir(Some(&fixture.0.join("second")));
    first
        .save(&Handle::current(), &fixture.state())
        .await
        .unwrap();
    assert_eq!(second.load().await.unwrap(), EditorState::default());
    assert!(!second.path().exists());
}

#[tokio::test]
async fn clearing_follows_in_flight_writes_and_supersedes_pending_history() {
    let fixture = Fixture::new();
    let store = EditorSessionStore::new(fixture.0.clone());
    let handle = Handle::current();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let old_store = store.clone();
    let bytes = serde_json::to_vec(&fixture.state()).unwrap();
    let first = store.writes.enqueue(store.path(), &handle, async move {
        release_rx.await.unwrap();
        super::super::write_atomic(&old_store.state_dir, &old_store.path(), &bytes)
    });
    let superseded = store.save(&handle, &fixture.state());
    let clear = store.save(&handle, &EditorState::default());
    assert_eq!(
        superseded.await.unwrap(),
        PersistenceWriteOutcome::Superseded
    );
    release_tx.send(()).unwrap();
    first.await.unwrap();
    clear.await.unwrap();
    assert_eq!(store.load().await.unwrap(), EditorState::default());
}

#[tokio::test]
async fn invalid_save_preserves_the_previous_record_and_write_errors_propagate() {
    let fixture = Fixture::new();
    let store = EditorSessionStore::new(fixture.0.clone());
    let state = fixture.state();
    store.save(&Handle::current(), &state).await.unwrap();
    let mut invalid = state.clone();
    invalid.workspace = None;
    assert!(store.save(&Handle::current(), &invalid).await.is_err());
    assert_eq!(store.load().await.unwrap(), state);
    let blocked = fixture.0.join("not-a-directory");
    std::fs::write(&blocked, b"keep").unwrap();
    let store = EditorSessionStore::new(blocked.clone());
    assert!(store.save(&Handle::current(), &state).await.is_err());
    assert_eq!(std::fs::read(blocked).unwrap(), b"keep");
}

#[test]
fn duplicate_tabs_and_stale_active_path_are_normalized() {
    let fixture = Fixture::new();
    let mut state = fixture.state();
    state.tabs.push(state.tabs[0].clone());
    state.active_path = Some(fixture.0.join("gone.c"));
    state.validate(&fixture.0).unwrap();
    assert_eq!(state.tabs.len(), 1);
    assert!(state.active_path.is_none());
}
