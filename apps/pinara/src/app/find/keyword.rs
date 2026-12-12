use std::ops::Range;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use gpui_kit::base::input::{
    RangeDecoration, RangeDecorationCollection, RangeDecorationStyle, Rope,
};
use gpui_kit::{App, Context, Subscription, Task};
use pinara_core::{DocumentId, tr};
use pinara_engine::process::CancelToken;
use regex::Regex;

use super::super::PinaraWorkbench;

const MAX_KEYWORD_BYTES: usize = 4_096;
const MAX_MATCHES: usize = 20_000;
const TIMEOUT: Duration = Duration::from_secs(2);

struct Worker {
    cancel: CancelToken,
    _task: Task<()>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Default)]
pub(crate) struct KeywordHighlight {
    keyword: Option<String>,
    document: Option<DocumentId>,
    source: Option<Rope>,
    decorations: Option<RangeDecorationCollection>,
    worker: Option<Worker>,
    observe: Option<Subscription>,
    generation: u64,
}

impl KeywordHighlight {
    fn suspend(&mut self, cx: &mut App) {
        self.generation = self.generation.wrapping_add(1);
        self.worker = None;
        self.source = None;
        if let Some(decorations) = self.decorations.take() {
            decorations.dispose(cx);
        }
    }

    fn release(&mut self, cx: &mut App) {
        self.suspend(cx);
        self.observe = None;
        self.document = None;
    }
}

fn selected_keyword(source: &Rope, selection: Range<usize>) -> Result<Option<String>, ()> {
    if !selection.is_empty() {
        return if selection.len() > MAX_KEYWORD_BYTES {
            Err(())
        } else {
            Ok(Some(source.slice(selection).to_string()))
        };
    }
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\w+").expect("keyword pattern"));
    let offset = selection.start;
    let start =
        source.char_to_byte_idx(source.byte_to_char_idx(offset.saturating_sub(MAX_KEYWORD_BYTES)));
    let end = source
        .char_to_byte_idx(source.byte_to_char_idx((offset + MAX_KEYWORD_BYTES).min(source.len())));
    let text = source.slice(start..end).to_string();
    let Some(word) = WORD
        .find_iter(&text)
        .find(|word| word.start() <= offset - start && offset - start <= word.end())
    else {
        return Ok(None);
    };
    if word.len() > MAX_KEYWORD_BYTES
        || (start > 0 && word.start() == 0)
        || (end < source.len() && word.end() == text.len())
    {
        return Err(());
    }
    Ok(Some(word.as_str().to_owned()))
}

fn keyword_matches(
    source: &Rope,
    keyword: &str,
    cancel: &CancelToken,
) -> Result<(Vec<Range<usize>>, bool), ()> {
    let deadline = Instant::now() + TIMEOUT;
    if cancel.is_cancelled() {
        return Err(());
    }
    let text = source.to_string();
    let mut ranges = Vec::new();
    for (start, _) in text.match_indices(keyword) {
        if cancel.is_cancelled() || Instant::now() >= deadline {
            return Err(());
        }
        if ranges.len() == MAX_MATCHES {
            return Ok((ranges, true));
        }
        ranges.push(start..start + keyword.len());
    }
    if cancel.is_cancelled() || Instant::now() >= deadline {
        return Err(());
    }
    Ok((ranges, false))
}

impl PinaraWorkbench {
    pub(crate) fn toggle_keyword_highlight(&mut self, cx: &mut Context<Self>) {
        if self.editor_bars_are_composing(cx) {
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        let editor = tab.editor.entity().read(cx);
        let keyword = match selected_keyword(editor.text(), editor.selected_range()) {
            Ok(Some(keyword)) => keyword,
            Ok(None) => return,
            Err(()) => {
                self.report_warning(tr!(
                    "panels.editor_bars.keyword_too_long",
                    limit = MAX_KEYWORD_BYTES
                ));
                cx.notify();
                return;
            }
        };
        if self.editor_bars.keyword.keyword.as_ref() == Some(&keyword) {
            self.clear_keyword_highlight(cx);
            return;
        }
        self.editor_bars.keyword.release(cx);
        self.editor_bars.keyword.keyword = Some(keyword);
        self.sync_keyword_highlight(cx);
        cx.notify();
    }

    pub(crate) fn clear_keyword_highlight(&mut self, cx: &mut Context<Self>) {
        if self.editor_bars_are_composing(cx) {
            return;
        }
        self.editor_bars.keyword.release(cx);
        self.editor_bars.keyword.keyword = None;
        cx.notify();
    }

    pub(super) fn sync_keyword_highlight(&mut self, cx: &mut Context<Self>) {
        let Some(keyword) = self.editor_bars.keyword.keyword.clone() else {
            return;
        };
        let Some(tab) = self.active_tab() else {
            self.editor_bars.keyword.release(cx);
            return;
        };
        let document = tab.meta.id;
        let editor = tab.editor.entity().clone();
        if self.editor_bars.keyword.document != Some(document) {
            self.editor_bars.keyword.release(cx);
            self.editor_bars.keyword.document = Some(document);
            self.editor_bars.keyword.observe =
                Some(cx.observe(&editor, |wb, _, cx| wb.sync_keyword_highlight(cx)));
        }
        if self.editor_bars.find_open || self.editor_bars_are_composing(cx) {
            if self.editor_bars.keyword.source.is_some() {
                self.editor_bars.keyword.suspend(cx);
            }
            return;
        }
        let source = editor.read(cx).text().clone();
        if self.editor_bars.keyword.source.as_ref() == Some(&source) {
            return;
        }
        self.editor_bars.keyword.suspend(cx);
        self.editor_bars.keyword.source = Some(source.clone());
        let generation = self.editor_bars.keyword.generation;
        let cancel = CancelToken::new();
        let check = cancel.clone();
        let snapshot = source.clone();
        let computation = cx
            .background_executor()
            .spawn(async move { keyword_matches(&snapshot, &keyword, &check) });
        let task = cx.spawn(async move |this, cx| {
            let result = computation.await;
            let _ = this.update(cx, |wb, cx| {
                if wb.editor_bars.keyword.generation != generation
                    || wb.tab_strip.active_id() != Some(document)
                    || wb.editor_bars.find_open
                    || wb.editor_bars_are_composing(cx)
                    || editor.read(cx).text() != &source
                {
                    return;
                }
                match result {
                    Ok((ranges, truncated)) => {
                        let decorations = editor.update(cx, |state, cx| {
                            state.create_range_decorations_collection(
                                ranges
                                    .into_iter()
                                    .map(|range| {
                                        RangeDecoration::new(range)
                                            .with_style(RangeDecorationStyle::Fill)
                                    })
                                    .collect(),
                                cx,
                            )
                        });
                        wb.editor_bars.keyword.decorations = Some(decorations);
                        if truncated {
                            wb.report_warning(tr!(
                                "panels.editor_bars.keyword_limited",
                                limit = MAX_MATCHES
                            ));
                        }
                    }
                    Err(()) => wb.report_warning(tr!("panels.editor_bars.keyword_timeout").into()),
                }
                wb.editor_bars.keyword.worker = None;
                cx.notify();
            });
        });
        self.editor_bars.keyword.worker = Some(Worker {
            cancel,
            _task: task,
        });
    }
}

#[cfg(test)]
#[path = "keyword_tests.rs"]
mod tests;
