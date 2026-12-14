mod debug;
mod flow;
mod path_bar;
mod sequence;

use super::*;
use crate::icons::PinaraIcon;
use crate::ui;
use gpui_kit::base::{Disableable as _, TestSupportExt as _};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Bounds, ClickEvent, CursorStyle, FontWeight, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement as _, PathBuilder,
    Pixels, Point, Render, Role, ScrollEvent, SharedString, StatefulInteractiveElement as _,
    Styled as _, black, canvas, div, fill, point, px, size, uniform_list,
};
use pinara_core::code_graph::{FLOW_WIDTH, NODE_HEIGHT, NODE_WIDTH, PlacedEdge};

struct NodeCard {
    title: String,
    subtitle: String,
    hint: String,
    linked: bool,
    root: bool,
    stripe: Option<gpui_kit::Hsla>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Camera {
    pub center: GraphPoint,
    pub zoom: f32,
}

impl Camera {
    fn fit(layout: &GraphLayout, bounds: Bounds<Pixels>) -> Self {
        let width = f32::from(bounds.size.width).max(1.);
        let height = f32::from(bounds.size.height).max(1.);
        let zoom = (width / layout.size.x.max(1.))
            .min(height / layout.size.y.max(1.))
            .min(1.);
        Self {
            center: GraphPoint {
                x: layout.size.x / 2.,
                y: layout.size.y / 2.,
            },
            zoom,
        }
    }

    fn local(&self, at: GraphPoint, bounds: Bounds<Pixels>) -> Point<Pixels> {
        point(
            bounds.size.width / 2. + px((at.x - self.center.x) * self.zoom),
            bounds.size.height / 2. + px((at.y - self.center.y) * self.zoom),
        )
    }

    fn anchored_zoom(&mut self, factor: f32, relative: Point<Pixels>) {
        let old = self.zoom;
        self.zoom = (old * factor).clamp(old.min(0.02), 2.5);
        self.center.x += f32::from(relative.x) * (1. / old - 1. / self.zoom);
        self.center.y += f32::from(relative.y) * (1. / old - 1. / self.zoom);
    }
}

impl GraphPanel {
    pub(super) fn camera(&self) -> Camera {
        if let Some(sequence) = &self.sequence {
            return sequence.camera.unwrap_or_else(|| {
                let mut camera = Camera::fit(&sequence.layout, self.canvas_bounds.get());
                if camera.zoom < 0.64
                    && let Some(pos) = sequence
                        .selected
                        .and_then(|id| sequence.layout.position(id))
                {
                    camera.zoom = 0.85;
                    camera.center = pos;
                }
                camera
            });
        }
        if let Some(flow) = &self.flow {
            return flow.camera.unwrap_or_else(|| {
                let bounds = self.canvas_bounds.get();
                let mut camera = Camera::fit(&flow.layout, bounds);
                // Start large functions at a readable scale near the entry.
                if camera.zoom < 0.76 {
                    camera.zoom = 0.9;
                    camera.center.y = f32::from(bounds.size.height) / (2. * camera.zoom);
                }
                camera
            });
        }
        self.frame.camera.unwrap_or_else(|| {
            let graph = &self.frame.layout;
            if let Some(id) = self.debug.current_node()
                && self.frame.selected == Some(id)
                && let Some(center) = graph.position(id)
            {
                return self.stack_camera(center);
            }
            let mut camera = Camera::fit(graph, self.canvas_bounds.get());
            if let Some(root) = self.frame.view.root.and_then(|id| graph.position(id)) {
                camera.center = root;
                camera.zoom = 1.;
            }
            camera
        })
    }

    fn zoom(&mut self, factor: f32, cursor: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let mut camera = self.camera();
        let bounds = self.canvas_bounds.get();
        let relative = cursor.map(|p| p - bounds.center()).unwrap_or_default();
        camera.anchored_zoom(factor, relative);
        self.set_camera(camera);
        cx.notify();
    }

    pub(super) fn center_on(&mut self, id: NodeId, cx: &mut Context<Self>) {
        if let Some(center) = self.active_layout().position(id) {
            self.set_camera(Camera {
                center,
                zoom: self.camera().zoom.max(0.9),
            });
            self.select(Some(id), cx);
        }
    }

    pub(super) fn find_nodes(&mut self, jump: bool, cx: &mut Context<Self>) {
        let query = self.active_search().read(cx).value().trim().to_lowercase();
        self.search_matches.clear();
        if !query.is_empty() {
            self.search_matches = self
                .active_layout()
                .nodes
                .iter()
                .filter_map(|node| {
                    if let Some(sequence) = &self.sequence {
                        return sequence.matches(node.id, &query).then_some(node.id);
                    }
                    if let Some(flow) = &self.flow {
                        return flow.graph.nodes[node.id]
                            .text
                            .to_lowercase()
                            .contains(&query)
                            .then_some(node.id);
                    }
                    let item = &self.frame.graph.nodes()[node.id].item;
                    (item.name.to_lowercase().contains(&query)
                        || item
                            .path
                            .file_name()?
                            .to_string_lossy()
                            .to_lowercase()
                            .contains(&query))
                    .then_some(node.id)
                })
                .collect();
            if jump && let Some(&id) = self.search_matches.first() {
                self.center_on(id, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn next_match(&mut self, cx: &mut Context<Self>) {
        if !self.search_matches.is_empty() {
            let next = self
                .search_matches
                .iter()
                .position(|id| Some(*id) == self.active_selection())
                .map_or(0, |i| (i + 1) % self.search_matches.len());
            self.center_on(self.search_matches[next], cx);
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if key == "escape" {
            if self.showing_sequence() && !self.stale {
                self.toggle_sequence(window, cx);
            } else if self.showing_flow() && !self.stale {
                self.toggle_flow(window, cx);
            } else if self.frame.edge.is_some() {
                self.clear_edge();
                self.focus.focus(window, cx);
                cx.notify();
            } else if self.paths.is_some() && !self.stale {
                self.toggle_paths(cx);
                self.focus.focus(window, cx);
            } else {
                self.dismiss(window, cx);
            }
        } else if self.stale || self.blocked.is_some() || self.loading_detail() {
            return;
        } else if key == "f" && modifiers.control && !self.active_layout().nodes.is_empty() {
            self.active_search()
                .update(cx, |input, cx| input.focus(window, cx));
        } else if !self.focus.is_focused(window) {
            if key == "tab" {
                self.focus.focus(window, cx);
                cx.stop_propagation();
            }
            return;
        } else if key == "d" && !modifiers.modified() && self.debug.data.current.is_some() {
            self.center_debug_frame(cx);
        } else if key == "q" && !modifiers.modified() {
            self.toggle_sequence(window, cx);
        } else if key == "f" && !modifiers.modified() {
            self.toggle_flow(window, cx);
        } else if key == "p" && !modifiers.modified() {
            self.toggle_paths(cx);
        } else if !self.showing_detail()
            && self.paths.is_some()
            && !modifiers.modified()
            && matches!(key, "s" | "t")
        {
            self.set_endpoint(key == "s", cx);
        } else if !self.showing_detail()
            && self.paths.is_some()
            && !modifiers.modified()
            && matches!(key, "pageup" | "pagedown")
        {
            self.change_path(key == "pageup", cx);
        } else if key == "enter" {
            if !self.choices.is_empty() {
                self.choose(self.choice, cx);
            } else if self.frame.edge.is_some() {
                self.jump_site(self.site_index, window, cx);
            } else if let Some(id) = self.active_selection() {
                self.jump(id, window, cx);
            }
        } else if matches!(key, "up" | "left" | "down" | "right" | "tab") {
            let prev = matches!(key, "up" | "left") || (key == "tab" && modifiers.shift);
            let step = |current: Option<usize>, len: usize| {
                if prev {
                    (current.unwrap_or(0) + len - 1) % len
                } else {
                    current.map_or(0, |i| (i + 1) % len)
                }
            };
            if !self.choices.is_empty() {
                self.choice = step(Some(self.choice), self.choices.len());
                self.list_scroll
                    .scroll_to_item(self.choice, gpui_kit::ScrollStrategy::Center);
            } else if let Some(edge) = self.frame.edge {
                let total = self.frame.graph.sites(edge).len();
                if total > 0 {
                    self.site_index = step(Some(self.site_index), total);
                    self.list_scroll
                        .scroll_to_item(self.site_index, gpui_kit::ScrollStrategy::Center);
                }
            } else if matches!(key, "left" | "right") && !self.current_path().is_empty() {
                let path = self.current_path();
                let current = path.iter().position(|&id| Some(id) == self.frame.selected);
                self.center_on(path[step(current, path.len())], cx);
            } else if !self.active_layout().nodes.is_empty() {
                let nodes = &self.active_layout().nodes;
                let current = nodes
                    .iter()
                    .position(|node| Some(node.id) == self.active_selection());
                let id = nodes[step(current, nodes.len())].id;
                self.center_on(id, cx);
            }
            cx.notify();
        } else if matches!(key, "+" | "=" | "-") {
            self.zoom(if key == "-" { 0.8 } else { 1.25 }, None, cx);
        } else if key == "space"
            && let Some(id) = self.active_selection()
        {
            self.center_on(id, cx);
        } else {
            return;
        }
        cx.stop_propagation();
    }

    fn label_for(&self, item: &CallItem, signature: Option<&str>) -> String {
        let path = self
            .context
            .root
            .as_ref()
            .and_then(|root| item.path.strip_prefix(root).ok())
            .unwrap_or(&item.path);
        let name = signature.or(item.detail.as_deref()).map_or_else(
            || item.name.clone(),
            |detail| format!("{}  {detail}", item.name),
        );
        format!(
            "{name} · {}:{}:{}",
            path.display(),
            item.selection.start.line + 1,
            item.selection.start.character + 1
        )
    }

    fn summary(&self) -> String {
        if self.showing_sequence() && !self.stale {
            return self.sequence_summary();
        }
        if self.showing_flow() && !self.stale {
            return self.flow_summary();
        }
        let layout = &self.frame.layout;
        let mut parts = Vec::new();
        if !self.context.target.is_empty() {
            parts.push(self.context.target.clone());
        }
        if self.fallback {
            parts.push(tr!("code_graph.folder_scope").into());
        }
        if self.context.conflicting_files > 0 {
            parts.push(tr!(
                "code_graph.conflicts",
                count = self.context.conflicting_files
            ));
        }
        if self.loading {
            parts.push(match self.progress {
                None => tr!("code_graph.loading").into(),
                Some(GraphProgress::Sources(done, total)) => {
                    tr!("code_graph.sources", done = done, total = total)
                }
                Some(GraphProgress::Relations(done, total)) => {
                    tr!("code_graph.relations", done = done, total = total)
                }
            });
        } else if self.blocked.is_none() && self.choices.is_empty() {
            if self.paths.is_some() {
                parts.push(tr!(
                    "code_graph.path_scope",
                    nodes = self.frame.graph.nodes().len(),
                    edges = self.frame.graph.edge_count()
                ));
            } else {
                parts.push(tr!(
                    "code_graph.summary",
                    nodes = layout.nodes.len(),
                    edges = layout.edges.len()
                ));
                let hidden = layout.hidden.values().sum::<usize>();
                if hidden > 0 {
                    parts.push(tr!("code_graph.more", count = hidden));
                }
            }
            if self.is_project_view() && self.limited {
                parts.push(tr!("code_graph.limited").into());
            }
            let skipped = if self.is_project_view() {
                self.skipped
            } else {
                self.paths
                    .as_ref()
                    .map_or(&self.frame, |p| &p.original)
                    .errors
                    .len()
            };
            if skipped > 0 {
                parts.push(tr!("code_graph.partial", count = skipped));
            }
            if self.stale {
                parts.push(tr!("code_graph.stale_short").into());
            } else if self.context.service.snapshot().active_indexing_tokens > 0 {
                parts.push(tr!("code_graph.indexing").into());
            } else if self.paths.is_none() {
                if self.any_busy() {
                    parts.push(tr!("code_graph.loading").into());
                } else if layout.edges.is_empty() {
                    parts.push(tr!("code_graph.empty").into());
                }
            }
        }
        parts.join(" · ")
    }

    fn header(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let summary = self.summary();
        let detail = self.showing_detail() && !self.stale;
        let sequence = self.showing_sequence() && !self.stale;
        let hint = if sequence {
            tr!("code_graph.sequence_hint")
        } else if detail {
            tr!("code_graph.flow_hint")
        } else {
            tr!("code_graph.summary_hint")
        };
        let mut info = format!("{summary}\n{hint}");
        if !detail && self.paths.is_some() {
            info.push('\n');
            info.push_str(tr!("code_graph.path_scope_hint"));
        }
        let visible = !self.active_layout().nodes.is_empty()
            && !self.stale
            && self.blocked.is_none()
            && !self.loading_detail();
        let compact = window.viewport_size().width < px(760.);
        let has_search = visible && !self.active_search().read(cx).value().trim().is_empty();
        let muted = cx.theme().muted_foreground;
        h_flex()
            .w_full()
            .h(px(54.))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Icon::new(PinaraIcon::CodeGraph)
                    .small()
                    .text_color(cx.theme().primary),
            )
            .when(!compact, |h| {
                h.child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(if sequence {
                            tr!("code_graph.sequence")
                        } else if detail {
                            tr!("code_graph.flow")
                        } else {
                            tr!("code_graph.title")
                        }),
                )
            })
            .when(detail, |h| {
                h.child(
                    Button::new(if sequence {
                        "code-graph-sequence-back"
                    } else {
                        "code-graph-flow-back"
                    })
                    .small()
                    .ghost()
                    .icon(PinaraIcon::Undo)
                    .label(if self.loading_detail() {
                        tr!("code_graph.cancel")
                    } else {
                        tr!("code_graph.return")
                    })
                    .tooltip(tr!("code_graph.flow_back"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if sequence {
                            this.toggle_sequence(window, cx);
                        } else {
                            this.toggle_flow(window, cx);
                        }
                    })),
                )
            })
            .when(
                !detail && visible && self.paths.is_none() && !self.history.is_empty(),
                |h| {
                    h.child(
                        Button::new("code-graph-back")
                            .ghost()
                            .small()
                            .icon(PinaraIcon::Undo)
                            .tooltip(tr!("code_graph.back"))
                            .on_click(cx.listener(|this, _, _, cx| this.back(cx))),
                    )
                },
            )
            .when(!detail && !self.is_project_view(), |h| {
                h.child(
                    Button::new("code-graph-project")
                        .ghost()
                        .small()
                        .label(tr!("code_graph.global"))
                        .tooltip(tr!("code_graph.open_project"))
                        .on_click(cx.listener(|this, _, window, cx| this.project(window, cx))),
                )
            })
            .child(
                div()
                    .id("code-graph-summary")
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_xs()
                    .text_color(if self.stale { cx.theme().danger } else { muted })
                    .tooltip(move |window, cx| Tooltip::new(info.clone()).build(window, cx))
                    .child(summary),
            )
            .when(visible, |h| {
                h.when(!detail, |h| {
                    h.child(self.sequence_button(window, cx))
                        .child(self.path_toggle(cx))
                })
                .child(
                    div().w(px(if compact { 132. } else { 208. })).child(
                        Input::new(self.active_search())
                            .id("code-graph-search")
                            .small()
                            .prefix(Icon::new(PinaraIcon::Search).small()),
                    ),
                )
            })
            .when(has_search, |h| {
                h.child(
                    Button::new("code-graph-next")
                        .ghost()
                        .xsmall()
                        .label(self.search_matches.len().to_string())
                        .icon(PinaraIcon::ArrowDown)
                        .tooltip(tr!("code_graph.search_next"))
                        .on_click(cx.listener(|this, _, _, cx| this.next_match(cx))),
                )
            })
            .when(!self.loading && !detail, |h| {
                h.child(
                    Button::new("code-graph-refresh")
                        .ghost()
                        .small()
                        .icon(PinaraIcon::Refresh)
                        .tooltip(tr!("code_graph.refresh"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.recover(Recovery::Refresh, window, cx)
                        })),
                )
            })
            .child(
                Button::new("code-graph-close")
                    .ghost()
                    .small()
                    .icon(PinaraIcon::Close)
                    .tooltip(tr!("code_graph.close"))
                    .on_click(cx.listener(|this, _, window, cx| this.dismiss(window, cx))),
            )
            .into_any_element()
    }

    fn placeholder(
        &self,
        message: String,
        action: Option<Recovery>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .justify_center()
            .p_4()
            .gap_3()
            .child(
                Icon::new(PinaraIcon::CodeGraph)
                    .with_size(px(40.))
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(message),
            )
            .when_some(action, |body, action| {
                let label = match action {
                    Recovery::Folder => tr!("code_graph.open_folder"),
                    Recovery::Trust => tr!("code_graph.trust"),
                    Recovery::Settings => tr!("code_graph.settings"),
                    Recovery::Start => tr!("code_graph.start"),
                    Recovery::References => tr!("panels.editor_context.menu_find_references"),
                    Recovery::Refresh => tr!("code_graph.refresh"),
                };
                body.child(
                    Button::new("code-graph-recover")
                        .small()
                        .label(label)
                        .on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.recover(action, window, cx)
                            }),
                        ),
                )
            })
            .when(self.loading, |body| {
                body.child(
                    Button::new("code-graph-cancel")
                        .small()
                        .label(tr!("code_graph.cancel"))
                        .on_click(cx.listener(|this, _, window, cx| this.dismiss(window, cx))),
                )
            })
            .into_any_element()
    }

    fn choices(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = cx.theme().list_active;
        let hover = cx.theme().accent;
        v_flex()
            .w_full()
            .flex_1()
            .min_h_0()
            .p_4()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr!("code_graph.choose")),
            )
            .child(
                uniform_list(
                    "code-graph-candidates",
                    self.choices.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .filter_map(|i| {
                                let label = this.label_for(this.choices.get(i)?, None);
                                Some(
                                    div()
                                        .id(("code-graph-choice", i))
                                        .cursor_pointer()
                                        .h(px(38.))
                                        .p_2()
                                        .rounded_md()
                                        .text_sm()
                                        .truncate()
                                        .child(label.clone())
                                        .tooltip(move |w, cx| {
                                            Tooltip::new(label.clone()).build(w, cx)
                                        })
                                        .when(i == this.choice, |r| r.bg(active))
                                        .hover(move |r| r.bg(hover))
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| this.choose(i, cx)),
                                        )
                                        .into_any_element(),
                                )
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.list_scroll)
                .flex_1()
                .min_h_0(),
            )
            .into_any_element()
    }

    fn branch_control(&self, branch: Branch, cx: &mut Context<Self>) -> AnyElement {
        let (id, side) = match branch.1 {
            CallDirection::Incoming => ("code-graph-incoming", tr!("code_graph.incoming")),
            CallDirection::Outgoing => ("code-graph-outgoing", tr!("code_graph.outgoing")),
        };
        let count = self.frame.graph.nodes()[branch.0].neighbors(branch.1).len();
        let expanded = self.frame.view.expanded.contains_key(&branch);
        let supported = self.supported(branch.1);
        let empty = self.frame.loaded.contains(&branch) && count == 0;
        let (label, hint) = if !supported {
            (
                format!("{side} —"),
                tr!("code_graph.unsupported_direction").to_owned(),
            )
        } else if let Some(error) = self.frame.errors.get(&branch) {
            (tr!("code_graph.retry", side = side), error.clone())
        } else if self.busy(branch) {
            (format!("{side} …"), tr!("code_graph.cancel").to_owned())
        } else if empty {
            (
                format!("{side} 0"),
                tr!("code_graph.empty_side", side = side),
            )
        } else if expanded {
            (
                format!("− {side} {count}"),
                tr!("code_graph.collapse", side = side),
            )
        } else {
            (format!("+ {side}"), tr!("code_graph.expand", side = side))
        };
        h_flex()
            .gap_1()
            .child(
                Button::new(id)
                    .small()
                    .label(label)
                    .tooltip(hint)
                    .disabled(!supported || empty)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.frame.camera = Some(this.camera());
                        this.toggle(branch, cx);
                    })),
            )
            .when_some(
                self.frame.layout.hidden.get(&branch).copied(),
                |bar, count| {
                    bar.child(
                        Button::new(("code-graph-more", branch.1 as usize))
                            .ghost()
                            .xsmall()
                            .label(tr!("code_graph.more", count = count))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.frame.camera = Some(this.camera());
                                this.more(branch, cx);
                            })),
                    )
                },
            )
            .into_any_element()
    }

    fn footer(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let compact = window.viewport_size().width < px(820.);
        let selected = self.active_selection();
        let zoom = self.camera().zoom;
        let mut bar = h_flex()
            .w_full()
            .h(px(48.))
            .flex_shrink_0()
            .items_center()
            .px_3()
            .gap_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("code-graph-zoom-out")
                    .ghost()
                    .small()
                    .icon(PinaraIcon::Minus)
                    .tooltip(tr!("code_graph.zoom_out"))
                    .on_click(cx.listener(|this, _, _, cx| this.zoom(0.8, None, cx))),
            )
            .child(
                Button::new("code-graph-fit")
                    .ghost()
                    .small()
                    .label(if zoom < 0.01 {
                        "<1%".into()
                    } else {
                        format!("{:.0}%", zoom * 100.)
                    })
                    .tooltip(tr!("code_graph.fit"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_camera(Camera::fit(
                            this.active_layout(),
                            this.canvas_bounds.get(),
                        ));
                        cx.notify();
                    })),
            )
            .child(
                Button::new("code-graph-zoom-in")
                    .ghost()
                    .small()
                    .icon(PinaraIcon::Plus)
                    .tooltip(tr!("code_graph.zoom_in"))
                    .on_click(cx.listener(|this, _, _, cx| this.zoom(1.25, None, cx))),
            )
            .child(
                Button::new("code-graph-center")
                    .ghost()
                    .small()
                    .icon(PinaraIcon::Locate)
                    .disabled(selected.is_none())
                    .tooltip(if self.sequence.is_some() {
                        tr!("code_graph.sequence_center")
                    } else if self.flow.is_some() {
                        if selected.is_some() {
                            tr!("code_graph.flow_center")
                        } else {
                            tr!("code_graph.flow_pick")
                        }
                    } else if selected.is_some() {
                        tr!("code_graph.center")
                    } else {
                        tr!("code_graph.no_selection")
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(id) = this.active_selection() {
                            this.center_on(id, cx);
                        }
                    })),
            );
        if let Some(sequence) = &self.sequence {
            return self.sequence_footer(sequence, bar, compact, cx);
        }
        if let Some(flow) = &self.flow {
            return self.flow_footer(flow, bar, compact, cx);
        }
        let has_path = !self.current_path().is_empty();
        if let Some(paths) = &self.paths
            && has_path
        {
            bar = bar.child(self.path_steps(paths, cx));
        }
        if let Some(id) = selected {
            if !has_path {
                let node = &self.frame.graph.nodes()[id];
                let detail = self.label_for(&node.item, node.signature.as_deref());
                bar = bar.child(
                    div()
                        .id("code-graph-selection")
                        .flex_1()
                        .min_w_0()
                        .mx_2()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .tooltip(move |w, cx| Tooltip::new(detail.clone()).build(w, cx))
                        .child(node.item.name.clone()),
                );
            }
            if self.paths.is_none() && !self.is_project_view() {
                for direction in CallDirection::BOTH {
                    bar = bar.child(self.branch_control((id, direction), cx));
                }
            }
            if self.paths.is_none() && self.frame.view.root != Some(id) {
                bar = bar.child(
                    Button::new("code-graph-root")
                        .small()
                        .label(tr!("code_graph.root"))
                        .tooltip(tr!("code_graph.show_calls"))
                        .on_click(cx.listener(move |this, _, _, cx| this.reroot(id, cx))),
                );
            }
            bar = bar.child(self.flow_button(compact, cx)).child(
                Button::new("code-graph-source")
                    .small()
                    .icon(PinaraIcon::External)
                    .when(!compact, |b| b.label(tr!("code_graph.open_source")))
                    .tooltip(tr!("code_graph.open_source"))
                    .on_click(cx.listener(move |this, _, window, cx| this.jump(id, window, cx))),
            );
        } else if !has_path {
            bar = bar
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .mx_2()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("code_graph.hint")),
                )
                .when(!compact, |bar| {
                    bar.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr!("code_graph.keyboard")),
                    )
                });
        }
        bar.into_any_element()
    }

    fn locations(&self, edge: EdgeId, cx: &mut Context<Self>) -> AnyElement {
        let sites = self.frame.graph.sites(edge);
        let count = sites.len();
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let active = cx.theme().list_active;
        let hover = cx.theme().accent;
        let from = &self.frame.graph.nodes()[edge.0].item;
        let to = &self.frame.graph.nodes()[edge.1].item;
        let file = file_name(&from.path);
        let title = format!("{} → {}", from.name, to.name);
        // Leave the endpoints visible when inspecting a short list of call sites.
        let bounds = self.canvas_bounds.get();
        let height = px(46. + 54. * count.clamp(1, 6) as f32)
            .min((bounds.size.height - px(24.)).max(px(80.)));
        let width = px(324.).min((bounds.size.width - px(24.)).max(px(120.)));
        let cover_target = self.frame.layout.position(edge.1).is_some_and(|target| {
            let pos = self.camera().local(target, bounds);
            pos.y < height + px(48.) && pos.x > bounds.size.width - width - px(120.)
        });
        ui::modal_card(v_flex(), cx)
            .id("code-graph-sites")
            .test_support()
            .absolute()
            .when(cover_target, |panel| panel.left(px(12.)))
            .when(!cover_target, |panel| panel.right(px(12.)))
            .top(px(12.))
            .h(height)
            .w(width)
            .max_w_full()
            .occlude()
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(title))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("code_graph.sites", count = count)),
                    )
                    .child(
                        Button::new("code-graph-sites-close")
                            .ghost()
                            .small()
                            .icon(PinaraIcon::Close)
                            .tooltip(tr!("code_graph.dismiss_sites"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.clear_edge();
                                cx.notify();
                            })),
                    ),
            )
            .when(count == 0, |body| {
                body.child(div().p_3().text_sm().child(tr!("code_graph.no_sites")))
            })
            .when(count > 0, |body| {
                body.child(
                    uniform_list(
                        "code-graph-sites-list",
                        count,
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            let sites = this.frame.graph.sites(edge);
                            range
                                .filter_map(|i| {
                                    let pos = sites.get(i)?.start;
                                    let site =
                                        format!("{}:{}:{}", file, pos.line + 1, pos.character + 1);
                                    let snippet = this.snippets.get(i).cloned().unwrap_or_default();
                                    Some(
                                        v_flex()
                                            .id(SharedString::from(format!("code-graph-site-{i}")))
                                            .test_support()
                                            .w_full()
                                            .h(px(54.))
                                            .justify_center()
                                            .px_3()
                                            .gap_1()
                                            .cursor_pointer()
                                            .when(this.site_index == i, |row| row.bg(active))
                                            .hover(move |row| row.bg(hover))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .truncate()
                                                    .child(site),
                                            )
                                            .child(
                                                div().text_sm().truncate().child(snippet.clone()),
                                            )
                                            .tooltip(move |w, cx| {
                                                Tooltip::new(snippet.clone()).build(w, cx)
                                            })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.jump_site(i, window, cx)
                                            }))
                                            .into_any_element(),
                                    )
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.list_scroll)
                    .flex_1()
                    .min_h_0(),
                )
            })
            .into_any_element()
    }

    fn call_card(&self, id: NodeId, cx: &Context<Self>) -> NodeCard {
        let node = &self.frame.graph.nodes()[id];
        let item = &node.item;
        let root = self.frame.view.root == Some(id);
        let path = self.current_path();
        let step = path.iter().position(|&node| node == id);
        let linked = if let Some(paths) = &self.paths {
            step.is_some() || paths.start == Some(id) || paths.end == Some(id)
        } else {
            self.frame.selected.is_some_and(|other| {
                CallDirection::BOTH
                    .iter()
                    .any(|&d| node.neighbors(d).contains(&other))
            })
        };
        let line = self
            .debug
            .frame_line(id)
            .unwrap_or(item.selection.start.line + 1);
        NodeCard {
            title: step.map_or_else(
                || item.name.clone(),
                |i| format!("{} · {}", i + 1, item.name),
            ),
            subtitle: format!("{} · {line}", file_name(&item.path)),
            hint: self.label_for(item, node.signature.as_deref()),
            linked,
            root,
            stripe: (root || step.is_some()).then(|| cx.theme().primary),
        }
    }

    fn node_card(
        &self,
        id: NodeId,
        pos: Point<Pixels>,
        zoom: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.active_selection() == Some(id);
        let NodeCard {
            title,
            subtitle,
            mut hint,
            linked,
            root,
            stripe,
        } = match (&self.flow, &self.sequence) {
            (Some(flow), _) => self.flow_card(flow, id, cx),
            (_, Some(sequence)) => self.sequence_card(sequence, id, cx),
            _ => self.call_card(id, cx),
        };
        let badges = self.debug_badges(id, zoom, &mut hint, cx);
        let on_stack = self
            .debug
            .marks
            .get(&id)
            .is_some_and(|mark| !mark.levels.is_empty());
        let primary = cx.theme().primary;
        let weak = cx.theme().muted_foreground;
        let border = if on_stack && !selected {
            cx.theme().warning
        } else if selected || root || linked {
            primary
        } else {
            cx.theme().border
        };
        let width = px(self.node_width() * zoom);
        let height = px(NODE_HEIGHT * zoom);
        let compact = zoom < 0.64;
        let prefix = if self.sequence.is_some() {
            "code-sequence"
        } else if self.flow.is_some() {
            "code-flow"
        } else {
            "code-graph"
        };
        let mut card = v_flex()
            .id(SharedString::from(format!("{prefix}-node-{id}")))
            .test_support()
            .aria_label(hint.clone())
            .aria_selected(selected)
            .absolute()
            .left(pos.x - width / 2.)
            .top(pos.y - height / 2.)
            .w(width)
            .h(height)
            .rounded(px(9. * zoom))
            .overflow_hidden()
            .justify_center()
            .cursor_pointer()
            .bg(if selected {
                cx.theme().list_active
            } else {
                cx.theme().popover
            })
            .border_1()
            .border_color(border)
            .when(selected, |card| card.border_2())
            .hover(move |card| card.border_color(primary))
            .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.focus.focus(window, cx);
                this.select(Some(id), cx);
                if event.click_count() == 2 {
                    this.jump(id, window, cx);
                } else if zoom < 0.42 {
                    this.center_on(id, cx);
                }
                cx.stop_propagation();
            }));
        if zoom < 0.24 {
            return card
                .bg(if on_stack {
                    cx.theme().warning
                } else if badges.is_some() {
                    cx.theme().danger
                } else if selected || linked || root {
                    primary
                } else {
                    weak.opacity(0.52)
                })
                .into_any_element();
        }
        let faded = !self.showing_detail()
            && (self.frame.selected.is_some() || !self.current_path().is_empty())
            && badges.is_none()
            && !linked
            && !selected
            && !root;
        let title = div()
            .text_size(px((14. * zoom).max(9.)))
            .line_height(px((18. * zoom).max(11.)))
            .font_weight(FontWeight::SEMIBOLD)
            .truncate()
            .text_color(if faded { weak } else { cx.theme().foreground })
            .child(title);
        let title = if let Some(badges) = badges {
            h_flex()
                .w_full()
                .gap(px(6. * zoom))
                .child(badges)
                .child(title.flex_1().min_w_0())
        } else {
            title
        };
        card = card
            .px(px(12. * zoom))
            .gap(px(3. * zoom))
            .child(title)
            .when(!compact, |card| {
                card.child(
                    div()
                        .text_size(px(11.5 * zoom))
                        .line_height(px(15. * zoom))
                        .text_color(weak)
                        .truncate()
                        .child(subtitle),
                )
            })
            .when(selected || stripe.is_some(), |card| {
                card.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(6. * zoom))
                        .bottom(px(6. * zoom))
                        .w(px(4. * zoom))
                        .rounded(px(2. * zoom))
                        .bg(stripe.unwrap_or(primary)),
                )
            });
        card.into_any_element()
    }

    fn edge_label(&self, edge: EdgeId, pos: Point<Pixels>, cx: &mut Context<Self>) -> AnyElement {
        let count = self.frame.graph.sites(edge).len();
        let from = &self.frame.graph.nodes()[edge.0].item.name;
        let to = &self.frame.graph.nodes()[edge.1].item.name;
        let mut hint = format!("{from} → {to} · {}", tr!("code_graph.sites", count = count));
        let on_stack = self.debug.edges.contains(&edge);
        if on_stack {
            hint.push('\n');
            hint.push_str(tr!("code_graph.debug_edge"));
        }
        let emphasized = highlighted(self.current_path(), self.neighbor_focus(), edge);
        let primary = cx.theme().primary;
        let width = if count > 99 { 40. } else { 26. };
        div()
            .id(SharedString::from(format!(
                "code-graph-edge-{}-{}",
                edge.0, edge.1
            )))
            .test_support()
            .absolute()
            .left(pos.x - px(width / 2.))
            .top(pos.y - px(10.))
            .w(px(width))
            .h(px(20.))
            .rounded(px(10.))
            .bg(cx.theme().popover)
            .border_1()
            .border_color(if on_stack {
                cx.theme().warning
            } else if emphasized {
                primary
            } else {
                cx.theme().border
            })
            .text_color(if emphasized {
                cx.theme().foreground
            } else {
                cx.theme().muted_foreground
            })
            .text_size(px(11.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |r| r.border_color(primary))
            .child(count.to_string())
            .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus.focus(window, cx);
                this.pick_edge(edge, window, cx);
                cx.stop_propagation();
            }))
            .into_any_element()
    }

    fn neighbor_focus(&self) -> Option<NodeId> {
        self.active_selection()
            .filter(|_| self.showing_detail() || self.paths.is_none())
    }

    fn node_width(&self) -> f32 {
        if self.sequence.is_some() {
            pinara_core::code_graph::SEQUENCE_WIDTH
        } else if self.flow.is_some() {
            FLOW_WIDTH
        } else {
            NODE_WIDTH
        }
    }

    fn graph_surface(&self, cx: &mut Context<Self>) -> AnyElement {
        let camera = self.camera();
        let viewport = self.canvas_bounds.get();
        let layout = self.active_layout().clone();
        let vertical = self.showing_detail();
        let lanes = self.sequence.as_ref().map(|sequence| sequence.guides());
        let current = self.neighbor_focus();
        let path = self.current_path().to_vec();
        let stack = self.debug.edges.clone();
        let stack_color = cx.theme().warning;
        let rect = self.canvas_bounds.clone();
        let active = cx.theme().primary;
        let line = cx.theme().muted_foreground;
        let grid = line.opacity(0.14);
        let surface = canvas(
            move |bounds, window, _| {
                if rect.replace(bounds).size != bounds.size {
                    window.on_next_frame(|window, _| window.refresh());
                }
            },
            move |bounds, _, window, _| {
                let offset = camera.local(GraphPoint::default(), bounds);
                let step = (26. * camera.zoom).clamp(17., 44.);
                let mut y = f32::from(offset.y).rem_euclid(step);
                while y < f32::from(bounds.size.height) {
                    let mut x = f32::from(offset.x).rem_euclid(step);
                    while x < f32::from(bounds.size.width) {
                        window.paint_quad(fill(
                            Bounds::new(
                                bounds.origin + point(px(x), px(y)),
                                size(px(1.3), px(1.3)),
                            ),
                            grid,
                        ));
                        x += step;
                    }
                    y += step;
                }
                if let Some(guides) = &lanes {
                    for &(first, last) in guides {
                        let a = bounds.origin + camera.local(first, bounds);
                        let b = bounds.origin + camera.local(last, bounds);
                        window.paint_quad(fill(
                            Bounds::new(a, size(px(1.5), b.y - a.y)),
                            line.opacity(0.36),
                        ));
                    }
                }
                for (highlight, on_stack) in [(false, false), (true, false), (false, true)] {
                    if (highlight && current.is_none() && path.is_empty())
                        || (on_stack && stack.is_empty())
                    {
                        continue;
                    }
                    let width = px(if on_stack {
                        3.
                    } else if highlight {
                        2.2
                    } else {
                        1.35
                    });
                    let mut lines = PathBuilder::stroke(width);
                    let mut tips = lanes.as_ref().map(|_| PathBuilder::stroke(width));
                    if lanes.is_some() {
                        lines = lines.dash_array(&[px(6.), px(4.)]);
                    }
                    let color = if on_stack {
                        stack_color
                    } else if highlight {
                        active
                    } else if current.is_some() || !path.is_empty() {
                        line.opacity(if vertical { 0.56 } else { 0.29 })
                    } else {
                        line.opacity(0.78)
                    };
                    let arrow = px((7. * camera.zoom).clamp(3., 10.));
                    for edge in &layout.edges {
                        if on_stack != stack.contains(&edge.id)
                            || (!on_stack && highlighted(&path, current, edge.id) != highlight)
                        {
                            continue;
                        }
                        if !edge_visible(edge, camera, bounds) {
                            continue;
                        }
                        let mut end = bounds.origin;
                        for (i, p) in edge.points.iter().enumerate() {
                            end = bounds.origin + camera.local(*p, bounds);
                            if i == 0 {
                                lines.move_to(end);
                            } else {
                                lines.line_to(end);
                            }
                        }
                        if vertical {
                            let tip = tips.as_mut().unwrap_or(&mut lines);
                            tip.move_to(end - point(arrow * 0.62, arrow));
                            tip.line_to(end);
                            tip.line_to(end - point(-arrow * 0.62, arrow));
                        } else {
                            lines.move_to(end - point(arrow, arrow * 0.62));
                            lines.line_to(end);
                            lines.line_to(end - point(arrow, -arrow * 0.62));
                        }
                    }
                    if let Ok(path) = lines.build() {
                        window.paint_path(path, color);
                    }
                    if let Some(tips) = tips
                        && let Ok(path) = tips.build()
                    {
                        window.paint_path(path, color);
                    }
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full();

        let mut content = div()
            .id("code-graph-canvas")
            .test_support()
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().background)
            .cursor(if self.drag.is_some() {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            })
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let dy = f32::from(event.delta.pixel_delta(px(36.)).y);
                this.zoom(
                    (dy * 0.004).clamp(-0.6, 0.6).exp(),
                    Some(event.position),
                    cx,
                );
                cx.stop_propagation();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    this.drag = Some(event.position);
                    this.panned = false;
                    this.clear_edge();
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let Some(previous) = this.drag else { return };
                if event.pressed_button == Some(MouseButton::Left) {
                    let delta = event.position - previous;
                    if !this.panned && delta.x.abs().max(delta.y.abs()) < px(2.) {
                        return;
                    }
                    this.panned = true;
                    let mut camera = this.camera();
                    camera.center.x -= f32::from(delta.x) / camera.zoom;
                    camera.center.y -= f32::from(delta.y) / camera.zoom;
                    this.set_camera(camera);
                    this.drag = Some(event.position);
                } else {
                    this.drag = None;
                }
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    let Some(start) = this.drag.take() else {
                        return;
                    };
                    cx.notify();
                    if this.panned {
                        return;
                    }
                    // A drag may start on a wire. Navigate only after a genuine click.
                    let rect = this.canvas_bounds.get();
                    let camera = this.camera();
                    let hit = this
                        .active_layout()
                        .edges
                        .iter()
                        .filter(|edge| edge_visible(edge, camera, rect))
                        .map(|edge| {
                            (
                                edge.id,
                                edge_distance(start - rect.origin, edge, camera, rect),
                            )
                        })
                        .filter(|(_, d)| *d < 6.)
                        .min_by(|a, b| a.1.total_cmp(&b.1));
                    if let Some((edge, _)) = hit {
                        this.pick_edge(edge, window, cx);
                    } else {
                        this.select(None, cx);
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(surface);
        let visible = |pos: Point<Pixels>, w: f32, h: f32| {
            pos.x > -px(w)
                && pos.y > -px(h)
                && pos.x < viewport.size.width + px(w)
                && pos.y < viewport.size.height + px(h)
        };
        if camera.zoom >= 0.54 {
            for (index, edge) in self.active_layout().edges.iter().enumerate() {
                let pos = camera.local(edge.label, viewport);
                if visible(pos, 63. * camera.zoom.max(1.), 12. * camera.zoom.max(1.)) {
                    if let Some(sequence) = &self.sequence {
                        content = content.child(self.sequence_edge_label(
                            sequence,
                            index,
                            pos,
                            camera.zoom,
                            cx,
                        ));
                    } else if let Some(flow) = &self.flow {
                        content = content.children(self.flow_edge_label(
                            flow,
                            index,
                            pos,
                            camera.zoom,
                            cx,
                        ));
                    } else {
                        content = content.child(self.edge_label(edge.id, pos, cx));
                    }
                }
            }
        }
        for node in &self.active_layout().nodes {
            let pos = camera.local(node.center, viewport);
            if visible(
                pos,
                self.node_width() * camera.zoom / 2.,
                NODE_HEIGHT * camera.zoom / 2.,
            ) {
                content = content.child(self.node_card(node.id, pos, camera.zoom, cx));
            }
        }
        content.into_any_element()
    }
}

fn highlighted(path: &[NodeId], selected: Option<NodeId>, edge: EdgeId) -> bool {
    if path.is_empty() {
        selected.is_some_and(|id| id == edge.0 || id == edge.1)
    } else {
        path.windows(2).any(|pair| pair == [edge.0, edge.1])
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn edge_visible(edge: &PlacedEdge, camera: Camera, bounds: Bounds<Pixels>) -> bool {
    let mut left = true;
    let mut right = true;
    let mut above = true;
    let mut below = true;
    for p in &edge.points {
        let pt = camera.local(*p, bounds);
        left &= pt.x < px(0.);
        right &= pt.x > bounds.size.width;
        above &= pt.y < px(0.);
        below &= pt.y > bounds.size.height;
        if !(left || right || above || below) {
            return true;
        }
    }
    false
}

fn edge_distance(
    click: Point<Pixels>,
    edge: &PlacedEdge,
    camera: Camera,
    bounds: Bounds<Pixels>,
) -> f32 {
    edge.points
        .windows(2)
        .map(|points| {
            let a = camera.local(points[0], bounds);
            let segment = camera.local(points[1], bounds) - a;
            let delta = click - a;
            let (dx, dy) = (f32::from(segment.x), f32::from(segment.y));
            let (x, y) = (f32::from(delta.x), f32::from(delta.y));
            let t = ((x * dx + y * dy) / (dx * dx + dy * dy).max(f32::EPSILON)).clamp(0., 1.);
            (x - t * dx).hypot(y - t * dy)
        })
        .fold(f32::INFINITY, f32::min)
}

impl Render for GraphPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = if self.stale {
            self.placeholder(tr!("code_graph.stale").into(), Some(Recovery::Refresh), cx)
        } else if let Some((message, action)) = &self.blocked {
            self.placeholder(message.clone(), Some(*action), cx)
        } else if !self.choices.is_empty() {
            self.choices(cx)
        } else if self.sequence_cancel.is_some() {
            self.placeholder(self.sequence_summary(), None, cx)
        } else if self.flow_cancel.is_some() {
            self.placeholder(tr!("code_graph.loading").into(), None, cx)
        } else if self.sequence.is_some() && self.active_layout().nodes.is_empty() {
            self.placeholder(tr!("code_graph.sequence_empty").into(), None, cx)
        } else if self.active_layout().nodes.is_empty() {
            let waiting = self.any_busy();
            let message = if waiting {
                tr!("code_graph.loading")
            } else if self.context.service.snapshot().active_indexing_tokens > 0 {
                tr!("code_graph.indexing")
            } else {
                tr!("code_graph.empty")
            };
            self.placeholder(message.into(), (!waiting).then_some(Recovery::Refresh), cx)
        } else {
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .when_some(
                    self.paths.as_ref().filter(|_| !self.showing_detail()),
                    |body, paths| body.child(self.path_bar(paths, cx)),
                )
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .w_full()
                        .min_h_0()
                        .child(self.graph_surface(cx))
                        .when_some(self.frame.edge, |body, edge| {
                            body.child(self.locations(edge, cx))
                        }),
                )
                .child(self.footer(window, cx))
                .into_any_element()
        };
        let card = ui::modal_card(v_flex(), cx)
            .id("code-graph-modal")
            .test_support()
            .role(Role::Dialog)
            .aria_label(tr!("code_graph.title"))
            .track_focus(&self.focus)
            .size_full()
            .occlude()
            .overflow_hidden()
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(self.header(window, cx))
            .when_some(
                self.debug
                    .data
                    .current
                    .filter(|_| !self.stale && self.blocked.is_none() && !self.loading_detail()),
                |card, frame| card.child(self.debug_bar(frame, window, cx)),
            )
            .child(body);
        let pad = (f32::from(window.viewport_size().width) * 0.025).clamp(8., 40.);
        div()
            .id("code-graph-overlay")
            .absolute()
            .inset_0()
            .occlude()
            .p(px(pad))
            .bg(black().opacity(0.35))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.dismiss(window, cx);
                    cx.stop_propagation();
                }),
            )
            .child(card)
    }
}
