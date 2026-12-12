use super::*;

fn placement() -> WindowPlacement {
    WindowPlacement {
        position: [-1600, -200],
        size: [1200, 800],
        maximized: true,
        display_uuid: Some("26d87838-2057-4908-9334-27c5ef4c64b0".into()),
    }
}

#[tokio::test]
async fn window_geometry_roundtrips_with_existing_session_metadata() {
    let fixture = Fixture::new();
    let store = EditorSessionStore::new(fixture.0.clone());
    let mut state = fixture.state();
    state.window = Some(placement());
    store.save(&Handle::current(), &state).await.unwrap();
    assert_eq!(store.load().await.unwrap(), state);
    assert!(!state.tabs[0].path.exists());
}

#[tokio::test]
async fn old_session_without_window_remains_readable_without_rewrite() {
    let fixture = Fixture::new();
    let store = EditorSessionStore::new(fixture.0.clone());
    let state = fixture.state();
    let bytes = serde_json::to_vec(&state).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("\"window\""));
    std::fs::write(store.path(), &bytes).unwrap();
    assert_eq!(store.load().await.unwrap(), state);
    assert_eq!(std::fs::read(store.path()).unwrap(), bytes);
}

#[tokio::test]
async fn malformed_geometry_is_rejected_without_replacing_the_session() {
    let fixture = Fixture::new();
    let store = EditorSessionStore::new(fixture.0.clone());
    let mut state = fixture.state();
    for invalid in [
        WindowPlacement {
            size: [0, 800],
            ..placement()
        },
        WindowPlacement {
            position: [i32::MIN, 0],
            ..placement()
        },
        WindowPlacement {
            size: [u32::MAX, 800],
            ..placement()
        },
        WindowPlacement {
            display_uuid: Some("invalid".into()),
            ..placement()
        },
    ] {
        state.window = Some(invalid);
        let bytes = serde_json::to_vec(&state).unwrap();
        std::fs::write(store.path(), &bytes).unwrap();
        assert!(matches!(
            store.load().await,
            Err(PinaraError::ConfigCorrupted { .. })
        ));
        assert!(store.save(&Handle::current(), &state).await.is_err());
        assert_eq!(std::fs::read(store.path()).unwrap(), bytes);
    }
}
