use super::*;
use crate::app::code_graph::sequence::SequenceMode;
use pinara_core::code_graph::{SequenceKind, SequenceLink, SequenceSite};

fn label(kind: SequenceKind) -> &'static str {
    match kind {
        SequenceKind::Function => tr!("code_graph.sequence_function"),
        SequenceKind::Task => tr!("code_graph.sequence_task"),
        SequenceKind::Callback => tr!("code_graph.sequence_callback"),
        SequenceKind::TaskAndCallback => tr!("code_graph.sequence_task_callback"),
        SequenceKind::CreateTask => tr!("code_graph.sequence_create"),
        SequenceKind::Register => tr!("code_graph.sequence_register"),
        SequenceKind::Send => tr!("code_graph.sequence_send"),
        SequenceKind::Receive => tr!("code_graph.sequence_receive"),
    }
}

fn location(site: &SequenceSite) -> String {
    format!(
        "{} · {}:{}:{}",
        site.function,
        site.path.display(),
        site.position.line + 1,
        site.position.character + 1
    )
}

impl SequenceMode {
    pub(super) fn matches(&self, id: NodeId, query: &str) -> bool {
        let event = &self.graph.events[id];
        [
            &event.api,
            &event.argument,
            &event.site.function,
            &self.graph.events[event.lane].site.function,
        ]
        .iter()
        .any(|s| s.to_lowercase().contains(query))
            || file_name(&event.site.path).to_lowercase().contains(query)
    }

    pub(super) fn guides(&self) -> Vec<(GraphPoint, GraphPoint)> {
        let mut guides = Vec::new();
        for node in &self.layout.nodes {
            let lane = self.graph.events[node.id].lane;
            if node.id == lane {
                guides.push((node.center, node.center));
            } else if let Some((_, last)) = guides.last_mut() {
                *last = node.center;
            }
        }
        guides.retain(|(a, b)| a != b);
        guides
    }

    fn peers(&self, id: NodeId) -> impl Iterator<Item = (NodeId, &SequenceLink)> {
        self.graph.links.iter().filter_map(move |link| {
            if link.from == id {
                Some((link.to, link))
            } else if link.to == id {
                Some((link.from, link))
            } else {
                None
            }
        })
    }

    fn evidence(&self, link: &SequenceLink) -> String {
        let from = &self.graph.events[link.from];
        if link.indirect {
            tr!("code_graph.sequence_alias", name = link.symbol)
        } else if from.kind == SequenceKind::Send {
            tr!("code_graph.sequence_shared", name = link.symbol)
        } else {
            tr!(
                "code_graph.sequence_registration",
                api = from.api,
                name = link.symbol
            )
        }
    }

    fn description(&self, id: NodeId) -> String {
        let event = &self.graph.events[id];
        let mut lines = vec![location(&event.site)];
        if id != event.lane {
            lines.insert(
                0,
                format!("{} · {}({})", label(event.kind), event.api, event.argument),
            );
        }
        if event.uncertain {
            lines.push(tr!("code_graph.sequence_unresolved").into());
        }
        for init in &event.initializers {
            lines.push(format!(
                "{} · {}",
                tr!("code_graph.sequence_initializer"),
                location(init)
            ));
        }
        lines.extend(event.via.iter().map(location));
        let count = self.peers(id).count();
        if count > 1 {
            lines.push(tr!("code_graph.sequence_candidates", count = count));
        } else if let Some((_, link)) = self.peers(id).next() {
            lines.push(self.evidence(link));
        } else if matches!(event.kind, SequenceKind::Send | SequenceKind::Receive) {
            lines.push(tr!("code_graph.sequence_none").into());
        }
        lines.join("\n")
    }
}

impl GraphPanel {
    pub(super) fn sequence_button(&self, window: &Window, cx: &mut Context<Self>) -> Button {
        let disabled = self.sequence_disabled();
        Button::new("code-graph-sequence")
            .small()
            .icon(PinaraIcon::Layers)
            .when(window.viewport_size().width >= px(960.), |b| {
                b.label(tr!("code_graph.sequence"))
            })
            .tooltip(disabled.unwrap_or_else(|| tr!("code_graph.sequence_open")))
            .disabled(disabled.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.toggle_sequence(window, cx)))
    }

    pub(super) fn sequence_summary(&self) -> String {
        let Some(mode) = &self.sequence else {
            return if let Some(GraphProgress::Sources(done, total)) = self.progress {
                tr!("code_graph.sources", done = done, total = total)
            } else {
                tr!("code_graph.sequence_loading").into()
            };
        };
        let graph = &mode.graph;
        let lanes = graph
            .events
            .iter()
            .enumerate()
            .filter(|(i, e)| *i == e.lane)
            .count();
        let mut parts = vec![tr!(
            "code_graph.sequence_summary",
            lanes = lanes,
            events = graph.events.len() - lanes,
            links = graph.links.len()
        )];
        if graph.limited {
            parts.push(tr!("code_graph.limited").into());
        }
        if mode.skipped > 0 {
            parts.push(tr!("code_graph.partial", count = mode.skipped));
        }
        if !self.context.target.is_empty() {
            parts.push(self.context.target.clone());
        }
        if mode.folder_scope {
            parts.push(tr!("code_graph.folder_scope").into());
        }
        if self.context.conflicting_files > 0 {
            parts.push(tr!(
                "code_graph.conflicts",
                count = self.context.conflicting_files
            ));
        }
        parts.join(" · ")
    }

    pub(super) fn sequence_card(
        &self,
        mode: &SequenceMode,
        id: NodeId,
        cx: &Context<Self>,
    ) -> NodeCard {
        let event = &mode.graph.events[id];
        let entry = event.lane == id;
        let title = if entry {
            event.site.function.clone()
        } else {
            format!("{} · {}", label(event.kind), event.argument)
        };
        let line = event.site.position.line + 1;
        let subtitle = if entry {
            format!(
                "{} · {} · L{line}",
                label(event.kind),
                file_name(&event.site.path)
            )
        } else if event.uncertain {
            format!(
                "{} · {} · L{line}",
                tr!("code_graph.sequence_possible"),
                event.api
            )
        } else {
            format!("{} · {} · L{line}", event.site.function, event.api)
        };
        let color = if event.uncertain {
            cx.theme().warning
        } else {
            match event.kind {
                SequenceKind::Send => cx.theme().info,
                SequenceKind::Receive => cx.theme().success,
                SequenceKind::Register | SequenceKind::CreateTask => cx.theme().muted_foreground,
                _ => cx.theme().primary,
            }
        };
        NodeCard {
            title,
            subtitle,
            hint: mode.description(id),
            root: entry,
            stripe: Some(color),
            linked: mode.peers(id).any(|(peer, _)| Some(peer) == mode.selected),
        }
    }

    pub(super) fn sequence_edge_label(
        &self,
        mode: &SequenceMode,
        index: usize,
        pos: Point<Pixels>,
        zoom: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let link = &mode.graph.links[index];
        let from = &mode.graph.events[link.from];
        let to = &mode.graph.events[link.to];
        let highlighted = mode
            .selected
            .is_some_and(|id| id == link.from || id == link.to);
        let text = if link.indirect {
            tr!("code_graph.sequence_possible")
        } else if from.kind == SequenceKind::Send {
            tr!("code_graph.sequence_queue")
        } else {
            label(from.kind)
        };
        let hint = format!(
            "{}\n{}\n→ {}",
            mode.evidence(link),
            location(&from.site),
            location(&to.site)
        );
        let width = px(126. * zoom);
        let height = px(23. * zoom);
        let color = cx.theme().primary;
        let edge = (link.from, link.to);
        h_flex()
            .id(("code-sequence-link", index))
            .test_support()
            .absolute()
            .left(pos.x - width / 2.)
            .top(pos.y - height / 2.)
            .w(width)
            .h(height)
            .justify_center()
            .rounded(height / 2.)
            .bg(cx.theme().popover)
            .border_1()
            .border_color(if highlighted {
                color
            } else {
                cx.theme().border
            })
            .cursor_pointer()
            .hover(move |e| e.border_color(color))
            .child(
                div()
                    .min_w_0()
                    .px_1()
                    .truncate()
                    .text_size(px((11. * zoom).max(9.)))
                    .child(text),
            )
            .tooltip(move |w, cx| Tooltip::new(hint.clone()).build(w, cx))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus.focus(window, cx);
                this.pick_edge(edge, window, cx);
                cx.stop_propagation();
            }))
            .into_any_element()
    }

    pub(super) fn sequence_footer(
        &self,
        mode: &SequenceMode,
        mut bar: gpui_kit::Div,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let detail = div()
            .id("code-sequence-selection")
            .flex_1()
            .min_w_0()
            .mx_2()
            .truncate()
            .text_xs()
            .text_color(cx.theme().muted_foreground);
        let Some(id) = mode.selected else {
            return bar
                .child(detail.child(tr!("code_graph.sequence_pick")))
                .into_any_element();
        };
        let event = &mode.graph.events[id];
        let peers = mode.peers(id).collect::<Vec<_>>();
        let hint = mode.description(id);
        let status = match peers.as_slice() {
            [] if event.uncertain => tr!("code_graph.sequence_unresolved").to_owned(),
            [] if matches!(event.kind, SequenceKind::Send | SequenceKind::Receive) => {
                tr!("code_graph.sequence_none").to_owned()
            }
            [] => location(&event.site),
            [(_, link)] => mode.evidence(link),
            _ => tr!("code_graph.sequence_candidates", count = peers.len()),
        };
        bar = bar.child(
            detail
                .child(status)
                .tooltip(move |w, cx| Tooltip::new(hint.clone()).build(w, cx)),
        );
        let mut steps = h_flex()
            .id(("code-sequence-steps", id))
            .gap_1()
            .min_w_0()
            .max_w(px(if compact { 220. } else { 540. }))
            .overflow_x_scroll();
        for (peer, link) in peers {
            let other = &mode.graph.events[peer];
            let line = other.site.position.line + 1;
            let entry = &mode.graph.events[other.lane].site.function;
            let name = &other.site.function;
            let context = if name == entry {
                name.clone()
            } else {
                format!("{entry} · {name}")
            };
            let arrow = if link.from == peer { "←" } else { "→" };
            let hint = format!(
                "{}\n{}\n{}",
                tr!("code_graph.sequence_peer", name = name, line = line),
                mode.evidence(link),
                location(&other.site)
            );
            steps = steps.child(
                Button::new(("code-sequence-peer", peer))
                    .small()
                    .label(format!("{arrow} {context} · L{line}"))
                    .tooltip(hint)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.center_on(peer, cx);
                    })),
            );
        }
        for (index, site) in event.initializers.iter().chain(&event.via).enumerate() {
            let reason = if index < event.initializers.len() {
                tr!("code_graph.sequence_initializer").to_owned()
            } else {
                tr!("code_graph.sequence_call", name = site.function)
            };
            let site = site.clone();
            steps = steps.child(
                Button::new(("code-sequence-evidence", index))
                    .small()
                    .label(format!("{} · L{}", site.function, site.position.line + 1))
                    .tooltip(format!("{reason}\n{}", location(&site)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.navigate(&site.path, site.position, window, cx)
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
