use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use gpui_kit::component::{ActiveTheme as _, tooltip::Tooltip, v_flex};
use gpui_kit::{
    AnyView, App, AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled as _,
    Task, Window, div, px,
};
use pinara_core::{FileTreeNode, WorkspaceTree, settings::PathSeparator, tr};

use super::PinaraWorkbench;
use crate::workbench::{TreeViewProjection, build_tree_projection_with_options};

struct CachedExclusions {
    patterns: Vec<String>,
    result: Result<Arc<GlobSet>, String>,
}

thread_local! {
    static EXCLUSIONS: RefCell<Option<CachedExclusions>> = const { RefCell::new(None) };
}

fn compile_exclusions(patterns: &[String]) -> Result<Arc<GlobSet>, String> {
    if patterns.len() > 64 || patterns.iter().map(String::len).sum::<usize>() > 8192 {
        return Err(tr!("workbench.file_preferences.pattern_limit").into());
    }
    EXCLUSIONS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(previous) = cache.as_ref()
            && previous.patterns == patterns
        {
            return previous.result.clone();
        }
        let result = build_exclusions(patterns).map(Arc::new);
        *cache = Some(CachedExclusions {
            patterns: patterns.to_vec(),
            result: result.clone(),
        });
        result
    })
}

fn build_exclusions(patterns: &[String]) -> Result<GlobSet, String> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        if pattern.len() > 512
            || pattern
                .chars()
                .filter(|c| matches!(c, '*' | '?' | '{' | '['))
                .count()
                > 32
            || pattern.contains(['\0', '\n', '\r'])
        {
            return Err(tr!("workbench.file_preferences.pattern_limit").into());
        }
        let pattern = pattern.trim();
        if pattern.is_empty() {
            continue;
        }
        // Bare names apply at any depth; slash-containing patterns start at the workspace root.
        let pattern = pattern.replace('\\', "/");
        let anchored = pattern.starts_with('/');
        let pattern = pattern.trim_end_matches('/').trim_start_matches('/');
        if pattern.is_empty() {
            return Err(tr!("workbench.file_preferences.invalid_pattern").into());
        }
        let glob = if anchored || pattern.contains('/') {
            pattern.to_owned()
        } else {
            format!("**/{pattern}")
        };
        builder.add(
            GlobBuilder::new(&glob)
                .literal_separator(true)
                .backslash_escape(false)
                .case_insensitive(cfg!(windows))
                .build()
                .map_err(|error| error.to_string())?,
        );
    }
    builder.build().map_err(|error| error.to_string())
}

fn filtered_workspace(workspace: &WorkspaceTree, exclusions: &GlobSet) -> WorkspaceTree {
    fn retain_children(node: &mut FileTreeNode, root: &Path, exclusions: &GlobSet) {
        node.children.retain_mut(|child| {
            let relative = pinara_core::relative_path_components(root, &child.path)
                .map(|parts| parts.join("/"));
            if relative.is_some_and(|path| exclusions.is_match(path)) {
                return false;
            }
            retain_children(child, root, exclusions);
            true
        });
    }
    let mut filtered = workspace.clone();
    retain_children(&mut filtered.root, &workspace.root_path, exclusions);
    for extra in &mut filtered.extra_roots {
        let extra_root = extra.path.clone();
        retain_children(extra, &extra_root, exclusions);
    }
    filtered
}

/// Converts separators after path validation. Unix backslashes remain filename characters.
pub(super) fn path_with_separator(path: &Path, separator: PathSeparator) -> Option<String> {
    let text = path.to_str()?;
    Some(match separator {
        PathSeparator::Native if cfg!(windows) => text.replace('/', "\\"),
        PathSeparator::Native => text.to_owned(),
        PathSeparator::Forward if cfg!(windows) => text.replace('\\', "/"),
        PathSeparator::Forward => text.to_owned(),
        PathSeparator::Backward => text.replace('/', "\\"),
    })
}

fn copied_path(path: &Path, root: Option<&Path>, separator: PathSeparator) -> Option<String> {
    path.to_str()?;
    let path = pinara_core::strip_windows_verbatim_prefix(path);
    if !path.is_absolute() {
        return None;
    }
    let selected = match root {
        Some(root) => {
            root.to_str()?;
            pinara_core::relative_path_components(root, &path)?
                .into_iter()
                .collect::<PathBuf>()
        }
        None => path,
    };
    path_with_separator(&selected, separator)
}

impl PinaraWorkbench {
    pub(crate) fn validate_tree_exclusions(patterns: &[String]) -> Result<(), String> {
        compile_exclusions(patterns).map(|_| ())
    }

    pub(super) fn project_file_tree(&self, workspace: &WorkspaceTree) -> TreeViewProjection {
        let config = &self.settings_ui.config;
        let filtered = (!config.tree_exclude_patterns.is_empty())
            .then(|| compile_exclusions(&config.tree_exclude_patterns).ok())
            .flatten()
            .map(|exclusions| filtered_workspace(workspace, &exclusions));
        // Invalid persisted rules are shown in Settings and never hide entries.
        build_tree_projection_with_options(
            filtered.as_ref().unwrap_or(workspace),
            config.compact_folders,
            config.tree_sort_order,
        )
    }

    pub(super) fn copy_tree_path(&mut self, path: &Path, relative: bool, cx: &mut Context<Self>) {
        let config = &self.settings_ui.config;
        let text = if relative {
            self.workspace
                .as_ref()
                .and_then(|ws| ws.root_for_path(path))
                .and_then(|root| copied_path(path, Some(root), config.copy_relative_path_separator))
        } else {
            copied_path(path, None, config.copy_path_separator)
        };
        if let Some(text) = text {
            self.copy_text_to_clipboard(text, tr!("workbench.file_preferences.copied"), cx);
        } else {
            self.report_warning(tr!("workbench.file_preferences.path_unavailable").into());
            cx.notify();
        }
    }
}

fn modified_time(time: SystemTime) -> Option<String> {
    let seconds = match time.duration_since(UNIX_EPOCH) {
        Ok(delta) => i64::try_from(delta.as_secs()).ok()?,
        Err(error) => {
            let delta = error.duration();
            i64::try_from(delta.as_secs())
                .ok()?
                .checked_neg()?
                .checked_sub(i64::from(delta.subsec_nanos() != 0))?
        }
    };
    let day_seconds = seconds.rem_euclid(86_400);
    Some(format!(
        "{} {:02}:{:02}:{:02} UTC",
        pinara_core::format_unix_date_ymd(seconds, 0),
        day_seconds / 3600,
        day_seconds / 60 % 60,
        day_seconds % 60,
    ))
}

fn metadata_text(metadata: &std::fs::Metadata) -> String {
    let modified = metadata
        .modified()
        .ok()
        .and_then(modified_time)
        .unwrap_or_else(|| tr!("workbench.file_preferences.unknown_time").into());
    tr!(
        "workbench.file_preferences.details",
        bytes = metadata.len(),
        modified = modified,
    )
}

async fn read_file_details(path: &Path) -> String {
    // shortcut: OS metadata may finish after cancellation; use a cancellable API if remote mounts block.
    match tokio::time::timeout(Duration::from_secs(3), tokio::fs::symlink_metadata(path)).await {
        Ok(Ok(metadata)) => metadata_text(&metadata),
        Ok(Err(_)) => tr!("workbench.file_preferences.details_unavailable").into(),
        Err(_) => tr!("workbench.file_preferences.details_timeout").into(),
    }
}

struct FileDetails {
    text: String,
    _task: Task<()>,
    worker: tokio::task::JoinHandle<()>,
}

impl Drop for FileDetails {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

impl Render for FileDetails {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(self.text.clone())
    }
}

pub(super) fn file_tooltip(
    name: Option<String>,
    path: Option<PathBuf>,
    runtime: tokio::runtime::Handle,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    let details = path.map(|path| {
        cx.new(|cx: &mut Context<FileDetails>| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let worker = runtime.spawn(async move {
                let text = read_file_details(&path).await;
                let _ = tx.send(text);
            });
            let task = cx.spawn(async move |this, cx| {
                if let Ok(text) = rx.await {
                    let _ = this.update(cx, |this, cx| {
                        this.text = text;
                        cx.notify();
                    });
                }
            });
            FileDetails {
                text: tr!("workbench.file_preferences.details_loading").into(),
                _task: task,
                worker,
            }
        })
    });
    Tooltip::element(move |_, _| {
        v_flex()
            .max_w(px(600.))
            .children(name.clone().map(|name| div().child(name)))
            .children(details.clone())
    })
    .build(window, cx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinara_core::{
        DirectoryLoadState, FileEntryKind, FilePathKey, TreeSortOrder, WorkspaceEpoch, WorkspaceId,
        WorkspaceMarkers,
    };

    fn node(root: &Path, name: &str, directory: bool, children: Vec<FileTreeNode>) -> FileTreeNode {
        let path = root.join(name);
        FileTreeNode {
            key: FilePathKey::from_path(&path),
            path,
            name: name.into(),
            kind: if directory {
                FileEntryKind::Directory
            } else {
                FileEntryKind::File
            },
            load_state: DirectoryLoadState::Loaded { truncated: false },
            expanded: true,
            children,
        }
    }

    #[test]
    fn file_preferences_filter_before_compaction_without_mutating_workspace() {
        let root = std::env::temp_dir().join("pinara-file-preferences");
        let mut workspace = WorkspaceTree::new(
            WorkspaceId(7),
            WorkspaceEpoch(4),
            root.clone(),
            WorkspaceMarkers::default(),
        );
        workspace.root.load_state = DirectoryLoadState::Loaded { truncated: false };
        workspace.root.children = vec![
            node(
                &root,
                "src",
                true,
                vec![
                    node(&root.join("src"), "主🙂.c", false, vec![]),
                    node(&root.join("src"), "main.o", false, vec![]),
                    node(
                        &root.join("src"),
                        "cache",
                        true,
                        vec![node(&root.join("src/cache"), "keep.c", false, vec![])],
                    ),
                ],
            ),
            node(
                &root,
                "cache",
                true,
                vec![node(&root.join("cache"), "keep.c", false, vec![])],
            ),
            node(&root, "out.o", false, vec![]),
            node(&root, "z.c", false, vec![]),
        ];
        let original = workspace.root.clone();
        let exclusions = compile_exclusions(&["*.o".into(), "cache".into()]).unwrap();
        let filtered = filtered_workspace(&workspace, &exclusions);
        let projection =
            build_tree_projection_with_options(&filtered, true, TreeSortOrder::NameDesc);
        assert_eq!(workspace.root, original);
        assert_eq!(filtered.workspace_id, workspace.workspace_id);
        assert_eq!(filtered.epoch, workspace.epoch);
        assert_eq!(projection.items.len(), 2);
        assert!(
            projection
                .rows
                .values()
                .any(|row| row.path.ends_with("主🙂.c"))
        );
        assert!(
            !projection
                .rows
                .values()
                .any(|row| row.path.ends_with("main.o") || row.path.ends_with("cache"))
        );
        assert_eq!(filtered.root.children[0].children.len(), 1);

        // Removing the only child preserves the folder's lazy-tree placeholder and identity.
        let filtered =
            filtered_workspace(&workspace, &compile_exclusions(&["src/**".into()]).unwrap());
        let projection =
            build_tree_projection_with_options(&filtered, true, TreeSortOrder::NameAsc);
        let src = projection
            .items
            .iter()
            .find(|item| item.label.as_ref() == "src")
            .unwrap();
        assert!(src.is_folder());
        assert_eq!(
            projection.rows.get(src.id.as_ref()).unwrap().path,
            root.join("src")
        );
    }

    #[test]
    fn file_preferences_globs_are_rooted_or_match_names_at_any_depth() {
        let names = compile_exclusions(&["*.{o,obj}".into(), "**/缓存".into()]).unwrap();
        for path in ["main.o", "src/main.obj", "缓存", "目录/缓存"] {
            assert!(names.is_match(path), "{path}");
        }
        for path in ["main.c", "src/main.object", "缓存文件"] {
            assert!(!names.is_match(path), "{path}");
        }
        let rooted = compile_exclusions(&["src/*.o".into()]).unwrap();
        assert!(rooted.is_match("src/main.o"));
        assert!(!rooted.is_match("other/src/main.o"));
        assert!(!rooted.is_match("src/nested/main.o"));
        let anchored = compile_exclusions(&["/cache".into()]).unwrap();
        assert!(anchored.is_match("cache"));
        assert!(!anchored.is_match("nested/cache"));
        let windows = compile_exclusions(&[r"src\*.o".into()]).unwrap();
        assert!(windows.is_match("src/main.o"));
        assert_eq!(windows.is_match("SRC/MAIN.O"), cfg!(windows));
    }

    #[test]
    fn file_preferences_invalid_or_excessive_globs_fail_as_a_whole_and_reuse_cache() {
        let patterns = vec!["*.o".to_owned()];
        let first = compile_exclusions(&patterns).unwrap();
        let second = compile_exclusions(&patterns).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert!(compile_exclusions(&["*.o".into(), "[".into()]).is_err());
        assert!(compile_exclusions(&vec!["*".into(); 65]).is_err());
        assert!(compile_exclusions(&vec!["a".repeat(512); 17]).is_err());
        assert!(compile_exclusions(&["a".repeat(513)]).is_err());
        assert!(compile_exclusions(&["?".repeat(33)]).is_err());
        assert!(compile_exclusions(&["bad\0path".into()]).is_err());
        assert!(compile_exclusions(&["bad\npath".into()]).is_err());
        assert!(compile_exclusions(&["/".into()]).is_err());
        assert!(compile_exclusions(&[]).unwrap().is_empty());
    }

    #[test]
    fn file_preferences_copy_preserves_unicode_and_rejects_relative_or_outside_paths() {
        let root = std::env::temp_dir().join("pinara-file-preferences");
        let path = root.join("源代码").join("主🙂.c");
        assert_eq!(
            copied_path(&path, Some(&root), PathSeparator::Forward).as_deref(),
            Some("源代码/主🙂.c")
        );
        assert_eq!(
            copied_path(&path, Some(&root), PathSeparator::Backward).as_deref(),
            Some(r"源代码\主🙂.c")
        );
        assert_eq!(
            copied_path(&path, None, PathSeparator::Native),
            path.to_str().map(str::to_owned)
        );
        assert!(copied_path(&path, Some(&root.join("other")), PathSeparator::Forward).is_none());
        assert!(copied_path(Path::new("relative.c"), None, PathSeparator::Native).is_none());
        assert!(
            copied_path(
                &root.join("../outside.c"),
                Some(&root),
                PathSeparator::Forward
            )
            .is_none()
        );
    }

    #[cfg(windows)]
    #[test]
    fn file_preferences_windows_verbatim_unc_case_and_invalid_unicode() {
        use std::os::windows::ffi::OsStringExt;
        assert_eq!(
            copied_path(
                Path::new(r"\\?\C:\Project\src\主.c"),
                Some(Path::new(r"c:\project")),
                PathSeparator::Forward
            )
            .as_deref(),
            Some("src/主.c")
        );
        assert_eq!(
            copied_path(
                Path::new(r"\\?\UNC\server\share\主.c"),
                None,
                PathSeparator::Forward
            )
            .as_deref(),
            Some("//server/share/主.c")
        );
        assert_eq!(
            copied_path(
                Path::new("C:/Project/src/主.c"),
                None,
                PathSeparator::Native
            )
            .as_deref(),
            Some(r"C:\Project\src\主.c")
        );
        let invalid = PathBuf::from(std::ffi::OsString::from_wide(&[
            b'C' as u16,
            b':' as u16,
            b'\\' as u16,
            0xd800,
        ]));
        assert!(copied_path(&invalid, None, PathSeparator::Forward).is_none());
        assert!(path_with_separator(&invalid, PathSeparator::Native).is_none());
    }

    #[test]
    fn file_preferences_disk_details_use_real_metadata_and_utc() {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let metadata = std::fs::metadata(file).unwrap();
        let text = metadata_text(&metadata);
        assert!(text.contains(&metadata.len().to_string()));
        assert!(text.contains("UTC"));
        assert_eq!(
            modified_time(UNIX_EPOCH).as_deref(),
            Some("1970-01-01 00:00:00 UTC")
        );
        assert_eq!(
            modified_time(UNIX_EPOCH - Duration::from_secs(1)).as_deref(),
            Some("1969-12-31 23:59:59 UTC")
        );
        assert_eq!(
            modified_time(UNIX_EPOCH - Duration::from_millis(1)).as_deref(),
            Some("1969-12-31 23:59:59 UTC")
        );
        assert_eq!(
            modified_time(UNIX_EPOCH + Duration::from_secs(86_400 + 3661)).as_deref(),
            Some("1970-01-02 01:01:01 UTC")
        );
    }

    #[test]
    fn file_preferences_missing_metadata_is_an_error_without_zero_size_fallback() {
        let runtime = pinara_engine::EngineRuntime::new().unwrap();
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let valid = runtime.handle().block_on(read_file_details(&file));
        assert_eq!(valid, metadata_text(&std::fs::metadata(&file).unwrap()));
        let missing = file.join("not-a-directory");
        assert_eq!(
            runtime.handle().block_on(read_file_details(&missing)),
            tr!("workbench.file_preferences.details_unavailable")
        );
    }

    #[gpui_kit::test]
    fn file_preferences_clipboard_and_invalid_persisted_rules_preserve_user_state(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::init_theme(gpui_kit::component::ThemeMode::Light, cx);
        });
        let root = std::env::temp_dir().join(format!(
            "pinara-file-preferences-{}-{}",
            std::process::id(),
            pinara_engine::persistence::current_unix_ms(),
        ));
        let runtime = pinara_engine::EngineRuntime::new().unwrap();
        let (workbench, vcx) = cx.add_window_view(|window, cx| {
            PinaraWorkbench::new_with_config(
                runtime,
                None,
                None,
                crate::workbench::WorkbenchConfig {
                    config_dir: Some(root.join("config")),
                    artifact_cache_dir: Some(root.join("artifacts")),
                    auto_probe_tools_on_startup: false,
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        workbench.update(vcx, |wb, cx| {
            let mut workspace = WorkspaceTree::new(
                WorkspaceId(1),
                WorkspaceEpoch(1),
                root.clone(),
                WorkspaceMarkers::default(),
            );
            workspace.root.load_state = DirectoryLoadState::Loaded { truncated: false };
            workspace
                .root
                .children
                .push(node(&root, "主.c", false, vec![]));
            wb.workspace = Some(workspace);
            wb.settings_ui.config.copy_path_separator = PathSeparator::Backward;
            wb.settings_ui.config.copy_relative_path_separator = PathSeparator::Forward;
            let path = root.join("目录").join("主🙂.c");
            wb.copy_tree_path(&path, true, cx);
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("目录/主🙂.c")
            );
            wb.copy_tree_path(&path, false, cx);
            let absolute = cx.read_from_clipboard().unwrap().text().unwrap();
            assert_eq!(
                absolute,
                path_with_separator(&path, PathSeparator::Backward).unwrap()
            );
            wb.copy_tree_path(&root.with_extension("outside").join("main.c"), true, cx);
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some(absolute.as_str())
            );
            wb.settings_ui.config.tree_exclude_patterns = vec!["*.c".into()];
            wb.sync_tree_state(cx);
            assert!(
                !wb.tree_row_meta
                    .values()
                    .any(|row| row.path.ends_with("主.c"))
            );
            wb.settings_ui.config.tree_exclude_patterns = vec!["*.c".into(), "[".into()];
            wb.sync_tree_state(cx);
            assert!(
                wb.tree_row_meta
                    .values()
                    .any(|row| row.path.ends_with("主.c"))
            );
            assert_eq!(wb.workspace.as_ref().unwrap().root.children.len(), 1);
        });
    }
}
