//! Self-contained Line-Duotone SVG icons embedded directly inside `pinara-markdown`.
//!
//! Because every icon is rendered through `gpui_kit::svg().data(...)`, host
//! applications do NOT need to register any custom `AssetSource` when migrating
//! this crate.

use gpui_kit::{Hsla, IntoElement, Styled as _, px, svg};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MdIcon {
    // Callouts
    Abstract,
    Tip,
    Note,
    Success,
    Question,
    Warning,
    Danger,
    Example,
    Quote,
    // Frontmatter properties
    Aliases,
    Tag,
    PropertyText,
    PropertyList,
    // UI controls
    Copy,
    Check,
    ExternalLink,
    ChevronDown,
    ChevronRight,
    Code,
    Image,
    Diagram,
    ZoomIn,
    ZoomOut,
}

impl MdIcon {
    pub const fn svg_bytes(self) -> &'static [u8] {
        match self {
            // Clipboard / problem statement icon (matches reference "题目" callout)
            Self::Abstract => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="8" y="2.8" width="8" height="3.6" rx="1.2" fill="currentColor" fill-opacity="0.18"/><path d="M8 4.6H6.2A2.2 2.2 0 0 0 4 6.8v12.4a2.2 2.2 0 0 0 2.2 2.2h11.6a2.2 2.2 0 0 0 2.2-2.2V6.8a2.2 2.2 0 0 0-2.2-2.2H16" fill="currentColor" fill-opacity="0.10"/><path d="M8.5 11.2h7M8.5 15h5"/></svg>"#,
            // Flame / key operation icon (matches reference "核心操作" callout)
            Self::Tip => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12.3 2.8c.4 3.4-2.2 5.1-2.8 7.5-.4 1.5.4 2.7 1.3 3.2-.2-1.3.6-2.5 1.7-3.2 2.4 1.6 4.7 4 4.7 7.1a5.2 5.2 0 1 1-10.4 0c0-3.3 2.1-5.8 3.6-8.4.8-1.4 1.5-3.5 1.9-6.2Z" fill="currentColor" fill-opacity="0.14"/></svg>"#,
            // Info circle
            Self::Note => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="8.8" fill="currentColor" fill-opacity="0.12"/><path d="M12 11.2v4.6"/><circle cx="12" cy="8.2" r="0.9" fill="currentColor" stroke="none"/></svg>"#,
            // Check circle
            Self::Success => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="8.8" fill="currentColor" fill-opacity="0.12"/><path d="m8.4 12.2 2.4 2.4 4.8-5.1"/></svg>"#,
            // Question circle
            Self::Question => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="8.8" fill="currentColor" fill-opacity="0.12"/><path d="M9.6 9.5a2.5 2.5 0 0 1 4.8.9c0 1.6-2.4 2-2.4 3.4"/><circle cx="12" cy="16.8" r="0.9" fill="currentColor" stroke="none"/></svg>"#,
            // Alert triangle
            Self::Warning => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M10.4 4.4a1.85 1.85 0 0 1 3.2 0l7.3 12.6a1.85 1.85 0 0 1-1.6 2.75H4.7a1.85 1.85 0 0 1-1.6-2.75L10.4 4.4Z" fill="currentColor" fill-opacity="0.12"/><path d="M12 9.4v4.2"/><circle cx="12" cy="16.4" r="0.9" fill="currentColor" stroke="none"/></svg>"#,
            // Danger / bolt circle
            Self::Danger => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="8.8" fill="currentColor" fill-opacity="0.12"/><path d="m9.2 9.2 5.6 5.6M14.8 9.2l-5.6 5.6"/></svg>"#,
            // Layers / example
            Self::Example => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="m12 4 8.2 4.3L12 12.6 3.8 8.3 12 4Z" fill="currentColor" fill-opacity="0.14"/><path d="m3.8 12.4 8.2 4.3 8.2-4.3"/><path d="m3.8 16.4 8.2 4.3 8.2-4.3"/></svg>"#,
            // Quote marks
            Self::Quote => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M10 11.2H5.8A2.3 2.3 0 0 1 8.1 7h.7V5.2h-.9A4.2 4.2 0 0 0 3.7 9.4v6.2a2.2 2.2 0 0 0 2.2 2.2h2.2a2 2 0 0 0 2-2v-4.6Z" fill="currentColor" fill-opacity="0.14"/><path d="M20.3 11.2h-4.2A2.3 2.3 0 0 1 18.4 7h.7V5.2h-.9A4.2 4.2 0 0 0 14 9.4v6.2a2.2 2.2 0 0 0 2.2 2.2h2.2a2 2 0 0 0 2-2v-4.6Z" fill="currentColor" fill-opacity="0.14"/></svg>"#,
            // Curved forward arrow for `aliases`
            Self::Aliases => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="m15 6 5 5-5 5"/><path d="M4 18v-2.6A4.4 4.4 0 0 1 8.4 11H20"/></svg>"#,
            // Tag icon for `tags`
            Self::Tag => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M11.6 3.8H6.2A2.4 2.4 0 0 0 3.8 6.2v5.4a2.4 2.4 0 0 0 .7 1.7l7.1 7.1a2.3 2.3 0 0 0 3.25 0l5.55-5.55a2.3 2.3 0 0 0 0-3.25l-7.1-7.1a2.4 2.4 0 0 0-1.7-.7Z" fill="currentColor" fill-opacity="0.10"/><circle cx="8.2" cy="8.2" r="1.25" fill="currentColor" stroke="none"/></svg>"#,
            // Generic property text
            Self::PropertyText => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M4.5 7h15M4.5 12h11M4.5 17h13"/></svg>"#,
            // Generic property list
            Self::PropertyList => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><circle cx="5.5" cy="7.5" r="1.1" fill="currentColor" stroke="none"/><circle cx="5.5" cy="12" r="1.1" fill="currentColor" stroke="none"/><circle cx="5.5" cy="16.5" r="1.1" fill="currentColor" stroke="none"/><path d="M9.5 7.5h10M9.5 12h10M9.5 16.5h7"/></svg>"#,
            // Copy
            Self::Copy => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect x="8.5" y="8.5" width="11.5" height="11.5" rx="2.4" fill="currentColor" fill-opacity="0.12"/><path d="M5.5 15.5h-.3A2.2 2.2 0 0 1 3 13.3V5.2A2.2 2.2 0 0 1 5.2 3h8.1a2.2 2.2 0 0 1 2.2 2.2v.3"/></svg>"#,
            // Check
            Self::Check => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><path d="m5 12.6 4.4 4.4L19 7.5"/></svg>"#,
            // External link
            Self::ExternalLink => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M14.5 4.5h5v5M19.5 4.5 11 13"/><path d="M18 14v4a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4"/></svg>"#,
            // Chevron down
            Self::ChevronDown => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="m6.5 9.5 5.5 5.5 5.5-5.5"/></svg>"#,
            // Chevron right
            Self::ChevronRight => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="m9.5 6.5 5.5 5.5-5.5 5.5"/></svg>"#,
            // Code
            Self::Code => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="m8.2 7.5-4.4 4.5 4.4 4.5M15.8 7.5l4.4 4.5-4.4 4.5M13.5 5.2l-3 13.6"/></svg>"#,
            // Image
            Self::Image => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect x="3.5" y="4.5" width="17" height="15" rx="2.4" fill="currentColor" fill-opacity="0.10"/><circle cx="8.8" cy="9.5" r="1.4" fill="currentColor" stroke="none"/><path d="m4.5 17 4.8-4.8a1.4 1.4 0 0 1 2 0l2.6 2.6 2-2a1.4 1.4 0 0 1 2 0L20 15"/></svg>"#,
            // Mermaid / Flowchart diagram
            Self::Diagram => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3.5" width="6.5" height="5" rx="1.4" fill="currentColor" fill-opacity="0.16"/><rect x="14.5" y="3.5" width="6.5" height="5" rx="1.4" fill="currentColor" fill-opacity="0.10"/><rect x="8.8" y="15.5" width="6.5" height="5" rx="1.4" fill="currentColor" fill-opacity="0.16"/><path d="M9.5 6h5M6.25 8.5v2.4a1.6 1.6 0 0 0 1.6 1.6h8.3a1.6 1.6 0 0 0 1.6-1.6V8.5M12 12.5v3"/></svg>"#,
            // Zoom In
            Self::ZoomIn => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="10.8" cy="10.8" r="6.8" fill="currentColor" fill-opacity="0.10"/><path d="m16 16 4.5 4.5M8.2 10.8h5.2M10.8 8.2v5.2"/></svg>"#,
            // Zoom Out
            Self::ZoomOut => br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="10.8" cy="10.8" r="6.8" fill="currentColor" fill-opacity="0.10"/><path d="m16 16 4.5 4.5M8.2 10.8h5.2"/></svg>"#,
        }
    }

    pub fn render(self, size_px: f32, color: Hsla) -> impl IntoElement {
        svg()
            .data(self.svg_bytes())
            .size(px(size_px))
            .flex_shrink_0()
            .text_color(color)
    }
}
