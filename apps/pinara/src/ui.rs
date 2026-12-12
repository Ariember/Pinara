//! Pinara 设计系统：主题装载与工作台通用组件（分隔线、项目徽章、微标签、横幅、面板页签、空状态）。

pub mod custom_theme;
pub mod palette;

use gpui_kit::base::{ReduceMotionPreference, TypographyTokens, set_reduce_motion_preference};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Side, Theme, ThemeMode, ThemeRegistry, button::Button, h_flex,
    menu::PopupMenu, popover::Popover, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, BoxShadow, Div, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Pixels, Refineable as _, Rems, RenderOnce, SharedString,
    StyleRefinement, Styled, Window, black, div, px, rems, rgb,
};

use crate::icons::PinaraIcon;

/// 顶栏与侧栏头部图标按钮尺寸（`gpui-kit` `Button::with_size` 会按 0.75 比例渲染 `19.5px` 图标）。
pub const ICON_BTN_HEADER: f32 = 26.0;
/// 文件树/面板工具栏图标按钮尺寸（图标 `18px`）。
pub const ICON_BTN_TOOLBAR: f32 = 24.0;
/// 状态栏、面包屑与底部工具栏图标按钮尺寸（图标 `17.25px`）。
pub const ICON_BTN_COMPACT: f32 = 23.0;
/// 标签页关闭按钮等紧凑图标按钮尺寸（图标 `15px`）。
pub const ICON_BTN_TINY: f32 = 20.0;

pub const MODAL_RADIUS: f32 = 16.;

/// 用随主题变化的细边界区分相邻表面，投影只在下缘留一点层次。
fn floating_surface<T: Styled>(surface: T, radius: Pixels, cx: &App) -> T {
    let theme = cx.theme();
    let edge = theme
        .popover_foreground
        .opacity(if theme.is_dark() { 0.14 } else { 0.11 });
    let shadow = BoxShadow::new(px(0.), px(2.), black().opacity(0.055))
        .blur_radius(px(4.))
        .spread_radius(px(-1.));
    surface
        .rounded(radius)
        .border_1()
        .border_color(edge)
        .bg(theme.popover)
        .text_color(theme.popover_foreground)
        .shadow(vec![shadow])
}

pub fn modal_card(card: Div, cx: &App) -> Div {
    floating_surface(card, px(MODAL_RADIUS), cx)
}

pub fn notice_card(card: Div, cx: &App) -> Div {
    floating_surface(card, cx.theme().radius_lg, cx)
}

pub fn popover(id: impl Into<gpui_kit::ElementId>, cx: &App) -> Popover {
    // 关闭默认的外圈和投影，保留组件原有的内容间距。
    floating_surface(
        Popover::new(id).appearance(false).p_3(),
        cx.theme().radius_lg,
        cx,
    )
}

/// 下拉选择器统一沿用普通按钮的细边框和展开底色。
pub fn select_button(id: impl Into<gpui_kit::ElementId>) -> Button {
    Button::new(id).rounded(px(7.)).dropdown_caret(true)
}

/// 勾选放在右侧，避免选中时替换选项图标或挤动左侧文字。
pub fn choice_menu(menu: PopupMenu) -> PopupMenu {
    menu.check_side(Side::Right).min_w(px(152.))
}

const PINARA_THEME_SET: &str = include_str!("../assets/themes/pinara.json");
const LIGHT_THEME: &str = "Pinara Light";
const DARK_THEME: &str = "Pinara Dark";

/// 注册 Pinara 明/暗主题并切换到 `mode`；主题文件解析失败时保留 gpui-kit 默认主题。
pub fn init_theme(mode: ThemeMode, cx: &mut App) {
    if let Err(err) = ThemeRegistry::global_mut(cx).load_themes_from_str(PINARA_THEME_SET) {
        tracing::warn!("failed to load Pinara theme set: {err:#}");
        return;
    }
    let themes = ThemeRegistry::global(cx).themes();
    let light = themes.get(LIGHT_THEME).cloned();
    let dark = themes.get(DARK_THEME).cloned();
    Theme::update(cx, |theme| {
        if let Some(light) = light {
            theme.light_theme = light;
        }
        if let Some(dark) = dark {
            theme.dark_theme = dark;
        }
    });
    Theme::change(mode, None, cx);
}

/// GPUI / GPUI-Kit 默认界面字体别名（映射到宿主平台的系统 UI 字体）。
pub const DEFAULT_UI_FONT_FAMILY: &str = ".SystemUIFont";
/// GPUI / GPUI-Kit 的 `1rem` 基准像素值（`text_sm()` = `0.875rem` = `14px` = `DEFAULT_UI_FONT_SIZE`）。
pub const BASELINE_UI_REM_PX: f32 = 16.0;

/// 解析当前设置对应的全局 UI 字体族（未配置、空白或 `.SystemUIFont` 时回退到系统默认 UI 字体）。
pub fn resolved_ui_font_family(settings: &pinara_core::AppSettings) -> SharedString {
    match settings.ui_font_family.as_deref().map(str::trim) {
        Some(family)
            if !family.is_empty() && !family.eq_ignore_ascii_case(DEFAULT_UI_FONT_FAMILY) =>
        {
            SharedString::from(family.to_string())
        }
        _ => SharedString::from(DEFAULT_UI_FONT_FAMILY),
    }
}

pub fn resolved_editor_font_family(settings: &pinara_core::AppSettings) -> SharedString {
    settings
        .editor_font_family
        .as_deref()
        .map(SharedString::from)
        .unwrap_or_else(|| TypographyTokens::default().mono)
}

/// 解析当前设置对应的全局 UI 基础字重（`100..=900`，按 `100` 步进对齐）。
pub fn resolved_ui_font_weight(settings: &pinara_core::AppSettings) -> FontWeight {
    let clamped = settings.ui_font_weight.clamp(
        pinara_core::MIN_UI_FONT_WEIGHT,
        pinara_core::MAX_UI_FONT_WEIGHT,
    );
    let step = pinara_core::UI_FONT_WEIGHT_STEP;
    let snapped = (((clamped + step / 2) / step) * step).clamp(
        pinara_core::MIN_UI_FONT_WEIGHT,
        pinara_core::MAX_UI_FONT_WEIGHT,
    );
    FontWeight(snapped as f32)
}

/// The root uses 16 px per rem for 14 px body text.
pub fn resolved_ui_rem_size(settings: &pinara_core::AppSettings) -> Pixels {
    let ui_px = settings
        .ui_font_size
        .clamp(pinara_core::MIN_UI_FONT_SIZE, pinara_core::MAX_UI_FONT_SIZE);
    px(
        BASELINE_UI_REM_PX * f32::from(ui_px) / f32::from(pinara_core::DEFAULT_UI_FONT_SIZE)
            * f32::from(settings.ui_zoom_percent)
            / 100.,
    )
}

pub fn theme_mode(
    settings: &pinara_core::AppSettings,
    appearance: gpui_kit::WindowAppearance,
) -> ThemeMode {
    match settings.theme {
        pinara_core::AppThemePreference::Light => ThemeMode::Light,
        pinara_core::AppThemePreference::Dark => ThemeMode::Dark,
        pinara_core::AppThemePreference::System => appearance.into(),
    }
}

pub fn apply_theme_settings(
    settings: &pinara_core::AppSettings,
    appearance: gpui_kit::WindowAppearance,
    cx: &mut App,
) {
    let target_mode = theme_mode(settings, appearance);
    set_reduce_motion_preference(
        if settings.animations {
            ReduceMotionPreference::System
        } else {
            ReduceMotionPreference::Reduce
        },
        cx,
    );
    let blink = if settings.cursor_blinking {
        gpui_kit::base::input::CursorBlink::blinking(std::time::Duration::from_millis(500))
    } else {
        gpui_kit::base::input::CursorBlink::steady()
    };
    let ui_family = resolved_ui_font_family(settings);
    let ui_rem = resolved_ui_rem_size(settings);
    let ui_rem_f32 = f32::from(ui_rem);
    let mono_size_f32 = settings.editor_font_size.clamp(
        pinara_core::MIN_EDITOR_FONT_SIZE,
        pinara_core::MAX_EDITOR_FONT_SIZE,
    ) as f32
        * f32::from(settings.ui_zoom_percent)
        / 100.;
    let mono_family = resolved_editor_font_family(settings);
    let themes = ThemeRegistry::global(cx).themes();
    let configure = |base: &std::rc::Rc<gpui_kit::component::ThemeConfig>, scheme| {
        let mut config = base.as_ref().clone();
        palette::customize(&mut config, scheme, settings.editor_italic_comments);
        custom_theme::customize(&mut config, settings);
        config.font_family = Some(ui_family.clone());
        config.font_size = Some(ui_rem_f32);
        config.mono_font_family = Some(mono_family.clone());
        config.mono_font_size = Some(mono_size_f32);
        std::rc::Rc::new(config)
    };
    let light = configure(
        themes.get(LIGHT_THEME).unwrap_or(&cx.theme().light_theme),
        settings.light_scheme,
    );
    let dark = configure(
        themes.get(DARK_THEME).unwrap_or(&cx.theme().dark_theme),
        settings.dark_scheme,
    );
    Theme::update(cx, |theme| {
        theme.light_theme = light.clone();
        theme.dark_theme = dark.clone();
        theme.apply_config(if target_mode == ThemeMode::Dark {
            &dark
        } else {
            &light
        });
        theme.cursor_blink = blink;
    });
}

/// 将主题与全局排版（字体族、`rem` 缩放字号、根容器字重）同步应用到当前窗口。
pub fn apply_window_typography(
    settings: &pinara_core::AppSettings,
    window: &mut gpui_kit::Window,
    cx: &mut App,
) {
    apply_theme_settings(settings, window.appearance(), cx);
    let rem_size = resolved_ui_rem_size(settings);
    window.set_rem_size(rem_size);
    if let Some(root) = window.root::<gpui_kit::base::Root>().flatten() {
        let weight = resolved_ui_font_weight(settings);
        root.update(cx, |root, cx| {
            root.style()
                .refine(&StyleRefinement::default().font_weight(weight));
            cx.notify();
        });
    }
    window.refresh();
}

/// 左侧项目头部的首字母方形徽标（参考现代 IDE 工程标识）。
pub fn project_avatar(project_name: &str, _is_cmake_project: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let initials: String = project_name
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    let initials = if initials.is_empty() {
        "PR".to_string()
    } else {
        initials
    };
    let bg: Hsla = if theme.is_dark() {
        rgb(0x2ea043).into()
    } else {
        rgb(0x2da44e).into()
    };
    let fg = theme.success_foreground;

    div()
        .size(px(22.))
        .rounded(px(6.))
        .bg(bg)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .text_size(px(11.))
        .font_weight(FontWeight::BOLD)
        .text_color(fg)
        .child(initials)
        .into_any_element()
}

fn icon_slot(child: impl IntoElement) -> AnyElement {
    div()
        .size(px(18.))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .child(child)
        .into_any_element()
}

fn compact_icon_slot(child: impl IntoElement) -> AnyElement {
    div()
        .size(px(17.))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .child(child)
        .into_any_element()
}

// 文件类型色按深色、浅色主题排列。源码与接口用冷色，构建与变更用暖色，执行与硬件用绿色。
const COLOR_C: [u32; 2] = [0xB9E0FF, 0x0F3052];
const COLOR_CSHARP: [u32; 2] = [0xE0D6FF, 0x3C2355];
const COLOR_HEADER: [u32; 2] = [0xD0DBFF, 0x232C52];
const COLOR_RUST: [u32; 2] = [0xFFD3B5, 0x4B2412];
const COLOR_CMAKE: [u32; 2] = [0xFFD0D2, 0x4F1F27];
const COLOR_SHELL: [u32; 2] = [0xC6E9BC, 0x1D341A];
const COLOR_JSON: [u32; 2] = [0xEEE0AB, 0x372E0A];
const COLOR_JS: [u32; 2] = [0xF4E5AB, 0x3B2D08];
const COLOR_TS: [u32; 2] = [0xB9E0FF, 0x0F3052];
const COLOR_GO: [u32; 2] = [0xB4E8ED, 0x0C333B];
const COLOR_PY: [u32; 2] = [0xE8DFB4, 0x332F0F];
const COLOR_JAVA: [u32; 2] = [0xFFD3B5, 0x4B2412];
const COLOR_HTML: [u32; 2] = [0xFFD2C0, 0x4A2416];
const COLOR_CSS: [u32; 2] = [0xD0DBFF, 0x232C52];
const COLOR_DIFF: [u32; 2] = [0xC6E9BC, 0x1D341A];
const COLOR_GRAPHQL: [u32; 2] = [0xF6D1E9, 0x4B1F3B];
const COLOR_RUBY: [u32; 2] = [0xFFD0D2, 0x4F1F27];
const COLOR_PHP: [u32; 2] = [0xE0D6FF, 0x3C2355];
const COLOR_TOML: [u32; 2] = [0xEDD8C5, 0x3E2B1B];
const COLOR_YAML: [u32; 2] = [0xD7E5B6, 0x293213];
const COLOR_CONFIG: [u32; 2] = [0xD5DCE2, 0x292F36];
const COLOR_LINKER: [u32; 2] = [0xC0E4D7, 0x15342E];
const COLOR_ASM: [u32; 2] = [0xE6D4FF, 0x3D2352];
const COLOR_MCU: [u32; 2] = [0xBDE5CB, 0x1B3425];
const COLOR_DOC: [u32; 2] = [0xCDDDED, 0x20303F];
const COLOR_GIT: [u32; 2] = [0xFFD2C0, 0x4A2416];
const COLOR_DIM: [u32; 2] = [0xD7DCE1, 0x2A2F36];
const COLOR_PLAIN: [u32; 2] = [0xD7DCE1, 0x282F38];
const COLOR_CODE: [u32; 2] = [0xC4E0EB, 0x17323D];

fn pair_color(pair: [u32; 2], is_dark: bool) -> Hsla {
    rgb(if is_dark { pair[0] } else { pair[1] }).into()
}

/// 根据文件名解析语义化的独立记号图标与深/浅双色板。
pub fn file_type_spec(name: &str) -> (PinaraIcon, [u32; 2]) {
    let base_name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let lower = base_name.to_ascii_lowercase();

    match lower.as_str() {
        "cargo.toml" => return (PinaraIcon::FilePackage, COLOR_RUST),
        "package.json" | "vcpkg.json" => return (PinaraIcon::FilePackage, COLOR_C),
        "cargo.lock" | "package-lock.json" | "pnpm-lock.yaml" | "yarn.lock" => {
            return (PinaraIcon::FileLock, COLOR_DIM);
        }
        ".gitignore" | ".gitattributes" | ".gitmodules" | ".gitkeep" | ".gitconfig" => {
            return (PinaraIcon::FileGit, COLOR_GIT);
        }
        "readme" | "readme.md" | "readme.txt" => return (PinaraIcon::FileInfo, COLOR_DOC),
        "license" | "license.md" | "license.txt" | "licence" | "licence.md" | "licence.txt"
        | "copying" => return (PinaraIcon::FileLicense, COLOR_JSON),
        "cmakelists.txt" => return (PinaraIcon::FileCmake, COLOR_CMAKE),
        "cmakepresets.json" | "cmakeuserpresets.json" => {
            return (PinaraIcon::FileJson, COLOR_JSON);
        }
        "rust-toolchain.toml" | "rust-toolchain" => return (PinaraIcon::FileConfig, COLOR_TOML),
        "makefile" | "gnumakefile" | "justfile" => return (PinaraIcon::FileShell, COLOR_SHELL),
        _ => {}
    }

    if lower.ends_with(".cmake") {
        return (PinaraIcon::FileCmake, COLOR_CMAKE);
    }
    if lower.ends_with(".lock") {
        return (PinaraIcon::FileLock, COLOR_DIM);
    }

    let ext = lower.rsplit_once('.').map(|(_, e)| e);
    match ext {
        Some("c") => (PinaraIcon::FileC, COLOR_C),
        Some("cc" | "cpp" | "cxx" | "ino" | "cu") => (PinaraIcon::FileCpp, COLOR_C),
        Some("h" | "hh" | "hpp" | "hxx") => (PinaraIcon::FileH, COLOR_HEADER),
        Some("rs") => (PinaraIcon::FileRs, COLOR_RUST),
        Some("s" | "asm") => (PinaraIcon::FileAsm, COLOR_ASM),
        Some("ioc") => (PinaraIcon::FileMcu, COLOR_MCU),
        Some("ld" | "sct" | "icf") => (PinaraIcon::FileLinker, COLOR_LINKER),
        Some("json" | "jsonc" | "json5") => (PinaraIcon::FileJson, COLOR_JSON),
        Some("toml") => (PinaraIcon::FileConfig, COLOR_TOML),
        Some("yaml" | "yml") => (PinaraIcon::FileConfig, COLOR_YAML),
        Some("ini" | "cfg" | "conf" | "config" | "properties" | "editorconfig") => {
            (PinaraIcon::FileConfig, COLOR_CONFIG)
        }
        Some("cs") => (PinaraIcon::FileCsharp, COLOR_CSHARP),
        Some("js" | "mjs" | "cjs" | "jsx") => (PinaraIcon::FileJs, COLOR_JS),
        Some("ts" | "mts" | "cts" | "tsx") => (PinaraIcon::FileTs, COLOR_TS),
        Some("go") => (PinaraIcon::FileGo, COLOR_GO),
        Some("py" | "pyi" | "pyw") => (PinaraIcon::FilePy, COLOR_PY),
        Some("java") => (PinaraIcon::FileJava, COLOR_JAVA),
        Some("sql") => (PinaraIcon::FileSql, COLOR_HEADER),
        Some("diff" | "patch") => (PinaraIcon::FileDiff, COLOR_DIFF),
        Some("rb") => (PinaraIcon::FileRuby, COLOR_RUBY),
        Some("html" | "htm" | "astro" | "svelte") => (PinaraIcon::FileCode, COLOR_HTML),
        Some("css" | "scss" | "less") => (PinaraIcon::FileCode, COLOR_CSS),
        Some("xml" | "svd") => (PinaraIcon::FileCode, COLOR_CODE),
        Some("sh" | "bash" | "zsh" | "ps1" | "bat" | "cmd" | "mk") => {
            (PinaraIcon::FileShell, COLOR_SHELL)
        }
        Some("md" | "markdown" | "mdx") => (PinaraIcon::FileMarkdown, COLOR_DOC),
        Some("txt" | "log" | "rst" | "adoc") => (PinaraIcon::FileText, COLOR_PLAIN),
        Some("elf" | "bin" | "hex" | "o" | "obj" | "a" | "lib" | "dll" | "exe" | "so") => {
            (PinaraIcon::FileBinary, COLOR_DIM)
        }
        _ => (PinaraIcon::FilePlain, COLOR_PLAIN),
    }
}

/// 统一 18×18 槽位的目录图标（区分展开/折叠、忽略态与活动分支强调态）。
pub fn folder_icon(
    expanded: bool,
    is_dimmed: bool,
    is_active_branch: bool,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let color = if is_dimmed {
        theme.muted_foreground.opacity(0.55)
    } else if is_active_branch {
        theme.foreground.opacity(0.90)
    } else {
        theme.muted_foreground.opacity(0.92)
    };
    let icon = if expanded {
        PinaraIcon::FolderOpen
    } else {
        PinaraIcon::Folder
    };
    icon_slot(icon.sized(17.).text_color(color))
}

/// 根据文件名返回语义化 18×18 独立记号图标（用于左侧文件树与编辑器标签页）。
pub fn file_type_icon(name: &str, cx: &App) -> AnyElement {
    let is_dark = cx.theme().is_dark();
    let (icon, colors) = file_type_spec(name);
    icon_slot(icon.sized(17.).text_color(pair_color(colors, is_dark)))
}

/// 根据语法高亮语言 ID 解析对应的独立记号图标与深/浅双色板（用于状态栏语言选择列表）。
pub fn language_type_spec(language_id: &str) -> (PinaraIcon, [u32; 2]) {
    match language_id {
        "plaintext" => (PinaraIcon::FileText, COLOR_PLAIN),
        "asm" => (PinaraIcon::FileAsm, COLOR_ASM),
        "astro" | "html" | "svelte" => (PinaraIcon::FileCode, COLOR_HTML),
        "c" => (PinaraIcon::FileC, COLOR_C),
        "csharp" => (PinaraIcon::FileCsharp, COLOR_CSHARP),
        "cpp" => (PinaraIcon::FileCpp, COLOR_C),
        "cmake" => (PinaraIcon::FileCmake, COLOR_CMAKE),
        "css" => (PinaraIcon::FileCode, COLOR_CSS),
        "diff" => (PinaraIcon::FileDiff, COLOR_DIFF),
        "elixir" | "kotlin" => (PinaraIcon::FileCode, COLOR_CSHARP),
        "go" => (PinaraIcon::FileGo, COLOR_GO),
        "graphql" => (PinaraIcon::FileCode, COLOR_GRAPHQL),
        "java" => (PinaraIcon::FileJava, COLOR_JAVA),
        "javascript" => (PinaraIcon::FileJs, COLOR_JS),
        "json" => (PinaraIcon::FileJson, COLOR_JSON),
        "ld" => (PinaraIcon::FileLinker, COLOR_LINKER),
        "lua" => (PinaraIcon::Moon, COLOR_C),
        "make" | "bash" => (PinaraIcon::FileShell, COLOR_SHELL),
        "markdown" => (PinaraIcon::FileMarkdown, COLOR_DOC),
        "php" => (PinaraIcon::FileCode, COLOR_PHP),
        "proto" => (PinaraIcon::Layers, COLOR_HEADER),
        "python" => (PinaraIcon::FilePy, COLOR_PY),
        "ruby" => (PinaraIcon::FileRuby, COLOR_RUBY),
        "rust" => (PinaraIcon::FileRs, COLOR_RUST),
        "scala" => (PinaraIcon::FileCode, COLOR_RUBY),
        "sql" => (PinaraIcon::FileSql, COLOR_HEADER),
        "swift" => (PinaraIcon::FileCode, COLOR_ASM),
        "toml" => (PinaraIcon::FileConfig, COLOR_TOML),
        "tsx" => (PinaraIcon::FileTs, COLOR_HEADER),
        "typescript" => (PinaraIcon::FileTs, COLOR_TS),
        "yaml" => (PinaraIcon::FileConfig, COLOR_YAML),
        "zig" => (PinaraIcon::FileCode, COLOR_JSON),
        _ => (PinaraIcon::FileCode, COLOR_CODE),
    }
}

/// 根据语法高亮语言 ID 返回紧凑 17×17 着色图标（用于状态栏语言上拉列表）。
pub fn language_type_icon(language_id: &str, cx: &App) -> AnyElement {
    let is_dark = cx.theme().is_dark();
    let (icon, colors) = language_type_spec(language_id);
    compact_icon_slot(icon.sized(15.5).text_color(pair_color(colors, is_dark)))
}

/// 语义标签色调（统一采用半透明浅色背景 + 同色系清晰文字 + 柔和圆角胶囊）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagTone {
    Primary,
    Secondary,
    Success,
    Warning,
    Danger,
    Info,
}

/// 标签尺寸档位（随全局 `window.rem_size()` 等比缩放）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagSize {
    XSmall,
    Small,
    Medium,
}

/// 纯函数解析标签在明/暗模式下的 `(背景色, 描边色, 文字色)`：
/// 统一采用低不透明度半透明浅色底，告别实心深色方块。
#[allow(clippy::too_many_arguments)]
pub fn resolve_tag_palette(
    tone: TagTone,
    is_dark: bool,
    foreground: Hsla,
    muted_foreground: Hsla,
    link: Hsla,
    info: Hsla,
    success: Hsla,
    warning: Hsla,
    danger: Hsla,
) -> (Hsla, Hsla, Hsla) {
    let (tint, text) = match tone {
        TagTone::Secondary => (muted_foreground, muted_foreground),
        TagTone::Primary | TagTone::Info => (if is_dark { link } else { info }, link),
        TagTone::Success => (success, success),
        TagTone::Warning => (warning, warning),
        TagTone::Danger => (danger, danger),
    };
    badge_colors(tint, text, foreground, is_dark)
}

fn badge_colors(tint: Hsla, text: Hsla, foreground: Hsla, is_dark: bool) -> (Hsla, Hsla, Hsla) {
    (
        tint.opacity(if is_dark { 0.12 } else { 0.075 }),
        tint.opacity(if is_dark { 0.19 } else { 0.14 }),
        foreground.blend(text.opacity(if is_dark { 0.60 } else { 0.50 })),
    )
}

/// 根据当前 `Theme` 解析标签配色。
pub fn resolve_tag_colors(tone: TagTone, theme: &Theme) -> (Hsla, Hsla, Hsla) {
    resolve_tag_palette(
        tone,
        theme.is_dark(),
        theme.foreground,
        theme.muted_foreground,
        theme.link,
        theme.info,
        theme.success,
        theme.warning,
        theme.danger,
    )
}

/// 工作台统一圆润半透明状态标签（替代 `gpui-kit` 默认实心直角 `Tag`）。
#[derive(IntoElement)]
pub struct Tag {
    tone: TagTone,
    size: TagSize,
    style: StyleRefinement,
    children: Vec<AnyElement>,
}

impl Tag {
    pub fn new(tone: TagTone) -> Self {
        Self {
            tone,
            size: TagSize::Medium,
            style: StyleRefinement::default(),
            children: Vec::new(),
        }
    }

    pub fn secondary() -> Self {
        Self::new(TagTone::Secondary)
    }

    pub fn success() -> Self {
        Self::new(TagTone::Success)
    }

    pub fn warning() -> Self {
        Self::new(TagTone::Warning)
    }

    pub fn danger() -> Self {
        Self::new(TagTone::Danger)
    }

    pub fn info() -> Self {
        Self::new(TagTone::Info)
    }

    pub fn xsmall(mut self) -> Self {
        self.size = TagSize::XSmall;
        self
    }

    pub fn small(mut self) -> Self {
        self.size = TagSize::Small;
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }
}

impl Styled for Tag {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for Tag {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let (bg, border, fg) = resolve_tag_colors(self.tone, cx.theme());
        let (height, pad_x, font_size): (Rems, Rems, Rems) = match self.size {
            TagSize::XSmall => (rems(18. / 16.), rems(7.5 / 16.), rems(10.5 / 16.)),
            TagSize::Small => (rems(20. / 16.), rems(9. / 16.), rems(11.5 / 16.)),
            TagSize::Medium => (rems(22. / 16.), rems(10. / 16.), rems(12. / 16.)),
        };
        let mut el = h_flex()
            .h(height)
            .px(pad_x)
            .gap_1()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .rounded_full()
            .bg(bg)
            .border_1()
            .border_color(border)
            .text_size(font_size)
            .line_height(rems(1.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg);
        el.style().refine(&self.style);
        el.children(self.children)
    }
}

/// 紧凑数字/状态微胶囊（用于底部面板标签计数等轻量信息展示）。
pub fn micro_badge(text: impl Into<SharedString>, color: Hsla, theme: &Theme) -> AnyElement {
    let (bg, border, fg) = badge_colors(color, color, theme.foreground, theme.is_dark());
    div()
        .h(px(17.))
        .min_w(px(17.))
        .px(px(6.))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .text_size(px(10.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(text.into())
        .into_any_element()
}

/// 带状态圆点的紧凑状态胶囊。
pub fn status_pill(label: impl Into<SharedString>, dot_color: Hsla, theme: &Theme) -> AnyElement {
    let (bg, border, fg) = badge_colors(dot_color, dot_color, theme.foreground, theme.is_dark());
    h_flex()
        .h(px(20.))
        .px(px(8.5))
        .gap_1p5()
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .items_center()
        .flex_shrink_0()
        .child(div().size(px(6.)).rounded_full().bg(dot_color))
        .child(
            div()
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .child(label.into()),
        )
        .into_any_element()
}

/// 工具栏/状态栏分组之间的竖向分隔线。
pub fn vdivider(cx: &App) -> AnyElement {
    div()
        .w(px(1.))
        .h(px(14.))
        .mx_1()
        .flex_shrink_0()
        .bg(cx.theme().border)
        .into_any_element()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BannerTone {
    Info,
    Success,
    Warning,
    Danger,
}

/// Build only the active banner's buttons in their own frame on the Windows debug UI stack.
#[inline(never)]
pub fn banner_actions(build: impl FnOnce(Div) -> Div) -> AnyElement {
    build(h_flex().gap_1().flex_wrap()).into_any_element()
}

/// 右下角通知弹窗：左侧色条 + 着色图标 + 文案，下方右对齐操作区。
pub fn banner(
    tone: BannerTone,
    icon: impl Into<Icon>,
    message: impl Into<SharedString>,
    actions: impl IntoElement,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let tone_color = match tone {
        BannerTone::Info => theme.primary,
        BannerTone::Success => theme.success,
        BannerTone::Warning => theme.warning,
        BannerTone::Danger => theme.danger,
    };
    notice_card(h_flex(), cx)
        .w(px(400.))
        .items_start()
        .gap_2()
        .flex_shrink_0()
        .p_3()
        // 吞掉点击，避免穿透到下层编辑区。
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .w(px(3.))
                .h(px(18.))
                .rounded(px(2.))
                .flex_shrink_0()
                .bg(tone_color),
        )
        .child(
            icon.into()
                .size(px(18.))
                .flex_shrink_0()
                .text_color(tone_color),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .when(!matches!(tone, BannerTone::Success), |col| col.gap_2())
                .child(div().text_xs().child(message.into()))
                .child(
                    h_flex()
                        .w_full()
                        .gap_1()
                        .justify_end()
                        .flex_wrap()
                        .child(actions),
                ),
        )
        .into_any_element()
}

/// 输出页签与文件标签共用选中底色。
pub fn panel_tab(content: impl IntoElement, active: bool, cx: &App) -> AnyElement {
    div()
        .rounded(px(7.))
        .when(active, |d| d.bg(cx.theme().tab_active))
        .child(content)
        .into_any_element()
}

/// 居中展示空状态标题、说明和纵向操作区。
pub fn empty_state(
    title: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    actions: impl IntoElement,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    v_flex()
        .size_full()
        .p_6()
        .gap_2()
        .items_center()
        .justify_center()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .text_center()
                .child(title.into()),
        )
        .child(
            div()
                .max_w(px(280.))
                .text_xs()
                .text_color(theme.muted_foreground)
                .text_center()
                .child(hint.into()),
        )
        .child(v_flex().mt_2().gap_2().items_center().child(actions))
        .into_any_element()
}

/// 使用当前主题背景色的圆角容器，供侧栏、编辑区和底部面板共用。
pub fn card(child: impl IntoElement, cx: &App) -> AnyElement {
    let theme = cx.theme();
    div()
        .size_full()
        .overflow_hidden()
        .rounded(px(10.))
        .bg(theme.background)
        .child(child)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_type_spec_maps_embedded_and_workspace_files_to_distinct_icons() {
        assert_eq!(file_type_spec("main.c").0, PinaraIcon::FileC);
        assert_eq!(file_type_spec("driver.cpp").0, PinaraIcon::FileCpp);
        assert_eq!(file_type_spec("stm32f4xx.h").0, PinaraIcon::FileH);
        assert_eq!(file_type_spec("startup_stm32f407.s").0, PinaraIcon::FileAsm);
        assert_eq!(file_type_spec("stm32f4_min.ld").0, PinaraIcon::FileLinker);
        assert_eq!(file_type_spec("board.ioc").0, PinaraIcon::FileMcu);
        assert_eq!(file_type_spec("CMakeLists.txt").0, PinaraIcon::FileCmake);
        assert_eq!(
            file_type_spec("arm-none-eabi.cmake").0,
            PinaraIcon::FileCmake
        );
        assert_eq!(file_type_spec("CMakePresets.json").0, PinaraIcon::FileJson);
        assert_eq!(file_type_spec("Cargo.toml").0, PinaraIcon::FilePackage);
        assert_eq!(file_type_spec("Cargo.lock").0, PinaraIcon::FileLock);
        assert_eq!(file_type_spec(".gitignore").0, PinaraIcon::FileGit);
        assert_eq!(file_type_spec("README.md").0, PinaraIcon::FileInfo);
        assert_eq!(file_type_spec("firmware.elf").0, PinaraIcon::FileBinary);
        assert_eq!(file_type_spec("Program.cs").0, PinaraIcon::FileCsharp);
        assert_eq!(file_type_spec("index.js").0, PinaraIcon::FileJs);
        assert_eq!(file_type_spec("app.ts").0, PinaraIcon::FileTs);
        assert_eq!(file_type_spec("main.go").0, PinaraIcon::FileGo);
        assert_eq!(file_type_spec("tool.py").0, PinaraIcon::FilePy);
        assert_eq!(file_type_spec("Main.java").0, PinaraIcon::FileJava);
        assert_eq!(file_type_spec("schema.sql").0, PinaraIcon::FileSql);
        assert_eq!(file_type_spec("fix.diff").0, PinaraIcon::FileDiff);
        assert_eq!(file_type_spec("script.rb").0, PinaraIcon::FileRuby);
        assert_eq!(file_type_spec("unknown.xyz").0, PinaraIcon::FilePlain);
    }

    #[test]
    fn language_picker_order_starts_with_plain_text_then_alphabetical_with_icons() {
        let langs = crate::editor::ALL_LANGUAGES;
        assert_eq!(langs[0].id, "plaintext");
        assert_eq!(langs[0].display, "Plain Text");
        for pair in langs[1..].windows(2) {
            assert!(
                pair[0].display.to_ascii_lowercase() <= pair[1].display.to_ascii_lowercase(),
                "expected alphabetical language order after Plain Text, got {} before {}",
                pair[0].display,
                pair[1].display
            );
        }
        assert_eq!(
            crate::editor::find_language_spec("unknown-id").id,
            "plaintext"
        );
        assert_eq!(language_type_spec("plaintext").0, PinaraIcon::FileText);
        assert_eq!(language_type_spec("c").0, PinaraIcon::FileC);
        assert_eq!(language_type_spec("csharp").0, PinaraIcon::FileCsharp);
        assert_eq!(language_type_spec("cpp").0, PinaraIcon::FileCpp);
        assert_eq!(language_type_spec("go").0, PinaraIcon::FileGo);
        assert_eq!(language_type_spec("java").0, PinaraIcon::FileJava);
        assert_eq!(language_type_spec("javascript").0, PinaraIcon::FileJs);
        assert_eq!(language_type_spec("typescript").0, PinaraIcon::FileTs);
        assert_eq!(language_type_spec("json").0, PinaraIcon::FileJson);
        assert_eq!(language_type_spec("rust").0, PinaraIcon::FileRs);
    }

    #[test]
    fn resolved_typography_helpers_preserve_16px_rem_baseline_and_scale_proportionally() {
        let mut cfg = pinara_core::AppSettings::default();
        assert_eq!(
            resolved_ui_font_family(&cfg),
            SharedString::from(DEFAULT_UI_FONT_FAMILY)
        );
        assert_eq!(resolved_ui_font_weight(&cfg), FontWeight(400.0));
        assert_eq!(resolved_ui_rem_size(&cfg), px(16.0));

        cfg.ui_font_family = Some("  Microsoft YaHei UI  ".to_string());
        cfg.ui_font_size = 16;
        cfg.ui_font_weight = 600;
        assert_eq!(
            resolved_ui_font_family(&cfg),
            SharedString::from("Microsoft YaHei UI")
        );
        assert_eq!(resolved_ui_font_weight(&cfg), FontWeight(600.0));
        // At `ui_font_size = 16`, `text_sm()` (`0.875rem`) resolves to exact `16.0px`.
        assert!((f32::from(resolved_ui_rem_size(&cfg)) * 0.875 - 16.0).abs() < 1e-4);

        cfg.ui_font_family = Some(".systemuifont".to_string());
        cfg.ui_font_size = 12;
        cfg.ui_font_weight = 540;
        assert_eq!(
            resolved_ui_font_family(&cfg),
            SharedString::from(DEFAULT_UI_FONT_FAMILY)
        );
        assert_eq!(resolved_ui_font_weight(&cfg), FontWeight(500.0));
        assert!((f32::from(resolved_ui_rem_size(&cfg)) * 0.875 - 12.0).abs() < 1e-4);
    }
}
