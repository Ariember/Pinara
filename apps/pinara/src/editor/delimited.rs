//! Read-only preview of the editor buffer with links to source lines.
mod parser;
mod view;

use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use gpui_kit::base::input::InputEditsEvent;
use gpui_kit::component::input::{EditorState, Position};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement as _, Subscription, Task,
    UniformListScrollHandle, WeakEntity, Window,
};
use pinara_core::{DocumentId, DocumentMeta};

use super::EditorAdapter;
use crate::app::PinaraWorkbench;
use parser::Table;

pub(crate) fn supports(path: &Path) -> bool {
    delimiter(path).is_some()
}

fn delimiter(path: &Path) -> Option<char> {
    let extension = path.extension()?.to_str()?;
    if extension.eq_ignore_ascii_case("csv") {
        Some(',')
    } else if extension.eq_ignore_ascii_case("tsv") {
        Some('\t')
    } else {
        None
    }
}

#[derive(Default)]
pub(crate) struct TablePreview {
    body: Option<Entity<PreviewBody>>,
}

struct Parsing {
    cancelled: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for Parsing {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

struct PreviewBody {
    key: (DocumentId, u64, char),
    editor: Entity<EditorState>,
    workbench: WeakEntity<PinaraWorkbench>,
    generation: u64,
    table: Option<Arc<Table>>,
    parsing: Option<Parsing>,
    scroll: UniformListScrollHandle,
    _edits: Subscription,
    _observe: Subscription,
}

impl TablePreview {
    pub(crate) fn render(
        &mut self,
        editor: &EditorAdapter,
        meta: &DocumentMeta,
        cx: &mut Context<PinaraWorkbench>,
    ) -> AnyElement {
        let Some(delimiter) = delimiter(&meta.path) else {
            self.body = None;
            return gpui_kit::div().into_any_element();
        };
        let key = (meta.id, meta.version, delimiter);
        if self
            .body
            .as_ref()
            .is_some_and(|body| body.read(cx).editor != *editor.entity())
        {
            self.body = None;
        }
        let body = self.body.get_or_insert_with(|| {
            let editor = editor.entity().clone();
            let workbench = cx.weak_entity();
            cx.new(|cx| PreviewBody::new(editor, workbench, key, cx))
        });
        if body.read(cx).key != key {
            body.update(cx, |body, cx| {
                body.key = key;
                body.invalidate(cx);
            });
        }
        body.clone().into_any_element()
    }
}

impl PreviewBody {
    fn new(
        editor: Entity<EditorState>,
        workbench: WeakEntity<PinaraWorkbench>,
        key: (DocumentId, u64, char),
        cx: &mut Context<Self>,
    ) -> Self {
        let edits = cx.subscribe(&editor, |body, _, _: &InputEditsEvent, cx| {
            body.invalidate(cx);
        });
        let observe = cx.observe(&editor, |body, editor, cx| {
            if body.table.is_none() && body.parsing.is_none() && !editor.read(cx).is_composing() {
                cx.notify();
            }
        });
        Self {
            key,
            editor,
            workbench,
            generation: 0,
            table: None,
            parsing: None,
            scroll: UniformListScrollHandle::new(),
            _edits: edits,
            _observe: observe,
        }
    }

    fn invalidate(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        self.parsing = None;
        self.table = None;
        cx.notify();
    }

    fn start_parse(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text().clone();
        let generation = self.generation;
        let delimiter = self.key.2;
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        let executor = cx.background_executor().clone();
        let task = cx.spawn(async move |this, cx| {
            executor.timer(Duration::from_millis(120)).await;
            let table = executor
                .spawn(async move {
                    parser::parse(
                        text.chars(),
                        delimiter,
                        &worker_cancelled,
                        Instant::now() + Duration::from_secs(1),
                    )
                })
                .await;
            let _ = this.update(cx, |body, cx| {
                if body.generation == generation {
                    body.table = Some(Arc::new(table));
                    body.parsing = None;
                    cx.notify();
                }
            });
        });
        self.parsing = Some(Parsing {
            cancelled,
            _task: task,
        });
    }

    fn navigate(&self, generation: u64, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.generation != generation || self.editor.read(cx).is_composing() {
            return;
        }
        let Some(row) = self.table.as_ref().and_then(|table| table.rows.get(index)) else {
            return;
        };
        let doc = self.key.0;
        let _ = self.workbench.update(cx, |workbench, cx| {
            if workbench.active_tab_id_live() != Some(doc) {
                workbench.activate_tab(doc, window, cx);
            }
        });
        self.editor.update(cx, |editor, cx| {
            editor.set_cursor_position(Position::new(row.source_line, 0), window, cx);
        });
    }
}

#[cfg(test)]
#[path = "delimited/tests/preview.rs"]
mod tests;
