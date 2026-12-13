use super::view::Camera;
use super::*;
use pinara_core::code_graph::ControlFlow;
use pinara_engine::lsp::FunctionFlow;

/// The call graph and its path search stay intact underneath this view.
pub(super) struct FlowMode {
    pub path: PathBuf,
    pub graph: ControlFlow,
    pub layout: Arc<GraphLayout>,
    pub selected: Option<NodeId>,
    pub camera: Option<Camera>,
    pub search: Entity<InputState>,
    _subscription: Subscription,
}

impl GraphPanel {
    pub(super) fn showing_flow(&self) -> bool {
        self.flow.is_some() || self.flow_cancel.is_some()
    }

    pub(super) fn active_layout(&self) -> &Arc<GraphLayout> {
        self.flow
            .as_ref()
            .map_or(&self.frame.layout, |flow| &flow.layout)
    }

    pub(super) fn active_selection(&self) -> Option<NodeId> {
        self.flow
            .as_ref()
            .map_or(self.frame.selected, |flow| flow.selected)
    }

    pub(super) fn active_search(&self) -> &Entity<InputState> {
        self.flow.as_ref().map_or(&self.search, |flow| &flow.search)
    }

    pub(super) fn set_camera(&mut self, camera: Camera) {
        if let Some(flow) = &mut self.flow {
            flow.camera = Some(camera);
        } else {
            self.frame.camera = Some(camera);
        }
    }

    pub(super) fn flow_disabled(&self) -> Option<&'static str> {
        let Some(id) = self.frame.selected else {
            return Some(tr!("code_graph.no_selection"));
        };
        let path = &self.frame.graph.nodes()[id].item.path;
        if self.any_busy() {
            Some(tr!("code_graph.paths_wait"))
        } else if !self.context.service.snapshot().features.ast_supported {
            Some(tr!("code_graph.flow_unavailable"))
        } else if self
            .context
            .root
            .as_ref()
            .is_none_or(|root| pinara_core::relative_path_components(root, path).is_none())
        {
            Some(tr!("code_graph.outside"))
        } else {
            None
        }
    }

    pub(super) fn toggle_flow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stale || self.context.cancel.is_cancelled() {
            return;
        }
        self.focus.focus(window, cx);
        self.drag = None;
        if self.showing_flow() {
            if let Some(token) = self.flow_cancel.take() {
                token.cancel();
            }
            self.flow = None;
            self.find_nodes(false, cx);
            return;
        }
        let Some(id) = self.frame.selected else {
            return;
        };
        if self.flow_disabled().is_some() {
            return;
        }
        self.clear_edge();
        let item = self.frame.graph.nodes()[id].item.clone();
        let query = self.query();
        let cancel = CancelToken::new();
        self.flow_cancel = Some(cancel.clone());
        let closed = self.context.cancel.clone();
        let request = cancel.clone();
        let task = self.context.runtime.spawn(async move {
            tokio::select! {
                biased;
                () = closed.cancelled() => None,
                result = query.control_flow(&item, &request) => Some(result),
            }
        });
        let (search, subscription) =
            Self::search_input(|| tr!("code_graph.flow_search"), window, cx);
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            let _ = this.update(cx, |this, cx| {
                if cancel.is_cancelled() || this.context.cancel.is_cancelled() {
                    return;
                }
                this.flow_cancel = None;
                match outcome {
                    Ok(Some(Ok(FunctionFlow {
                        path,
                        graph,
                        layout,
                    }))) => {
                        this.flow = Some(FlowMode {
                            path,
                            graph,
                            layout: Arc::new(layout),
                            selected: Some(0),
                            camera: None,
                            search,
                            _subscription: subscription,
                        });
                        this.find_nodes(false, cx);
                    }
                    Ok(Some(Err(LspError::InvalidConfig { message }))) => this.error(message, cx),
                    Ok(Some(Err(err))) => this.error(err.to_string(), cx),
                    Err(err) => this.error(err.to_string(), cx),
                    Ok(None) => return,
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
