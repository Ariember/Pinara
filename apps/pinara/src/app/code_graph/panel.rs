use super::flow::FlowMode;
use super::paths::PathMode;
use super::sequence::SequenceMode;
use super::view::Camera;
use super::*;
use gpui_kit::Window;

#[derive(Default)]
pub(super) struct Frame {
    pub graph: Arc<CodeGraph>,
    pub view: GraphView,
    pub layout: Arc<GraphLayout>,
    pub selected: Option<NodeId>,
    pub edge: Option<EdgeId>,
    pub camera: Option<Camera>,
    pub loaded: HashSet<Branch>,
    pub errors: HashMap<Branch, String>,
}

impl Frame {
    fn focused(item: Arc<CallItem>, signature: Option<String>) -> Self {
        let mut graph = CodeGraph::default();
        let root = graph.insert(item, signature);
        Self {
            graph: Arc::new(graph),
            view: GraphView::focused(root),
            selected: Some(root),
            ..Self::default()
        }
    }
}

#[derive(Default)]
struct Queue {
    pending: VecDeque<NodeId>,
    running: Option<(NodeId, CancelToken)>,
}

impl Queue {
    fn remove(&mut self, id: NodeId) {
        self.pending.retain(|node| *node != id);
        if let Some((node, cancel)) = &self.running
            && *node == id
        {
            cancel.cancel();
            self.running = None;
        }
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        if let Some((_, cancel)) = &self.running {
            cancel.cancel();
        }
    }
}

pub(in crate::app) struct GraphPanel {
    pub(super) context: GraphContext,
    pub(super) focus: FocusHandle,
    pub(super) search: Entity<InputState>,
    _subscription: Subscription,
    pub(super) frame: Frame,
    pub(super) debug: debug::DebugOverlay,
    pub(super) paths: Option<PathMode>,
    pub(super) flow: Option<FlowMode>,
    pub(super) flow_cancel: Option<CancelToken>,
    pub(super) sequence: Option<SequenceMode>,
    pub(super) sequence_cancel: Option<CancelToken>,
    pub(super) history: VecDeque<Frame>,
    pub(super) anchor: Option<GraphAnchor>,
    pub(super) blocked: Option<(String, Recovery)>,
    pub(super) choices: Vec<Arc<CallItem>>,
    pub(super) choice: usize,
    pub(super) loading: bool,
    pub(super) progress: Option<GraphProgress>,
    pub(super) limited: bool,
    pub(super) skipped: usize,
    pub(super) fallback: bool,
    pub(super) stale: bool,
    pub(super) drag: Option<gpui_kit::Point<gpui_kit::Pixels>>,
    pub(super) panned: bool,
    pub(super) list_scroll: gpui_kit::UniformListScrollHandle,
    pub(super) snippets: Vec<String>,
    pub(super) site_index: usize,
    pub(super) search_matches: Vec<NodeId>,
    pub(super) canvas_bounds: std::rc::Rc<std::cell::Cell<gpui_kit::Bounds<gpui_kit::Pixels>>>,
    queues: BTreeMap<CallDirection, Queue>,
    // Until the layout is published, the UI continues to use the previous graph.
    // A faster sibling can supersede the layout job without losing its answers.
    pending_calls: BTreeMap<Branch, Arc<[CallNeighbor]>>,
    layout_cancel: Option<CancelToken>,
    preview_cancel: Option<CancelToken>,
}

impl GraphPanel {
    pub(super) fn search_input(
        hint: impl Fn() -> &'static str + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Subscription) {
        let search = cx.new(|cx| crate::language::input(window, cx, hint));
        let subscription = cx.subscribe_in(&search, window, |this, _, event, _, cx| match event {
            InputEvent::Change => this.find_nodes(true, cx),
            InputEvent::PressEnter { .. } => this.next_match(cx),
            _ => {}
        });
        (search, subscription)
    }

    pub(super) fn new(
        context: GraphContext,
        start: Start,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (search, subscription) = Self::search_input(|| tr!("code_graph.search"), window, cx);
        let mut panel = Self {
            context,
            focus: cx.focus_handle(),
            search,
            _subscription: subscription,
            frame: Frame::default(),
            debug: debug::DebugOverlay::default(),
            paths: None,
            flow: None,
            flow_cancel: None,
            sequence: None,
            sequence_cancel: None,
            history: VecDeque::new(),
            anchor: None,
            blocked: None,
            choices: Vec::new(),
            choice: 0,
            progress: None,
            loading: true,
            limited: false,
            skipped: 0,
            fallback: false,
            stale: false,
            drag: None,
            snippets: Vec::new(),
            site_index: 0,
            list_scroll: Default::default(),
            panned: false,
            search_matches: Vec::new(),
            canvas_bounds: Default::default(),
            queues: BTreeMap::new(),
            pending_calls: BTreeMap::new(),
            layout_cancel: None,
            preview_cancel: None,
        };
        match start {
            Start::Blocked(reason, recovery) => {
                panel.blocked = Some((reason, recovery));
                panel.loading = false;
            }
            Start::Waiting => {}
            Start::Project {
                root,
                database,
                sources,
            } => {
                panel.fallback = database.is_none();
                panel.scan(root, database, sources, cx);
            }
            Start::Cursor(doc, position) => {
                panel.anchor = Some(GraphAnchor::Editor(doc));
                panel.prepare(doc, position, cx);
            }
        }
        panel
    }

    pub(super) fn is_project_view(&self) -> bool {
        let frame = self.paths.as_ref().map_or(&self.frame, |p| &p.original);
        self.context.origin == Origin::Project && frame.view.root.is_none()
    }

    pub(super) fn showing_detail(&self) -> bool {
        self.showing_flow() || self.showing_sequence()
    }

    pub(super) fn loading_detail(&self) -> bool {
        self.flow_cancel.is_some() || self.sequence_cancel.is_some()
    }

    pub(super) fn active_layout(&self) -> &Arc<GraphLayout> {
        if let Some(sequence) = &self.sequence {
            return &sequence.layout;
        }
        self.flow
            .as_ref()
            .map_or(&self.frame.layout, |flow| &flow.layout)
    }

    pub(super) fn active_selection(&self) -> Option<NodeId> {
        if let Some(sequence) = &self.sequence {
            return sequence.selected;
        }
        self.flow
            .as_ref()
            .map_or(self.frame.selected, |flow| flow.selected)
    }

    pub(super) fn active_search(&self) -> &Entity<InputState> {
        if let Some(sequence) = &self.sequence {
            return &sequence.search;
        }
        self.flow.as_ref().map_or(&self.search, |flow| &flow.search)
    }

    pub(super) fn set_camera(&mut self, camera: Camera) {
        if let Some(sequence) = &mut self.sequence {
            sequence.camera = Some(camera);
        } else if let Some(flow) = &mut self.flow {
            flow.camera = Some(camera);
        } else {
            self.frame.camera = Some(camera);
        }
    }

    pub(super) fn query(&self) -> pinara_engine::lsp::CodeGraphQuery {
        self.context.service.code_graph(
            self.context
                .session
                .expect("graph request has an active session"),
        )
    }

    fn scan(
        &self,
        root: PathBuf,
        database: Option<PathBuf>,
        sources: Option<HashSet<FilePathKey>>,
        cx: &mut Context<Self>,
    ) {
        let query = self.query();
        let cancel = self.context.cancel.clone();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let task = self.context.runtime.spawn(async move {
            query
                .project(
                    &root,
                    database.as_deref(),
                    sources.as_ref(),
                    &cancel,
                    |progress| {
                        let _ = tx.try_send(progress);
                    },
                )
                .await
        });
        cx.spawn(async move |this, cx| {
            while let Some(progress) = rx.recv().await {
                if this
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
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.context.cancel.is_cancelled() {
                    return;
                }
                this.loading = false;
                this.progress = None;
                match result {
                    Ok(Ok(ProjectGraph {
                        graph,
                        layout,
                        anchor,
                        limited,
                        failures,
                    })) => {
                        this.anchor = Some(anchor);
                        this.limited = limited;
                        this.skipped = failures.len();
                        this.frame.graph = Arc::new(graph);
                        this.frame.layout = Arc::new(layout);
                        this.report_skipped(failures, cx);
                        this.layout_changed(cx);
                    }
                    Ok(Err(err)) => this.failed(err.to_string(), cx),
                    Err(err) => this.failed(err.to_string(), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn prepare(&self, doc: DocumentId, position: LspPosition, cx: &mut Context<Self>) {
        let query = self.query();
        let cancel = self.context.cancel.clone();
        let task = self
            .context
            .runtime
            .spawn(async move { query.prepare(doc, position, &cancel).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.context.cancel.is_cancelled() {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(Ok(mut items)) if items.len() == 1 => {
                        this.focus_item(items.remove(0), None, cx)
                    }
                    Ok(Ok(items)) if items.is_empty() => {
                        this.blocked = Some((
                            tr!("code_graph.select_function").into(),
                            Recovery::References,
                        ));
                    }
                    Ok(Ok(items)) => this.choices = items,
                    Ok(Err(err)) => this.failed(err.to_string(), cx),
                    Err(err) => this.failed(err.to_string(), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn failed(&mut self, detail: String, cx: &mut Context<Self>) {
        self.context.cancel.cancel();
        self.cancel_queries();
        self.blocked = Some((tr!("code_graph.try_again").into(), Recovery::Refresh));
        self.error(detail, cx);
    }

    pub(super) fn error(&self, detail: String, cx: &mut Context<Self>) {
        let _ = self.context.wb.update(cx, |wb, cx| {
            wb.push_log(detail.clone());
            wb.report_error(tr!("code_graph.query_failed", reason = detail));
            cx.notify();
        });
    }

    pub(super) fn report_skipped(&self, failures: Vec<String>, cx: &mut Context<Self>) {
        let count = failures.len();
        if count > 0 {
            let _ = self.context.wb.update(cx, |wb, cx| {
                for failure in failures {
                    wb.push_log(failure);
                }
                wb.report_warning(tr!("code_graph.skipped", count = count));
                cx.notify();
            });
        }
    }

    pub(super) fn invalidate(&mut self, cx: &mut Context<Self>) {
        if !self.stale && self.blocked.is_none() {
            self.stale = true;
            self.loading = false;
            self.context.cancel.cancel();
            self.cancel_queries();
            self.debug = Default::default();
            cx.notify();
        }
    }

    pub(super) fn cancel_queries(&mut self) {
        if let Some(token) = self.debug.fetch.take() {
            token.cancel();
        }
        if let Some(token) = self.sequence_cancel.take() {
            token.cancel();
        }
        if let Some(token) = self.flow_cancel.take() {
            token.cancel();
        }
        if let Some(paths) = &mut self.paths {
            paths.cancel();
        }
        self.queues.clear();
        self.pending_calls.clear();
        if let Some(token) = self.layout_cancel.take() {
            token.cancel();
        }
        if let Some(token) = self.preview_cancel.take() {
            token.cancel();
        }
    }

    pub(super) fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(item) = self.choices.get(index).cloned() {
            self.choices.clear();
            self.focus_item(item, None, cx);
        }
    }

    pub(super) fn reroot(&mut self, id: NodeId, cx: &mut Context<Self>) {
        if self.stale {
            return;
        }
        let node = &self.frame.graph.nodes()[id];
        let item = node.item.clone();
        let signature = node.signature.clone();
        self.clear_edge();
        if self.history.len() == 12 {
            self.history.pop_front();
        }
        self.history.push_back(std::mem::take(&mut self.frame));
        self.focus_item(item, signature, cx);
    }

    fn focus_item(
        &mut self,
        item: Arc<CallItem>,
        signature: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.cancel_queries();
        self.frame = Frame::focused(item, signature);
        // Discard IDs from the old graph before D or Enter can use them.
        self.update_debug_marks(cx);
        self.relayout(cx);
        self.query_expanded(cx);
        cx.notify();
    }

    pub(super) fn back(&mut self, cx: &mut Context<Self>) {
        if let Some(frame) = self.history.pop_back() {
            self.cancel_queries();
            self.clear_edge();
            self.frame = frame;
            self.update_debug_marks(cx);
            self.relayout(cx);
            self.query_expanded(cx);
            cx.notify();
        }
    }

    fn query_expanded(&mut self, cx: &mut Context<Self>) {
        for branch in self.frame.view.expanded.keys().copied().collect::<Vec<_>>() {
            if !self.frame.loaded.contains(&branch) && !self.frame.errors.contains_key(&branch) {
                self.enqueue(branch, cx);
            }
        }
    }

    pub(super) fn supported(&self, direction: CallDirection) -> bool {
        let features = self.context.service.snapshot().features;
        match direction {
            CallDirection::Incoming => features.incoming_calls_supported,
            CallDirection::Outgoing => features.outgoing_calls_supported,
        }
    }

    pub(super) fn busy(&self, branch: Branch) -> bool {
        self.pending_calls.contains_key(&branch)
            || self.queues.get(&branch.1).is_some_and(|q| {
                q.pending.contains(&branch.0)
                    || q.running
                        .as_ref()
                        .is_some_and(|(node, _)| branch.0 == *node)
            })
    }

    pub(super) fn any_busy(&self) -> bool {
        self.loading
            || self.debug.fetch.is_some()
            || self.loading_detail()
            || self.paths.as_ref().is_some_and(PathMode::searching)
            || self.layout_cancel.is_some()
            || self.queues.values().any(|q| q.running.is_some())
    }

    pub(super) fn toggle(&mut self, branch: Branch, cx: &mut Context<Self>) {
        if self.stale {
            return;
        }
        if self.frame.errors.remove(&branch).is_some() {
            self.enqueue(branch, cx);
        } else if self.frame.view.expanded.remove(&branch).is_some() {
            self.pending_calls.remove(&branch);
            if let Some(q) = self.queues.get_mut(&branch.1) {
                q.remove(branch.0);
            }
            self.dispatch(branch.1, cx);
            self.relayout(cx);
        } else {
            self.frame.view.expanded.insert(branch, BRANCH_PAGE);
            if self.frame.loaded.contains(&branch) {
                self.relayout(cx);
            } else {
                self.enqueue(branch, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn more(&mut self, branch: Branch, cx: &mut Context<Self>) {
        if let Some(max) = self.frame.view.expanded.get_mut(&branch) {
            *max += BRANCH_PAGE;
            self.relayout(cx);
        }
    }

    fn enqueue(&mut self, branch: Branch, cx: &mut Context<Self>) {
        if !self.supported(branch.1) || self.busy(branch) {
            return;
        }
        self.queues
            .entry(branch.1)
            .or_default()
            .pending
            .push_back(branch.0);
        self.dispatch(branch.1, cx);
    }

    // The synchronizer keeps a latest request sequence per kind and document.
    // Serialize each direction independently so siblings never supersede one another.
    fn dispatch(&mut self, direction: CallDirection, cx: &mut Context<Self>) {
        if self.stale || !self.supported(direction) {
            self.queues.remove(&direction);
            return;
        }
        let Some(anchor) = self.anchor.clone() else {
            return;
        };
        let queue = self.queues.entry(direction).or_default();
        if queue.running.is_some() {
            return;
        }
        let Some(id) = queue.pending.pop_front() else {
            return;
        };
        let token = CancelToken::new();
        queue.running = Some((id, token.clone()));
        let item = self.frame.graph.nodes()[id].item.clone();
        let query = self.query();
        let cancelled = self.context.cancel.clone();
        let request = token.clone();
        let task = self.context.runtime.spawn(async move {
            tokio::select! {
                biased;
                () = cancelled.cancelled() => None,
                () = request.cancelled() => None,
                result = tokio::time::timeout(Duration::from_secs(20), query.neighbors(&anchor, item, direction, &request)) =>
                    Some(result.unwrap_or_else(|_| Err(LspError::Timeout {
                        method: "callHierarchy".into(), timeout_ms: 20_000,
                    }))),
            }
        });
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.context.cancel.is_cancelled() || token.is_cancelled() {
                    return;
                }
                let result = match outcome {
                    Ok(Some(result)) => result.map_err(|err| err.to_string()),
                    Ok(None) => return,
                    Err(err) => Err(err.to_string()),
                };
                this.finish_branch((id, direction), result, cx);
            });
        })
        .detach();
    }

    fn finish_branch(
        &mut self,
        branch: Branch,
        result: Result<Vec<CallNeighbor>, String>,
        cx: &mut Context<Self>,
    ) {
        self.queues.entry(branch.1).or_default().running = None;
        if self.frame.view.expanded.contains_key(&branch) {
            match result {
                Ok(calls) => {
                    self.pending_calls.insert(branch, calls.into());
                    self.relayout(cx);
                }
                Err(err) => {
                    self.frame.errors.insert(branch, err.clone());
                    self.error(err, cx);
                }
            }
        }
        self.dispatch(branch.1, cx);
        cx.notify();
    }

    pub(super) fn relayout(&mut self, cx: &mut Context<Self>) {
        let token = CancelToken::new();
        if let Some(old) = self.layout_cancel.replace(token.clone()) {
            old.cancel();
        }
        let mut graph = self.frame.graph.clone();
        let pending = self.pending_calls.clone();
        let view = self.frame.view.clone();
        let cancel = token.clone();
        let closed = self.context.cancel.clone();
        let task = self.context.runtime.spawn(async move {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let stop = || {
                cancel.is_cancelled()
                    || closed.is_cancelled()
                    || std::time::Instant::now() >= deadline
            };
            for (branch, calls) in pending {
                if stop() {
                    return None;
                }
                if !calls.is_empty() {
                    Arc::make_mut(&mut graph).connect(branch, calls.iter().cloned());
                }
            }
            graph.layout(&view, stop).map(|layout| (graph, layout))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.context.cancel.is_cancelled() || token.is_cancelled() {
                    return;
                }
                this.layout_cancel = None;
                match result {
                    Ok(Some((graph, layout))) => {
                        this.frame.graph = graph;
                        this.frame.loaded.extend(this.pending_calls.keys().copied());
                        this.pending_calls.clear();
                        this.install_layout(layout, cx);
                    }
                    Ok(None) => this.failed(tr!("code_graph.layout_timeout").into(), cx),
                    Err(err) => this.failed(err.to_string(), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn install_layout(&mut self, layout: GraphLayout, cx: &mut Context<Self>) {
        let visible = layout.nodes.iter().map(|n| n.id).collect::<HashSet<_>>();
        self.frame
            .view
            .expanded
            .retain(|(node, _), _| visible.contains(node));
        for queue in self.queues.values_mut() {
            queue.pending.retain(|id| visible.contains(id));
            if let Some((node, _)) = &queue.running
                && !visible.contains(node)
            {
                queue.remove(*node);
            }
        }
        if let Some(id) = self.frame.selected {
            if let Some(new) = layout.position(id) {
                if let Some(old) = self.frame.layout.position(id)
                    && let Some(camera) = self.frame.camera.as_mut()
                {
                    camera.center.x += new.x - old.x;
                    camera.center.y += new.y - old.y;
                }
            } else {
                self.frame.selected = self.frame.view.root;
            }
        }
        self.frame.layout = Arc::new(layout);
        self.fit_path();
        for direction in CallDirection::BOTH {
            self.dispatch(direction, cx);
        }
        self.layout_changed(cx);
    }

    pub(super) fn layout_changed(&mut self, cx: &mut Context<Self>) {
        self.update_debug_marks(cx);
        self.find_nodes(false, cx);
    }

    pub(super) fn select(&mut self, id: Option<NodeId>, cx: &mut Context<Self>) {
        // Keep the initial view still between the two clicks of a double-click.
        if self
            .sequence
            .as_ref()
            .is_some_and(|mode| mode.camera.is_none())
            || (!self.showing_detail()
                && self.frame.camera.is_none()
                && self.frame.selected.is_some()
                && self.frame.selected == self.debug.current_node()
                && self.frame.selected != id)
        {
            self.set_camera(self.camera());
        }
        if let Some(sequence) = &mut self.sequence {
            sequence.selected = id;
            cx.notify();
            return;
        }
        if let Some(flow) = &mut self.flow {
            flow.selected = id;
            cx.notify();
            return;
        }
        self.frame.selected = id;
        self.reveal_path_step();
        self.clear_edge();
        cx.notify();
    }

    pub(super) fn clear_edge(&mut self) {
        if let Some(cancel) = self.preview_cancel.take() {
            cancel.cancel();
        }
        self.frame.edge = None;
        self.snippets.clear();
        self.site_index = 0;
    }

    pub(super) fn pick_edge(&mut self, edge: EdgeId, window: &mut Window, cx: &mut Context<Self>) {
        if self.stale {
            return;
        }
        if let Some(sequence) = &self.sequence {
            self.center_on(
                if sequence.selected == Some(edge.1) {
                    edge.0
                } else {
                    edge.1
                },
                cx,
            );
            return;
        }
        if self.flow.is_some() {
            self.center_on(edge.1, cx);
            return;
        }
        self.select(Some(edge.0), cx);
        let sites = self.frame.graph.sites(edge);
        if sites.len() == 1 {
            self.navigate(
                &self.frame.graph.nodes()[edge.0].item.path,
                sites[0].start,
                window,
                cx,
            );
            return;
        }
        self.frame.edge = Some(edge);
        if sites.is_empty() {
            return;
        }
        self.list_scroll
            .scroll_to_item(0, gpui_kit::ScrollStrategy::Top);
        let path = self.frame.graph.nodes()[edge.0].item.path.clone();
        let lines = sites.iter().map(|site| site.start.line).collect::<Vec<_>>();
        let preview = self
            .context
            .wb
            .read_with(cx, |wb, cx| {
                let tab = wb.tabs.get(&wb.tab_strip.find_by_path(&path)?)?;
                Some(
                    lines
                        .iter()
                        .map(|line| tab.editor.line_preview(line.saturating_add(1), cx))
                        .collect(),
                )
            })
            .ok()
            .flatten();
        if let Some(preview) = preview {
            self.snippets = preview;
            return;
        }
        // Avoid reading arbitrary server-provided URIs. Locations outside the project
        // can still be opened explicitly through the normal definition navigator.
        if self
            .context
            .root
            .as_ref()
            .is_none_or(|root| pinara_core::relative_path_components(root, &path).is_none())
        {
            return;
        }
        let token = CancelToken::new();
        self.preview_cancel = Some(token.clone());
        let request = token.clone();
        let task = self.context.runtime.spawn(async move {
            let read = async {
                let real = tokio::fs::canonicalize(&path).await.ok()?;
                if FilePathKey::from_path(&real) != FilePathKey::from_path(&path)
                    || tokio::fs::metadata(&path).await.ok()?.len() > 5 * 1024 * 1024
                {
                    return None;
                }
                let text = tokio::fs::read_to_string(&path).await.ok()?;
                let rows: Vec<_> = text.lines().collect();
                Some(
                    lines
                        .iter()
                        .map(|line| {
                            rows.get(*line as usize)
                                .copied()
                                .unwrap_or("")
                                .trim()
                                .chars()
                                .take(220)
                                .collect::<String>()
                        })
                        .collect::<Vec<_>>(),
                )
            };
            tokio::select! {
                () = request.cancelled() => None,
                value = tokio::time::timeout(Duration::from_secs(3), read) => value.ok().flatten(),
            }
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Some(lines)) = task.await {
                let _ = this.update(cx, |this, cx| {
                    if !token.is_cancelled() && this.frame.edge == Some(edge) {
                        this.snippets = lines;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn jump(&self, id: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(sequence) = &self.sequence {
            let site = &sequence.graph.events[id].site;
            self.navigate(&site.path, site.position, window, cx);
        } else if let Some(flow) = &self.flow {
            self.navigate(&flow.path, flow.graph.nodes[id].position, window, cx);
        } else {
            let item = &self.frame.graph.nodes()[id].item;
            self.navigate(&item.path, item.selection.start, window, cx);
        }
    }

    pub(super) fn jump_site(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edge) = self.frame.edge
            && let Some(site) = self.frame.graph.sites(edge).get(index)
        {
            self.site_index = index;
            self.navigate(
                &self.frame.graph.nodes()[edge.0].item.path,
                site.start,
                window,
                cx,
            );
        }
    }

    pub(super) fn navigate(
        &self,
        path: &Path,
        position: LspPosition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.stale || self.context.cancel.is_cancelled() {
            return;
        }
        let _ = self.context.wb.update(cx, |wb, cx| {
            wb.check_code_graph_session();
            let Some(overlay) = &mut wb.code_graph else {
                return;
            };
            if overlay.session != self.context.service.snapshot().session_id {
                return;
            }
            overlay.visible = false;
            let target =
                JumpTarget::GraphSource(position, self.context.encoding, overlay.panel.entity_id());
            wb.navigate_to_lsp_location(path.to_owned(), target, window, cx);
            cx.notify();
        });
    }

    pub(super) fn dismiss(&self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self
            .context
            .wb
            .update(cx, |wb, cx| wb.dismiss_graph(window, cx));
    }

    pub(super) fn project(&self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self
            .context
            .wb
            .update(cx, |wb, cx| wb.open_graph(Origin::Project, window, cx));
    }

    pub(super) fn recover(&self, action: Recovery, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.context.wb.update(cx, |wb, cx| {
            if action == Recovery::Refresh {
                if self.stale {
                    wb.report_info(tr!("code_graph.index_lag").into());
                }
                wb.open_graph(self.context.origin, window, cx);
                return;
            }
            wb.dismiss_graph(window, cx);
            match action {
                Recovery::Folder => wb.on_open_folder(&OpenFolder, window, cx),
                Recovery::Trust => wb.open_workspace_trust_modal(cx),
                Recovery::Settings => {
                    wb.open_settings_modal(Some(SettingsPage::LanguageServices), window, cx)
                }
                Recovery::Start => {
                    wb.restart_lsp_server(cx);
                    if wb.lsp_state.status.is_active() {
                        wb.open_graph(self.context.origin, window, cx);
                    } else {
                        wb.open_settings_modal(Some(SettingsPage::LanguageServices), window, cx);
                    }
                }
                Recovery::References => wb.trigger_active_find_references(window, cx),
                Recovery::Refresh => {}
            }
        });
    }
}

impl Drop for GraphPanel {
    fn drop(&mut self) {
        self.cancel_queries();
    }
}
