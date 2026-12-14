use super::view::Camera;
use super::*;
use pinara_core::code_graph::{SequenceKind, TaskSequence};
use pinara_engine::lsp::SequenceGraph;

/// The original call graph, path selection and search are kept underneath.
pub(super) struct SequenceMode {
    pub graph: TaskSequence,
    pub layout: Arc<GraphLayout>,
    pub selected: Option<NodeId>,
    pub camera: Option<Camera>,
    pub search: Entity<InputState>,
    pub skipped: usize,
    pub folder_scope: bool,
    _subscription: Subscription,
}

impl GraphPanel {
    pub(super) fn showing_sequence(&self) -> bool {
        self.sequence.is_some() || self.sequence_cancel.is_some()
    }

    pub(super) fn sequence_disabled(&self) -> Option<&'static str> {
        if self.any_busy() {
            return Some(tr!("code_graph.paths_wait"));
        }
        let features = self.context.service.snapshot().features;
        if !features.ast_supported {
            Some(tr!("code_graph.flow_unavailable"))
        } else if !features.document_symbols_supported {
            Some(tr!("code_graph.symbols_unsupported"))
        } else {
            None
        }
    }

    pub(super) fn toggle_sequence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stale
            || self.context.cancel.is_cancelled()
            || self.showing_flow()
            || self.blocked.is_some()
            || !self.choices.is_empty()
        {
            return;
        }
        self.focus.focus(window, cx);
        self.drag = None;
        if self.showing_sequence() {
            if let Some(cancel) = self.sequence_cancel.take() {
                cancel.cancel();
            }
            self.sequence = None;
            self.progress = None;
            self.layout_changed(cx);
            return;
        }
        if self.sequence_disabled().is_some() {
            return;
        }
        let Ok(Start::Project {
            root,
            database,
            sources,
        }) = self
            .context
            .wb
            .update(cx, |wb, cx| wb.graph_start(Origin::Project, cx))
        else {
            return;
        };
        self.clear_edge();
        let folder_scope = database.is_none();
        let query = self.query();
        let cancel = CancelToken::new();
        self.sequence_cancel = Some(cancel.clone());
        let closed = self.context.cancel.clone();
        let request = cancel.clone();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let task = self.context.runtime.spawn(async move {
            tokio::select! {
                biased;
                () = closed.cancelled() => None,
                result = query.task_sequence(
                    &root, database.as_deref(), sources.as_ref(), &request,
                    |done, total| { let _ = tx.try_send(GraphProgress::Sources(done, total)); },
                ) => Some(result),
            }
        });
        let (search, subscription) =
            Self::search_input(|| tr!("code_graph.sequence_search"), window, cx);
        cx.spawn(async move |this, cx| {
            while let Some(progress) = rx.recv().await {
                if cancel.is_cancelled()
                    || this
                        .update(cx, |this, cx| {
                            if !this.context.cancel.is_cancelled() {
                                this.progress = Some(progress);
                                cx.notify();
                            }
                        })
                        .is_err()
                {
                    return;
                }
            }
            let outcome = task.await;
            let _ = this.update(cx, |this, cx| {
                if cancel.is_cancelled() || this.context.cancel.is_cancelled() {
                    return;
                }
                this.sequence_cancel = None;
                this.progress = None;
                match outcome {
                    Ok(Some(Ok(SequenceGraph {
                        graph,
                        layout,
                        failures,
                    }))) => {
                        let selected = this.initial_event(&graph);
                        this.sequence = Some(SequenceMode {
                            graph,
                            layout: Arc::new(layout),
                            selected,
                            camera: None,
                            search,
                            _subscription: subscription,
                            folder_scope,
                            skipped: failures.len(),
                        });
                        this.report_skipped(failures, cx);
                    }
                    Ok(Some(Err(LspError::InvalidConfig { message }))) => this.error(message, cx),
                    Ok(Some(Err(err))) => this.error(err.to_string(), cx),
                    Err(err) => this.error(err.to_string(), cx),
                    Ok(None) => return,
                }
                this.layout_changed(cx);
                if this.showing_detail() {
                    this.center_debug_frame(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn initial_event(&self, graph: &TaskSequence) -> Option<NodeId> {
        let selected = self
            .frame
            .selected
            .map(|id| &self.frame.graph.nodes()[id].item);
        graph
            .events
            .iter()
            .enumerate()
            .min_by_key(|(id, event)| {
                let active = selected.is_some_and(|item| {
                    let entry = &graph.events[event.lane].site;
                    let matches = |site: &pinara_core::code_graph::SequenceSite| {
                        site.function == item.name && site.path == item.path
                    };
                    matches(&event.site) || matches(entry) || event.api == item.name
                });
                (
                    !active,
                    event.kind != SequenceKind::Receive,
                    event.lane == *id,
                )
            })
            .map(|(id, _)| id)
    }
}
