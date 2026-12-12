use super::*;

#[test]
fn pane_paths_preserve_unicode_and_reject_missing_or_outside_roots() {
    let root = std::env::temp_dir().join("pane-paths");
    let path = root.join("源代码").join("主🙂.c");
    assert_eq!(
        path_text(&path, None, PaneCommand::CopyFileName),
        Some("主🙂.c".into())
    );
    assert_eq!(
        path_text(&path, None, PaneCommand::CopyAbsolutePath),
        path.to_str().map(str::to_owned)
    );
    assert_eq!(
        path_text(&path, Some(&root), PaneCommand::CopyRelativePath),
        Some(Path::new("源代码").join("主🙂.c").to_str().unwrap().into())
    );
    assert_eq!(path_text(&path, None, PaneCommand::CopyRelativePath), None);
    assert_eq!(
        path_text(
            &path,
            Some(&root.join("other")),
            PaneCommand::CopyRelativePath
        ),
        None
    );
    assert_eq!(
        path_text(Path::new("relative.c"), None, PaneCommand::CopyAbsolutePath),
        None
    );
}

#[cfg(windows)]
#[test]
fn pane_paths_handle_verbatim_unc_case_and_reject_unpaired_surrogates() {
    use std::os::windows::ffi::OsStringExt;
    assert_eq!(
        path_text(
            Path::new(r"\\?\C:\Project\Src\主.c"),
            Some(Path::new(r"c:\project")),
            PaneCommand::CopyRelativePath
        ),
        Some(r"Src\主.c".into())
    );
    assert_eq!(
        path_text(
            Path::new(r"\\?\UNC\server\share\主.c"),
            None,
            PaneCommand::CopyAbsolutePath
        ),
        Some(r"\\server\share\主.c".into())
    );
    let mut units: Vec<u16> = r"\\?\C:\bad".encode_utf16().collect();
    units.push(0xd800);
    let invalid = PathBuf::from(std::ffi::OsString::from_wide(&units));
    assert_eq!(
        path_text(&invalid, None, PaneCommand::CopyAbsolutePath),
        None
    );
}
