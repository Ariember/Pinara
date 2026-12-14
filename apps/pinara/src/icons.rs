//! Pinara 原生矢量图标集（参考 Winc 的极简圆头描边风格）。
//!
//! 特点：
//! - 统一 `24×24` 紧凑光学画布与一致的圆头圆角描边，避免 Lucide 默认留白过大与杂乱外框。
//! - 所有 SVG 通过 `include_bytes!` 静态嵌入二进制，零新增外部 crate 依赖。
//! - 通过 [`PinaraAssets`] 与 [`install_icon_resolver`] 同时接管应用内图标及 `gpui-kit` 内部控件图标
//!   （窗口最小化/最大化/还原/关闭、菜单勾选、折叠箭头等）。

use std::borrow::Cow;

use gpui_kit::assets::AllAssets;
use gpui_kit::component::{Icon, IconNamed, set_icon_resolver};
use gpui_kit::{App, AssetSource, Result, SharedString, Styled as _, px};

macro_rules! define_pinara_icons {
    ($($variant:ident => $file:literal),* $(,)?) => {
        /// Pinara 完整图标枚举。实现 [`IconNamed`] 后可直接传入 `Icon::new(...)` 与 `Button::icon(...)`。
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum PinaraIcon {
            $($variant,)*
        }

        impl PinaraIcon {
            /// 全部内置图标列表，供自动化完整性测试遍历验证。
            #[cfg(test)]
            pub const ALL: &'static [PinaraIcon] = &[
                $(PinaraIcon::$variant,)*
            ];

            /// 对应的资产路径（`pinara-icons/<name>.svg`）。
            pub const fn asset_path(self) -> &'static str {
                match self {
                    $(Self::$variant => concat!("pinara-icons/", $file),)*
                }
            }

            /// 静态嵌入的 SVG 原始字节（供完整性测试验证）。
            #[cfg(test)]
            pub const fn svg_bytes(self) -> &'static [u8] {
                match self {
                    $(Self::$variant => include_bytes!(concat!("../assets/icons/", $file)),)*
                }
            }

            /// 按指定逻辑像素尺寸构建 `Icon`。
            pub fn sized(self, size_px: f32) -> Icon {
                Icon::new(self).size(px(size_px))
            }
        }

        impl IconNamed for PinaraIcon {
            fn path(self) -> SharedString {
                self.asset_path().into()
            }
        }

        const ALL_ASSET_PATHS: &[(&str, &[u8])] = &[
            $((concat!("pinara-icons/", $file), include_bytes!(concat!("../assets/icons/", $file))),)*
        ];
    };
}

define_pinara_icons! {
    // 导航、布局与窗口控制
    SidebarOpen => "sidebar-open.svg",
    SidebarClosed => "sidebar-closed.svg",
    PanelBottom => "panel-bottom.svg",
    SplitView => "split-view.svg",
    Files => "files.svg",
    Layers => "layers.svg",
    ChevronLeft => "chevron-left.svg",
    ChevronRight => "chevron-right.svg",
    ChevronUp => "chevron-up.svg",
    ChevronDown => "chevron-down.svg",
    ChevronsUpDown => "chevrons-up-down.svg",
    DiffFold => "diff-fold.svg",
    DiffUnified => "diff-unified.svg",
    DiffSplit => "diff-split.svg",
    FileOpen => "file-open.svg",
    CopyDoc => "copy-doc.svg",
    More => "more.svg",
    Close => "close.svg",
    Plus => "plus.svg",
    Minus => "minus.svg",
    Check => "check.svg",
    Search => "search.svg",
    Copy => "copy.svg",
    Lock => "lock.svg",
    Unlock => "unlock.svg",
    Eye => "eye.svg",
    EyeOff => "eye-off.svg",
    CollapseAll => "collapse-all.svg",
    GitBranch => "git-branch.svg",
    CodeGraph => "code-graph.svg",
    GitCommit => "git-commit.svg",
    GitSync => "git-sync.svg",
    Tag => "tag.svg",
    Bookmark => "bookmark.svg",
    External => "external.svg",
    Download => "download.svg",
    Worktree => "worktree.svg",
    Format => "format.svg",
    Modules => "modules.svg",
    History => "history.svg",
    ArrowUp => "arrow-up.svg",
    ArrowDown => "arrow-down.svg",
    Undo => "undo.svg",
    WindowMinimize => "window-minimize.svg",
    WindowMaximize => "window-maximize.svg",
    WindowRestore => "window-restore.svg",
    WindowClose => "window-close.svg",

    // 工作区与文件树操作
    Refresh => "refresh.svg",
    Locate => "locate.svg",
    Folder => "folder.svg",
    FolderPlus => "folder-plus.svg",
    FilePlus => "file-plus.svg",
    FolderOpen => "folder-open.svg",
    Restore => "restore.svg",

    // 构建、嵌入式与工具链操作
    Play => "play.svg",
    Pause => "pause.svg",
    StepOver => "step-over.svg",
    StepInto => "step-into.svg",
    StepOut => "step-out.svg",
    Rebuild => "rebuild.svg",
    Stop => "stop.svg",
    Build => "build.svg",
    Wrench => "wrench.svg",
    Chip => "chip.svg",
    Serial => "serial.svg",
    Lsp => "lsp.svg",
    Save => "save.svg",
    Filter => "filter.svg",
    FollowScroll => "follow-scroll.svg",
    Trash => "trash.svg",

    // 状态、主题与设置
    Settings => "settings.svg",
    Terminal => "terminal.svg",
    Sliders => "sliders.svg",
    Contrast => "contrast.svg",
    Code => "code.svg",
    Keyboard => "keyboard.svg",
    Info => "info.svg",
    Warning => "warning.svg",
    Sun => "sun.svg",
    Moon => "moon.svg",
    Sparkles => "sparkles.svg",

    // 品牌标识
    PinaraLogo => "pinara-logo.svg",

    // 文件类型独立记号（参考 Winc 无冗余纸框设计）
    FileC => "file-c.svg",
    FileCpp => "file-cpp.svg",
    FileCsharp => "file-csharp.svg",
    FileH => "file-h.svg",
    FileRs => "file-rs.svg",
    FileJs => "file-js.svg",
    FileTs => "file-ts.svg",
    FileGo => "file-go.svg",
    FilePy => "file-py.svg",
    FileJava => "file-java.svg",
    FileSql => "file-sql.svg",
    FileDiff => "file-diff.svg",
    FileRuby => "file-ruby.svg",
    FileCode => "file-code.svg",
    FileCmake => "file-cmake.svg",
    FileJson => "file-json.svg",
    FileConfig => "file-config.svg",
    FileLinker => "file-linker.svg",
    FileAsm => "file-asm.svg",
    FileMcu => "file-mcu.svg",
    FileShell => "file-shell.svg",
    FileMarkdown => "file-markdown.svg",
    FilePackage => "file-package.svg",
    FileLock => "file-lock.svg",
    FileGit => "file-git.svg",
    FileInfo => "file-info.svg",
    FileLicense => "file-license.svg",
    FileText => "file-text.svg",
    FileBinary => "file-binary.svg",
    FilePlain => "file-plain.svg",
}

/// Pinara 复合资产源：优先提供 `pinara-icons/*.svg`，其余路径透明回退到 `gpui_kit::assets::AllAssets`。
#[derive(Clone, Copy, Debug, Default)]
pub struct PinaraAssets;

impl PinaraAssets {
    fn lookup_pinara(path: &str) -> Option<&'static [u8]> {
        ALL_ASSET_PATHS
            .iter()
            .find_map(|&(asset_path, bytes)| (asset_path == path).then_some(bytes))
    }
}

impl AssetSource for PinaraAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path.is_empty() {
            return Ok(None);
        }
        if let Some(bytes) = Self::lookup_pinara(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        AllAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut results: Vec<SharedString> = ALL_ASSET_PATHS
            .iter()
            .filter(|&&(asset_path, _)| asset_path.starts_with(path))
            .map(|&(asset_path, _)| asset_path.into())
            .collect();
        if let Ok(mut fallback) = AllAssets.list(path) {
            results.append(&mut fallback);
        }
        Ok(results)
    }
}

/// 将 `gpui-kit` 组件内部引用的内置 Lucide 图标路径重定向到 Pinara 同风格图标。
pub fn resolve_builtin_icon_path(path: &str) -> Option<&'static str> {
    let icon = match path {
        "icons/window-minimize.svg" => PinaraIcon::WindowMinimize,
        "icons/window-maximize.svg" => PinaraIcon::WindowMaximize,
        "icons/window-restore.svg" => PinaraIcon::WindowRestore,
        "icons/window-close.svg" => PinaraIcon::WindowClose,
        "icons/check.svg" => PinaraIcon::Check,
        "icons/chevron-left.svg" => PinaraIcon::ChevronLeft,
        "icons/chevron-right.svg" => PinaraIcon::ChevronRight,
        "icons/chevron-up.svg" => PinaraIcon::ChevronUp,
        "icons/chevron-down.svg" => PinaraIcon::ChevronDown,
        "icons/chevrons-up-down.svg" => PinaraIcon::ChevronsUpDown,
        "icons/close.svg" | "icons/x.svg" => PinaraIcon::Close,
        "icons/plus.svg" => PinaraIcon::Plus,
        "icons/minus.svg" => PinaraIcon::Minus,
        "icons/search.svg" => PinaraIcon::Search,
        "icons/ellipsis.svg" => PinaraIcon::More,
        "icons/folder.svg" => PinaraIcon::Folder,
        "icons/folder-open.svg" => PinaraIcon::FolderOpen,
        "icons/file.svg" => PinaraIcon::FilePlain,
        "icons/file-text.svg" => PinaraIcon::FileText,
        "icons/settings.svg" => PinaraIcon::Settings,
        "icons/sun.svg" => PinaraIcon::Sun,
        "icons/moon.svg" => PinaraIcon::Moon,
        "icons/eye.svg" => PinaraIcon::Eye,
        "icons/eye-off.svg" => PinaraIcon::EyeOff,
        "icons/refresh-cw.svg" => PinaraIcon::Refresh,
        "icons/panel-left-close.svg" => PinaraIcon::SidebarOpen,
        "icons/panel-left-open.svg" => PinaraIcon::SidebarClosed,
        "icons/panel-bottom.svg" => PinaraIcon::PanelBottom,
        "icons/triangle-alert.svg" => PinaraIcon::Warning,
        "icons/info.svg" => PinaraIcon::Info,
        "icons/copy.svg" => PinaraIcon::Copy,
        "icons/trash.svg" => PinaraIcon::Trash,
        _ => return None,
    };
    Some(icon.asset_path())
}

/// 在 GPUI 应用初始化阶段安装全局图标解析器，使 `TitleBar`、`PopupMenu` 等组件自带图标保持一致风格。
pub fn install_icon_resolver(cx: &mut App) {
    set_icon_resolver(cx, |path, _cx| {
        resolve_builtin_icon_path(path).map(SharedString::from)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_pinara_icons_have_valid_embedded_svg_and_load_via_asset_source() {
        let assets = PinaraAssets;
        assert!(
            PinaraIcon::ALL.len() >= 60,
            "expected complete Pinara icon catalog"
        );
        for &icon in PinaraIcon::ALL {
            let path = icon.asset_path();
            let raw = std::str::from_utf8(icon.svg_bytes())
                .unwrap_or_else(|e| panic!("icon {path} is not valid UTF-8: {e}"));
            assert!(
                raw.contains("<svg")
                    && raw.contains("</svg>")
                    && raw.contains("viewBox=\"0 0 24 24\""),
                "icon {path} must be a 24x24 SVG document"
            );
            let loaded = assets
                .load(path)
                .unwrap_or_else(|e| panic!("PinaraAssets failed to load {path}: {e}"))
                .unwrap_or_else(|| panic!("PinaraAssets returned None for {path}"));
            assert_eq!(loaded.as_ref(), icon.svg_bytes());
        }
    }

    #[test]
    fn builtin_icon_resolver_redirects_to_existing_pinara_assets() {
        let assets = PinaraAssets;
        for builtin in [
            "icons/window-minimize.svg",
            "icons/window-maximize.svg",
            "icons/window-restore.svg",
            "icons/window-close.svg",
            "icons/check.svg",
            "icons/chevron-down.svg",
            "icons/chevron-right.svg",
            "icons/close.svg",
            "icons/settings.svg",
        ] {
            let mapped = resolve_builtin_icon_path(builtin)
                .unwrap_or_else(|| panic!("expected resolver mapping for {builtin}"));
            assert!(
                assets.load(mapped).expect("load mapped asset").is_some(),
                "mapped asset {mapped} must exist in PinaraAssets"
            );
        }
    }
}
