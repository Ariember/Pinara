use super::*;
use pinara_engine::debug::{FrameContext, StackFrame};

fn frame_label(frame: &StackFrame) -> String {
    let name = frame
        .function
        .as_deref()
        .unwrap_or(tr!("devices.debug.unknown_function"));
    let location = frame
        .source
        .as_ref()
        .map(|s| format!("{}:{}", s.path.display(), s.line))
        .or_else(|| frame.address.clone())
        .unwrap_or_default();
    format!("#{} {name} · {location}", frame.level)
}

impl GraphPanel {
    pub(super) fn debug_bar(
        &self,
        current: FrameContext,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let debug = &self.debug;
        let data = &debug.data;
        let compact = window.viewport_size().width < px(820.);
        let thread = data.thread_id.as_ref().map_or_else(
            || tr!("devices.debug.section_call_stack").to_owned(),
            |id| tr!("code_graph.debug_thread", id = id),
        );
        let mut hint = tr!("code_graph.debug_hint").to_owned();
        if data.frames.len() == 64 {
            hint.push('\n');
            hint.push_str(tr!("devices.debug.max_frames_hint"));
        }
        if let Some(error) = &data.error {
            hint.push('\n');
            hint.push_str(error);
        }
        let mut frames = h_flex()
            .id("code-graph-debug-frames")
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .track_scroll(&debug.scroll)
            .gap_1();
        for frame in &data.frames {
            let level = frame.level;
            let target = FrameContext { level, ..current };
            let name = frame
                .function
                .as_deref()
                .unwrap_or(tr!("devices.debug.unknown_function"));
            let label = if let Some(source) = &frame.source {
                format!("#{level} {name} · L{}", source.line)
            } else {
                format!("#{level} {name}")
            };
            frames = frames.child(
                Button::new(("code-graph-frame", level as usize))
                    .ghost()
                    .small()
                    .flex_shrink_0()
                    .when(level == current.level, |b| b.primary())
                    .label(label)
                    .tooltip(frame_label(frame))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.choose_debug_frame(target, cx);
                    })),
            );
        }
        let mapped = debug.levels.contains_key(&current.level);
        let can_open = !data.source_changed
            && data.current_source().is_some_and(|loc| {
                self.context
                    .wb
                    .read_with(cx, |wb, _| wb.can_navigate_debug_source(loc))
                    .unwrap_or(false)
            });
        let reason = if data.source_changed {
            Some(tr!("code_graph.debug_stale"))
        } else if data.loading {
            Some(tr!("devices.debug.loading_call_stack"))
        } else if data.frames.is_empty() {
            Some(tr!("devices.debug.no_frames"))
        } else if !mapped {
            Some(if debug.fetch.is_some() {
                tr!("code_graph.loading")
            } else if !can_open {
                tr!("code_graph.debug_no_source")
            } else {
                tr!("code_graph.debug_unmapped")
            })
        } else {
            None
        };
        h_flex()
            .id("code-graph-debug")
            .test_support()
            .w_full()
            .h(px(40.))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .id("code-graph-thread")
                    .gap_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(
                        Icon::new(PinaraIcon::Pause)
                            .small()
                            .text_color(cx.theme().warning),
                    )
                    .child(thread)
                    .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx)),
            )
            .child(frames)
            .when_some(reason, |bar, reason| {
                bar.child(
                    div()
                        .id("code-graph-debug-status")
                        .test_support()
                        .min_w_0()
                        .max_w(px(if compact { 112. } else { 280. }))
                        .text_xs()
                        .truncate()
                        .text_color(cx.theme().muted_foreground)
                        .child(reason)
                        .tooltip(move |window, cx| Tooltip::new(reason).build(window, cx)),
                )
            })
            .child(
                Button::new("code-graph-debug-locate")
                    .ghost()
                    .small()
                    .icon(PinaraIcon::Locate)
                    .tooltip(if mapped {
                        tr!("code_graph.debug_locate")
                    } else {
                        reason.unwrap_or(tr!("code_graph.debug_unmapped"))
                    })
                    .disabled(!mapped)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.center_debug_frame(cx);
                    })),
            )
            .child(
                Button::new("code-graph-debug-source")
                    .ghost()
                    .small()
                    .icon(PinaraIcon::FileCode)
                    .when(!compact, |b| b.label(tr!("code_graph.debug_source")))
                    .tooltip(if can_open {
                        tr!("code_graph.debug_open")
                    } else if data.source_changed {
                        tr!("code_graph.debug_stale")
                    } else {
                        tr!("code_graph.debug_no_source")
                    })
                    .disabled(!can_open)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.debug.data.current == Some(current)
                            && !this.stale
                            && !this.context.cancel.is_cancelled()
                        {
                            let _ = this.context.wb.update(cx, |wb, cx| {
                                wb.open_graph_frame_source(current, window, cx);
                            });
                        }
                    })),
            )
            .into_any_element()
    }

    /// Keep short stacks in view when a modest zoom-out suffices. For a
    /// deep stack keep the current frame readable and the strip navigable.
    pub(super) fn stack_camera(&self, center: GraphPoint) -> Camera {
        let bounds = self.canvas_bounds.get();
        let mut zoom = 1.0_f32;
        for node in &self.frame.layout.nodes {
            if self
                .debug
                .marks
                .get(&node.id)
                .is_some_and(|m| !m.levels.is_empty())
            {
                let width = 2. * (node.center.x - center.x).abs() + NODE_WIDTH + 36.;
                let height = 2. * (node.center.y - center.y).abs() + NODE_HEIGHT + 36.;
                zoom = zoom
                    .min(f32::from(bounds.size.width) / width)
                    .min(f32::from(bounds.size.height) / height);
            }
        }
        Camera {
            center,
            zoom: if zoom < 0.77 { 0.9 } else { zoom },
        }
    }

    pub(super) fn debug_badges(
        &self,
        id: NodeId,
        zoom: f32,
        hint: &mut String,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let mark = self.debug.marks.get(&id)?;
        let data = &self.debug.data;
        let mut badges = h_flex().gap(px(5. * zoom)).flex_shrink_0();
        if let Some(&first) = mark.levels.first() {
            let current = data
                .current
                .filter(|frame| mark.levels.contains(&frame.level));
            let mut label = current.map_or_else(
                || format!("#{first}"),
                |frame| format!("→ #{}", frame.level),
            );
            if mark.levels.len() > 1 {
                label.push_str(&format!(" +{}", mark.levels.len() - 1));
            }
            for frame in data
                .frames
                .iter()
                .filter(|f| mark.levels.contains(&f.level))
            {
                hint.push('\n');
                if Some(frame.level) == current.map(|c| c.level) {
                    hint.push_str(&tr!("code_graph.debug_frame", level = frame.level));
                    hint.push_str(" · ");
                }
                hint.push_str(&frame_label(frame));
            }
            badges = badges.child(
                div()
                    .id(("code-graph-stack-mark", id))
                    .test_support()
                    .rounded(px(4. * zoom))
                    .px(px(4. * zoom))
                    .text_size(px((11.5 * zoom).max(9.)))
                    .line_height(px((17. * zoom).max(11.)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .bg(cx
                        .theme()
                        .warning
                        .opacity(if current.is_some() { 0.32 } else { 0.15 }))
                    .child(label),
            );
        }
        if !mark.breakpoints.is_empty() {
            let bound = mark
                .breakpoints
                .iter()
                .any(|&index| data.breakpoints[index].is_bound());
            hint.push('\n');
            hint.push_str(&tr!(
                "devices.debug.breakpoints",
                count = mark.breakpoints.len()
            ));
            for &index in &mark.breakpoints {
                let bp = &data.breakpoints[index];
                let requested = bp.requested();
                let status = bp.status(self.context.root.as_deref());
                hint.push_str(&format!(
                    "\n{}:{} · {status}",
                    requested.path.display(),
                    requested.line
                ));
            }
            let red = cx.theme().danger;
            badges = badges.child(
                div()
                    .id(("code-graph-breakpoint-mark", id))
                    .test_support()
                    .size(px((9. * zoom).max(5.)))
                    .rounded_full()
                    .border_1()
                    .border_color(red)
                    .when(bound, |dot| dot.bg(red)),
            );
        }
        Some(badges.into_any_element())
    }
}
