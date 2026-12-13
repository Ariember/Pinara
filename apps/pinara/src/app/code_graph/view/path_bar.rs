use super::*;
use crate::app::code_graph::paths::PathMode;
use pinara_core::code_graph::{MAX_PATH_CHECKS, MAX_PATH_HOPS, MAX_PATHS, PathLimit};

impl PathMode {
    pub(in crate::app::code_graph) fn status(&self) -> String {
        match (self.start, self.end) {
            (None, None) => return tr!("code_graph.pick_endpoints").into(),
            (None, _) => return tr!("code_graph.pick_start").into(),
            (_, None) => return tr!("code_graph.pick_end").into(),
            (Some(a), Some(b)) if a == b => return tr!("code_graph.different_endpoints").into(),
            _ if self.searching() => return tr!("code_graph.paths_searching").into(),
            _ => {}
        }
        let mut label = if let Some(path) = self.result.paths.get(self.index) {
            tr!(
                "code_graph.path_candidate",
                index = self.index + 1,
                count = self.result.paths.len(),
                hops = path.len() - 1
            )
        } else if self.result.truncated.is_some() {
            tr!("code_graph.path_unresolved").into()
        } else {
            tr!("code_graph.no_path").into()
        };
        if let Some(limit) = self.result.truncated {
            let reason = match limit {
                PathLimit::Results => tr!("code_graph.path_count_limit", limit = MAX_PATHS),
                PathLimit::Hops => tr!("code_graph.path_hop_limit", limit = MAX_PATH_HOPS),
                PathLimit::EdgeChecks => tr!("code_graph.path_work_limit", limit = MAX_PATH_CHECKS),
                PathLimit::Interrupted => tr!("code_graph.path_timeout").into(),
            };
            label.push_str(" · ");
            label.push_str(&reason);
        }
        label
    }
}

impl GraphPanel {
    pub(in crate::app::code_graph) fn fit_path(&mut self) {
        let path = self.current_path();
        let Some(&start) = path.first() else { return };
        let bounds = self.canvas_bounds.get();
        let mut min = GraphPoint {
            x: f32::MAX,
            y: f32::MAX,
        };
        let mut max = GraphPoint::default();
        for &id in path {
            let Some(center) = self.frame.layout.position(id) else {
                return;
            };
            min.x = min.x.min(center.x);
            min.y = min.y.min(center.y);
            max.x = max.x.max(center.x);
            max.y = max.y.max(center.y);
        }
        let width = max.x - min.x + NODE_WIDTH + 80.;
        let height = max.y - min.y + NODE_HEIGHT + 80.;
        let zoom = (f32::from(bounds.size.width).max(1.) / width)
            .min(f32::from(bounds.size.height).max(1.) / height)
            .min(1.);
        if self.frame.selected.is_none_or(|id| !path.contains(&id)) {
            self.frame.selected = Some(start);
        }
        self.reveal_path_step();
        self.frame.camera = Some(Camera {
            center: GraphPoint {
                x: (min.x + max.x) / 2.,
                y: (min.y + max.y) / 2.,
            },
            zoom,
        });
    }

    pub(super) fn path_toggle(&self, cx: &mut Context<Self>) -> Button {
        let active = self.paths.is_some();
        let busy = !active && self.any_busy();
        Button::new("code-graph-paths")
            .small()
            .when(active, |b| b.primary())
            .label(if active {
                tr!("code_graph.exit_paths")
            } else {
                tr!("code_graph.find_paths")
            })
            .disabled(busy)
            .tooltip(if active {
                format!("{} (Esc)", tr!("code_graph.exit_paths"))
            } else if busy {
                tr!("code_graph.paths_wait").into()
            } else {
                tr!("code_graph.find_paths_hint").into()
            })
            .on_click(cx.listener(|this, _, window, cx| {
                this.focus.focus(window, cx);
                this.toggle_paths(cx);
            }))
    }

    pub(super) fn path_bar(&self, paths: &PathMode, cx: &mut Context<Self>) -> AnyElement {
        let status = paths.status();
        let info = format!("{status}\n{}", tr!("code_graph.path_scope_hint"));
        let mut bar = h_flex()
            .id("code-graph-path-bar")
            .test_support()
            .w_full()
            .h(px(44.))
            .flex_shrink_0()
            .items_center()
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border);
        for (start, endpoint, id, label, key) in [
            (
                true,
                paths.start,
                "code-graph-path-start",
                tr!("code_graph.set_start"),
                "S",
            ),
            (
                false,
                paths.end,
                "code-graph-path-end",
                tr!("code_graph.set_end"),
                "T",
            ),
        ] {
            if !start {
                bar = bar.child(
                    Button::new("code-graph-path-swap")
                        .ghost()
                        .small()
                        .label("⇄")
                        .tooltip(tr!("code_graph.swap"))
                        .disabled(paths.start == paths.end)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.focus.focus(window, cx);
                            this.swap_endpoints(cx);
                        })),
                );
            }
            let hint = if self.frame.selected.is_none() {
                tr!("code_graph.no_selection").into()
            } else {
                format!("{label} ({key})")
            };
            let name = div()
                .flex_1()
                .min_w_0()
                .max_w(px(180.))
                .truncate()
                .text_sm();
            let name = if let Some(node_id) = endpoint {
                let node = &self.frame.graph.nodes()[node_id];
                let detail = self.label_for(&node.item, node.signature.as_deref());
                name.id(("code-graph-endpoint", start as usize))
                    .cursor_pointer()
                    .tooltip(move |w, cx| Tooltip::new(detail.clone()).build(w, cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.center_on(node_id, cx);
                    }))
                    .child(node.item.name.clone())
                    .into_any_element()
            } else {
                name.text_color(cx.theme().muted_foreground)
                    .child("—")
                    .into_any_element()
            };
            bar = bar
                .child(
                    Button::new(id)
                        .small()
                        .label(label)
                        .tooltip(hint)
                        .disabled(self.frame.selected.is_none())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.focus.focus(window, cx);
                            this.set_endpoint(start, cx);
                        })),
                )
                .child(name);
        }
        bar.child(
            div()
                .id("code-graph-path-status")
                .test_support()
                .min_w_0()
                .flex_1()
                .truncate()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .tooltip(move |w, cx| Tooltip::new(info.clone()).build(w, cx))
                .child(status),
        )
        .when(paths.result.paths.len() > 1, |bar| {
            bar.child(
                Button::new("code-graph-path-prev")
                    .ghost()
                    .small()
                    .icon(PinaraIcon::ArrowUp)
                    .tooltip(tr!("code_graph.previous_path"))
                    .on_click(cx.listener(|this, _, _, cx| this.change_path(true, cx))),
            )
            .child(
                Button::new("code-graph-path-next")
                    .ghost()
                    .small()
                    .icon(PinaraIcon::ArrowDown)
                    .tooltip(tr!("code_graph.next_path"))
                    .on_click(cx.listener(|this, _, _, cx| this.change_path(false, cx))),
            )
        })
        .into_any_element()
    }

    pub(super) fn path_steps(&self, paths: &PathMode, cx: &mut Context<Self>) -> AnyElement {
        let path = self.current_path();
        let mut steps = h_flex()
            .id("code-graph-path-steps")
            .test_support()
            .min_w_0()
            .flex_1()
            .overflow_x_scroll()
            .track_scroll(&paths.steps)
            .items_center()
            .mx_2()
            .gap_1();
        for (i, &id) in path.iter().enumerate() {
            let node = &self.frame.graph.nodes()[id];
            if i > 0 {
                let edge = (path[i - 1], id);
                let count = self.frame.graph.sites(edge).len();
                steps = steps.child(
                    Button::new(("code-graph-path-edge", i))
                        .xsmall()
                        .label(format!("→ {count}"))
                        .tooltip(tr!("code_graph.sites", count = count))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.focus.focus(window, cx);
                            this.pick_edge(edge, window, cx);
                        })),
                );
            }
            steps = steps.child(
                Button::new(("code-graph-path-node", i))
                    .ghost()
                    .small()
                    .when(self.frame.selected == Some(id), |b| b.primary())
                    .label(node.item.name.clone())
                    .tooltip(self.label_for(&node.item, node.signature.as_deref()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.center_on(id, cx);
                    })),
            );
        }
        steps.into_any_element()
    }
}
