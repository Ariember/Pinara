use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use pinara_core::DocumentId;
use tokio::sync::mpsc;

use super::LspActorCommand;

#[derive(Clone)]
pub(super) struct LspCommandSender {
    pending: Arc<Mutex<VecDeque<LspActorCommand>>>,
    ready: mpsc::UnboundedSender<()>,
}

pub(super) struct LspCommandReceiver {
    pending: Arc<Mutex<VecDeque<LspActorCommand>>>,
    ready: mpsc::UnboundedReceiver<()>,
}

pub(super) fn command_channel() -> (LspCommandSender, LspCommandReceiver) {
    let pending = Arc::new(Mutex::new(VecDeque::new()));
    let (ready_tx, ready_rx) = mpsc::unbounded_channel();
    (
        LspCommandSender {
            pending: Arc::clone(&pending),
            ready: ready_tx,
        },
        LspCommandReceiver {
            pending,
            ready: ready_rx,
        },
    )
}

impl LspCommandSender {
    pub(super) fn send(&self, command: LspActorCommand) -> Result<(), ()> {
        let mut pending = self.pending.lock().expect("lsp command queue mutex");
        if self.ready.is_closed() {
            return Err(());
        }

        // Merge within the trailing run of edits, preserving the order of the latest revisions.
        if let Some(doc_id) = changed_document(&command)
            && let Some(index) = pending
                .iter()
                .enumerate()
                .rev()
                .map_while(|(index, command)| changed_document(command).map(|doc| (index, doc)))
                .find_map(|(index, doc)| (doc == doc_id).then_some(index))
        {
            let mut previous = pending.remove(index).expect("pending edit index");
            merge_change(&mut previous, command);
            pending.push_back(previous);
            return Ok(());
        }

        pending.push_back(command);
        // One wakeup per queue entry, so a burst of merged edits retains one wakeup too.
        self.ready.send(()).map_err(|_| ())
    }
}

impl LspCommandReceiver {
    pub(super) async fn recv(&mut self) -> Option<LspActorCommand> {
        self.ready.recv().await?;
        self.pending
            .lock()
            .expect("lsp command queue mutex")
            .pop_front()
    }
}

impl Drop for LspCommandReceiver {
    fn drop(&mut self) {
        self.ready.close();
        // Release pending oneshot replies even while service handles are still alive.
        self.pending
            .lock()
            .expect("lsp command queue mutex")
            .clear();
    }
}

fn changed_document(command: &LspActorCommand) -> Option<DocumentId> {
    match command {
        LspActorCommand::ApplyByteEdits { doc_id, .. }
        | LspActorCommand::ApplyFullTextChange { doc_id, .. } => Some(*doc_id),
        _ => None,
    }
}

fn merge_change(previous: &mut LspActorCommand, next: LspActorCommand) {
    match next {
        LspActorCommand::ApplyFullTextChange { .. } => *previous = next,
        LspActorCommand::ApplyByteEdits {
            doc_id,
            new_doc_version,
            edits,
            authoritative_snapshot,
        } => {
            if let Some(full_text) = authoritative_snapshot {
                *previous = LspActorCommand::ApplyFullTextChange {
                    doc_id,
                    new_doc_version,
                    full_text,
                };
                return;
            }

            match previous {
                LspActorCommand::ApplyFullTextChange {
                    new_doc_version: version,
                    full_text,
                    ..
                } => {
                    full_text.following.extend(edits);
                    *version = new_doc_version;
                }
                LspActorCommand::ApplyByteEdits {
                    new_doc_version: version,
                    edits: pending_edits,
                    authoritative_snapshot: snapshot,
                    ..
                } => {
                    if let Some(mut full_text) = snapshot.take() {
                        full_text.following.extend(edits);
                        *previous = LspActorCommand::ApplyFullTextChange {
                            doc_id,
                            new_doc_version,
                            full_text,
                        };
                    } else {
                        pending_edits.extend(edits);
                        *version = new_doc_version;
                    }
                }
                _ => unreachable!("only document changes can be merged"),
            }
        }
        _ => unreachable!("only document changes can be merged"),
    }
}

#[cfg(test)]
mod tests {
    use pinara_core::{LspOpenDocument, LspRequestKind, TextByteEdit, TextEncoding};
    use tokio::sync::oneshot;

    use super::*;

    fn open_document(id: u64) -> LspActorCommand {
        LspActorCommand::OpenDocument {
            doc: LspOpenDocument {
                document_id: DocumentId(id),
                path: format!("source-{id}.c").into(),
                encoding: TextEncoding::Utf8 { bom: false },
                document_version: 0,
                text: String::new(),
                language_id_override: None,
            },
        }
    }

    fn full_change(id: u64, version: u64) -> LspActorCommand {
        LspActorCommand::ApplyFullTextChange {
            doc_id: DocumentId(id),
            new_doc_version: version,
            full_text: format!("document {id}, revision {version}").into(),
        }
    }

    #[tokio::test]
    async fn congestion_preserves_all_open_and_close_commands() {
        let (tx, mut rx) = command_channel();
        for id in 0..2048 {
            tx.send(open_document(id)).unwrap();
            tx.send(LspActorCommand::CloseDocument {
                doc_id: DocumentId(id),
            })
            .unwrap();
        }
        drop(tx);

        for id in 0..2048 {
            let Some(LspActorCommand::OpenDocument { doc }) = rx.recv().await else {
                panic!("missing open for {id}");
            };
            assert_eq!(doc.document_id, DocumentId(id));
            assert!(matches!(rx.recv().await,
                Some(LspActorCommand::CloseDocument { doc_id }) if doc_id == DocumentId(id)));
        }
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn five_mib_burst_only_materializes_the_last_snapshot() {
        let (tx, mut rx) = command_channel();
        let text = Arc::new("a".repeat(5 * 1024 * 1024));
        for version in 1..=10 {
            let text = text.clone();
            tx.send(LspActorCommand::ApplyByteEdits {
                doc_id: DocumentId(1),
                new_doc_version: version,
                edits: vec![TextByteEdit {
                    start_byte: 0,
                    old_end_byte: 1,
                    new_text: "b".into(),
                }],
                authoritative_snapshot: Some(super::super::PendingText::new(move || {
                    assert_eq!(version, 10, "materialized a superseded snapshot");
                    text.as_ref().clone()
                })),
            })
            .unwrap();
        }
        let Some(LspActorCommand::ApplyFullTextChange { full_text, .. }) = rx.recv().await else {
            panic!("missing merged snapshot")
        };
        assert_eq!(full_text.resolve(), *text);
    }

    #[tokio::test]
    async fn congestion_keeps_one_latest_snapshot_and_wakeup_per_document() {
        let (tx, mut rx) = command_channel();
        for version in 1..4096 {
            for id in 1..=2 {
                tx.send(LspActorCommand::ApplyByteEdits {
                    doc_id: DocumentId(id),
                    new_doc_version: version,
                    edits: Vec::new(),
                    authoritative_snapshot: Some(format!("文档{id}🚀 第{version}版").into()),
                })
                .unwrap();
            }
        }
        tx.send(full_change(1, 4096)).unwrap();
        assert_eq!(tx.pending.lock().unwrap().len(), 2);
        assert_eq!(rx.ready.len(), 2);
        drop(tx);

        for (id, version, expected) in [
            (2, 4095, "文档2🚀 第4095版"),
            (1, 4096, "document 1, revision 4096"),
        ] {
            let Some(LspActorCommand::ApplyFullTextChange {
                doc_id,
                new_doc_version,
                full_text,
            }) = rx.recv().await
            else {
                panic!("missing latest snapshot for {id}");
            };
            assert_eq!(doc_id, DocumentId(id));
            assert_eq!(new_doc_version, version);
            assert_eq!(full_text.resolve(), expected);
        }
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn delta_only_edits_remain_sequential_until_a_snapshot_arrives() {
        let (tx, mut rx) = command_channel();
        for (version, start_byte, new_text) in [(1, 0, "中"), (2, 3, "🚀")] {
            tx.send(LspActorCommand::ApplyByteEdits {
                doc_id: DocumentId(1),
                new_doc_version: version,
                edits: vec![TextByteEdit {
                    start_byte,
                    old_end_byte: start_byte,
                    new_text: new_text.into(),
                }],
                authoritative_snapshot: None,
            })
            .unwrap();
        }
        let Some(LspActorCommand::ApplyByteEdits {
            new_doc_version,
            edits,
            authoritative_snapshot,
            ..
        }) = rx.recv().await
        else {
            panic!("missing combined byte edits");
        };
        assert_eq!(new_doc_version, 2);
        assert_eq!(edits.len(), 2);
        assert!(authoritative_snapshot.is_none());
        let mut text = String::new();
        pinara_core::lsp_sync::apply_byte_edits_with_fallback(&mut text, &edits, None);
        assert_eq!(text, "中🚀");

        // Both an explicit full change and an incremental snapshot can seed later deltas.
        for first in [
            LspActorCommand::ApplyFullTextChange {
                doc_id: DocumentId(1),
                new_doc_version: 2,
                full_text: text.clone().into(),
            },
            LspActorCommand::ApplyByteEdits {
                doc_id: DocumentId(1),
                new_doc_version: 2,
                edits,
                authoritative_snapshot: Some(text.into()),
            },
        ] {
            tx.send(first).unwrap();
            tx.send(LspActorCommand::ApplyByteEdits {
                doc_id: DocumentId(1),
                new_doc_version: 3,
                edits: vec![
                    TextByteEdit {
                        start_byte: 1,
                        old_end_byte: 3,
                        new_text: "invalid UTF-8 boundary".into(),
                    },
                    TextByteEdit {
                        start_byte: 3,
                        old_end_byte: 7,
                        new_text: "文".into(),
                    },
                ],
                authoritative_snapshot: None,
            })
            .unwrap();
            let Some(LspActorCommand::ApplyFullTextChange {
                new_doc_version,
                full_text,
                ..
            }) = rx.recv().await
            else {
                panic!("missing merged full text");
            };
            assert_eq!(new_doc_version, 3);
            assert_eq!(full_text.resolve(), "中文");
        }
    }

    #[tokio::test]
    async fn control_commands_and_requests_are_edit_coalescing_barriers() {
        let (reply, _response) = oneshot::channel();
        let barriers = vec![
            open_document(1),
            LspActorCommand::SaveDocument {
                doc_id: DocumentId(1),
                saved_version: 1,
                is_composing: false,
            },
            LspActorCommand::CloseDocument {
                doc_id: DocumentId(1),
            },
            LspActorCommand::UpdateDocumentIdentity {
                doc_id: DocumentId(1),
                new_path: "renamed.c".into(),
                new_encoding: TextEncoding::Utf8 { bom: false },
                new_doc_version: 1,
                latest_committed_text: "saved".into(),
                language_id_override: None,
            },
            LspActorCommand::DispatchFeature {
                doc_id: DocumentId(1),
                expected_session: None,
                kind: LspRequestKind::Hover,
                method: "textDocument/hover",
                params_builder: Box::new(|_, _| serde_json::Value::Null),
                timeout: None,
                cancel: None,
                reply,
            },
            LspActorCommand::StopSession {
                clear_documents: true,
                reply: None,
            },
            LspActorCommand::ShutdownService,
        ];
        for barrier in barriers {
            let expected = std::mem::discriminant(&barrier);
            let (tx, mut rx) = command_channel();
            tx.send(full_change(1, 1)).unwrap();
            tx.send(barrier).unwrap();
            tx.send(full_change(1, 2)).unwrap();
            drop(tx);

            assert!(matches!(
                rx.recv().await,
                Some(LspActorCommand::ApplyFullTextChange {
                    new_doc_version: 1,
                    ..
                })
            ));
            assert_eq!(std::mem::discriminant(&rx.recv().await.unwrap()), expected);
            assert!(matches!(
                rx.recv().await,
                Some(LspActorCommand::ApplyFullTextChange {
                    new_doc_version: 2,
                    ..
                })
            ));
            assert!(rx.recv().await.is_none());
        }
    }

    #[tokio::test]
    async fn dropping_receiver_releases_pending_replies_and_rejects_commands() {
        let (tx, rx) = command_channel();
        let (reply, response) = oneshot::channel();
        tx.send(LspActorCommand::StopSession {
            clear_documents: false,
            reply: Some(reply),
        })
        .unwrap();
        drop(rx);
        assert!(response.await.is_err());
        assert!(tx.send(open_document(1)).is_err());
        assert!(tx.pending.lock().unwrap().is_empty());
    }
}
