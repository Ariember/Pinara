use gpui_kit::component::{ThemeConfig, ThemeMode, highlighter::ThemeStyle};
use gpui_kit::{Hsla, SharedString, rgb};
use pinara_core::{settings::ColorScheme, tr};

use ColorScheme::*;

pub const SCHEMES: &[ColorScheme] = &[Pinara, Fjord, Jade, Amber, Iris, Rose, Graphite, Contrast];

pub fn name(scheme: ColorScheme) -> &'static str {
    match scheme {
        Pinara => "Pinara",
        Fjord => tr!("settings.preferences.fjord"),
        Jade => tr!("settings.preferences.jade"),
        Amber => tr!("settings.preferences.amber"),
        Iris => tr!("settings.preferences.iris"),
        Rose => tr!("settings.preferences.rose"),
        Graphite => tr!("settings.preferences.graphite"),
        Contrast => tr!("settings.preferences.contrast"),
    }
}

/// The preview and workbench share these colors, including inactive mode previews.
#[derive(Clone, Copy)]
pub struct Palette {
    pub paper: u32,
    pub panel: u32,
    pub ink: u32,
    pub subtle: u32,
    pub accent: u32,
    pub keyword: u32,
    pub string: u32,
}

pub fn palette(scheme: ColorScheme, dark: bool) -> Palette {
    let [paper, panel, ink, subtle, accent, keyword, string] = match (scheme, dark) {
        (Pinara, false) => [
            0xffffff, 0xebecf0, 0x1f2328, 0x6c707e, 0x3574f0, 0xa13939, 0x067d17,
        ],
        (Pinara, true) => [
            0x1e1f22, 0x141517, 0xdfe1e5, 0x8b8f98, 0x5a9cff, 0xcf8e6d, 0x6aab73,
        ],
        (Fjord, false) => [
            0xf8fbff, 0xe9f2fa, 0x142f46, 0x546f85, 0x0967ab, 0x7741a6, 0x007267,
        ],
        (Fjord, true) => [
            0x101e30, 0x0b1726, 0xdcecff, 0x8daccb, 0x69c5ff, 0xdba6fd, 0x6ee5c8,
        ],
        (Jade, false) => [
            0xf8fcf9, 0xe4f2ed, 0x153e36, 0x54726b, 0x007161, 0x934181, 0x497315,
        ],
        (Jade, true) => [
            0x102622, 0x0b1d19, 0xe2f3ed, 0x92b3a8, 0x65dcb7, 0xf6a9ca, 0xb6e07c,
        ],
        (Amber, false) => [
            0xfffaee, 0xf6ecd8, 0x423426, 0x806745, 0x995200, 0x933758, 0x416936,
        ],
        (Amber, true) => [
            0x292118, 0x211a12, 0xf6ead0, 0xc0a480, 0xffbd63, 0xfa9c96, 0xc8d890,
        ],
        (Iris, false) => [
            0xfbfaff, 0xefecfb, 0x2e264d, 0x6e628c, 0x6444b5, 0xaa365c, 0x12735e,
        ],
        (Iris, true) => [
            0x211e35, 0x18152a, 0xeee8ff, 0xaaa1c6, 0xbea1ff, 0xff99bf, 0x8cd8cb,
        ],
        (Rose, false) => [
            0xfffaf9, 0xf9ebe9, 0x4f2938, 0x805f67, 0xab3662, 0x6948ab, 0x087568,
        ],
        (Rose, true) => [
            0x301d29, 0x24161f, 0xfde7ee, 0xc29baa, 0xff94b9, 0xd6a8ff, 0x80e4c2,
        ],
        (Graphite, false) => [
            0xf9f9fa, 0xe8e9ea, 0x212326, 0x606469, 0x43546a, 0x883e34, 0x396955,
        ],
        (Graphite, true) => [
            0x191b1e, 0x101114, 0xe4e6e9, 0x9ea3ae, 0xb1c9e8, 0xf7b6a1, 0x9cdaba,
        ],
        (Contrast, false) => [
            0xffffff, 0xf1f1f1, 0x000000, 0x393939, 0x003aac, 0x890068, 0x005a15,
        ],
        (Contrast, true) => [
            0x000000, 0x101010, 0xffffff, 0xd6d6d6, 0x70eaff, 0xffda52, 0x86ff8b,
        ],
    };
    Palette {
        paper,
        panel,
        ink,
        subtle,
        accent,
        keyword,
        string,
    }
}

fn mix(a: u32, b: u32, percent: u32) -> u32 {
    let channel = |shift: u32| {
        let x = (a >> shift) & 255;
        let y = (b >> shift) & 255;
        ((x * (100 - percent) + y * percent) / 100) << shift
    };
    channel(16) | channel(8) | channel(0)
}

fn hex(color: u32) -> SharedString {
    format!("#{color:06x}").into()
}

// ThemeStyle exposes its portable JSON format, but has private fields.
fn token(color: u32, italic: bool) -> Option<ThemeStyle> {
    let style = serde_json::json!({
        "color": format!("#{color:06x}"),
        "font_style": if italic { "italic" } else { "normal" }
    });
    Some(serde_json::from_value(style).expect("built-in syntax color"))
}

pub(super) fn customize(config: &mut ThemeConfig, scheme: ColorScheme, italic: bool) {
    let dark = config.mode == ThemeMode::Dark;
    let Palette {
        paper,
        panel,
        ink,
        subtle,
        accent,
        keyword,
        string,
    } = palette(scheme, dark);
    config.name = format!("Pinara {scheme:?} {:?}", config.mode).into();
    let style = config.highlight.get_or_insert_default();
    let syntax = &mut style.syntax;
    syntax.comment = token(subtle, italic);
    syntax.comment_doc = syntax.comment;
    let c = &mut config.colors;
    // Keep the solid accent for focus rings, switches and progress. Compact
    // actions and dropdowns use tinted surfaces with contrasting text.
    let tint = |light, deep| Some(hex(mix(paper, accent, if dark { deep } else { light })));
    c.button_primary = tint(10, 16);
    c.button_primary_hover = tint(15, 22);
    c.button_primary_active = tint(20, 28);
    c.button_primary_foreground = Some(hex(mix(ink, accent, if dark { 60 } else { 48 })));
    c.button = Some(hex(mix(paper, ink, if dark { 5 } else { 0 })));
    c.button_hover = tint(5, 10);
    c.button_active = tint(9, 16);
    c.accent = tint(6, 12);
    c.secondary_active = c.button_active.clone();
    if scheme == Pinara {
        return;
    }
    let raised = mix(paper, ink, 9);
    let edge = if scheme == Contrast {
        subtle
    } else {
        mix(paper, ink, 18)
    };
    let selected = mix(paper, accent, if dark { 23 } else { 15 });
    for field in [
        &mut c.background,
        &mut c.accordion,
        &mut c.popover,
        &mut c.list,
        &mut c.table,
        &mut c.tab_bar,
    ] {
        *field = Some(hex(paper));
    }
    for field in [
        &mut c.group_box,
        &mut c.title_bar,
        &mut c.status_bar,
        &mut c.sidebar,
        &mut c.muted,
        &mut c.list_head,
        &mut c.list_even,
        &mut c.table_head,
        &mut c.table_even,
        &mut c.tab_bar_segmented,
    ] {
        *field = Some(hex(panel));
    }
    for field in [
        &mut c.foreground,
        &mut c.group_box_foreground,
        &mut c.accent_foreground,
        &mut c.sidebar_foreground,
        &mut c.sidebar_accent_foreground,
        &mut c.tab_active_foreground,
        &mut c.popover_foreground,
        &mut c.secondary_foreground,
        &mut c.table_head_foreground,
    ] {
        *field = Some(hex(ink));
    }
    for field in [
        &mut c.border,
        &mut c.input,
        &mut c.sidebar_border,
        &mut c.table_row_border,
    ] {
        *field = Some(hex(edge));
    }
    for field in [
        &mut c.muted_foreground,
        &mut c.tab_foreground,
        &mut c.scrollbar_thumb_hover,
    ] {
        *field = Some(hex(subtle));
    }
    for field in [
        &mut c.primary,
        &mut c.sidebar_primary,
        &mut c.ring,
        &mut c.caret,
        &mut c.link,
        &mut c.drag_border,
        &mut c.progress_bar,
        &mut c.list_highlight_foreground,
    ] {
        *field = Some(hex(accent));
    }
    for field in [
        &mut c.secondary,
        &mut c.list_hover,
        &mut c.sidebar_accent,
        &mut c.table_hover,
    ] {
        *field = Some(hex(raised));
    }
    for field in [
        &mut c.tab_active,
        &mut c.list_active,
        &mut c.table_active,
        &mut c.secondary_hover,
    ] {
        *field = Some(hex(selected));
    }
    c.primary_foreground = Some(hex(paper));
    c.sidebar_primary_foreground = Some(hex(paper));
    c.primary_hover = Some(hex(mix(accent, ink, 12)));
    c.primary_active = Some(hex(mix(accent, ink, 24)));
    c.link_hover = c.primary_hover.clone();
    c.link_active = c.primary_active.clone();
    c.selection = Some(format!("#{accent:06x}55").into());
    c.scrollbar_thumb = Some(format!("#{subtle:06x}88").into());
    let color = |v| Some(Hsla::from(rgb(v)));
    style.editor_background = color(paper);
    style.editor_foreground = color(ink);
    style.editor_active_line = color(mix(paper, accent, 8));
    style.editor_line_number = color(subtle);
    style.editor_active_line_number = color(accent);
    style.editor_invisible = color(mix(paper, subtle, 64));
    syntax.variable = token(ink, false);
    syntax.operator = syntax.variable;
    syntax.embedded = syntax.variable;
    syntax.keyword = token(keyword, false);
    syntax.boolean = syntax.keyword;
    syntax.preproc = syntax.keyword;
    syntax.function = token(accent, false);
    syntax.constructor = syntax.function;
    syntax.number = syntax.function;
    syntax.string = token(string, false);
    syntax.type_ = syntax.string;
    syntax.constant = syntax.keyword;
    syntax.property = syntax.function;
    syntax.punctuation = token(subtle, false);
    syntax.punctuation_bracket = syntax.variable;
    syntax.punctuation_delimiter = syntax.punctuation;
}
