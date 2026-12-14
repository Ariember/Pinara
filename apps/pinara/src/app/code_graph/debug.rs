//! Project live debugger locations onto the visible graph. Debugger data never
//! enters CodeGraph, its path search or the history of static views.
use super::*;
use crate::app::debug::GraphDebug;
use pinara_core::LspRange;
use pinara_engine::debug::{FrameContext, SourceLine};

#[cfg(test)]
#[path = "tests/debug_locations.rs"]
mod tests;

#[derive(Default)]
pub(super) struct DebugOverlay {
    pub data: GraphDebug,
    pub marks: HashMap<NodeId, DebugMark>,
    pub edges: HashSet<EdgeId>,
    pub levels: BTreeMap<u32, NodeId>,
    pub scroll: gpui_kit::ScrollHandle,
    pub fetch: Option<CancelToken>,
    ranges: HashMap<FilePathKey, HashMap<LspPosition, LspRange>>,
    follow: bool,
}

impl DebugOverlay {
    pub(super) fn current_node(&self) -> Option<NodeId> {
        self.levels.get(&self.data.current?.level).copied()
    }

    pub(super) fn frame_line(&self, id: NodeId) -> Option<u32> {
        let level = if self.current_node() == Some(id) {
            self.data.current?.level
        } else {
            *self.marks.get(&id)?.levels.first()?
        };
        let frame = self.data.frames.iter().find(|f| f.level == level)?;
        Some(frame.source.as_ref()?.line)
    }
}

#[derive(Default)]
pub(super) struct DebugMark {
    pub levels: Vec<u32>,
    pub breakpoints: Vec<usize>,
}

struct Site<'a> {
    id: NodeId,
    name: &'a str,
    range: LspRange,
}

// MI lines are one-based and have no column. Do not guess between two
// statements on the same line or fall back to a basename or symbol alone.
fn locate(
    files: &HashMap<FilePathKey, Vec<Site<'_>>>,
    source: &SourceLine,
    function: Option<&str>,
) -> Option<NodeId> {
    let line = source.line.checked_sub(1)?;
    let sites = files.get(&FilePathKey::from_path(&source.path))?;
    let mut matches = sites.iter().filter(|s| {
        let LspRange { start, end } = s.range;
        start.line <= line
            && (line < end.line || (line == end.line && (end.character > 0 || start == end)))
            && function.is_none_or(|f| {
                let f = f.split('(').next().unwrap_or(f);
                f == "??" || f == s.name || f.rsplit("::").next() == s.name.rsplit("::").next()
            })
    });
    let id = matches.next()?.id;
    matches.next().is_none().then_some(id)
}

impl PinaraWorkbench {
    pub(in crate::app) fn show_debug_graph(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.check_code_graph_session();
        if let Some(overlay) = &self.code_graph
            && let panel = overlay.panel.read(cx)
            && panel.is_project_view()
            && !panel.showing_detail()
            && !panel.stale
            && overlay.active
        {
            let panel = overlay.panel.clone();
            self.return_to_code_graph(window, cx);
            panel.update(cx, |panel, cx| panel.center_debug_frame(cx));
        } else {
            self.open_graph(Origin::Project, window, cx);
        }
    }

    pub(super) fn open_graph_frame_source(
        &mut self,
        frame: FrameContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.check_code_graph_session();
        let data = self.graph_debug();
        if data.current == Some(frame)
            && !data.source_changed
            && let Some(source) = data.current_source()
            && self.can_navigate_debug_source(source)
            && let Some(overlay) = &mut self.code_graph
            && overlay.visible
        {
            overlay.visible = false;
            self.navigate_debug_source(Some(source.clone()), window, cx);
            cx.notify();
        }
    }

    pub(in crate::app) fn sync_graph_debug(&self, cx: &mut Context<Self>) {
        if let Some(overlay) = &self.code_graph
            && overlay.visible
            && overlay.active
        {
            let data = self.graph_debug();
            overlay.panel.update(cx, |panel, cx| {
                panel.set_graph_debug(data, cx);
            });
        }
    }
}

impl GraphPanel {
    fn set_graph_debug(&mut self, data: GraphDebug, cx: &mut Context<Self>) {
        if self.debug.data.current != data.current
            || self.debug.data.current_source() != data.current_source()
        {
            self.debug.follow = data.current.is_some();
        }
        self.debug.data = data;
        self.update_debug_marks(cx);
    }

    pub(super) fn update_debug_marks(&mut self, cx: &mut Context<Self>) {
        let debug = &mut self.debug;
        debug.marks.clear();
        debug.edges.clear();
        debug.levels.clear();
        if self.stale || self.context.cancel.is_cancelled() || self.loading_detail() {
            return;
        }
        cx.notify();
        let debug = &mut self.debug;
        let data = &debug.data;
        if data.source_changed || (data.frames.is_empty() && data.breakpoints.is_empty()) {
            if let Some(token) = debug.fetch.take() {
                token.cancel();
            }
            return;
        }
        let mut files: HashMap<FilePathKey, Vec<Site<'_>>> = data
            .frames
            .iter()
            .filter_map(|f| f.source.as_ref())
            .chain(data.breakpoints.iter().map(|bp| bp.location()))
            .map(|source| (FilePathKey::from_path(&source.path), Vec::new()))
            .collect();
        let mut missing = BTreeMap::new();
        if let Some(flow) = &self.flow {
            if let Some(sites) = files.get_mut(&FilePathKey::from_path(&flow.path)) {
                for (id, node) in flow.graph.nodes.iter().enumerate() {
                    sites.push(Site {
                        id,
                        name: "",
                        range: LspRange::new(node.position, node.position),
                    });
                }
            }
        } else if let Some(sequence) = &self.sequence {
            for (id, event) in sequence.graph.events.iter().enumerate() {
                let site = &event.site;
                if let Some(sites) = files.get_mut(&FilePathKey::from_path(&site.path)) {
                    sites.push(Site {
                        id,
                        name: &site.function,
                        range: LspRange::new(site.position, site.position),
                    });
                }
            }
        } else {
            for node in &self.frame.layout.nodes {
                let item = &self.frame.graph.nodes()[node.id].item;
                let key = FilePathKey::from_path(&item.path);
                let Some(sites) = files.get_mut(&key) else {
                    continue;
                };
                let mut range = item.range;
                if range == item.selection {
                    if let Some(symbols) = debug.ranges.get(&key) {
                        if let Some(full) = symbols.get(&item.selection.start) {
                            range = *full;
                        }
                    } else if self.context.root.as_ref().is_some_and(|root| {
                        pinara_core::relative_path_components(root, &item.path).is_some()
                    }) {
                        missing.entry(key).or_insert_with(|| item.path.clone());
                    }
                }
                sites.push(Site {
                    id: node.id,
                    name: &item.name,
                    range,
                });
            }
        }
        for frame in &data.frames {
            let Some(source) = &frame.source else {
                continue;
            };
            let name = if self.flow.is_some() {
                None
            } else {
                frame.function.as_deref()
            };
            if let Some(id) = locate(&files, source, name) {
                debug.levels.insert(frame.level, id);
                debug.marks.entry(id).or_default().levels.push(frame.level);
            }
        }
        for (i, bp) in data.breakpoints.iter().enumerate() {
            if let Some(id) = locate(&files, bp.location(), None) {
                debug.marks.entry(id).or_default().breakpoints.push(i);
            }
        }
        if self.flow.is_none() && self.sequence.is_none() {
            for (&level, &callee) in &debug.levels {
                if let Some(caller) = level.checked_add(1).and_then(|l| debug.levels.get(&l))
                    && self.frame.graph.nodes()[*caller]
                        .neighbors(CallDirection::Outgoing)
                        .contains(&callee)
                {
                    debug.edges.insert((*caller, callee));
                }
            }
        }
        if !missing.is_empty()
            && debug.fetch.is_none()
            && self
                .context
                .service
                .snapshot()
                .features
                .document_symbols_supported
        {
            self.fetch_debug_ranges(missing, cx);
        }
        if self.debug.follow {
            self.center_debug_frame(cx);
        }
    }

    pub(super) fn center_debug_frame(&mut self, cx: &mut Context<Self>) {
        let Some(frame) = self.debug.data.current else {
            return;
        };
        if let Some(i) = self
            .debug
            .data
            .frames
            .iter()
            .position(|f| f.level == frame.level)
        {
            self.debug.scroll.scroll_to_item(i);
        }
        if let Some(id) = self.debug.current_node() {
            self.debug.follow = false;
            if self.showing_detail() || self.frame.camera.is_some_and(|camera| camera.zoom > 1.) {
                self.center_on(id, cx);
            } else {
                // Bounds are measured on the first paint, after an initial scan.
                self.frame.camera = None;
                self.select(Some(id), cx);
            }
        }
    }

    pub(super) fn choose_debug_frame(&mut self, frame: FrameContext, cx: &mut Context<Self>) {
        if self.stale || self.context.cancel.is_cancelled() {
            return;
        }
        if self.debug.data.current == Some(frame) {
            self.center_debug_frame(cx);
            return;
        }
        if let Ok(Some(data)) = self
            .context
            .wb
            .update(cx, |wb, cx| wb.select_graph_frame(frame, cx))
        {
            self.set_graph_debug(data, cx);
        }
    }

    // The cache contains only source ranges for this graph revision. A reply
    // is always projected onto the *latest* stop, even after a resume/step.
    fn fetch_debug_ranges(
        &mut self,
        files: BTreeMap<FilePathKey, PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let token = CancelToken::new();
        self.debug.fetch = Some(token.clone());
        let query = self.query();
        let closed = self.context.cancel.clone();
        let request = token.clone();
        let task = self.context.runtime.spawn(async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            // A timeout leaves the remaining positions unknown until refresh.
            // Do not schedule the same unresolved files again on every frame.
            let mut ranges = files
                .keys()
                .cloned()
                .map(|key| (key, HashMap::new()))
                .collect::<HashMap<_, _>>();
            let mut failures = Vec::new();
            for (key, path) in files {
                let result = tokio::select! {
                    biased;
                    () = closed.cancelled() => return None,
                    () = request.cancelled() => return None,
                    r = tokio::time::timeout_at(deadline, query.function_ranges(&path, &request)) => r,
                };
                let symbols = match result {
                    Ok(Ok(items)) => items.into_iter().map(|s| (s.position, s.range)).collect(),
                    Ok(Err(err)) => {
                        failures.push(format!("{} · {err}", path.display()));
                        HashMap::new()
                    }
                    Err(_) => {
                        let error = LspError::Timeout {
                            method: "textDocument/documentSymbol".into(),
                            timeout_ms: 10_000,
                        };
                        failures.push(error.to_string());
                        break;
                    }
                };
                ranges.insert(key, symbols);
            }
            Some((ranges, failures))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if token.is_cancelled() || this.context.cancel.is_cancelled() {
                    return;
                }
                this.debug.fetch = None;
                match result {
                    Ok(Some((ranges, failures))) => {
                        this.debug.ranges.extend(ranges);
                        this.report_skipped(failures, cx);
                        this.update_debug_marks(cx);
                    }
                    Ok(None) => {}
                    Err(err) => this.error(err.to_string(), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
