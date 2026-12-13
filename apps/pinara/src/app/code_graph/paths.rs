use super::panel::Frame;
use super::*;
use pinara_core::code_graph::PathSearch;

/// Search a fixed snapshot. The temporary view can show cached nodes from
/// collapsed branches without changing the user's expansions or camera.
pub(super) struct PathMode {
    pub original: Frame,
    pub start: Option<NodeId>,
    pub end: Option<NodeId>,
    pub result: PathSearch,
    pub index: usize,
    pub steps: gpui_kit::ScrollHandle,
    cancel: Option<CancelToken>,
}

impl PathMode {
    pub fn searching(&self) -> bool {
        self.cancel.is_some()
    }

    pub fn cancel(&mut self) {
        if let Some(token) = self.cancel.take() {
            token.cancel();
        }
    }
}

impl GraphPanel {
    pub(super) fn toggle_paths(&mut self, cx: &mut Context<Self>) {
        if self.stale || self.context.cancel.is_cancelled() || self.showing_detail() {
            return;
        }
        if let Some(mut paths) = self.paths.take() {
            paths.cancel();
            self.cancel_queries();
            self.clear_edge();
            self.frame = paths.original;
        } else {
            if self.any_busy() || self.frame.graph.nodes().is_empty() {
                return;
            }
            self.clear_edge();
            let frame = Frame {
                graph: self.frame.graph.clone(),
                layout: self.frame.layout.clone(),
                selected: self.frame.selected,
                camera: self.frame.camera,
                ..Frame::default()
            };
            let original = std::mem::replace(&mut self.frame, frame);
            self.paths = Some(PathMode {
                original,
                start: self.frame.selected,
                end: None,
                result: PathSearch::default(),
                index: 0,
                steps: gpui_kit::ScrollHandle::new(),
                cancel: None,
            });
            if self.frame.layout.nodes.len() != self.frame.graph.nodes().len()
                || self.frame.layout.edges.len() != self.frame.graph.edge_count()
            {
                self.frame.camera = None;
                self.relayout(cx);
            }
        }
        self.find_nodes(false, cx);
    }

    pub(super) fn current_path(&self) -> &[NodeId] {
        if self.showing_detail() {
            return &[];
        }
        self.paths
            .as_ref()
            .and_then(|p| p.result.paths.get(p.index))
            .map_or(&[], Vec::as_slice)
    }

    pub(super) fn reveal_path_step(&self) {
        if let Some(paths) = &self.paths
            && let Some(i) = self
                .current_path()
                .iter()
                .position(|&id| Some(id) == self.frame.selected)
        {
            // The strip alternates nodes and their outgoing site buttons.
            paths.steps.scroll_to_item(2 * i);
        }
    }

    pub(super) fn set_endpoint(&mut self, start: bool, cx: &mut Context<Self>) {
        let (Some(paths), Some(id)) = (&mut self.paths, self.frame.selected) else {
            return;
        };
        let slot = if start {
            &mut paths.start
        } else {
            &mut paths.end
        };
        if slot.replace(id) != Some(id) {
            self.search_paths(cx);
        }
    }

    pub(super) fn swap_endpoints(&mut self, cx: &mut Context<Self>) {
        if let Some(paths) = &mut self.paths {
            std::mem::swap(&mut paths.start, &mut paths.end);
            self.search_paths(cx);
        }
    }

    fn search_paths(&mut self, cx: &mut Context<Self>) {
        self.clear_edge();
        let Some(paths) = &mut self.paths else { return };
        paths.cancel();
        paths.index = 0;
        paths.result = PathSearch::default();
        cx.notify();
        let (Some(start), Some(end)) = (paths.start, paths.end) else {
            return;
        };
        if start == end || self.context.cancel.is_cancelled() {
            return;
        }
        let token = CancelToken::new();
        paths.cancel = Some(token.clone());
        let request = token.clone();
        let closed = self.context.cancel.clone();
        let graph = self.frame.graph.clone();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let task = self.context.runtime.spawn_blocking(move || {
            graph.find_paths(start, end, || {
                request.is_cancelled()
                    || closed.is_cancelled()
                    || std::time::Instant::now() >= deadline
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if token.is_cancelled() || this.context.cancel.is_cancelled() {
                    return;
                }
                let Some(paths) = &mut this.paths else { return };
                paths.cancel = None;
                match result {
                    Ok(result) => {
                        paths.result = result;
                        this.fit_path();
                    }
                    Err(err) => {
                        paths.end = None;
                        this.error(err.to_string(), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn change_path(&mut self, previous: bool, cx: &mut Context<Self>) {
        let Some(paths) = &mut self.paths else { return };
        let count = paths.result.paths.len();
        if count > 1 {
            paths.index = (paths.index + if previous { count - 1 } else { 1 }) % count;
            self.clear_edge();
            self.fit_path();
            cx.notify();
        }
    }
}
