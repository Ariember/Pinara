//! Top-level Mermaid layout dispatcher plus dedicated engines for
//! **Sequence**, **Pie**, **Mindmap**, and **Gantt** diagrams.

use std::f32::consts::PI;

use gpui_kit::{FontWeight, Window, transparent_black};

use super::ast::{
    ArrowEnd, GanttDiagram, GanttTaskStatus, MermaidDiagram, MindmapDiagram, MindmapNode,
    NodeShape, ParticipantKind, PieDiagram, SeqItem, SeqNotePosition, SequenceDiagram,
};
use super::canvas::{
    CanvasOp, DrawCmd, MeasuredTextBlock, MermaidCanvas, emit_actor_figure, emit_arrow_marker,
    emit_centered_text, emit_left_text, emit_node_shape, emit_pie_wedge, emit_polygon,
    measure_text_block, rgb_hex, shape_line,
};
use super::layered::{layout_class, layout_er, layout_flowchart, layout_state};
use super::parser::format_epoch_day_md;
use crate::text_shaper::{GpuiTextShaper, TextShaper};
use crate::theme::MermaidTheme;

/// Lays out any parsed [`MermaidDiagram`] into a native GPUI [`MermaidCanvas`].
pub fn layout_mermaid(
    diagram: &MermaidDiagram,
    theme: &MermaidTheme,
    scale: f32,
    window: &mut Window,
) -> MermaidCanvas {
    layout_mermaid_with(diagram, theme, scale, &GpuiTextShaper(window))
}

/// Backend-neutral Mermaid diagram layout shared between GPUI preview and PDF export.
pub fn layout_mermaid_with<S: TextShaper + ?Sized>(
    diagram: &MermaidDiagram,
    theme: &MermaidTheme,
    scale: f32,
    shaper: &S,
) -> MermaidCanvas<S::Line> {
    let scale = scale.clamp(0.5, 2.5);
    match diagram {
        MermaidDiagram::Flowchart(d) => layout_flowchart(d, theme, scale, shaper),
        MermaidDiagram::Sequence(d) => layout_sequence(d, theme, scale, shaper),
        MermaidDiagram::State(d) => layout_state(d, theme, scale, shaper),
        MermaidDiagram::Class(d) => layout_class(d, theme, scale, shaper),
        MermaidDiagram::Er(d) => layout_er(d, theme, scale, shaper),
        MermaidDiagram::Pie(d) => layout_pie(d, theme, scale, shaper),
        MermaidDiagram::Mindmap(d) => layout_mindmap(d, theme, scale, shaper),
        MermaidDiagram::Gantt(d) => layout_gantt(d, theme, scale, shaper),
    }
}

// ============================================================================
// Sequence Diagram Layout
// ============================================================================

fn layout_sequence<S: TextShaper + ?Sized>(
    diag: &SequenceDiagram,
    theme: &MermaidTheme,
    scale: f32,
    shaper: &S,
) -> MermaidCanvas<S::Line> {
    let n = diag.participants.len();
    if n == 0 {
        return MermaidCanvas::default();
    }

    let pad = 24.0 * scale;
    let font_size = 12.6 * scale;
    let msg_font_size = 11.8 * scale;

    // 1. Measure participant headers
    let mut header_blocks = Vec::with_capacity(n);
    let mut box_widths = Vec::with_capacity(n);
    let mut max_header_h = 38.0 * scale;

    for p in &diag.participants {
        let tb = measure_text_block(
            &p.label,
            font_size,
            160.0 * scale,
            FontWeight::SEMIBOLD,
            false,
            false,
            theme.node_text,
            theme,
            shaper,
        );
        let bw = (tb.width + 28.0 * scale).max(88.0 * scale);
        let bh = match p.kind {
            ParticipantKind::Participant => (tb.height + 16.0 * scale).max(38.0 * scale),
            ParticipantKind::Actor => 36.0 * scale + tb.height + 10.0 * scale,
        };
        max_header_h = max_header_h.max(bh);
        box_widths.push(bw);
        header_blocks.push(tb);
    }

    // 2. Solve horizontal lifeline column centers so no message label overflows between columns
    let mut min_span: Vec<Vec<f32>> = vec![vec![0.0; n]; n];
    for i in 0..n.saturating_sub(1) {
        let base_gap = (box_widths[i] + box_widths[i + 1]) * 0.5 + 36.0 * scale;
        min_span[i][i + 1] = base_gap.max(132.0 * scale);
    }

    let mut right_overhang = 0.0f32;
    let mut left_overhang = 0.0f32;
    collect_seq_spacing(
        &diag.items,
        n,
        msg_font_size,
        theme,
        scale,
        shaper,
        &mut min_span,
        &mut left_overhang,
        &mut right_overhang,
    );

    let mut col_x = vec![0.0f32; n];
    col_x[0] = pad + left_overhang.max(box_widths[0] * 0.5);
    for j in 1..n {
        let mut xj = col_x[j - 1] + min_span[j - 1][j];
        for i in 0..j {
            if min_span[i][j] > 0.0 {
                xj = xj.max(col_x[i] + min_span[i][j]);
            }
        }
        col_x[j] = xj;
    }

    let title_block = diag.title.as_ref().map(|t| {
        measure_text_block(
            t,
            15.0 * scale,
            600.0 * scale,
            FontWeight::SEMIBOLD,
            false,
            false,
            theme.title_text,
            theme,
            shaper,
        )
    });
    let title_h = title_block
        .as_ref()
        .map_or(0.0, |tb| tb.height + 16.0 * scale);

    let header_top = pad + title_h;
    let lifeline_start_y = header_top + max_header_h;

    // 3. Emit rows recursively into foreground (messages/notes) & background (block frames)
    let mut bg_ops = Vec::new();
    let mut fg_ops = Vec::new();
    let mut cur_y = lifeline_start_y + 22.0 * scale;
    let mut active_stacks: Vec<Vec<f32>> = vec![Vec::new(); n];
    let mut activation_bars: Vec<(usize, usize, f32, f32)> = Vec::new();
    let mut msg_seq = 0usize;

    let mut seq_ctx = SeqEmitCtx {
        col_x: &col_x,
        box_widths: &box_widths,
        autonumber: diag.autonumber,
        msg_font_size,
        theme,
        scale,
        bg_ops: &mut bg_ops,
        fg_ops: &mut fg_ops,
        active_stacks: &mut active_stacks,
        activation_bars: &mut activation_bars,
        msg_seq: &mut msg_seq,
    };
    emit_seq_items(&diag.items, &mut cur_y, 0, &mut seq_ctx, shaper);

    // Close any still-open activations cleanly at the bottom of the lifeline
    let lifeline_end_y = cur_y + 18.0 * scale;
    for (p_idx, stack) in active_stacks.iter_mut().enumerate() {
        while let Some(start_y) = stack.pop() {
            activation_bars.push((p_idx, stack.len(), start_y, lifeline_end_y - 8.0 * scale));
        }
    }

    let footer_top = lifeline_end_y;
    let content_right = (col_x[n - 1] + right_overhang.max(box_widths[n - 1] * 0.5)) + pad;
    let total_w = content_right.max(title_block.as_ref().map_or(0.0, |tb| tb.width + pad * 2.0));
    let total_h = footer_top + max_header_h + pad;

    let mut ops = Vec::new();

    // Title
    if let Some(tb) = title_block {
        let tx = (total_w - tb.width) * 0.5;
        emit_left_text(&mut ops, tb, tx, pad * 0.75);
    }

    // Control block frames behind lifelines
    ops.extend(bg_ops);

    // Dashed vertical lifelines
    for &cx in &col_x {
        ops.push(CanvasOp::StrokePath {
            cmds: vec![
                DrawCmd::MoveTo(cx, lifeline_start_y),
                DrawCmd::LineTo(cx, lifeline_end_y),
            ],
            width: 1.25 * scale,
            color: theme.seq_lifeline,
            dash: Some((5.0 * scale, 4.0 * scale)),
        });
    }

    // Activation bars along lifelines
    let act_w = 10.0 * scale;
    for (p_idx, depth, y0, y1) in activation_bars {
        let x = col_x[p_idx] - act_w * 0.5 + depth as f32 * 3.5 * scale;
        let h = (y1 - y0).max(16.0 * scale);
        ops.push(CanvasOp::Quad {
            x,
            y: y0,
            width: act_w,
            height: h,
            fill: theme.seq_activation_bg,
            border_color: theme.seq_activation_border,
            border_width: 1.2 * scale,
            corner_radius: 2.5 * scale,
        });
    }

    // Top & bottom participant boxes / actors
    for (i, p) in diag.participants.iter().enumerate() {
        let cx = col_x[i];
        let bw = box_widths[i];
        for &box_y in &[header_top, footer_top] {
            let tb = measure_text_block(
                &p.label,
                font_size,
                160.0 * scale,
                FontWeight::SEMIBOLD,
                false,
                false,
                theme.node_text,
                theme,
                shaper,
            );
            match p.kind {
                ParticipantKind::Participant => {
                    let bh = (tb.height + 16.0 * scale).max(38.0 * scale);
                    let y = box_y + (max_header_h - bh) * 0.5;
                    ops.push(CanvasOp::Quad {
                        x: cx - bw * 0.5,
                        y,
                        width: bw,
                        height: bh,
                        fill: theme.node_bg,
                        border_color: theme.node_border,
                        border_width: 1.45 * scale,
                        corner_radius: 7.0 * scale,
                    });
                    emit_centered_text(&mut ops, tb, cx - bw * 0.5, y, bw, bh);
                }
                ParticipantKind::Actor => {
                    emit_actor_figure(
                        &mut ops,
                        cx,
                        box_y + 2.0 * scale,
                        scale,
                        theme.node_border,
                        theme.node_bg,
                    );
                    let lbl_y = box_y + 38.0 * scale;
                    emit_centered_text(
                        &mut ops,
                        tb,
                        cx - bw * 0.5,
                        lbl_y,
                        bw,
                        max_header_h - 38.0 * scale,
                    );
                }
            }
        }
    }

    // Messages, arrows & notes on top
    ops.extend(fg_ops);
    let _ = header_blocks;

    MermaidCanvas {
        width: total_w.ceil(),
        height: total_h.ceil(),
        ops,
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_seq_spacing<S: TextShaper + ?Sized>(
    items: &[SeqItem],
    n: usize,
    msg_font_size: f32,
    theme: &MermaidTheme,
    scale: f32,
    shaper: &S,
    min_span: &mut [Vec<f32>],
    left_overhang: &mut f32,
    right_overhang: &mut f32,
) {
    for item in items {
        match item {
            SeqItem::Message {
                from, to, label, ..
            } => {
                let tb = measure_text_block(
                    label,
                    msg_font_size,
                    260.0 * scale,
                    FontWeight::NORMAL,
                    false,
                    false,
                    theme.node_text,
                    theme,
                    shaper,
                );
                if from == to {
                    let needed = tb.width + 64.0 * scale;
                    if *from + 1 < n {
                        min_span[*from][*from + 1] = min_span[*from][*from + 1].max(needed);
                    } else {
                        *right_overhang = right_overhang.max(needed);
                    }
                } else {
                    let lo = (*from).min(*to);
                    let hi = (*from).max(*to);
                    min_span[lo][hi] = min_span[lo][hi].max(tb.width + 44.0 * scale);
                }
            }
            SeqItem::Note {
                position,
                participants,
                text,
            } => {
                let tb = measure_text_block(
                    text,
                    11.4 * scale,
                    190.0 * scale,
                    FontWeight::NORMAL,
                    false,
                    false,
                    theme.note_text,
                    theme,
                    shaper,
                );
                let nw = tb.width + 26.0 * scale;
                if let Some(&first) = participants.first() {
                    match position {
                        SeqNotePosition::RightOf => {
                            if first + 1 < n {
                                min_span[first][first + 1] =
                                    min_span[first][first + 1].max(nw + 28.0 * scale);
                            } else {
                                *right_overhang = right_overhang.max(nw + 22.0 * scale);
                            }
                        }
                        SeqNotePosition::LeftOf => {
                            if first > 0 {
                                min_span[first - 1][first] =
                                    min_span[first - 1][first].max(nw + 28.0 * scale);
                            } else {
                                *left_overhang = left_overhang.max(nw + 22.0 * scale);
                            }
                        }
                        SeqNotePosition::Over => {
                            let lo = participants.iter().copied().min().unwrap_or(first);
                            let hi = participants.iter().copied().max().unwrap_or(first);
                            if lo == hi {
                                if lo == 0 {
                                    *left_overhang = left_overhang.max(nw * 0.5 + 8.0 * scale);
                                }
                                if hi + 1 == n {
                                    *right_overhang = right_overhang.max(nw * 0.5 + 8.0 * scale);
                                }
                            } else {
                                min_span[lo][hi] = min_span[lo][hi].max(nw + 16.0 * scale);
                            }
                        }
                    }
                }
            }
            SeqItem::Block { sections, .. } => {
                for sec in sections {
                    collect_seq_spacing(
                        &sec.items,
                        n,
                        msg_font_size,
                        theme,
                        scale,
                        shaper,
                        min_span,
                        left_overhang,
                        right_overhang,
                    );
                }
            }
            SeqItem::Activate(_) | SeqItem::Deactivate(_) => {}
        }
    }
}

struct SeqEmitCtx<'a, L> {
    col_x: &'a [f32],
    box_widths: &'a [f32],
    autonumber: bool,
    msg_font_size: f32,
    theme: &'a MermaidTheme,
    scale: f32,
    bg_ops: &'a mut Vec<CanvasOp<L>>,
    fg_ops: &'a mut Vec<CanvasOp<L>>,
    active_stacks: &'a mut [Vec<f32>],
    activation_bars: &'a mut Vec<(usize, usize, f32, f32)>,
    msg_seq: &'a mut usize,
}

fn emit_seq_items<S: TextShaper + ?Sized>(
    items: &[SeqItem],
    cur_y: &mut f32,
    depth: usize,
    ctx: &mut SeqEmitCtx<'_, S::Line>,
    shaper: &S,
) {
    let scale = ctx.scale;
    let theme = ctx.theme;

    for item in items {
        match item {
            SeqItem::Activate(p) => {
                ctx.active_stacks[*p].push(*cur_y - 8.0 * scale);
            }
            SeqItem::Deactivate(p) => {
                if let Some(start_y) = ctx.active_stacks[*p].pop() {
                    let d = ctx.active_stacks[*p].len();
                    ctx.activation_bars.push((*p, d, start_y, *cur_y));
                }
            }
            SeqItem::Message {
                from,
                to,
                arrow,
                label,
                activate_target,
                deactivate_source,
            } => {
                *ctx.msg_seq += 1;
                let full_label = if ctx.autonumber {
                    format!("{}. {}", *ctx.msg_seq, label)
                } else {
                    label.clone()
                };
                let tb = measure_text_block(
                    &full_label,
                    ctx.msg_font_size,
                    250.0 * scale,
                    FontWeight::NORMAL,
                    false,
                    false,
                    theme.node_text,
                    theme,
                    shaper,
                );
                let dash = arrow.is_dotted().then_some((5.5 * scale, 4.0 * scale));
                let x_from = ctx.col_x[*from];
                let x_to = ctx.col_x[*to];

                if from == to {
                    // Self-message right-side loop
                    let loop_w = 38.0 * scale;
                    let loop_h = 26.0 * scale;
                    let top_y = *cur_y + 4.0 * scale;
                    let bot_y = top_y + loop_h;
                    let r = 6.0 * scale;
                    ctx.fg_ops.push(CanvasOp::StrokePath {
                        cmds: vec![
                            DrawCmd::MoveTo(x_from, top_y),
                            DrawCmd::LineTo(x_from + loop_w - r, top_y),
                            DrawCmd::QuadTo {
                                ctrl_x: x_from + loop_w,
                                ctrl_y: top_y,
                                to_x: x_from + loop_w,
                                to_y: top_y + r,
                            },
                            DrawCmd::LineTo(x_from + loop_w, bot_y - r),
                            DrawCmd::QuadTo {
                                ctrl_x: x_from + loop_w,
                                ctrl_y: bot_y,
                                to_x: x_from + loop_w - r,
                                to_y: bot_y,
                            },
                            DrawCmd::LineTo(x_from + 4.0 * scale, bot_y),
                        ],
                        width: 1.5 * scale,
                        color: theme.edge_stroke,
                        dash,
                    });
                    emit_arrow_marker(
                        ctx.fg_ops,
                        x_from,
                        bot_y,
                        -1.0,
                        0.0,
                        arrow.end_marker(),
                        theme.edge_stroke,
                        theme.canvas_bg,
                        scale,
                    );
                    if !full_label.trim().is_empty() {
                        let lbl_y = top_y + (loop_h - tb.height) * 0.5;
                        emit_left_text(ctx.fg_ops, tb, x_from + loop_w + 8.0 * scale, lbl_y);
                    }
                    *cur_y = bot_y + 22.0 * scale;
                } else {
                    let lbl_y = *cur_y;
                    let arrow_y = lbl_y + tb.height + 6.0 * scale;
                    let dir = if x_to > x_from { 1.0 } else { -1.0 };
                    let act_half = 5.0 * scale;
                    let from_active = !ctx.active_stacks[*from].is_empty();
                    let to_active = !ctx.active_stacks[*to].is_empty() || *activate_target;
                    let start_x = if from_active {
                        x_from + dir * act_half
                    } else {
                        x_from
                    };
                    let end_x = if to_active {
                        x_to - dir * act_half
                    } else {
                        x_to
                    };
                    let trim = if arrow.end_marker() == ArrowEnd::Arrow {
                        4.5 * scale
                    } else {
                        0.0
                    };
                    ctx.fg_ops.push(CanvasOp::StrokePath {
                        cmds: vec![
                            DrawCmd::MoveTo(start_x, arrow_y),
                            DrawCmd::LineTo(end_x - dir * trim, arrow_y),
                        ],
                        width: 1.5 * scale,
                        color: theme.edge_stroke,
                        dash,
                    });
                    emit_arrow_marker(
                        ctx.fg_ops,
                        end_x,
                        arrow_y,
                        dir,
                        0.0,
                        arrow.end_marker(),
                        theme.edge_stroke,
                        theme.canvas_bg,
                        scale,
                    );
                    if !full_label.trim().is_empty() {
                        let mid_x = (start_x + end_x) * 0.5;
                        emit_centered_text(
                            ctx.fg_ops,
                            tb,
                            mid_x - 130.0 * scale,
                            lbl_y,
                            260.0 * scale,
                            arrow_y - lbl_y - 4.0 * scale,
                        );
                    }
                    if *activate_target {
                        ctx.active_stacks[*to].push(arrow_y);
                    }
                    if *deactivate_source && let Some(start_y) = ctx.active_stacks[*from].pop() {
                        let d = ctx.active_stacks[*from].len();
                        ctx.activation_bars.push((*from, d, start_y, arrow_y));
                    }
                    *cur_y = arrow_y + 22.0 * scale;
                }
            }
            SeqItem::Note {
                position,
                participants,
                text,
            } => {
                let tb = measure_text_block(
                    text,
                    11.4 * scale,
                    190.0 * scale,
                    FontWeight::NORMAL,
                    false,
                    false,
                    theme.note_text,
                    theme,
                    shaper,
                );
                let nw = (tb.width + 22.0 * scale).max(74.0 * scale);
                let nh = tb.height + 14.0 * scale;
                let first = participants.first().copied().unwrap_or(0);
                let nx = match position {
                    SeqNotePosition::RightOf => ctx.col_x[first] + 14.0 * scale,
                    SeqNotePosition::LeftOf => ctx.col_x[first] - nw - 14.0 * scale,
                    SeqNotePosition::Over => {
                        let lo = participants.iter().copied().min().unwrap_or(first);
                        let hi = participants.iter().copied().max().unwrap_or(first);
                        let mid = (ctx.col_x[lo] + ctx.col_x[hi]) * 0.5;
                        let span_w = (ctx.col_x[hi] - ctx.col_x[lo] + 40.0 * scale).max(nw);
                        mid - span_w * 0.5
                    }
                };
                let final_w = if *position == SeqNotePosition::Over && participants.len() >= 2 {
                    let lo = participants.iter().copied().min().unwrap_or(first);
                    let hi = participants.iter().copied().max().unwrap_or(first);
                    (ctx.col_x[hi] - ctx.col_x[lo] + 40.0 * scale).max(nw)
                } else {
                    nw
                };
                let ny = *cur_y;
                ctx.fg_ops.push(CanvasOp::Quad {
                    x: nx,
                    y: ny,
                    width: final_w,
                    height: nh,
                    fill: theme.note_bg,
                    border_color: theme.note_border,
                    border_width: 1.2 * scale,
                    corner_radius: 6.0 * scale,
                });
                emit_centered_text(ctx.fg_ops, tb, nx, ny, final_w, nh);
                *cur_y = ny + nh + 18.0 * scale;
            }
            SeqItem::Block {
                kind,
                tint_rgb,
                sections,
            } => {
                let inset = (depth as f32) * 10.0 * scale;
                let left_x = ctx.col_x[0] - ctx.box_widths[0] * 0.42 + inset;
                let last = ctx.col_x.len() - 1;
                let right_x = ctx.col_x[last] + ctx.box_widths[last] * 0.42 - inset;
                let top_y = *cur_y;
                let header_h = 26.0 * scale;
                let mut divider_ys: Vec<(f32, String)> = Vec::new();

                *cur_y += header_h + 10.0 * scale;
                for (si, sec) in sections.iter().enumerate() {
                    if si > 0 {
                        let div_y = *cur_y - 4.0 * scale;
                        divider_ys.push((div_y, sec.label.clone()));
                        *cur_y += 22.0 * scale;
                    }
                    emit_seq_items(&sec.items, cur_y, depth + 1, ctx, shaper);
                }
                let bot_y = *cur_y + 4.0 * scale;
                *cur_y = bot_y + 18.0 * scale;

                let fill = tint_rgb
                    .map(|c| rgb_hex(c).opacity(if theme.is_dark { 0.16 } else { 0.22 }))
                    .unwrap_or(theme.seq_block_bg);
                ctx.bg_ops.push(CanvasOp::Quad {
                    x: left_x,
                    y: top_y,
                    width: (right_x - left_x).max(60.0 * scale),
                    height: (bot_y - top_y).max(header_h),
                    fill,
                    border_color: theme.seq_block_border,
                    border_width: 1.2 * scale,
                    corner_radius: 7.0 * scale,
                });

                // Corner kind badge (`loop` / `alt` / `opt` / ...)
                let badge_text = shape_line(
                    kind.badge(),
                    10.8 * scale,
                    FontWeight::SEMIBOLD,
                    false,
                    false,
                    theme.seq_block_badge_text,
                    theme,
                    shaper,
                );
                let badge_w = badge_text.width + 18.0 * scale;
                ctx.bg_ops.push(CanvasOp::Quad {
                    x: left_x,
                    y: top_y,
                    width: badge_w,
                    height: 21.0 * scale,
                    fill: theme.seq_block_badge_bg,
                    border_color: theme.seq_block_border,
                    border_width: 1.0 * scale,
                    corner_radius: 5.0 * scale,
                });
                ctx.bg_ops.push(CanvasOp::Text {
                    x: left_x + 9.0 * scale,
                    y: top_y + 3.0 * scale,
                    shaped: badge_text.shaped,
                    line_height: 15.0 * scale,
                });

                if let Some(first_sec) = sections.first()
                    && !first_sec.label.is_empty()
                {
                    let cond = shape_line(
                        &format!("[{}]", first_sec.label),
                        11.2 * scale,
                        FontWeight::MEDIUM,
                        false,
                        false,
                        theme.subgraph_title,
                        theme,
                        shaper,
                    );
                    let cw = cond.width;
                    let cx = left_x + badge_w + 10.0 * scale;
                    ctx.fg_ops.push(CanvasOp::Quad {
                        x: cx - 4.0 * scale,
                        y: top_y + 2.0 * scale,
                        width: cw + 8.0 * scale,
                        height: 18.0 * scale,
                        fill: theme.canvas_bg,
                        border_color: transparent_black(),
                        border_width: 0.0,
                        corner_radius: 3.5 * scale,
                    });
                    ctx.fg_ops.push(CanvasOp::Text {
                        x: cx,
                        y: top_y + 3.0 * scale,
                        shaped: cond.shaped,
                        line_height: 16.0 * scale,
                    });
                }

                for (dy, sec_lbl) in divider_ys {
                    ctx.bg_ops.push(CanvasOp::StrokePath {
                        cmds: vec![DrawCmd::MoveTo(left_x, dy), DrawCmd::LineTo(right_x, dy)],
                        width: 1.1 * scale,
                        color: theme.seq_block_border,
                        dash: Some((5.0 * scale, 4.0 * scale)),
                    });
                    if !sec_lbl.is_empty() {
                        let cond = shape_line(
                            &format!("[{sec_lbl}]"),
                            11.0 * scale,
                            FontWeight::MEDIUM,
                            false,
                            false,
                            theme.subgraph_title,
                            theme,
                            shaper,
                        );
                        let cw = cond.width;
                        let cx = left_x + badge_w + 10.0 * scale;
                        ctx.fg_ops.push(CanvasOp::Quad {
                            x: cx - 4.0 * scale,
                            y: dy + 3.0 * scale,
                            width: cw + 8.0 * scale,
                            height: 17.0 * scale,
                            fill: theme.canvas_bg,
                            border_color: transparent_black(),
                            border_width: 0.0,
                            corner_radius: 3.5 * scale,
                        });
                        ctx.fg_ops.push(CanvasOp::Text {
                            x: cx,
                            y: dy + 4.0 * scale,
                            shaped: cond.shaped,
                            line_height: 15.0 * scale,
                        });
                    }
                }
            }
        }
    }
}

// ============================================================================
// Pie Chart Layout
// ============================================================================

fn layout_pie<S: TextShaper + ?Sized>(
    diag: &PieDiagram,
    theme: &MermaidTheme,
    scale: f32,
    shaper: &S,
) -> MermaidCanvas<S::Line> {
    let total: f64 = diag.slices.iter().map(|s| s.value).sum();
    if total <= 0.0 || diag.slices.is_empty() {
        return MermaidCanvas::default();
    }

    let pad = 24.0 * scale;
    let radius = 92.0 * scale;
    let title_block = diag.title.as_ref().map(|t| {
        measure_text_block(
            t,
            15.0 * scale,
            520.0 * scale,
            FontWeight::SEMIBOLD,
            false,
            false,
            theme.title_text,
            theme,
            shaper,
        )
    });
    let title_h = title_block
        .as_ref()
        .map_or(0.0, |tb| tb.height + 18.0 * scale);

    // Measure legend entries
    let mut legend_lines = Vec::with_capacity(diag.slices.len());
    let mut max_legend_w = 0.0f32;
    let row_h = 24.0 * scale;
    for slice in &diag.slices {
        let pct = slice.value / total * 100.0;
        let text = if diag.show_data {
            format!(
                "{}  ({:.1}% · {})",
                slice.label,
                pct,
                format_num(slice.value)
            )
        } else {
            format!("{}  ({:.1}%)", slice.label, pct)
        };
        let shaped = shape_line(
            &text,
            12.2 * scale,
            FontWeight::NORMAL,
            false,
            false,
            theme.node_text,
            theme,
            shaper,
        );
        max_legend_w = max_legend_w.max(shaped.width);
        legend_lines.push(shaped.shaped);
    }

    let legend_h = diag.slices.len() as f32 * row_h;
    let pie_d = radius * 2.0;
    let body_h = pie_d.max(legend_h);
    let gap = 34.0 * scale;
    let swatch_w = 13.0 * scale;

    let pie_cx = pad + radius;
    let pie_cy = pad + title_h + body_h * 0.5;
    let legend_x = pad + pie_d + gap;
    let legend_y_start = pad + title_h + (body_h - legend_h) * 0.5;

    let total_w = (legend_x + swatch_w + 10.0 * scale + max_legend_w + pad)
        .max(title_block.as_ref().map_or(0.0, |tb| tb.width + pad * 2.0));
    let total_h = pad + title_h + body_h + pad;

    let mut ops = Vec::new();
    if let Some(tb) = title_block {
        let tx = (total_w - tb.width) * 0.5;
        emit_left_text(&mut ops, tb, tx, pad * 0.75);
    }

    // Draw slices starting at 12 o'clock (-PI/2) clockwise
    let mut angle = -PI * 0.5;
    let mut pct_labels = Vec::new();
    for (idx, slice) in diag.slices.iter().enumerate() {
        let frac = (slice.value / total) as f32;
        let sweep = frac * 2.0 * PI;
        let end_angle = angle + sweep;
        let color = theme.palette[idx % theme.palette.len()];

        emit_pie_wedge(
            &mut ops,
            pie_cx,
            pie_cy,
            radius,
            angle,
            end_angle,
            color,
            theme.canvas_bg,
            scale,
        );

        if frac >= 0.06 {
            let mid = (angle + end_angle) * 0.5;
            let lx = pie_cx + radius * 0.63 * mid.cos();
            let ly = pie_cy + radius * 0.63 * mid.sin();
            pct_labels.push((lx, ly, format!("{:.0}%", frac * 100.0)));
        }
        angle = end_angle;
    }

    // Crisp percentage labels on wedges
    for (lx, ly, text) in pct_labels {
        let shaped = shape_line(
            &text,
            11.2 * scale,
            FontWeight::SEMIBOLD,
            false,
            false,
            rgb_hex(0xFFFFFF),
            theme,
            shaper,
        );
        let lw = shaped.width;
        let lh = 15.0 * scale;
        ops.push(CanvasOp::Text {
            x: lx - lw * 0.5,
            y: ly - lh * 0.5,
            shaped: shaped.shaped,
            line_height: lh,
        });
    }

    // Legend swatches + labels
    for (idx, shaped) in legend_lines.into_iter().enumerate() {
        let color = theme.palette[idx % theme.palette.len()];
        let ry = legend_y_start + idx as f32 * row_h;
        ops.push(CanvasOp::Quad {
            x: legend_x,
            y: ry + (row_h - swatch_w) * 0.5,
            width: swatch_w,
            height: swatch_w,
            fill: color,
            border_color: transparent_black(),
            border_width: 0.0,
            corner_radius: 3.5 * scale,
        });
        ops.push(CanvasOp::Text {
            x: legend_x + swatch_w + 9.0 * scale,
            y: ry + (row_h - 16.0 * scale) * 0.5,
            shaped,
            line_height: 16.0 * scale,
        });
    }

    MermaidCanvas {
        width: total_w.ceil(),
        height: total_h.ceil(),
        ops,
    }
}

fn format_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-6 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.2}")
    }
}

// ============================================================================
// Mindmap Layout (Balanced Radial / Left-to-Right Tree)
// ============================================================================

struct MeasuredMindNode<L> {
    text: MeasuredTextBlock<L>,
    shape: NodeShape,
    w: f32,
    h: f32,
    subtree_h: f32,
    branch_idx: usize,
    children: Vec<MeasuredMindNode<L>>,
}

fn layout_mindmap<S: TextShaper + ?Sized>(
    diag: &MindmapDiagram,
    theme: &MermaidTheme,
    scale: f32,
    shaper: &S,
) -> MermaidCanvas<S::Line> {
    let v_gap = 14.0 * scale;
    let h_gap = 42.0 * scale;
    let pad = 26.0 * scale;

    fn measure_rec<S: TextShaper + ?Sized>(
        node: &MindmapNode,
        depth: usize,
        branch_idx: usize,
        theme: &MermaidTheme,
        scale: f32,
        v_gap: f32,
        shaper: &S,
    ) -> MeasuredMindNode<S::Line> {
        let font_size = match depth {
            0 => 14.5 * scale,
            1 => 13.0 * scale,
            _ => 12.0 * scale,
        };
        let weight = if depth <= 1 {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        };
        let text_color = if depth == 0 {
            rgb_hex(0xFFFFFF)
        } else {
            theme.node_text
        };
        let text = measure_text_block(
            &node.label,
            font_size,
            190.0 * scale,
            weight,
            false,
            false,
            text_color,
            theme,
            shaper,
        );
        let pad_x = if depth == 0 { 22.0 } else { 15.0 } * scale;
        let pad_y = if depth == 0 { 11.0 } else { 7.5 } * scale;
        let w = (text.width + pad_x * 2.0).max(60.0 * scale);
        let h = (text.height + pad_y * 2.0).max(32.0 * scale);

        let mut children = Vec::with_capacity(node.children.len());
        for (ci, child) in node.children.iter().enumerate() {
            let b_idx = if depth == 0 { ci } else { branch_idx };
            children.push(measure_rec(
                child,
                depth + 1,
                b_idx,
                theme,
                scale,
                v_gap,
                shaper,
            ));
        }
        let children_h: f32 = if children.is_empty() {
            0.0
        } else {
            children.iter().map(|c| c.subtree_h).sum::<f32>()
                + v_gap * (children.len().saturating_sub(1) as f32)
        };
        let subtree_h = h.max(children_h);

        MeasuredMindNode {
            text,
            shape: if depth == 0 {
                NodeShape::Stadium
            } else {
                node.shape
            },
            w,
            h,
            subtree_h,
            branch_idx,
            children,
        }
    }

    let mut root = measure_rec(&diag.root, 0, 0, theme, scale, v_gap, shaper);

    // Split top-level branches symmetrically left & right when root has >= 4 branches
    let symmetric = root.children.len() >= 4;
    let (left_branches, right_branches) = if symmetric {
        let mid = root.children.len().div_ceil(2);
        let right = root.children.drain(..mid).collect::<Vec<_>>();
        let left = std::mem::take(&mut root.children);
        (left, right)
    } else {
        (Vec::new(), std::mem::take(&mut root.children))
    };

    fn subtree_width<L>(nodes: &[MeasuredMindNode<L>], h_gap: f32) -> f32 {
        nodes
            .iter()
            .map(|n| {
                if n.children.is_empty() {
                    n.w
                } else {
                    n.w + h_gap + subtree_width(&n.children, h_gap)
                }
            })
            .fold(0.0f32, f32::max)
    }
    fn branch_group_h<L>(nodes: &[MeasuredMindNode<L>], v_gap: f32) -> f32 {
        if nodes.is_empty() {
            0.0
        } else {
            nodes.iter().map(|n| n.subtree_h).sum::<f32>()
                + v_gap * (nodes.len().saturating_sub(1) as f32)
        }
    }

    let left_w = if left_branches.is_empty() {
        0.0
    } else {
        subtree_width(&left_branches, h_gap) + h_gap
    };
    let right_w = if right_branches.is_empty() {
        0.0
    } else {
        subtree_width(&right_branches, h_gap) + h_gap
    };
    let left_h = branch_group_h(&left_branches, v_gap);
    let right_h = branch_group_h(&right_branches, v_gap);
    let total_h = root.h.max(left_h).max(right_h) + pad * 2.0;
    let total_w = pad * 2.0 + left_w + root.w + right_w;

    let root_x = pad + left_w;
    let root_y = (total_h - root.h) * 0.5;
    let root_cy = root_y + root.h * 0.5;

    let mut edge_ops = Vec::new();
    let mut node_ops = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn place_side<L>(
        nodes: Vec<MeasuredMindNode<L>>,
        parent_anchor_x: f32,
        parent_anchor_y: f32,
        start_y: f32,
        dir: f32, // +1.0 right, -1.0 left
        depth: usize,
        h_gap: f32,
        v_gap: f32,
        theme: &MermaidTheme,
        scale: f32,
        edge_ops: &mut Vec<CanvasOp<L>>,
        node_ops: &mut Vec<CanvasOp<L>>,
    ) {
        let mut cy = start_y;
        for node in nodes {
            let nx = if dir > 0.0 {
                parent_anchor_x + h_gap
            } else {
                parent_anchor_x - h_gap - node.w
            };
            let ny = cy + (node.subtree_h - node.h) * 0.5;
            let n_mid_y = ny + node.h * 0.5;
            let connect_x = if dir > 0.0 { nx } else { nx + node.w };

            let accent = theme.palette[node.branch_idx % theme.palette.len()];
            let c1x = parent_anchor_x + dir * h_gap * 0.55;
            let c2x = connect_x - dir * h_gap * 0.45;
            edge_ops.push(CanvasOp::StrokePath {
                cmds: vec![
                    DrawCmd::MoveTo(parent_anchor_x, parent_anchor_y),
                    DrawCmd::CubicTo {
                        c1_x: c1x,
                        c1_y: parent_anchor_y,
                        c2_x: c2x,
                        c2_y: n_mid_y,
                        to_x: connect_x,
                        to_y: n_mid_y,
                    },
                ],
                width: (if depth == 1 { 2.0 } else { 1.45 }) * scale,
                color: accent.opacity(0.75),
                dash: None,
            });

            let fill = if depth == 1 {
                accent.opacity(if theme.is_dark { 0.22 } else { 0.12 })
            } else {
                theme.node_bg
            };
            let border = accent.opacity(if depth == 1 { 0.85 } else { 0.55 });
            let shape = if matches!(node.shape, NodeShape::Circle | NodeShape::DoubleCircle) {
                NodeShape::Stadium
            } else {
                node.shape
            };
            emit_node_shape(
                node_ops,
                nx,
                ny,
                node.w,
                node.h,
                shape,
                fill,
                border,
                1.35 * scale,
                scale,
            );
            emit_centered_text(node_ops, node.text, nx, ny, node.w, node.h);

            if !node.children.is_empty() {
                let child_anchor_x = if dir > 0.0 { nx + node.w } else { nx };
                let child_h = branch_group_h(&node.children, v_gap);
                let child_start_y = cy + (node.subtree_h - child_h) * 0.5;
                place_side(
                    node.children,
                    child_anchor_x,
                    n_mid_y,
                    child_start_y,
                    dir,
                    depth + 1,
                    h_gap,
                    v_gap,
                    theme,
                    scale,
                    edge_ops,
                    node_ops,
                );
            }
            cy += node.subtree_h + v_gap;
        }
    }

    if !right_branches.is_empty() {
        let start_y = (total_h - right_h) * 0.5;
        place_side(
            right_branches,
            root_x + root.w,
            root_cy,
            start_y,
            1.0,
            1,
            h_gap,
            v_gap,
            theme,
            scale,
            &mut edge_ops,
            &mut node_ops,
        );
    }
    if !left_branches.is_empty() {
        let start_y = (total_h - left_h) * 0.5;
        place_side(
            left_branches,
            root_x,
            root_cy,
            start_y,
            -1.0,
            1,
            h_gap,
            v_gap,
            theme,
            scale,
            &mut edge_ops,
            &mut node_ops,
        );
    }

    // Root pill on top
    let root_color = theme.palette[0];
    emit_node_shape(
        &mut node_ops,
        root_x,
        root_y,
        root.w,
        root.h,
        NodeShape::Stadium,
        root_color,
        root_color,
        0.0,
        scale,
    );
    emit_centered_text(&mut node_ops, root.text, root_x, root_y, root.w, root.h);

    let mut ops = edge_ops;
    ops.extend(node_ops);

    MermaidCanvas {
        width: total_w.ceil(),
        height: total_h.ceil(),
        ops,
    }
}

// ============================================================================
// Gantt Chart Layout
// ============================================================================

fn layout_gantt<S: TextShaper + ?Sized>(
    diag: &GanttDiagram,
    theme: &MermaidTheme,
    scale: f32,
    shaper: &S,
) -> MermaidCanvas<S::Line> {
    if diag.tasks.is_empty() {
        return MermaidCanvas::default();
    }

    let pad = 22.0 * scale;
    let row_h = 30.0 * scale;
    let header_h = 28.0 * scale;

    let title_block = diag.title.as_ref().map(|t| {
        measure_text_block(
            t,
            14.8 * scale,
            600.0 * scale,
            FontWeight::SEMIBOLD,
            false,
            false,
            theme.title_text,
            theme,
            shaper,
        )
    });
    let title_h = title_block
        .as_ref()
        .map_or(0.0, |tb| tb.height + 16.0 * scale);

    // Measure left labels (task names & section headers)
    let mut max_lbl_w = 120.0 * scale;
    for t in &diag.tasks {
        let s = shape_line(
            &t.label,
            12.0 * scale,
            FontWeight::NORMAL,
            false,
            false,
            theme.node_text,
            theme,
            shaper,
        );
        max_lbl_w = max_lbl_w.max(s.width + 20.0 * scale);
    }
    let label_col_w = max_lbl_w.min(230.0 * scale);

    let max_end_day = diag
        .tasks
        .iter()
        .map(|t| t.start_day + t.duration_days.max(0.5))
        .fold(1.0f32, f32::max);
    let total_days = max_end_day.ceil().max(1.0);
    let chart_w = (total_days * 28.0 * scale).clamp(320.0 * scale, 620.0 * scale);
    let px_per_day = chart_w / total_days;

    // Group rows by section order
    let mut rows: Vec<(bool, String, Option<usize>)> = Vec::new();
    let multi_sec = diag.sections.len() > 1 || diag.sections.first().is_some_and(|s| !s.is_empty());
    for sec in &diag.sections {
        if multi_sec {
            let display_sec = if sec.is_empty() {
                pinara_core::tr!("editor.markdown.gantt_default_section").to_string()
            } else {
                sec.clone()
            };
            rows.push((true, display_sec, None));
        }
        for (ti, task) in diag.tasks.iter().enumerate() {
            if &task.section == sec {
                rows.push((false, task.label.clone(), Some(ti)));
            }
        }
    }

    let chart_left = pad + label_col_w;
    let chart_top = pad + title_h + header_h;
    let body_h = rows.len() as f32 * row_h;
    let total_w = chart_left + chart_w + pad + 20.0 * scale;
    let total_h = chart_top + body_h + pad;

    let mut ops = Vec::new();
    if let Some(tb) = title_block {
        let tx = (total_w - tb.width) * 0.5;
        emit_left_text(&mut ops, tb, tx, pad * 0.7);
    }

    // Chart background frame
    ops.push(CanvasOp::Quad {
        x: chart_left,
        y: chart_top,
        width: chart_w,
        height: body_h,
        fill: theme.subgraph_bg,
        border_color: theme.grid_line,
        border_width: 1.0,
        corner_radius: 6.0 * scale,
    });

    // Time ticks & vertical gridlines
    let tick_count = (total_days.round() as usize).clamp(2, 8);
    let step_days = (total_days / tick_count as f32).ceil().max(1.0);
    let mut d = 0.0f32;
    while d <= total_days + 0.01 {
        let tx = chart_left + d * px_per_day;
        if d > 0.0 && d < total_days {
            ops.push(CanvasOp::StrokePath {
                cmds: vec![
                    DrawCmd::MoveTo(tx, chart_top),
                    DrawCmd::LineTo(tx, chart_top + body_h),
                ],
                width: 1.0,
                color: theme.grid_line,
                dash: Some((3.0 * scale, 3.0 * scale)),
            });
        }
        let tick_lbl = match diag.start_epoch_days {
            Some(base) => format_epoch_day_md(base + d.round() as i64),
            None => format!("D{}", d.round() as i64),
        };
        let shaped = shape_line(
            &tick_lbl,
            10.8 * scale,
            FontWeight::NORMAL,
            false,
            true,
            theme.subgraph_title,
            theme,
            shaper,
        );
        let lw = shaped.width;
        ops.push(CanvasOp::Text {
            x: (tx - lw * 0.5).max(chart_left - 8.0 * scale),
            y: chart_top - 20.0 * scale,
            shaped: shaped.shaped,
            line_height: 15.0 * scale,
        });
        d += step_days;
    }

    // Section rows & task bars
    for (ri, (is_sec, label, task_opt)) in rows.into_iter().enumerate() {
        let ry = chart_top + ri as f32 * row_h;
        if is_sec {
            ops.push(CanvasOp::Quad {
                x: pad,
                y: ry + 2.0 * scale,
                width: total_w - pad * 2.0 - 20.0 * scale,
                height: row_h - 4.0 * scale,
                fill: theme.header_accent_bg.opacity(0.65),
                border_color: transparent_black(),
                border_width: 0.0,
                corner_radius: 4.0 * scale,
            });
            let shaped = shape_line(
                &label,
                11.6 * scale,
                FontWeight::SEMIBOLD,
                false,
                false,
                theme.seq_block_badge_text,
                theme,
                shaper,
            );
            ops.push(CanvasOp::Text {
                x: pad + 8.0 * scale,
                y: ry + (row_h - 16.0 * scale) * 0.5,
                shaped: shaped.shaped,
                line_height: 16.0 * scale,
            });
            continue;
        }

        // Row separator
        if ri > 0 {
            ops.push(CanvasOp::StrokePath {
                cmds: vec![
                    DrawCmd::MoveTo(chart_left, ry),
                    DrawCmd::LineTo(chart_left + chart_w, ry),
                ],
                width: 0.8,
                color: theme.grid_line.opacity(0.75),
                dash: None,
            });
        }

        // Left task label
        let shaped = shape_line(
            &label,
            11.8 * scale,
            FontWeight::NORMAL,
            false,
            false,
            theme.node_text,
            theme,
            shaper,
        );
        ops.push(CanvasOp::Text {
            x: pad + 6.0 * scale,
            y: ry + (row_h - 16.0 * scale) * 0.5,
            shaped: shaped.shaped,
            line_height: 16.0 * scale,
        });

        if let Some(ti) = task_opt {
            let task = &diag.tasks[ti];
            let bar_x = chart_left + task.start_day * px_per_day;
            let bar_h = 18.0 * scale;
            let bar_y = ry + (row_h - bar_h) * 0.5;

            if task.status == GanttTaskStatus::Milestone {
                let r = 8.0 * scale;
                let cy = ry + row_h * 0.5;
                emit_polygon(
                    &mut ops,
                    &[
                        (bar_x, cy - r),
                        (bar_x + r, cy),
                        (bar_x, cy + r),
                        (bar_x - r, cy),
                    ],
                    theme.palette[3],
                    theme.canvas_bg,
                    1.2 * scale,
                );
            } else {
                let bar_w = (task.duration_days * px_per_day).max(12.0 * scale);
                let fill = match task.status {
                    GanttTaskStatus::Done => theme.palette[5].opacity(0.78),
                    GanttTaskStatus::Active => theme.palette[0],
                    GanttTaskStatus::Critical => theme.palette[4],
                    GanttTaskStatus::Normal | GanttTaskStatus::Milestone => {
                        theme.palette[2].opacity(0.88)
                    }
                };
                ops.push(CanvasOp::Quad {
                    x: bar_x,
                    y: bar_y,
                    width: bar_w,
                    height: bar_h,
                    fill,
                    border_color: transparent_black(),
                    border_width: 0.0,
                    corner_radius: 5.0 * scale,
                });
            }
        }
    }

    MermaidCanvas {
        width: total_w.ceil(),
        height: total_h.ceil(),
        ops,
    }
}
