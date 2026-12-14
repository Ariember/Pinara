use std::f32::consts::PI;

use gpui_kit::base::{Progress as BaseProgress, Spring, spring};
use gpui_kit::{
    Animation, AnimationExt as _, BorderStyle, Corners, Edges, Hsla, ease_in_out, quad, relative,
    rgb,
};

use super::*;

const EMBLEM_W: f32 = 96.;
const EMBLEM_H: f32 = 56.;
const CARD_W: f32 = 20.;
const CARD_H: f32 = 13.;
const CARD_RADIUS: f32 = 4.;
const TRACK_W: f32 = 240.;
const TRACK_H: f32 = 5.;
const TRACK_RADIUS: f32 = 2.5;
const MIN_ACTIVE_FILL: f32 = 0.10;

#[derive(Clone, Copy)]
enum CancelKind {
    Dismiss,
    Flow,
    Sequence,
}

#[derive(Clone, Copy)]
enum BarMode {
    Indeterminate,
    SingleDeterminate(f32),
    TwoStage {
        first: f32,
        second: f32,
        second_active: bool,
    },
}

struct QueryProgressView {
    stage: String,
    counter: Option<(usize, usize)>,
    mode: BarMode,
    cancel: CancelKind,
}

#[derive(Clone, Copy)]
struct EmblemPalette {
    surface: Hsla,
    accent: Hsla,
    muted: Hsla,
    dark: bool,
}

fn progress_ratio(done: usize, total: usize) -> f32 {
    if total == 0 {
        1.0
    } else {
        (done.min(total) as f32) / (total as f32)
    }
}

fn progress_spring() -> Spring {
    Spring::new(Duration::from_millis(220))
        .with_damping(1.0)
        .with_epsilon(0.002)
}

fn pulse_window(phase: f32, center: f32, half_width: f32) -> f32 {
    let mut dist = (phase - center).abs();
    if dist > 0.5 {
        dist = 1.0 - dist;
    }
    if dist >= half_width {
        0.0
    } else {
        0.5 * (1.0 + (PI * dist / half_width).cos())
    }
}

fn lerp_hsla(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    Hsla {
        h: a.h + (b.h - a.h) * t,
        s: a.s + (b.s - a.s) * t,
        l: a.l + (b.l - a.l) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

fn cubic_point(
    p0: (f32, f32),
    c1: (f32, f32),
    c2: (f32, f32),
    p3: (f32, f32),
    t: f32,
) -> (f32, f32) {
    let u = 1.0 - t;
    let uu = u * u;
    let tt = t * t;
    let w0 = uu * u;
    let w1 = 3.0 * uu * t;
    let w2 = 3.0 * u * tt;
    let w3 = tt * t;
    (
        w0 * p0.0 + w1 * c1.0 + w2 * c2.0 + w3 * p3.0,
        w0 * p0.1 + w1 * c1.1 + w2 * c2.1 + w3 * p3.1,
    )
}

fn glider_window(phase: f32, min_span: f32, extra_span: f32) -> (f32, f32) {
    let p = phase.clamp(0.0, 1.0);
    let eased = ease_in_out(p);
    let span = min_span + extra_span * (p * PI).sin();
    let raw_start = -span + eased * (1.0 + span);
    let vis_start = raw_start.clamp(0.0, 1.0);
    let vis_end = (raw_start + span).clamp(0.0, 1.0);
    (vis_start, (vis_end - vis_start).max(0.0))
}

fn paint_emblem(
    bounds: Bounds<Pixels>,
    phase: f32,
    animating: bool,
    palette: EmblemPalette,
    window: &mut Window,
) {
    let nodes = [(14.0, 28.0), (48.0, 12.0), (48.0, 44.0), (82.0, 28.0)];
    let edges = [
        (
            (24.0, 26.2),
            (32.0, 26.2),
            (30.0, 12.0),
            (38.0, 12.0),
            0.08_f32,
            0.42_f32,
        ),
        (
            (24.0, 29.8),
            (32.0, 29.8),
            (30.0, 44.0),
            (38.0, 44.0),
            0.16_f32,
            0.50_f32,
        ),
        (
            (58.0, 12.0),
            (66.0, 12.0),
            (64.0, 26.2),
            (72.0, 26.2),
            0.44_f32,
            0.78_f32,
        ),
        (
            (58.0, 44.0),
            (66.0, 44.0),
            (64.0, 29.8),
            (72.0, 29.8),
            0.52_f32,
            0.86_f32,
        ),
    ];

    let at = |(x, y): (f32, f32)| bounds.origin + point(px(x), px(y));

    let mut base_wires = PathBuilder::stroke(px(1.4));
    for &(p0, c1, c2, p3, _, _) in &edges {
        base_wires.move_to(at(p0));
        base_wires.cubic_bezier_to(at(p3), at(c1), at(c2));
    }
    if let Ok(path) = base_wires.build() {
        let idle_wire = palette
            .muted
            .opacity(if palette.dark { 0.30 } else { 0.25 });
        window.paint_path(path, idle_wire);
    }

    if animating {
        for &(p0, c1, c2, p3, t0, t1) in &edges {
            if phase < t0 || phase > t1 {
                continue;
            }
            let local = ((phase - t0) / (t1 - t0)).clamp(0.0, 1.0);
            let head_u = ease_in_out(local);
            let tail_u = (head_u - 0.28).max(0.0);
            let envelope = (local * PI).sin();

            if head_u > tail_u + 0.01 {
                let mut trail = PathBuilder::stroke(px(1.8));
                let steps = 6;
                for step in 0..=steps {
                    let u = tail_u + (head_u - tail_u) * (step as f32 / steps as f32);
                    let pt = at(cubic_point(p0, c1, c2, p3, u));
                    if step == 0 {
                        trail.move_to(pt);
                    } else {
                        trail.line_to(pt);
                    }
                }
                if let Ok(path) = trail.build() {
                    window.paint_path(path, palette.accent.opacity(0.62 * envelope));
                }
            }

            let head = cubic_point(p0, c1, c2, p3, head_u);
            let halo_r = 3.8;
            window.paint_quad(quad(
                Bounds::new(
                    at((head.0 - halo_r, head.1 - halo_r)),
                    size(px(halo_r * 2.0), px(halo_r * 2.0)),
                ),
                Corners::all(px(halo_r)),
                palette
                    .accent
                    .opacity((if palette.dark { 0.28 } else { 0.22 }) * envelope),
                Edges::all(px(0.)),
                Hsla::transparent_black(),
                BorderStyle::Solid,
            ));
            let dot_r = 1.8;
            window.paint_quad(quad(
                Bounds::new(
                    at((head.0 - dot_r, head.1 - dot_r)),
                    size(px(dot_r * 2.0), px(dot_r * 2.0)),
                ),
                Corners::all(px(dot_r)),
                palette.accent.opacity(0.96 * envelope),
                Edges::all(px(0.)),
                Hsla::transparent_black(),
                BorderStyle::Solid,
            ));
        }
    }

    let activations = if animating {
        [
            pulse_window(phase, 0.08, 0.24),
            pulse_window(phase, 0.43, 0.23),
            pulse_window(phase, 0.51, 0.23),
            pulse_window(phase, 0.82, 0.24),
        ]
    } else {
        [0.85, 0.28, 0.28, 0.14]
    };

    let idle_border = palette
        .muted
        .opacity(if palette.dark { 0.38 } else { 0.30 });
    let idle_bar = palette
        .muted
        .opacity(if palette.dark { 0.42 } else { 0.36 });

    for (&(cx_pt, cy_pt), &act) in nodes.iter().zip(&activations) {
        let card_origin = (cx_pt - CARD_W * 0.5, cy_pt - CARD_H * 0.5);
        if act > 0.02 {
            let pad = 2.0 + 2.0 * act;
            window.paint_quad(quad(
                Bounds::new(
                    at((card_origin.0 - pad, card_origin.1 - pad)),
                    size(px(CARD_W + pad * 2.0), px(CARD_H + pad * 2.0)),
                ),
                Corners::all(px(CARD_RADIUS + pad)),
                palette
                    .accent
                    .opacity((if palette.dark { 0.16 } else { 0.11 }) * act),
                Edges::all(px(0.)),
                Hsla::transparent_black(),
                BorderStyle::Solid,
            ));
        }

        let card_bounds = Bounds::new(at(card_origin), size(px(CARD_W), px(CARD_H)));
        window.paint_quad(quad(
            card_bounds,
            Corners::all(px(CARD_RADIUS)),
            palette.surface,
            Edges::all(px(0.)),
            Hsla::transparent_black(),
            BorderStyle::Solid,
        ));
        let tint_alpha = (if palette.dark { 0.20 } else { 0.10 }) * act;
        let border_color = lerp_hsla(idle_border, palette.accent, act);
        window.paint_quad(quad(
            card_bounds,
            Corners::all(px(CARD_RADIUS)),
            palette.accent.opacity(tint_alpha),
            Edges::all(px(1.3)),
            border_color,
            BorderStyle::Solid,
        ));

        let bar_w = 9.0;
        let bar_h = 2.0;
        let bar_color = lerp_hsla(idle_bar, palette.accent.opacity(0.92), act);
        window.paint_quad(quad(
            Bounds::new(
                at((cx_pt - bar_w * 0.5, cy_pt - bar_h * 0.5)),
                size(px(bar_w), px(bar_h)),
            ),
            Corners::all(px(1.0)),
            bar_color,
            Edges::all(px(0.)),
            Hsla::transparent_black(),
            BorderStyle::Solid,
        ));
    }
}

fn emblem_canvas(phase: f32, animating: bool, palette: EmblemPalette) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| paint_emblem(bounds, phase, animating, palette, window),
    )
    .size_full()
    .into_any_element()
}

fn fill_sheen(id: &'static str, dark: bool, reduce_motion: bool) -> Option<AnyElement> {
    if reduce_motion {
        return None;
    }
    let highlight = Hsla::from(rgb(0xffffff)).opacity(if dark { 0.22 } else { 0.34 });
    Some(
        div()
            .absolute()
            .top_0()
            .h_full()
            .rounded(px(TRACK_RADIUS))
            .bg(highlight)
            .with_animation(
                id,
                Animation::new(Duration::from_millis(1500)).repeat_synced(),
                |el, phase| {
                    let (start, width) = glider_window(phase, 0.30, 0.14);
                    el.left(relative(start)).w(relative(width))
                },
            )
            .into_any_element(),
    )
}

fn track_pulse(
    id: &'static str,
    accent: Hsla,
    dark: bool,
    reduce_motion: bool,
) -> Option<AnyElement> {
    if reduce_motion {
        return None;
    }
    let glow = accent.opacity(if dark { 0.20 } else { 0.16 });
    Some(
        div()
            .absolute()
            .top_0()
            .h_full()
            .rounded(px(TRACK_RADIUS))
            .bg(glow)
            .with_animation(
                id,
                Animation::new(Duration::from_millis(1500)).repeat_synced(),
                |el, phase| {
                    let (start, width) = glider_window(phase, 0.28, 0.16);
                    el.left(relative(start)).w(relative(width))
                },
            )
            .into_any_element(),
    )
}

#[derive(Clone, Copy)]
struct PillIds {
    slot: &'static str,
    pulse: &'static str,
    sheen: &'static str,
}

#[derive(Clone, Copy)]
struct PillStyle {
    accent: Hsla,
    track_bg: Hsla,
    dark: bool,
    reduce_motion: bool,
}

fn stage_pill(
    ids: PillIds,
    target: f32,
    active: bool,
    style: PillStyle,
    window: &mut Window,
    cx: &mut Context<GraphPanel>,
) -> AnyElement {
    let visual_target = if active {
        target.clamp(MIN_ACTIVE_FILL, 1.0)
    } else {
        target.clamp(0.0, 1.0)
    };
    let fill_ratio = spring(
        ("code-graph-progress", ids.slot),
        visual_target,
        progress_spring(),
        window,
        cx,
    )
    .clamp(0.0, 1.0);
    let fill_color = if !active && target >= 1.0 {
        style.accent.opacity(if style.dark { 0.72 } else { 0.65 })
    } else {
        style.accent
    };

    div()
        .relative()
        .flex_1()
        .h(px(TRACK_H))
        .rounded(px(TRACK_RADIUS))
        .overflow_hidden()
        .bg(style.track_bg)
        .children(
            active
                .then(|| track_pulse(ids.pulse, style.accent, style.dark, style.reduce_motion))
                .flatten(),
        )
        .when(fill_ratio > 0.001, |track| {
            track.child(
                div()
                    .relative()
                    .h_full()
                    .w(relative(fill_ratio))
                    .rounded(px(TRACK_RADIUS))
                    .overflow_hidden()
                    .bg(fill_color)
                    .children(
                        active
                            .then(|| fill_sheen(ids.sheen, style.dark, style.reduce_motion))
                            .flatten(),
                    ),
            )
        })
        .into_any_element()
}

fn indeterminate_glider(
    anim_id: &'static str,
    radius: Pixels,
    accent: Hsla,
    reduce_motion: bool,
) -> AnyElement {
    let bar = div().absolute().top_0().h_full().rounded(radius).bg(accent);
    if reduce_motion {
        bar.left(relative(0.30))
            .w(relative(0.40))
            .into_any_element()
    } else {
        bar.with_animation(
            anim_id,
            Animation::new(Duration::from_millis(1350)).repeat_synced(),
            |el, phase| {
                let (start, width) = glider_window(phase, 0.22, 0.18);
                el.left(relative(start)).w(relative(width))
            },
        )
        .into_any_element()
    }
}

impl GraphPanel {
    fn query_progress_state(&self) -> QueryProgressView {
        if self.sequence_cancel.is_some() {
            if let Some(GraphProgress::Sources(done, total)) = self.progress {
                QueryProgressView {
                    stage: tr!("code_graph.stage_sources").into(),
                    counter: Some((done, total)),
                    mode: BarMode::SingleDeterminate(progress_ratio(done, total)),
                    cancel: CancelKind::Sequence,
                }
            } else {
                QueryProgressView {
                    stage: tr!("code_graph.sequence_loading").into(),
                    counter: None,
                    mode: BarMode::Indeterminate,
                    cancel: CancelKind::Sequence,
                }
            }
        } else if self.flow_cancel.is_some() {
            let summary = self.flow_summary();
            QueryProgressView {
                stage: if summary.is_empty() {
                    tr!("code_graph.loading").into()
                } else {
                    summary
                },
                counter: None,
                mode: BarMode::Indeterminate,
                cancel: CancelKind::Flow,
            }
        } else if self.is_project_view() {
            match self.progress {
                Some(GraphProgress::Sources(done, total)) => QueryProgressView {
                    stage: tr!("code_graph.stage_sources").into(),
                    counter: Some((done, total)),
                    mode: BarMode::TwoStage {
                        first: progress_ratio(done, total),
                        second: 0.0,
                        second_active: false,
                    },
                    cancel: CancelKind::Dismiss,
                },
                Some(GraphProgress::Relations(done, total)) => QueryProgressView {
                    stage: tr!("code_graph.stage_relations").into(),
                    counter: Some((done, total)),
                    mode: BarMode::TwoStage {
                        first: 1.0,
                        second: progress_ratio(done, total),
                        second_active: true,
                    },
                    cancel: CancelKind::Dismiss,
                },
                None => QueryProgressView {
                    stage: tr!("code_graph.loading").into(),
                    counter: None,
                    mode: BarMode::Indeterminate,
                    cancel: CancelKind::Dismiss,
                },
            }
        } else {
            QueryProgressView {
                stage: tr!("code_graph.loading").into(),
                counter: None,
                mode: BarMode::Indeterminate,
                cancel: CancelKind::Dismiss,
            }
        }
    }

    pub(super) fn header_busy_bar(&self, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let accent = theme.progress_bar;
        let reduce_motion = cx.reduce_motion();
        div()
            .id("code-graph-busy-bar")
            .test_support()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .h(px(2.))
            .overflow_hidden()
            .bg(accent.opacity(if theme.is_dark() { 0.14 } else { 0.10 }))
            .child(indeterminate_glider(
                "code-graph-header-glider",
                px(1.),
                accent,
                reduce_motion,
            ))
            .into_any_element()
    }

    pub(super) fn loading_view(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let state = self.query_progress_state();
        let reduce_motion = cx.reduce_motion();
        let (accent, track_bg, fg, muted, mono, palette) = {
            let theme = cx.theme();
            let dark = theme.is_dark();
            let accent = theme.progress_bar;
            (
                accent,
                accent.opacity(if dark { 0.16 } else { 0.12 }),
                theme.foreground,
                theme.muted_foreground,
                theme.mono_font_family.clone(),
                EmblemPalette {
                    surface: theme.popover,
                    accent,
                    muted: theme.muted_foreground,
                    dark,
                },
            )
        };

        let emblem_box = div()
            .id("code-graph-loading-emblem")
            .test_support()
            .w(px(EMBLEM_W))
            .h(px(EMBLEM_H));
        let emblem = if reduce_motion {
            emblem_box
                .child(emblem_canvas(0.0, false, palette))
                .into_any_element()
        } else {
            emblem_box
                .with_animation(
                    "code-graph-emblem-wave",
                    Animation::new(Duration::from_millis(2000)).repeat_synced(),
                    move |el, phase| el.child(emblem_canvas(phase, true, palette)),
                )
                .into_any_element()
        };

        let aria_label = match state.counter {
            Some((done, total)) => format!("{} ({done}/{total})", state.stage),
            None => state.stage.clone(),
        };

        let label_row = if let Some((done, total)) = state.counter {
            h_flex()
                .w(px(TRACK_W))
                .items_baseline()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(state.stage),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(mono)
                        .text_xs()
                        .text_color(muted)
                        .child(format!("{done}/{total}")),
                )
                .into_any_element()
        } else {
            div()
                .max_w(px(320.))
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .text_center()
                .child(state.stage)
                .into_any_element()
        };

        let pill_style = PillStyle {
            accent,
            track_bg,
            dark: palette.dark,
            reduce_motion,
        };
        let progress_bar = match state.mode {
            BarMode::Indeterminate => BaseProgress::new("code-graph-progress")
                .indeterminate(true)
                .accessibility_label(aria_label)
                .relative()
                .w(px(TRACK_W))
                .h(px(TRACK_H))
                .rounded(px(TRACK_RADIUS))
                .overflow_hidden()
                .bg(track_bg)
                .child(indeterminate_glider(
                    "code-graph-progress-glider",
                    px(TRACK_RADIUS),
                    accent,
                    reduce_motion,
                ))
                .into_any_element(),
            BarMode::SingleDeterminate(ratio) => {
                let pct = (ratio * 100.0).clamp(0.0, 100.0);
                let pill = stage_pill(
                    PillIds {
                        slot: "single",
                        pulse: "code-graph-pulse-single",
                        sheen: "code-graph-sheen-single",
                    },
                    ratio,
                    ratio < 0.999,
                    pill_style,
                    window,
                    cx,
                );
                BaseProgress::new("code-graph-progress")
                    .value(pct)
                    .accessibility_label(aria_label)
                    .w(px(TRACK_W))
                    .h(px(TRACK_H))
                    .flex()
                    .child(pill)
                    .into_any_element()
            }
            BarMode::TwoStage {
                first,
                second,
                second_active,
            } => {
                let pct = ((first + second) * 50.0).clamp(0.0, 100.0);
                let first_pill = stage_pill(
                    PillIds {
                        slot: "stage-1",
                        pulse: "code-graph-pulse-1",
                        sheen: "code-graph-sheen-1",
                    },
                    first,
                    !second_active && first < 0.999,
                    pill_style,
                    window,
                    cx,
                );
                let second_pill = stage_pill(
                    PillIds {
                        slot: "stage-2",
                        pulse: "code-graph-pulse-2",
                        sheen: "code-graph-sheen-2",
                    },
                    second,
                    second_active && second < 0.999,
                    pill_style,
                    window,
                    cx,
                );
                BaseProgress::new("code-graph-progress")
                    .value(pct)
                    .accessibility_label(aria_label)
                    .w(px(TRACK_W))
                    .h(px(TRACK_H))
                    .flex()
                    .gap(px(5.))
                    .child(first_pill)
                    .child(second_pill)
                    .into_any_element()
            }
        };

        let cancel_kind = state.cancel;
        v_flex()
            .id("code-graph-loading")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .justify_center()
            .p_6()
            .gap_3()
            .child(emblem)
            .child(
                v_flex()
                    .items_center()
                    .gap_2()
                    .child(label_row)
                    .child(progress_bar),
            )
            .child(
                div().pt_1().child(
                    Button::new("code-graph-cancel")
                        .small()
                        .label(tr!("code_graph.cancel"))
                        .on_click(cx.listener(move |this, _, window, cx| match cancel_kind {
                            CancelKind::Sequence => this.toggle_sequence(window, cx),
                            CancelKind::Flow => this.toggle_flow(window, cx),
                            CancelKind::Dismiss => this.dismiss(window, cx),
                        })),
                ),
            )
            .into_any_element()
    }
}
