use super::*;
use crate::app::code_graph::flow::FlowMode;
use pinara_core::code_graph::{FlowBranch, FlowKind, FlowNode};

fn kind_label(kind: FlowKind) -> &'static str {
    match kind {
        FlowKind::Entry => tr!("code_graph.flow_entry"),
        FlowKind::Exit => tr!("code_graph.flow_exit"),
        FlowKind::Statement => tr!("code_graph.flow_statement"),
        FlowKind::If | FlowKind::Switch => tr!("code_graph.flow_condition"),
        FlowKind::Loop => tr!("code_graph.flow_loop"),
        FlowKind::Case => tr!("code_graph.flow_case"),
        FlowKind::Return => tr!("code_graph.flow_return"),
        FlowKind::Break | FlowKind::Continue | FlowKind::Goto => tr!("code_graph.flow_jump"),
        FlowKind::Label => tr!("code_graph.flow_label"),
    }
}

fn branch_label(branch: FlowBranch) -> Option<&'static str> {
    match branch {
        FlowBranch::True => Some(tr!("code_graph.flow_true")),
        FlowBranch::False => Some(tr!("code_graph.flow_false")),
        FlowBranch::NoMatch => Some(tr!("code_graph.flow_no_match")),
        FlowBranch::Case | FlowBranch::Next => None,
    }
}

fn description(node: &FlowNode) -> String {
    let kind = kind_label(node.kind);
    if node.text.is_empty() {
        kind.to_owned()
    } else {
        format!("{kind} · {}", node.text)
    }
}

impl GraphPanel {
    pub(super) fn flow_button(&self, compact: bool, cx: &mut Context<Self>) -> Button {
        let reason = self.flow_disabled();
        Button::new("code-graph-flow")
            .small()
            .when(compact, |button| button.icon(PinaraIcon::GitBranch))
            .when(!compact, |button| button.label(tr!("code_graph.flow")))
            .tooltip(reason.unwrap_or_else(|| tr!("code_graph.flow_open")))
            .disabled(reason.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.toggle_flow(window, cx)))
    }

    pub(super) fn flow_summary(&self) -> String {
        let Some(id) = self.frame.selected else {
            return String::new();
        };
        let name = &self.frame.graph.nodes()[id].item.name;
        let Some(flow) = &self.flow else {
            return tr!("code_graph.flow_loading", name = name);
        };
        let file = self
            .context
            .root
            .as_ref()
            .and_then(|root| flow.path.strip_prefix(root).ok())
            .unwrap_or(&flow.path);
        let summary = tr!(
            "code_graph.flow_summary",
            name = name,
            file = file.display(),
            count = flow.graph.nodes.len()
        );
        if self.context.target.is_empty() {
            summary
        } else {
            format!("{summary} · {}", self.context.target)
        }
    }

    pub(super) fn flow_card(&self, flow: &FlowMode, id: NodeId, cx: &Context<Self>) -> NodeCard {
        let node = &flow.graph.nodes[id];
        let line = node.position.line + 1;
        let column = node.position.character + 1;
        let kind = kind_label(node.kind);
        let mut hint = format!(
            "{}\n{}:{line}:{column}",
            description(node),
            flow.path.display()
        );
        let subtitle = if node.expansion {
            hint.push('\n');
            hint.push_str(tr!("code_graph.flow_macro"));
            format!("{kind} · L{line} · {}", tr!("code_graph.flow_macro"))
        } else if matches!(node.kind, FlowKind::Entry | FlowKind::Exit) {
            format!("{} · L{line}", file_name(&flow.path))
        } else {
            format!("{kind} · L{line}")
        };
        let stripe = match node.kind {
            FlowKind::Entry | FlowKind::Exit => Some(cx.theme().primary),
            FlowKind::Loop | FlowKind::If | FlowKind::Switch => Some(cx.theme().info),
            FlowKind::Case | FlowKind::Label => Some(cx.theme().success),
            FlowKind::Break | FlowKind::Continue | FlowKind::Return | FlowKind::Goto => {
                Some(cx.theme().warning)
            }
            FlowKind::Statement => None,
        };
        NodeCard {
            title: if matches!(node.kind, FlowKind::Entry | FlowKind::Exit) {
                description(node)
            } else {
                node.text.clone()
            },
            subtitle,
            hint,
            linked: flow.selected.is_some_and(|other| {
                flow.graph.edges.iter().any(|edge| {
                    (edge.from == id && edge.to == other) || (edge.to == id && edge.from == other)
                })
            }),
            root: false,
            stripe,
        }
    }

    pub(super) fn flow_edge_label(
        &self,
        flow: &FlowMode,
        index: usize,
        pos: Point<Pixels>,
        zoom: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let edge = flow.graph.edges[index];
        let label = branch_label(edge.branch)?;
        let color = if edge.branch == FlowBranch::True {
            cx.theme().success
        } else {
            cx.theme().warning
        };
        let scale = zoom.clamp(0.72, 1.2);
        let width = px(if edge.branch == FlowBranch::NoMatch {
            76.
        } else {
            44.
        } * scale);
        let height = px(20. * scale);
        let primary = cx.theme().primary;
        let hint = description(&flow.graph.nodes[edge.to]);
        Some(
            h_flex()
                .id(("code-flow-branch", index))
                .test_support()
                .absolute()
                .left(pos.x - width / 2.)
                .top(pos.y - height / 2.)
                .w(width)
                .h(height)
                .justify_center()
                .items_center()
                .rounded(height / 2.)
                .bg(cx.theme().popover)
                .border_1()
                .border_color(color)
                .text_color(cx.theme().foreground)
                .text_size(px((11. * scale).max(9.)))
                .cursor_pointer()
                .hover(move |r| r.border_color(primary))
                .child(label)
                .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.focus.focus(window, cx);
                    this.center_on(edge.to, cx);
                    cx.stop_propagation();
                }))
                .into_any_element(),
        )
    }

    pub(super) fn flow_footer(
        &self,
        flow: &FlowMode,
        mut bar: gpui_kit::Div,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let detail = div()
            .id("code-flow-selection")
            .flex_1()
            .min_w_0()
            .mx_2()
            .truncate()
            .text_xs()
            .text_color(cx.theme().muted_foreground);
        let Some(id) = flow.selected else {
            return bar
                .child(detail.child(tr!("code_graph.flow_pick")))
                .into_any_element();
        };
        let node = &flow.graph.nodes[id];
        let label = format!("L{} · {}", node.position.line + 1, description(node));
        bar = bar.child(
            detail
                .child(label.clone())
                .tooltip(move |w, cx| Tooltip::new(label.clone()).build(w, cx)),
        );
        let mut steps = h_flex()
            .id(("code-flow-steps", id))
            .min_w_0()
            .max_w(px(if compact { 170. } else { 380. }))
            .overflow_x_scroll()
            .gap_1();
        for edge in flow.graph.edges.iter().filter(|e| e.from == id) {
            let to = edge.to;
            let target = &flow.graph.nodes[to];
            let step = if edge.branch == FlowBranch::Case {
                target.text.as_str()
            } else {
                branch_label(edge.branch).unwrap_or_else(|| tr!("code_graph.flow_next"))
            };
            steps = steps.child(
                Button::new(("code-flow-step", to))
                    .small()
                    .label(format!("{step} → L{}", target.position.line + 1))
                    .tooltip(description(target))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.center_on(to, cx);
                    })),
            );
        }
        bar.child(steps)
            .child(
                Button::new("code-graph-source")
                    .small()
                    .icon(PinaraIcon::External)
                    .when(!compact, |b| b.label(tr!("code_graph.open_source")))
                    .tooltip(tr!("code_graph.open_source"))
                    .on_click(cx.listener(move |this, _, window, cx| this.jump(id, window, cx))),
            )
            .into_any_element()
    }
}
