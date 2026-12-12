use std::path::PathBuf;
use std::rc::Rc;
use std::str::FromStr;

use gpui_kit::base::input::{
    CompletionProvider, DefinitionProvider, HoverProvider, Rope, RopeExt, ShowDocumentHandler,
};
use gpui_kit::{App, Result as GpuiResult, Task, Window};
use pinara_core::{
    DocumentId, LspCompletionItem, LspCompletionTextEdit, LspCompletionTriggerKind, LspPosition,
    LspPositionEncoding, LspRange, LspTextEdit, file_uri_to_path, line_byte_offset_to_lsp_col,
    line_lsp_col_to_char_index, strip_line_terminator,
};
use pinara_engine::lsp::{LspFeatureOutcome, LspServiceHandle};
use tokio::runtime::Handle;

/// Target emitted when the user triggers Go to Definition (`F12` or `Ctrl+Click`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspDefinitionNavTarget {
    pub uri: String,
    pub path: Option<PathBuf>,
    pub lsp_position: LspPosition,
    pub encoding: LspPositionEncoding,
}

pub type DefinitionNavigateCallback = Rc<dyn Fn(LspDefinitionNavTarget, &mut Window, &mut App)>;

/// Bridges a single open `EditorState` tab to Pinara's background `LspService` actor
/// without ever executing blocking I/O on the GPUI UI thread.
///
/// Crucial coordinate invariant:
/// - `gpui-base 0.13.0` interprets `lsp_types::Position.character` as 0-based Unicode `char` index
///   (`RopeExt::position_to_offset`);
/// - Real LSP servers (e.g. `clangd`) negotiate UTF-16, UTF-8, or UTF-32;
/// - This bridge translates EVERY outgoing position and EVERY incoming range (`TextEdit`,
///   `Hover::range`, `LocationLink::origin_selection_range`) against the same Rope snapshot
///   using the negotiated `LspPositionEncoding`.
#[derive(Clone)]
pub struct EditorLspBridge {
    doc_id: DocumentId,
    service: LspServiceHandle,
    runtime: Handle,
}

impl EditorLspBridge {
    pub fn new(doc_id: DocumentId, service: LspServiceHandle, runtime: Handle) -> Self {
        Self {
            doc_id,
            service,
            runtime,
        }
    }

    pub fn make_show_document_handler(
        &self,
        on_navigate: DefinitionNavigateCallback,
    ) -> ShowDocumentHandler {
        let service = self.service.clone();
        Rc::new(move |params: &lsp_types::ShowDocumentParams, window, cx| {
            let uri_str = params.uri.as_str().to_string();
            let path = file_uri_to_path(&uri_str);
            let lsp_position = params
                .selection
                .map(|r| LspPosition::new(r.start.line, r.start.character))
                .unwrap_or_else(|| LspPosition::new(0, 0));
            let encoding = service.snapshot().position_encoding;
            on_navigate(
                LspDefinitionNavTarget {
                    uri: uri_str,
                    path,
                    lsp_position,
                    encoding,
                },
                window,
                cx,
            );
            true
        })
    }

    /// Asynchronously queries `clangd` completions at `offset` for inline ghost-text prediction
    /// without opening a popup menu or blocking the GPUI UI thread.
    pub(crate) fn fetch_inline_candidates(
        &self,
        text: &Rope,
        offset: usize,
        cx: &mut App,
    ) -> Option<Task<Vec<lsp_types::CompletionItem>>> {
        let snap = self.service.snapshot();
        if !snap.status.is_active() || !snap.features.completion_supported {
            return None;
        }

        let text = text.clone();
        let position = lsp_position_at(&text, offset, snap.position_encoding);

        let doc_id = self.doc_id;
        let service = self.service.clone();
        let runtime = self.runtime.clone();

        // Spawn on GPUI foreground executor so synchronous `InputEditsEvent` observers
        // flush `ApplyByteEdits` onto `LspService` FIFO queue before `DispatchFeature`.
        Some(cx.spawn(async move |_cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            runtime.spawn(async move {
                let res = service
                    .request_completion(
                        doc_id,
                        position,
                        LspCompletionTriggerKind::Invoked,
                        None,
                        None,
                        None,
                    )
                    .await;
                let _ = tx.send(res);
            });

            match rx.await {
                Ok(Ok(LspFeatureOutcome::Fresh {
                    value: list,
                    encoding: resp_encoding,
                    ..
                })) => list
                    .items
                    .into_iter()
                    .map(|item| to_gpui_completion_item(item, &text, resp_encoding))
                    .collect(),
                _ => Vec::new(),
            }
        }))
    }
}

impl CompletionProvider for EditorLspBridge {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        trigger: lsp_types::CompletionContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<GpuiResult<lsp_types::CompletionResponse>> {
        let snap = self.service.snapshot();
        if !snap.status.is_active() || !snap.features.completion_supported {
            return Task::ready(Ok(lsp_types::CompletionResponse::Array(Vec::new())));
        }

        let text = text.clone();
        let position = lsp_position_at(&text, offset, snap.position_encoding);

        let trigger_chars =
            effective_trigger_characters(&snap.features.completion_trigger_characters);
        let (trigger_kind, trigger_char) = if trigger.trigger_kind
            == lsp_types::CompletionTriggerKind::TRIGGER_CHARACTER
            && let Some(raw_ch) = trigger.trigger_character.as_deref()
            && trigger_chars.iter().any(|tc| tc == raw_ch)
        {
            (
                LspCompletionTriggerKind::TriggerCharacter,
                Some(raw_ch.to_string()),
            )
        } else if trigger.trigger_kind
            == lsp_types::CompletionTriggerKind::TRIGGER_FOR_INCOMPLETE_COMPLETIONS
        {
            (
                LspCompletionTriggerKind::TriggerForIncompleteCompletions,
                None,
            )
        } else {
            (LspCompletionTriggerKind::Invoked, None)
        };

        let doc_id = self.doc_id;
        let service = self.service.clone();
        let runtime = self.runtime.clone();

        // Spawn on GPUI foreground executor first so synchronous `InputEditsEvent` observers
        // flush `ApplyByteEdits` onto `LspService`'s FIFO command queue BEFORE `DispatchFeature`
        // is enqueued on Tokio.
        cx.spawn(async move |_cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            runtime.spawn(async move {
                let res = service
                    .request_completion(doc_id, position, trigger_kind, trigger_char, None, None)
                    .await;
                let _ = tx.send(res);
            });

            match rx.await {
                Ok(Ok(LspFeatureOutcome::Fresh {
                    value: list,
                    encoding: resp_encoding,
                    ..
                })) => {
                    let items: Vec<lsp_types::CompletionItem> = list
                        .items
                        .into_iter()
                        .map(|item| to_gpui_completion_item(item, &text, resp_encoding))
                        .collect();
                    Ok(lsp_types::CompletionResponse::List(
                        lsp_types::CompletionList {
                            is_incomplete: list.is_incomplete,
                            items,
                        },
                    ))
                }
                Ok(Ok(LspFeatureOutcome::Stale(_) | LspFeatureOutcome::Unavailable)) => {
                    Ok(lsp_types::CompletionResponse::Array(Vec::new()))
                }
                Ok(Err(_)) | Err(_) => Ok(lsp_types::CompletionResponse::Array(Vec::new())),
            }
        })
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        if new_text.is_empty() {
            return false;
        }
        let snap = self.service.snapshot();
        if !snap.status.is_active() || !snap.features.completion_supported {
            return false;
        }
        let trigger_chars =
            effective_trigger_characters(&snap.features.completion_trigger_characters);
        trigger_chars.iter().any(|tc| tc == new_text)
    }
}

impl HoverProvider for EditorLspBridge {
    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<GpuiResult<Option<lsp_types::Hover>>> {
        let snap = self.service.snapshot();
        if !snap.status.is_active() || !snap.features.hover_supported {
            return Task::ready(Ok(None));
        }

        let text = text.clone();
        let position = lsp_position_at(&text, offset, snap.position_encoding);

        let doc_id = self.doc_id;
        let service = self.service.clone();
        let runtime = self.runtime.clone();

        cx.spawn(async move |_cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            runtime.spawn(async move {
                let res = service.request_hover(doc_id, position, None, None).await;
                let _ = tx.send(res);
            });

            match rx.await {
                Ok(Ok(LspFeatureOutcome::Fresh {
                    value: Some(hover),
                    encoding: resp_encoding,
                    ..
                })) => {
                    let range = hover
                        .range
                        .map(|r| lsp_range_to_gpui_char_range(&text, r, resp_encoding));
                    Ok(Some(lsp_types::Hover {
                        contents: lsp_types::HoverContents::Markup(lsp_types::MarkupContent {
                            kind: lsp_types::MarkupKind::Markdown,
                            value: hover.contents_markdown,
                        }),
                        range,
                    }))
                }
                _ => Ok(None),
            }
        })
    }
}

impl DefinitionProvider for EditorLspBridge {
    fn definitions(
        &self,
        text: &Rope,
        offset: usize,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<GpuiResult<Vec<lsp_types::LocationLink>>> {
        let snap = self.service.snapshot();
        if !snap.status.is_active() || !snap.features.definition_supported {
            return Task::ready(Ok(Vec::new()));
        }

        let text = text.clone();
        let position = lsp_position_at(&text, offset, snap.position_encoding);

        let doc_id = self.doc_id;
        let service = self.service.clone();
        let runtime = self.runtime.clone();

        cx.spawn(async move |_cx| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            runtime.spawn(async move {
                let res = service
                    .request_definition(doc_id, position, None, None)
                    .await;
                let _ = tx.send(res);
            });

            match rx.await {
                Ok(Ok(LspFeatureOutcome::Fresh {
                    value: links,
                    encoding: resp_encoding,
                    ..
                })) => {
                    let out = links
                        .into_iter()
                        .filter_map(|link| {
                            let target_uri = lsp_types::Uri::from_str(&link.target_uri).ok()?;
                            // `origin_selection_range` is painted on the CURRENT editor buffer
                            // by `gpui-base`, which expects 0-based Unicode `char` columns.
                            let origin_selection_range = link
                                .origin_selection_range
                                .map(|r| lsp_range_to_gpui_char_range(&text, r, resp_encoding));
                            // `target_selection_range` / `target_range` are consumed by our
                            // `ShowDocumentHandler`, which converts them using the TARGET file's
                            // text and negotiated `LspPositionEncoding`.
                            let target_range = raw_lsp_range_to_lsp_types(link.target_range);
                            let target_selection_range =
                                raw_lsp_range_to_lsp_types(link.target_selection_range);
                            Some(lsp_types::LocationLink {
                                origin_selection_range,
                                target_uri,
                                target_range,
                                target_selection_range,
                            })
                        })
                        .collect();
                    Ok(out)
                }
                _ => Ok(Vec::new()),
            }
        })
    }
}

fn effective_trigger_characters(negotiated: &[String]) -> Vec<String> {
    if !negotiated.is_empty() {
        return negotiated.to_vec();
    }
    vec![
        ".".to_string(),
        ">".to_string(),
        ":".to_string(),
        "/".to_string(),
    ]
}

fn lsp_position_at(text: &Rope, offset: usize, encoding: LspPositionEncoding) -> LspPosition {
    let point = text.offset_to_point(offset);
    let line = text.slice_line(point.row);
    // Editor text is LF-normalized. For unnormalized snapshots, preserve LineIndex's
    // treatment of trailing CRs and offsets inside a CRLF pair.
    let character = if line.get_byte(line.len().saturating_sub(1)) == Some(b'\r') {
        line_byte_offset_to_lsp_col(
            strip_line_terminator(&line.to_string()),
            point.column,
            encoding,
        )
    } else {
        (match encoding {
            LspPositionEncoding::Utf8 => point.column,
            LspPositionEncoding::Utf16 => line.byte_to_utf16_idx(point.column),
            LspPositionEncoding::Utf32 => line.byte_to_char_idx(point.column),
        }) as u32
    };
    LspPosition::new(point.row as u32, character)
}

fn gpui_position(
    text: &Rope,
    pos: LspPosition,
    encoding: LspPositionEncoding,
) -> lsp_types::Position {
    let last = text.lines_len() - 1;
    let row = (pos.line as usize).min(last);
    let line = text.slice_line(row);
    let col = pos.character as usize;
    let ends_cr = line.get_byte(line.len().saturating_sub(1)) == Some(b'\r');
    let character = if pos.line as usize > last {
        line.len_chars() - usize::from(ends_cr)
    } else if ends_cr {
        line_lsp_col_to_char_index(
            strip_line_terminator(&line.to_string()),
            pos.character,
            encoding,
        )
    } else {
        match encoding {
            LspPositionEncoding::Utf8 => line.byte_to_char_idx(col.min(line.len())),
            LspPositionEncoding::Utf16 => {
                let byte = line.utf16_to_byte_idx(col.min(line.len_utf16()));
                line.byte_to_char_idx(byte)
            }
            LspPositionEncoding::Utf32 => col.min(line.len_chars()),
        }
    };
    lsp_types::Position::new(row as u32, character as u32)
}

fn lsp_range_to_gpui_char_range(
    text: &Rope,
    range: LspRange,
    encoding: LspPositionEncoding,
) -> lsp_types::Range {
    let start = gpui_position(text, range.start, encoding);
    let end = gpui_position(text, range.end, encoding);
    lsp_types::Range::new(start.min(end), start.max(end))
}

fn raw_lsp_range_to_lsp_types(range: LspRange) -> lsp_types::Range {
    lsp_types::Range::new(
        lsp_types::Position::new(range.start.line, range.start.character),
        lsp_types::Position::new(range.end.line, range.end.character),
    )
}

fn to_gpui_completion_item(
    item: LspCompletionItem,
    text: &Rope,
    encoding: LspPositionEncoding,
) -> lsp_types::CompletionItem {
    let text_edit = item.text_edit.map(|te| match te {
        LspCompletionTextEdit::Edit(LspTextEdit { range, new_text }) => {
            lsp_types::CompletionTextEdit::Edit(lsp_types::TextEdit {
                range: lsp_range_to_gpui_char_range(text, range, encoding),
                new_text,
            })
        }
        LspCompletionTextEdit::InsertAndReplace {
            new_text,
            insert,
            replace,
        } => lsp_types::CompletionTextEdit::InsertAndReplace(lsp_types::InsertReplaceEdit {
            new_text,
            insert: lsp_range_to_gpui_char_range(text, insert, encoding),
            replace: lsp_range_to_gpui_char_range(text, replace, encoding),
        }),
    });

    let additional_text_edits = if item.additional_text_edits.is_empty() {
        None
    } else {
        Some(
            item.additional_text_edits
                .into_iter()
                .map(|e| lsp_types::TextEdit {
                    range: lsp_range_to_gpui_char_range(text, e.range, encoding),
                    new_text: e.new_text,
                })
                .collect(),
        )
    };

    let kind = item.kind.map(lsp_types::CompletionItemKind::from_lsp_u32);
    let documentation = item.documentation.map(|md| {
        lsp_types::Documentation::MarkupContent(lsp_types::MarkupContent {
            kind: lsp_types::MarkupKind::Markdown,
            value: md,
        })
    });

    #[allow(deprecated)]
    lsp_types::CompletionItem {
        label: item.label,
        kind,
        detail: item.detail,
        documentation,
        deprecated: Some(item.deprecated),
        preselect: Some(item.preselect),
        sort_text: item.sort_text,
        filter_text: item.filter_text,
        insert_text: item.insert_text,
        insert_text_format: Some(lsp_types::InsertTextFormat::PLAIN_TEXT),
        text_edit,
        additional_text_edits,
        ..Default::default()
    }
}

trait CompletionItemKindExt {
    fn from_lsp_u32(v: u32) -> Self;
}

impl CompletionItemKindExt for lsp_types::CompletionItemKind {
    fn from_lsp_u32(v: u32) -> Self {
        match v {
            1 => Self::TEXT,
            2 => Self::METHOD,
            3 => Self::FUNCTION,
            4 => Self::CONSTRUCTOR,
            5 => Self::FIELD,
            6 => Self::VARIABLE,
            7 => Self::CLASS,
            8 => Self::INTERFACE,
            9 => Self::MODULE,
            10 => Self::PROPERTY,
            11 => Self::UNIT,
            12 => Self::VALUE,
            13 => Self::ENUM,
            14 => Self::KEYWORD,
            15 => Self::SNIPPET,
            16 => Self::COLOR,
            17 => Self::FILE,
            18 => Self::REFERENCE,
            19 => Self::FOLDER,
            20 => Self::ENUM_MEMBER,
            21 => Self::CONSTANT,
            22 => Self::STRUCT,
            23 => Self::EVENT,
            24 => Self::OPERATOR,
            25 => Self::TYPE_PARAMETER,
            _ => Self::TEXT,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinara_core::LineIndex;

    #[test]
    fn rope_positions_match_the_document_index_in_both_directions() {
        let long = format!("first\n{}🙂end\nlast", "中a".repeat(4096));
        for src in ["", "\n", "中😀\r\n\t👩‍💻\n", "a\r\r\nb\r", &long] {
            let text = Rope::from(src);
            let index = LineIndex::new(src);
            for enc in [
                LspPositionEncoding::Utf8,
                LspPositionEncoding::Utf16,
                LspPositionEncoding::Utf32,
            ] {
                for offset in
                    (0..=src.len().min(32)).chain(src.len().saturating_sub(20)..=src.len() + 1)
                {
                    assert_eq!(
                        lsp_position_at(&text, offset, enc),
                        index.byte_offset_to_lsp_position(src, offset, enc)
                    );
                }
                for row in 0..=index.line_count() as u32 {
                    for col in (0..20).chain([8192, 8193, 16_385, u32::MAX]) {
                        let range =
                            LspRange::new(LspPosition::new(row, col), LspPosition::new(0, 1));
                        let (a, b) = index.lsp_range_to_char_range(src, range, enc);
                        assert_eq!(
                            lsp_range_to_gpui_char_range(&text, range, enc),
                            lsp_types::Range::new(
                                lsp_types::Position::new(a.line, a.character),
                                lsp_types::Position::new(b.line, b.character)
                            )
                        );
                    }
                }
            }
        }
    }
}
