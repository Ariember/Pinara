use super::super::scan::scan_files;
use super::TestDirectory;
use pinara_core::{DirectoryFilter, PinaraError};
use pinara_engine::process::CancelToken;

#[tokio::test]
async fn scans_unexpanded_nested_directories_and_uses_the_workspace_filter() {
    let root = TestDirectory::new("recursive");
    let source = root.file("Core/Deep/电机.c", "int motor;\n");
    let visible = root.file("main.c", "int main(void) {}\n");
    root.file("target/generated.c", "ignored");
    root.file(".cache/cached.c", "ignored");
    root.file(".private/secret.c", "hidden");
    root.file("excluded/no.c", "excluded");
    let result = scan_files(
        &root.0,
        DirectoryFilter {
            always_exclude_names: vec!["excluded".to_string()],
            ..DirectoryFilter::default()
        },
        &CancelToken::new(),
        100,
    )
    .await
    .unwrap();
    assert_eq!(result.files.len(), 2);
    assert!(result.files.contains(&source));
    assert!(result.files.contains(&visible));
    assert!(!result.truncated);
}

#[tokio::test]
async fn explicit_hidden_and_ignored_preferences_are_honored() {
    let root = TestDirectory::new("filters");
    root.file("target/generated.c", "ignored");
    root.file(".private/hidden.c", "hidden");
    let result = scan_files(
        &root.0,
        DirectoryFilter {
            show_hidden: true,
            show_ignored: true,
            ..DirectoryFilter::default()
        },
        &CancelToken::new(),
        100,
    )
    .await
    .unwrap();
    assert_eq!(result.files.len(), 2);
}

#[tokio::test]
async fn scan_limits_are_reported_and_cancellation_does_not_return_success() {
    let root = TestDirectory::new("bounded");
    for index in 0..5 {
        root.file(&format!("source-{index}.c"), "source");
    }
    let result = scan_files(&root.0, DirectoryFilter::default(), &CancelToken::new(), 2)
        .await
        .unwrap();
    assert_eq!(result.files.len(), 2);
    assert!(result.truncated);
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(matches!(
        scan_files(&root.0, DirectoryFilter::default(), &cancel, 100).await,
        Err(PinaraError::Cancelled(_))
    ));
    assert!(matches!(
        scan_files(
            &root.0.join("missing"),
            DirectoryFilter::default(),
            &CancelToken::new(),
            100
        )
        .await,
        Err(PinaraError::FileIo { .. })
    ));
}

#[cfg(windows)]
#[tokio::test]
async fn directory_links_do_not_revisit_or_escape_the_workspace() {
    let root = TestDirectory::new("links");
    let outside = TestDirectory::new("outside");
    let source = root.file("src/main.c", "int main(void) {}\n");
    outside.file("private.c", "outside");
    std::os::windows::fs::symlink_dir(&root.0, root.0.join("src/loop")).unwrap();
    std::os::windows::fs::symlink_dir(&outside.0, root.0.join("outside")).unwrap();
    let result = scan_files(
        &root.0,
        DirectoryFilter::default(),
        &CancelToken::new(),
        100,
    )
    .await
    .unwrap();
    assert_eq!(result.files, vec![source]);
    assert!(!result.truncated);
}
