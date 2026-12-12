use super::*;

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("pinara-drag-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn accepts_regular_files_in_order_deduplicates_and_accepts_one_folder() {
    let dir = Directory::new();
    let a = dir.0.join("a中.txt");
    let b = dir.0.join("b.txt");
    std::fs::write(&a, "original").unwrap();
    std::fs::write(&b, "other").unwrap();
    let cancel = CancelToken::new();
    assert_eq!(
        classify_paths(
            vec![a.clone(), b.clone(), a.clone()],
            &cancel,
            Instant::now()
        ),
        Ok(DroppedPaths::Files(vec![a.clone(), b]))
    );
    assert_eq!(
        classify_paths(vec![dir.0.clone()], &cancel, Instant::now()),
        Ok(DroppedPaths::Folder(dir.0.clone()))
    );
    assert_eq!(std::fs::read_to_string(a).unwrap(), "original");
}

#[test]
fn rejects_mixed_missing_relative_and_oversized_batches_without_partial_results() {
    let dir = Directory::new();
    let file = dir.0.join("file.txt");
    std::fs::write(&file, "untouched").unwrap();
    let cancel = CancelToken::new();
    for paths in [
        vec![file.clone(), dir.0.clone()],
        vec![dir.0.clone(), file.clone()],
        vec![dir.0.clone(), dir.0.clone()],
    ] {
        assert_eq!(
            classify_paths(paths, &cancel, Instant::now()),
            Err(PathError::Unsupported)
        );
    }
    assert_eq!(
        classify_paths(
            vec![file.clone(), dir.0.join("missing")],
            &cancel,
            Instant::now()
        ),
        Err(PathError::Unavailable)
    );
    assert_eq!(
        classify_paths(vec![PathBuf::from("relative.txt")], &cancel, Instant::now()),
        Err(PathError::Unsupported)
    );
    assert_eq!(
        classify_paths(vec![], &cancel, Instant::now()),
        Err(PathError::Count)
    );
    assert_eq!(
        classify_paths(vec![file.clone(); MAX_PATHS + 1], &cancel, Instant::now()),
        Err(PathError::Count)
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), "untouched");
}

#[test]
fn cancellation_and_deadline_prevent_even_first_filesystem_lookup() {
    let nonexistent = std::env::temp_dir().join("pinara-drag-no-such-path");
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert_eq!(
        classify_paths(vec![nonexistent.clone()], &cancelled, Instant::now()),
        Err(PathError::Cancelled)
    );
    assert_eq!(
        classify_paths(
            vec![nonexistent],
            &CancelToken::new(),
            Instant::now() - CHECK_TIMEOUT
        ),
        Err(PathError::Timeout)
    );
}

#[test]
fn background_slot_remains_bounded_after_cancellation() {
    let mut drop = PathDrop::default();
    let permit = drop.slot.clone().try_acquire_owned().unwrap();
    drop.cancel();
    assert!(drop.slot.clone().try_acquire_owned().is_err());
    std::mem::drop(permit);
    assert!(drop.slot.clone().try_acquire_owned().is_ok());
}

#[cfg(windows)]
#[test]
fn windows_device_namespaces_are_not_external_files() {
    assert!(!ordinary_path(Path::new(r"\\.\PhysicalDrive0")));
    assert!(!ordinary_path(Path::new(
        r"\\?\GLOBALROOT\Device\HarddiskVolume1"
    )));
    assert!(ordinary_path(Path::new(r"C:\project\main.c")));
    assert!(ordinary_path(Path::new(r"\\?\C:\project\main.c")));
}
