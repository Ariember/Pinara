use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    StyleRefinement, Styled as _, Task, Window, div,
};
use pinara_core::{DocumentId, DocumentMeta, i18n};
use pinara_markdown::{MarkdownDocument, MarkdownTheme, MarkdownView};

use super::EditorAdapter;

#[derive(Default)]
pub struct MarkdownPreview {
    body: Option<Entity<PreviewBody>>,
}

struct PreviewBody {
    id: DocumentId,
    version: Option<u64>,
    directory: Option<PathBuf>,
    language: i18n::Language,
    document: Option<MarkdownDocument>,
    parsing: Option<Task<()>>,
}

impl MarkdownPreview {
    pub fn render(
        &mut self,
        editor: &EditorAdapter,
        meta: &DocumentMeta,
        cx: &mut App,
    ) -> AnyElement {
        let directory = meta.path.parent().filter(|_| !meta.is_untitled);
        let language = i18n::language();
        let body = self.body.get_or_insert_with(|| {
            cx.new(|_| PreviewBody {
                id: meta.id,
                version: None,
                directory: directory.map(PathBuf::from),
                language,
                document: None,
                parsing: None,
            })
        });
        let state = body.read(cx);
        if state.version != Some(meta.version)
            || state.directory.as_deref() != directory
            || state.language != language
        {
            body.update(cx, |state, cx| {
                if state.version != Some(meta.version) {
                    state.parse(editor, meta.version, cx);
                }
                state.directory = directory.map(PathBuf::from);
                state.language = language;
                cx.notify();
            });
        }
        body.clone()
            .cached(StyleRefinement::default().size_full())
            .into_any_element()
    }
}

impl PreviewBody {
    fn parse(&mut self, editor: &EditorAdapter, version: u64, cx: &mut Context<Self>) {
        let text = editor.entity().read(cx).text().clone();
        let editing = self.version.replace(version).is_some();
        let executor = cx.background_executor().clone();
        // Replacing the task cancels the previous debounce and ignores its parse result.
        self.parsing = Some(cx.spawn(async move |this, cx| {
            if editing {
                executor.timer(Duration::from_millis(75)).await;
            }
            let parse = executor.spawn(async move { MarkdownDocument::parse(&text.to_string()) });
            let result = tokio::select! {
                doc = parse => Some(doc),
                _ = executor.timer(Duration::from_secs(10)) => None,
            };
            let _ = this.update(cx, |body, cx| {
                if body.version == Some(version) {
                    body.document = result;
                    body.parsing = None;
                    cx.notify();
                }
            });
        }));
    }
}

impl Render for PreviewBody {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(document) = self.document.as_ref() else {
            return div()
                .when(self.parsing.is_none(), |view| {
                    view.child(pinara_core::tr!("editor.markdown.preview_timeout"))
                })
                .into_any_element();
        };
        let palette = cx.theme();
        let theme = MarkdownTheme::for_dark(palette.is_dark())
            .with_bg(palette.background)
            .with_body_font_family(palette.font_family.clone())
            .with_mono_font_family(palette.mono_font_family.clone());
        MarkdownView::new(("markdown-preview", self.id.0), document, &theme)
            .image_directory(self.directory.as_deref())
            .mermaid_scope(self.id.0)
            .compact_padding(true)
            .into_element()
    }
}
