//! Shared Sugiyama-inspired layered DAG layout engine powering Mermaid
//! **Flowchart**, **State**, **Class**, and **ER** diagrams.

use std::collections::HashMap;

use gpui_kit::{FontWeight, Hsla, transparent_black};

use super::ast::{
    ArrowEnd, ClassDiagram, EdgeLineStyle, ErDiagram, FlowDirection, FlowchartDiagram, NodeShape,
    NodeStyleOverride, StateDiagram, StateNodeKind,
};
use super::canvas::{
    CanvasOp, DrawCmd, MeasuredTextBlock, MermaidCanvas, clip_ray_to_shape, contrast_text_for_rgb,
    emit_arrow_marker, emit_centered_text, emit_edge_label, emit_left_text, emit_node_shape,
    eval_cubic, measure_text_block, rgb_hex, shape_line,
};
use crate::text_shaper::TextShaper;
use crate::theme::MermaidTheme;

/// Visual content flavor for a node laid out by the layered engine.
enum LayeredNodeBody<L> {
    /// Standard Flowchart or Mindmap-style shaped label node.
    Flow {
        text: MeasuredTextBlock<L>,
        shape: NodeShape,
        fill: Hsla,
        border: Hsla,
        stroke_w: f32,
    },
    /// State diagram start (`[*]`), end (`[*]`), choice diamond, or fork/join bar.
    StateMarker(StateNodeKind),
    /// State diagram rounded card with optional separator + multi-line description.
    StateCard {
        title: MeasuredTextBlock<L>,
        desc: Option<MeasuredTextBlock<L>>,
    },
    /// UML 3-compartment Class box (header + fields + methods).
    UmlClass {
        annotation: Option<MeasuredTextBlock<L>>,
        name: MeasuredTextBlock<L>,
        fields: Vec<MeasuredTextBlock<L>>,
        methods: Vec<MeasuredTextBlock<L>>,
    },
    /// ER entity table card (header + attribute rows).
    ErEntity {
        name: MeasuredTextBlock<L>,
        rows: Vec<ErAttributeRow<L>>,
        col_type_w: f32,
        col_name_w: f32,
    },
}

type ErAttributeRow<L> = (
    MeasuredTextBlock<L>,
    MeasuredTextBlock<L>,
    Option<MeasuredTextBlock<L>>,
);

struct LayeredNode<L> {
    id: String,
    width: f32,
    height: f32,
    shape_for_clip: NodeShape,
    group: Option<usize>,
    body: LayeredNodeBody<L>,
}

struct LayeredEdge {
    from: usize,
    to: usize,
    label: Option<String>,
    line_style: EdgeLineStyle,
    start_arrow: ArrowEnd,
    end_arrow: ArrowEnd,
}

struct LayeredGroup {
    title: String,
    parent: Option<usize>,
    style: NodeStyleOverride,
}

struct LayeredSpec<L> {
    title: Option<String>,
    direction: FlowDirection,
    nodes: Vec<LayeredNode<L>>,
    edges: Vec<LayeredEdge>,
    groups: Vec<LayeredGroup>,
}

// ============================================================================
// Diagram -> LayeredSpec Adapters
// ============================================================================

pub fn layout_flowchart<S: TextShaper + ?Sized>(
    diag: &FlowchartDiagram,
    theme: &MermaidTheme,
    scale: f32,
    shaper: &S,
) -> MermaidCanvas<S::Line> {
    let mut id_map = HashMap::new();
    let mut nodes = Vec::with_capacity(diag.nodes.len());
    let font_size = 13.0 * scale;
    let max_text_w = 240.0 * scale;

    for (idx, n) in diag.nodes.iter().enumerate() {
        id_map.insert(n.id.clone(), idx);

        let (default_fill, default_border) = match n.shape {
            NodeShape::Diamond => (theme.decision_bg, theme.decision_border),
            NodeShape::Cylinder => (theme.cylinder_bg, theme.cylinder_border),
            _ => (theme.node_bg, theme.node_border),
        };
        let fill = n.style.fill.map(rgb_hex).unwrap_or(default_fill);
        let border = n.style.stroke.map(rgb_hex).unwrap_or(default_border);
        let text_color = n
            .style
            .text_color
            .map(rgb_hex)
            .or_else(|| n.style.fill.map(contrast_text_for_rgb))
            .unwrap_or(theme.node_text);
        let stroke_w = n.style.stroke_width.unwrap_or(1.45) * scale;

        let text = measure_text_block(
            &n.label,
            font_size,
            max_text_w,
            FontWeight::MEDIUM,
            false,
            false,
            text_color,
            theme,
            shaper,
        );

        let (w, h) = node_dimensions_for_shape(n.shape, text.width, text.height, scale);
        nodes.push(LayeredNode {
            id: n.id.clone(),
            width: w,
            height: h,
            shape_for_clip: n.shape,
            group: n.subgraph,
            body: LayeredNodeBody::Flow {
                text,
                shape: n.shape,
                fill,
                border,
                stroke_w,
            },
        });
    }

    let mut edges = Vec::with_capacity(diag.edges.len());
    for e in &diag.edges {
        if let (Some(&from), Some(&to)) = (id_map.get(&e.from), id_map.get(&e.to)) {
            edges.push(LayeredEdge {
                from,
                to,
                label: e.label.clone(),
                line_style: e.line_style,
                start_arrow: e.start_arrow,
                end_arrow: e.end_arrow,
            });
        }
    }

    let groups = diag
        .subgraphs
        .iter()
        .map(|sg| LayeredGroup {
            title: sg.title.clone(),
            parent: sg.parent,
            style: sg.style.clone(),
        })
        .collect();

    render_layered_spec(
        LayeredSpec {
            title: diag.title.clone(),
            direction: diag.direction,
            nodes,
            edges,
            groups,
        },
        theme,
        scale,
        shaper,
    )
}

pub fn layout_state<S: TextShaper + ?Sized>(
    diag: &StateDiagram,
    theme: &MermaidTheme,
    scale: f32,
    shaper: &S,
) -> MermaidCanvas<S::Line> {
    let mut id_map = HashMap::new();
    let mut nodes = Vec::with_capacity(diag.states.len());
    let font_size = 13.0 * scale;

    for (idx, st) in diag.states.iter().enumerate() {
        id_map.insert(st.id.clone(), idx);
        match st.kind {
            StateNodeKind::Start => {
                let d = 18.0 * scale;
                nodes.push(LayeredNode {
                    id: st.id.clone(),
                    width: d,
                    height: d,
                    shape_for_clip: NodeShape::Circle,
                    group: st.parent,
                    body: LayeredNodeBody::StateMarker(StateNodeKind::Start),
                });
            }
            StateNodeKind::End => {
                let d = 22.0 * scale;
                nodes.push(LayeredNode {
                    id: st.id.clone(),
                    width: d,
                    height: d,
                    shape_for_clip: NodeShape::DoubleCircle,
                    group: st.parent,
                    body: LayeredNodeBody::StateMarker(StateNodeKind::End),
                });
            }
            StateNodeKind::Choice => {
                let d = 28.0 * scale;
                nodes.push(LayeredNode {
                    id: st.id.clone(),
                    width: d,
                    height: d,
                    shape_for_clip: NodeShape::Diamond,
                    group: st.parent,
                    body: LayeredNodeBody::StateMarker(StateNodeKind::Choice),
                });
            }
            StateNodeKind::ForkJoin => {
                let (w, h) = if diag.direction.is_horizontal() {
                    (8.0 * scale, 56.0 * scale)
                } else {
                    (64.0 * scale, 8.0 * scale)
                };
                nodes.push(LayeredNode {
                    id: st.id.clone(),
                    width: w,
                    height: h,
                    shape_for_clip: NodeShape::Rect,
                    group: st.parent,
                    body: LayeredNodeBody::StateMarker(StateNodeKind::ForkJoin),
                });
            }
            StateNodeKind::Normal => {
                let title = measure_text_block(
                    &st.label,
                    font_size,
                    220.0 * scale,
                    FontWeight::SEMIBOLD,
                    false,
                    false,
                    theme.node_text,
                    theme,
                    shaper,
                );
                let desc = st.description.as_ref().map(|d| {
                    measure_text_block(
                        d,
                        11.5 * scale,
                        220.0 * scale,
                        FontWeight::NORMAL,
                        false,
                        false,
                        theme.edge_label_text,
                        theme,
                        shaper,
                    )
                });
                let pad_x = 18.0 * scale;
                let pad_y = 10.0 * scale;
                let inner_w = title
                    .width
                    .max(desc.as_ref().map_or(0.0, |d| d.width))
                    .max(64.0 * scale);
                let w = inner_w + pad_x * 2.0;
                let h = if let Some(ref d) = desc {
                    pad_y + title.height + 10.0 * scale + d.height + pad_y
                } else {
                    (title.height + pad_y * 2.0).max(38.0 * scale)
                };
                nodes.push(LayeredNode {
                    id: st.id.clone(),
                    width: w,
                    height: h,
                    shape_for_clip: NodeShape::Rounded,
                    group: st.parent,
                    body: LayeredNodeBody::StateCard { title, desc },
                });
            }
        }
    }

    let mut edges = Vec::with_capacity(diag.transitions.len());
    for tr in &diag.transitions {
        if let (Some(&from), Some(&to)) = (id_map.get(&tr.from), id_map.get(&tr.to)) {
            edges.push(LayeredEdge {
                from,
                to,
                label: tr.label.clone(),
                line_style: EdgeLineStyle::Solid,
                start_arrow: ArrowEnd::None,
                end_arrow: ArrowEnd::Arrow,
            });
        }
    }

    let groups = diag
        .composites
        .iter()
        .map(|c| LayeredGroup {
            title: c.title.clone(),
            parent: c.parent,
            style: NodeStyleOverride::default(),
        })
        .collect();

    render_layered_spec(
        LayeredSpec {
            title: diag.title.clone(),
            direction: diag.direction,
            nodes,
            edges,
            groups,
        },
        theme,
        scale,
        shaper,
    )
}

pub fn layout_class<S: TextShaper + ?Sized>(
    diag: &ClassDiagram,
    theme: &MermaidTheme,
    scale: f32,
    shaper: &S,
) -> MermaidCanvas<S::Line> {
    let mut id_map = HashMap::new();
    let mut nodes = Vec::with_capacity(diag.classes.len());
    let pad_x = 14.0 * scale;
    let sec_pad_y = 7.0 * scale;

    for (idx, cls) in diag.classes.iter().enumerate() {
        id_map.insert(cls.id.clone(), idx);
        let annotation = cls.annotation.as_ref().map(|ann| {
            measure_text_block(
                ann,
                10.5 * scale,
                260.0 * scale,
                FontWeight::NORMAL,
                true,
                false,
                theme.subgraph_title,
                theme,
                shaper,
            )
        });
        let name = measure_text_block(
            &cls.label,
            13.2 * scale,
            260.0 * scale,
            FontWeight::SEMIBOLD,
            false,
            false,
            theme.node_text,
            theme,
            shaper,
        );
        let fields: Vec<MeasuredTextBlock<S::Line>> = cls
            .fields
            .iter()
            .map(|f| {
                measure_text_block(
                    f,
                    11.5 * scale,
                    280.0 * scale,
                    FontWeight::NORMAL,
                    false,
                    true,
                    theme.node_text,
                    theme,
                    shaper,
                )
            })
            .collect();
        let methods: Vec<MeasuredTextBlock<S::Line>> = cls
            .methods
            .iter()
            .map(|m| {
                measure_text_block(
                    m,
                    11.5 * scale,
                    280.0 * scale,
                    FontWeight::NORMAL,
                    false,
                    true,
                    theme.node_text,
                    theme,
                    shaper,
                )
            })
            .collect();

        let mut max_w = name.width.max(104.0 * scale);
        if let Some(ref a) = annotation {
            max_w = max_w.max(a.width);
        }
        for f in &fields {
            max_w = max_w.max(f.width);
        }
        for m in &methods {
            max_w = max_w.max(m.width);
        }

        let header_h = sec_pad_y * 2.0
            + name.height
            + annotation.as_ref().map_or(0.0, |a| a.height + 2.0 * scale);
        let fields_h = if fields.is_empty() {
            0.0
        } else {
            sec_pad_y * 2.0
                + fields.iter().map(|f| f.height).sum::<f32>()
                + (fields.len().saturating_sub(1) as f32) * 3.0 * scale
        };
        let methods_h = if methods.is_empty() {
            0.0
        } else {
            sec_pad_y * 2.0
                + methods.iter().map(|m| m.height).sum::<f32>()
                + (methods.len().saturating_sub(1) as f32) * 3.0 * scale
        };

        nodes.push(LayeredNode {
            id: cls.id.clone(),
            width: max_w + pad_x * 2.0,
            height: (header_h + fields_h + methods_h).max(40.0 * scale),
            shape_for_clip: NodeShape::Rect,
            group: None,
            body: LayeredNodeBody::UmlClass {
                annotation,
                name,
                fields,
                methods,
            },
        });
    }

    let mut edges = Vec::with_capacity(diag.relations.len());
    for rel in &diag.relations {
        if let (Some(&from), Some(&to)) = (id_map.get(&rel.from), id_map.get(&rel.to)) {
            let mut label_parts = Vec::new();
            if let Some(ref c) = rel.from_card {
                label_parts.push(c.clone());
            }
            if let Some(ref l) = rel.label {
                label_parts.push(l.clone());
            }
            if let Some(ref c) = rel.to_card {
                label_parts.push(c.clone());
            }
            let combined_label = if label_parts.is_empty() {
                None
            } else {
                Some(label_parts.join(" · "))
            };
            edges.push(LayeredEdge {
                from,
                to,
                label: combined_label,
                line_style: rel.line_style,
                start_arrow: rel.start_arrow,
                end_arrow: rel.end_arrow,
            });
        }
    }

    render_layered_spec(
        LayeredSpec {
            title: diag.title.clone(),
            direction: diag.direction,
            nodes,
            edges,
            groups: Vec::new(),
        },
        theme,
        scale,
        shaper,
    )
}

pub fn layout_er<S: TextShaper + ?Sized>(
    diag: &ErDiagram,
    theme: &MermaidTheme,
    scale: f32,
    shaper: &S,
) -> MermaidCanvas<S::Line> {
    let mut id_map = HashMap::new();
    let mut nodes = Vec::with_capacity(diag.entities.len());
    let pad_x = 14.0 * scale;
    let col_gap = 12.0 * scale;
    let sec_pad_y = 7.0 * scale;

    for (idx, ent) in diag.entities.iter().enumerate() {
        id_map.insert(ent.id.clone(), idx);
        let name = measure_text_block(
            &ent.label,
            13.0 * scale,
            260.0 * scale,
            FontWeight::SEMIBOLD,
            false,
            false,
            theme.node_text,
            theme,
            shaper,
        );

        let mut rows = Vec::with_capacity(ent.attributes.len());
        let mut col_type_w = 0.0f32;
        let mut col_name_w = 0.0f32;
        let mut col_key_w = 0.0f32;

        for attr in &ent.attributes {
            let t_blk = measure_text_block(
                &attr.attr_type,
                11.2 * scale,
                120.0 * scale,
                FontWeight::NORMAL,
                false,
                true,
                theme.subgraph_title,
                theme,
                shaper,
            );
            let n_blk = measure_text_block(
                &attr.name,
                11.2 * scale,
                160.0 * scale,
                FontWeight::MEDIUM,
                false,
                true,
                theme.node_text,
                theme,
                shaper,
            );
            let k_blk = if attr.keys.is_empty() {
                None
            } else {
                Some(measure_text_block(
                    &attr.keys,
                    10.2 * scale,
                    80.0 * scale,
                    FontWeight::SEMIBOLD,
                    false,
                    true,
                    theme.node_border,
                    theme,
                    shaper,
                ))
            };
            col_type_w = col_type_w.max(t_blk.width);
            col_name_w = col_name_w.max(n_blk.width);
            if let Some(ref kb) = k_blk {
                col_key_w = col_key_w.max(kb.width);
            }
            rows.push((t_blk, n_blk, k_blk));
        }

        let row_table_w = if rows.is_empty() {
            0.0
        } else {
            col_type_w
                + col_gap
                + col_name_w
                + if col_key_w > 0.0 {
                    col_gap + col_key_w
                } else {
                    0.0
                }
        };
        let inner_w = name.width.max(row_table_w).max(100.0 * scale);
        let header_h = sec_pad_y * 2.0 + name.height;
        let rows_h = if rows.is_empty() {
            0.0
        } else {
            sec_pad_y * 2.0
                + rows
                    .iter()
                    .map(|(t, n, _)| t.height.max(n.height))
                    .sum::<f32>()
                + (rows.len().saturating_sub(1) as f32) * 4.0 * scale
        };

        nodes.push(LayeredNode {
            id: ent.id.clone(),
            width: inner_w + pad_x * 2.0,
            height: (header_h + rows_h).max(38.0 * scale),
            shape_for_clip: NodeShape::Rect,
            group: None,
            body: LayeredNodeBody::ErEntity {
                name,
                rows,
                col_type_w,
                col_name_w,
            },
        });
    }

    let mut edges = Vec::with_capacity(diag.relations.len());
    for rel in &diag.relations {
        if let (Some(&from), Some(&to)) = (id_map.get(&rel.from), id_map.get(&rel.to)) {
            edges.push(LayeredEdge {
                from,
                to,
                label: (!rel.label.is_empty()).then(|| rel.label.clone()),
                line_style: if rel.identifying {
                    EdgeLineStyle::Solid
                } else {
                    EdgeLineStyle::Dotted
                },
                start_arrow: rel.start_card,
                end_arrow: rel.end_card,
            });
        }
    }

    render_layered_spec(
        LayeredSpec {
            title: diag.title.clone(),
            direction: diag.direction,
            nodes,
            edges,
            groups: Vec::new(),
        },
        theme,
        scale,
        shaper,
    )
}

fn node_dimensions_for_shape(shape: NodeShape, text_w: f32, text_h: f32, scale: f32) -> (f32, f32) {
    let pad_x = 18.0 * scale;
    let pad_y = 10.0 * scale;
    match shape {
        NodeShape::Diamond => {
            // Rhombus inscribed rectangle requires ~1.45x diagonal clearance so text never touches borders
            let w = (text_w * 1.48 + 36.0 * scale).max(76.0 * scale);
            let h = (text_h * 1.55 + 32.0 * scale).max(58.0 * scale);
            (w, h)
        }
        NodeShape::Circle | NodeShape::DoubleCircle => {
            let extra = if shape == NodeShape::DoubleCircle {
                12.0 * scale
            } else {
                0.0
            };
            let diag = (text_w * text_w + text_h * text_h).sqrt();
            let d = (diag + 22.0 * scale + extra).max(52.0 * scale);
            (d, d)
        }
        NodeShape::Cylinder => {
            let w = (text_w + pad_x * 2.0).max(74.0 * scale);
            let h = (text_h + pad_y * 2.0 + 16.0 * scale).max(48.0 * scale);
            (w, h)
        }
        NodeShape::Hexagon
        | NodeShape::Parallelogram
        | NodeShape::ParallelogramAlt
        | NodeShape::Trapezoid
        | NodeShape::TrapezoidAlt
        | NodeShape::Asymmetric
        | NodeShape::Subroutine => {
            let w = (text_w + pad_x * 2.0 + 18.0 * scale).max(76.0 * scale);
            let h = (text_h + pad_y * 2.0).max(38.0 * scale);
            (w, h)
        }
        NodeShape::Stadium => {
            let h = (text_h + pad_y * 2.0).max(38.0 * scale);
            let w = (text_w + pad_x * 2.0 + h * 0.45).max(72.0 * scale);
            (w, h)
        }
        NodeShape::Rect | NodeShape::Rounded => {
            let w = (text_w + pad_x * 2.0).max(66.0 * scale);
            let h = (text_h + pad_y * 2.0).max(38.0 * scale);
            (w, h)
        }
    }
}

// ============================================================================
// Core Sugiyama-Inspired Layered Graph Engine
// ============================================================================

fn render_layered_spec<S: TextShaper + ?Sized>(
    spec: LayeredSpec<S::Line>,
    theme: &MermaidTheme,
    scale: f32,
    shaper: &S,
) -> MermaidCanvas<S::Line> {
    let n = spec.nodes.len();
    if n == 0 {
        return MermaidCanvas {
            width: 120.0 * scale,
            height: 60.0 * scale,
            ops: Vec::new(),
        };
    }

    // 1. Identify cycle back-edges via DFS so ranking is strictly acyclic.
    let mut adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    for (ei, e) in spec.edges.iter().enumerate() {
        if e.from != e.to {
            adj[e.from].push((e.to, ei));
        }
    }

    let mut is_back_edge = vec![false; spec.edges.len()];
    let mut color = vec![0u8; n]; // 0 = white, 1 = gray (on stack), 2 = black
    // Start DFS from root nodes (zero in-degree) first to respect natural flow
    let mut in_deg = vec![0usize; n];
    for e in &spec.edges {
        if e.from != e.to {
            in_deg[e.to] += 1;
        }
    }
    let mut dfs_order: Vec<usize> = (0..n).filter(|&i| in_deg[i] == 0).collect();
    for (i, &deg) in in_deg.iter().enumerate() {
        if deg > 0 {
            dfs_order.push(i);
        }
    }

    fn dfs_mark(
        u: usize,
        adj: &[Vec<(usize, usize)>],
        color: &mut [u8],
        is_back_edge: &mut [bool],
    ) {
        color[u] = 1;
        for &(v, ei) in &adj[u] {
            if color[v] == 1 {
                is_back_edge[ei] = true;
            } else if color[v] == 0 {
                dfs_mark(v, adj, color, is_back_edge);
            }
        }
        color[u] = 2;
    }

    for start in dfs_order {
        if color[start] == 0 {
            dfs_mark(start, &adj, &mut color, &mut is_back_edge);
        }
    }

    // 2. Longest-path topological rank assignment on forward DAG edges.
    let mut fwd_out: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut fwd_in: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut fwd_in_deg = vec![0usize; n];
    for (ei, e) in spec.edges.iter().enumerate() {
        if e.from != e.to && !is_back_edge[ei] {
            fwd_out[e.from].push(e.to);
            fwd_in[e.to].push(e.from);
            fwd_in_deg[e.to] += 1;
        }
    }

    let mut queue: Vec<usize> = (0..n).filter(|&i| fwd_in_deg[i] == 0).collect();
    let mut rank = vec![0usize; n];
    let mut head = 0usize;
    while head < queue.len() {
        let u = queue[head];
        head += 1;
        for &v in &fwd_out[u] {
            rank[v] = rank[v].max(rank[u] + 1);
            fwd_in_deg[v] -= 1;
            if fwd_in_deg[v] == 0 {
                queue.push(v);
            }
        }
    }

    // Source pull-down compaction: pull root nodes closer to their earliest child
    // (e.g., `GUI --> IPC`, `HOST --> BRIDGE --> IPC` aligns GUI/CLI right above IPC!).
    for u in 0..n {
        if fwd_in[u].is_empty() && !fwd_out[u].is_empty() {
            let min_child = fwd_out[u].iter().map(|&v| rank[v]).min().unwrap_or(0);
            if min_child > rank[u] + 1 {
                rank[u] = min_child - 1;
            }
        }
    }

    let max_rank = rank.iter().copied().max().unwrap_or(0);
    let num_layers = max_rank + 1;
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); num_layers];
    for (u, &r) in rank.iter().enumerate() {
        layers[r].push(u);
    }

    // 3. Crossing minimization: barycenter sweeps (keeping subgraph peers contiguous).
    let mut order_in_layer = vec![0usize; n];
    let update_order = |layers: &[Vec<usize>], order: &mut [usize]| {
        for layer in layers {
            for (pos, &u) in layer.iter().enumerate() {
                order[u] = pos;
            }
        }
    };
    update_order(&layers, &mut order_in_layer);

    for _ in 0..4 {
        // Forward sweep (order each layer by average position of predecessors)
        for r in 1..num_layers {
            layers[r].sort_by(|&a, &b| {
                let ga = spec.nodes[a].group;
                let gb = spec.nodes[b].group;
                let ba = barycenter(&fwd_in[a], &order_in_layer, order_in_layer[a] as f32);
                let bb = barycenter(&fwd_in[b], &order_in_layer, order_in_layer[b] as f32);
                ga.cmp(&gb)
                    .then_with(|| ba.total_cmp(&bb))
                    .then_with(|| a.cmp(&b))
            });
            update_order(&layers, &mut order_in_layer);
        }
        // Backward sweep (order each layer by average position of successors)
        for r in (0..num_layers.saturating_sub(1)).rev() {
            layers[r].sort_by(|&a, &b| {
                let ga = spec.nodes[a].group;
                let gb = spec.nodes[b].group;
                let ba = barycenter(&fwd_out[a], &order_in_layer, order_in_layer[a] as f32);
                let bb = barycenter(&fwd_out[b], &order_in_layer, order_in_layer[b] as f32);
                ga.cmp(&gb)
                    .then_with(|| ba.total_cmp(&bb))
                    .then_with(|| a.cmp(&b))
            });
            update_order(&layers, &mut order_in_layer);
        }
    }

    // 4. Coordinate assignment with dynamic per-rank gap sized to fit edge labels comfortably
    let horiz = spec.direction.is_horizontal();
    let rev = spec.direction.is_reversed();

    let base_rank_gap = if horiz { 58.0 * scale } else { 52.0 * scale };
    let node_gap = if horiz { 28.0 * scale } else { 26.0 * scale };

    // Measure edge label widths/heights between adjacent ranks so pills never crowd arrowheads
    let mut rank_gap_between = vec![base_rank_gap; num_layers.saturating_sub(1)];
    for (ei, e) in spec.edges.iter().enumerate() {
        if e.from == e.to || is_back_edge[ei] {
            continue;
        }
        let Some(ref lbl) = e.label else {
            continue;
        };
        let r_lo = rank[e.from].min(rank[e.to]);
        let r_hi = rank[e.from].max(rank[e.to]);
        if r_hi == r_lo + 1 && r_lo < rank_gap_between.len() {
            let tb = measure_text_block(
                lbl,
                11.2 * scale,
                170.0 * scale,
                FontWeight::NORMAL,
                false,
                false,
                theme.edge_label_text,
                theme,
                shaper,
            );
            let needed = if horiz {
                tb.width + 52.0 * scale
            } else {
                tb.height + 44.0 * scale
            };
            rank_gap_between[r_lo] = rank_gap_between[r_lo].max(needed);
        }
    }

    // Compute per-layer primary extent & cross-axis total extent
    let mut layer_primary = vec![0.0f32; num_layers];
    let mut layer_cross = vec![0.0f32; num_layers];
    for (r, layer) in layers.iter().enumerate() {
        let mut max_p = 0.0f32;
        let mut sum_c = 0.0f32;
        for (idx, &u) in layer.iter().enumerate() {
            let (p_sz, c_sz) = if horiz {
                (spec.nodes[u].width, spec.nodes[u].height)
            } else {
                (spec.nodes[u].height, spec.nodes[u].width)
            };
            max_p = max_p.max(p_sz);
            if idx > 0 {
                // Slight extra gap between nodes in different subgraphs
                let extra = if spec.nodes[layer[idx - 1]].group != spec.nodes[u].group {
                    24.0 * scale
                } else {
                    0.0
                };
                sum_c += node_gap + extra;
            }
            sum_c += c_sz;
        }
        layer_primary[r] = max_p;
        layer_cross[r] = sum_c;
    }

    let max_cross = layer_cross.iter().copied().fold(0.0f32, f32::max);
    let mut layer_p_start = vec![0.0f32; num_layers];
    let mut cur_p = 0.0f32;
    let layer_iter: Vec<usize> = if rev {
        (0..num_layers).rev().collect()
    } else {
        (0..num_layers).collect()
    };
    for (seq_i, &r) in layer_iter.iter().enumerate() {
        if seq_i > 0 {
            let prev_r = layer_iter[seq_i - 1];
            let gap_idx = prev_r.min(r);
            cur_p += rank_gap_between
                .get(gap_idx)
                .copied()
                .unwrap_or(base_rank_gap);
        }
        layer_p_start[r] = cur_p;
        cur_p += layer_primary[r];
    }

    // Center each node inside its layer slot
    let mut pos: Vec<(f32, f32)> = vec![(0.0, 0.0); n];
    for (r, layer) in layers.iter().enumerate() {
        let mut cur_c = (max_cross - layer_cross[r]) * 0.5;
        for (idx, &u) in layer.iter().enumerate() {
            if idx > 0 {
                let extra = if spec.nodes[layer[idx - 1]].group != spec.nodes[u].group {
                    24.0 * scale
                } else {
                    0.0
                };
                cur_c += node_gap + extra;
            }
            let (p_sz, c_sz) = if horiz {
                (spec.nodes[u].width, spec.nodes[u].height)
            } else {
                (spec.nodes[u].height, spec.nodes[u].width)
            };
            let p_coord = layer_p_start[r] + (layer_primary[r] - p_sz) * 0.5;
            if horiz {
                pos[u] = (p_coord, cur_c);
            } else {
                pos[u] = (cur_c, p_coord);
            }
            cur_c += c_sz;
        }
    }

    // 5. Compute subgraph bounding boxes (bottom-up for nested subgraphs)
    let sg_pad_x = 18.0 * scale;
    let sg_pad_top = 34.0 * scale;
    let sg_pad_bot = 16.0 * scale;
    let mut sg_bounds: Vec<Option<(f32, f32, f32, f32)>> = vec![None; spec.groups.len()];

    // Expand from member nodes
    for (u, node) in spec.nodes.iter().enumerate() {
        let mut cur_sg = node.group;
        while let Some(sg_idx) = cur_sg {
            let (nx, ny) = pos[u];
            let nw = node.width;
            let nh = node.height;
            let entry = &mut sg_bounds[sg_idx];
            match entry {
                Some((min_x, min_y, max_x, max_y)) => {
                    *min_x = min_x.min(nx);
                    *min_y = min_y.min(ny);
                    *max_x = max_x.max(nx + nw);
                    *max_y = max_y.max(ny + nh);
                }
                None => *entry = Some((nx, ny, nx + nw, ny + nh)),
            }
            cur_sg = spec.groups[sg_idx].parent;
        }
    }

    // Add padding per nesting depth (inner subgraphs padded first, outer wraps inner)
    let mut sg_depths = vec![0usize; spec.groups.len()];
    for i in 0..spec.groups.len() {
        let mut d = 0usize;
        let mut cur = spec.groups[i].parent;
        while let Some(p) = cur {
            d += 1;
            cur = spec.groups[p].parent;
            if d > 16 {
                break;
            }
        }
        sg_depths[i] = d;
    }
    let mut sg_order: Vec<usize> = (0..spec.groups.len()).collect();
    sg_order.sort_by(|&a, &b| sg_depths[b].cmp(&sg_depths[a])); // deepest first

    for &sg_idx in &sg_order {
        if let Some((min_x, min_y, max_x, max_y)) = sg_bounds[sg_idx] {
            let padded = (
                min_x - sg_pad_x,
                min_y - sg_pad_top,
                max_x + sg_pad_x,
                max_y + sg_pad_bot,
            );
            sg_bounds[sg_idx] = Some(padded);
            if let Some(parent) = spec.groups[sg_idx].parent {
                match &mut sg_bounds[parent] {
                    Some((pmx, pmy, pxx, pxy)) => {
                        *pmx = pmx.min(padded.0);
                        *pmy = pmy.min(padded.1);
                        *pxx = pxx.max(padded.2);
                        *pxy = pxy.max(padded.3);
                    }
                    None => sg_bounds[parent] = Some(padded),
                }
            }
        }
    }

    // 6. Compute exact bounding box including arcs, self-loops, back-edge labels, and title
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (u, node) in spec.nodes.iter().enumerate() {
        min_x = min_x.min(pos[u].0);
        min_y = min_y.min(pos[u].1);
        max_x = max_x.max(pos[u].0 + node.width);
        max_y = max_y.max(pos[u].1 + node.height);
    }
    for b in sg_bounds.iter().flatten() {
        min_x = min_x.min(b.0);
        min_y = min_y.min(b.1);
        max_x = max_x.max(b.2);
        max_y = max_y.max(b.3);
    }

    // Account for actual arch/self-loop reach on whichever side curves extend
    let mut back_idx = 0usize;
    for (ei, e) in spec.edges.iter().enumerate() {
        if e.from == e.to {
            let u = e.from;
            max_x = max_x.max(pos[u].0 + spec.nodes[u].width + 46.0 * scale);
            min_y = min_y.min(pos[u].1 - 14.0 * scale);
            max_y = max_y.max(pos[u].1 + spec.nodes[u].height + 14.0 * scale);
            continue;
        }
        let rank_diff = (rank[e.to] as isize - rank[e.from] as isize).abs();
        if is_back_edge[ei] || rank_diff > 1 {
            let sign = if back_idx.is_multiple_of(2) {
                1.0
            } else {
                -1.0
            };
            back_idx += 1;
            let arch = if is_back_edge[ei] {
                (48.0 + (rank_diff as f32 * 14.0).min(80.0)) * scale
            } else {
                (32.0 + (rank_diff as f32 * 10.0).min(60.0)) * scale
            };
            let label_extra = if e.label.is_some() { 18.0 * scale } else { 0.0 };
            let reach = arch * 0.78 + label_extra;
            let uy = pos[e.from].1 + spec.nodes[e.from].height * 0.5;
            let vy = pos[e.to].1 + spec.nodes[e.to].height * 0.5;
            let ux = pos[e.from].0 + spec.nodes[e.from].width * 0.5;
            let vx = pos[e.to].0 + spec.nodes[e.to].width * 0.5;
            if horiz {
                if sign > 0.0 {
                    max_y = max_y.max(uy.max(vy) + reach);
                } else {
                    min_y = min_y.min(uy.min(vy) - reach);
                }
            } else if sign > 0.0 {
                max_x = max_x.max(ux.max(vx) + reach);
            } else {
                min_x = min_x.min(ux.min(vx) - reach);
            }
        }
    }

    let pad = 24.0 * scale;

    let title_block = spec.title.as_ref().map(|t| {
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

    let shift_x = pad - min_x;
    let shift_y = pad + title_h - min_y;

    let content_w = (max_x - min_x) + pad * 2.0;
    let total_w = content_w.max(title_block.as_ref().map_or(0.0, |tb| tb.width + pad * 2.0));
    let total_h = (max_y - min_y) + pad * 2.0 + title_h;

    // Shift everything into positive canvas space
    let extra_center_x = ((total_w - content_w) * 0.5).max(0.0);
    for p in &mut pos {
        p.0 += shift_x + extra_center_x;
        p.1 += shift_y;
    }
    for b in sg_bounds.iter_mut().flatten() {
        b.0 += shift_x + extra_center_x;
        b.1 += shift_y;
        b.2 += shift_x + extra_center_x;
        b.3 += shift_y;
    }

    let mut ops = Vec::new();

    // Optional centered diagram title
    if let Some(tb) = title_block {
        let tx = (total_w - tb.width) * 0.5;
        emit_left_text(&mut ops, tb, tx, pad * 0.75);
    }

    // 7. Paint subgraphs (outermost first)
    let mut sg_paint_order: Vec<usize> = (0..spec.groups.len()).collect();
    sg_paint_order.sort_by(|&a, &b| sg_depths[a].cmp(&sg_depths[b]));
    for sg_idx in sg_paint_order {
        let Some((x0, y0, x1, y1)) = sg_bounds[sg_idx] else {
            continue;
        };
        let sg = &spec.groups[sg_idx];
        let fill = sg.style.fill.map(rgb_hex).unwrap_or(theme.subgraph_bg);
        let border = sg
            .style
            .stroke
            .map(rgb_hex)
            .unwrap_or(theme.subgraph_border);
        let title_col = sg
            .style
            .text_color
            .map(rgb_hex)
            .unwrap_or(theme.subgraph_title);
        ops.push(CanvasOp::Quad {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
            fill,
            border_color: border,
            border_width: 1.2 * scale,
            corner_radius: 10.0 * scale,
        });
        if !sg.title.is_empty() {
            let shaped = shape_line(
                &sg.title,
                11.8 * scale,
                FontWeight::SEMIBOLD,
                false,
                false,
                title_col,
                theme,
                shaper,
            );
            ops.push(CanvasOp::Text {
                x: x0 + 12.0 * scale,
                y: y0 + 8.0 * scale,
                shaped: shaped.shaped,
                line_height: 16.0 * scale,
            });
        }
    }

    // 8. Paint edges (behind nodes for clean overlaps, with edge labels painted AFTER nodes!)
    // Distribute incoming/outgoing port offsets when multiple adjacent forward edges share a node
    // so converging arrowheads never stack on the exact same pixel.
    let mut in_ports: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut out_ports: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (ei, e) in spec.edges.iter().enumerate() {
        if e.from != e.to
            && !is_back_edge[ei]
            && (rank[e.to] as isize - rank[e.from] as isize).abs() == 1
        {
            in_ports[e.to].push(ei);
            out_ports[e.from].push(ei);
        }
    }
    let mut edge_in_offset = vec![0.0f32; spec.edges.len()];
    let mut edge_out_offset = vec![0.0f32; spec.edges.len()];
    for (v, edges_in) in in_ports.iter_mut().enumerate() {
        if edges_in.len() > 1 {
            edges_in.sort_by(|&a, &b| {
                let ca = if horiz {
                    pos[spec.edges[a].from].1 + spec.nodes[spec.edges[a].from].height * 0.5
                } else {
                    pos[spec.edges[a].from].0 + spec.nodes[spec.edges[a].from].width * 0.5
                };
                let cb = if horiz {
                    pos[spec.edges[b].from].1 + spec.nodes[spec.edges[b].from].height * 0.5
                } else {
                    pos[spec.edges[b].from].0 + spec.nodes[spec.edges[b].from].width * 0.5
                };
                ca.total_cmp(&cb)
            });
            let side_len = if horiz {
                spec.nodes[v].height
            } else {
                spec.nodes[v].width
            };
            let span = (side_len * 0.52).min((edges_in.len() as f32 - 1.0) * 26.0 * scale);
            let count = edges_in.len() as f32;
            for (k, &ei) in edges_in.iter().enumerate() {
                edge_in_offset[ei] = -span * 0.5 + span * (k as f32 / (count - 1.0));
            }
        }
    }
    for (u, edges_out) in out_ports.iter_mut().enumerate() {
        if edges_out.len() > 1 {
            edges_out.sort_by(|&a, &b| {
                let ca = if horiz {
                    pos[spec.edges[a].to].1 + spec.nodes[spec.edges[a].to].height * 0.5
                } else {
                    pos[spec.edges[a].to].0 + spec.nodes[spec.edges[a].to].width * 0.5
                };
                let cb = if horiz {
                    pos[spec.edges[b].to].1 + spec.nodes[spec.edges[b].to].height * 0.5
                } else {
                    pos[spec.edges[b].to].0 + spec.nodes[spec.edges[b].to].width * 0.5
                };
                ca.total_cmp(&cb)
            });
            let side_len = if horiz {
                spec.nodes[u].height
            } else {
                spec.nodes[u].width
            };
            let factor = if spec.nodes[u].shape_for_clip == NodeShape::Diamond {
                0.38
            } else {
                0.48
            };
            let span = (side_len * factor).min((edges_out.len() as f32 - 1.0) * 24.0 * scale);
            let count = edges_out.len() as f32;
            for (k, &ei) in edges_out.iter().enumerate() {
                edge_out_offset[ei] = -span * 0.5 + span * (k as f32 / (count - 1.0));
            }
        }
    }

    // Group parallel edges between the same unordered node pair to fan them slightly apart.
    let mut pair_totals: HashMap<(usize, usize), usize> = HashMap::new();
    for e in &spec.edges {
        let key = (e.from.min(e.to), e.from.max(e.to));
        *pair_totals.entry(key).or_insert(0) += 1;
    }
    let mut pair_seen: HashMap<(usize, usize), usize> = HashMap::new();
    let mut deferred_labels: Vec<(f32, f32, String)> = Vec::new();
    let mut arch_seq = 0usize;

    for (ei, e) in spec.edges.iter().enumerate() {
        if e.line_style == EdgeLineStyle::Invisible {
            continue;
        }
        let u = e.from;
        let v = e.to;
        let stroke_w = match e.line_style {
            EdgeLineStyle::Thick => 2.5 * scale,
            _ => 1.5 * scale,
        };
        let dash = match e.line_style {
            EdgeLineStyle::Dotted => Some((5.5 * scale, 4.0 * scale)),
            _ => None,
        };

        let ux = pos[u].0 + spec.nodes[u].width * 0.5;
        let uy = pos[u].1 + spec.nodes[u].height * 0.5;
        let vx = pos[v].0 + spec.nodes[v].width * 0.5;
        let vy = pos[v].1 + spec.nodes[v].height * 0.5;

        // Self-loop edge
        if u == v {
            let nw = spec.nodes[u].width;
            let nh = spec.nodes[u].height;
            let p0 = (pos[u].0 + nw, uy - nh * 0.18);
            let p3 = (pos[u].0 + nw, uy + nh * 0.18);
            let loop_out = 36.0 * scale;
            let c1 = (p0.0 + loop_out, p0.1 - 24.0 * scale);
            let c2 = (p3.0 + loop_out, p3.1 + 24.0 * scale);
            ops.push(CanvasOp::StrokePath {
                cmds: vec![
                    DrawCmd::MoveTo(p0.0, p0.1),
                    DrawCmd::CubicTo {
                        c1_x: c1.0,
                        c1_y: c1.1,
                        c2_x: c2.0,
                        c2_y: c2.1,
                        to_x: p3.0,
                        to_y: p3.1,
                    },
                ],
                width: stroke_w,
                color: theme.edge_stroke,
                dash,
            });
            emit_arrow_marker(
                &mut ops,
                p3.0,
                p3.1,
                p3.0 - c2.0,
                p3.1 - c2.1,
                e.end_arrow,
                theme.edge_stroke,
                theme.canvas_bg,
                scale,
            );
            if let Some(ref lbl) = e.label {
                let mid = eval_cubic(p0, c1, c2, p3, 0.5);
                deferred_labels.push((mid.0 + 6.0 * scale, mid.1, lbl.clone()));
            }
            continue;
        }

        let key = (u.min(v), u.max(v));
        let total_p = *pair_totals.get(&key).unwrap_or(&1);
        let idx_p = {
            let c = pair_seen.entry(key).or_insert(0);
            let cur = *c;
            *c += 1;
            cur
        };
        let lateral_shift = if total_p > 1 {
            (idx_p as f32 - (total_p as f32 - 1.0) * 0.5) * 16.0 * scale
        } else {
            0.0
        };

        let rank_diff = (rank[v] as isize - rank[u] as isize).abs();
        let back = is_back_edge[ei];

        // Compute smooth cubic Bézier control points and clip endpoints to exact node borders
        let (p0, c1, c2, p3) = if back || rank_diff > 1 {
            // Arch outward to avoid cutting through intermediate nodes
            let sign = if arch_seq.is_multiple_of(2) {
                1.0
            } else {
                -1.0
            };
            arch_seq += 1;
            let arch = if back {
                (48.0 + (rank_diff as f32 * 14.0).min(80.0)) * scale * sign
            } else {
                (32.0 + (rank_diff as f32 * 10.0).min(60.0)) * scale * sign + lateral_shift
            };
            let (raw_c1, raw_c2) = if horiz {
                (
                    (ux + (vx - ux) * 0.25, uy + arch),
                    (ux + (vx - ux) * 0.75, vy + arch),
                )
            } else {
                (
                    (ux + arch, uy + (vy - uy) * 0.25),
                    (vx + arch, uy + (vy - uy) * 0.75),
                )
            };
            let start_pt = clip_ray_to_shape(
                ux,
                uy,
                spec.nodes[u].width,
                spec.nodes[u].height,
                spec.nodes[u].shape_for_clip,
                raw_c1.0,
                raw_c1.1,
            );
            let end_pt = clip_ray_to_shape(
                vx,
                vy,
                spec.nodes[v].width,
                spec.nodes[v].height,
                spec.nodes[v].shape_for_clip,
                raw_c2.0,
                raw_c2.1,
            );
            (start_pt, raw_c1, raw_c2, end_pt)
        } else if horiz {
            let out_off = edge_out_offset[ei];
            let in_off = edge_in_offset[ei];
            let go_right = vx >= ux;
            let start_pt = if matches!(
                spec.nodes[u].shape_for_clip,
                NodeShape::Circle | NodeShape::DoubleCircle | NodeShape::Diamond
            ) {
                clip_ray_to_shape(
                    ux,
                    uy,
                    spec.nodes[u].width,
                    spec.nodes[u].height,
                    spec.nodes[u].shape_for_clip,
                    vx,
                    vy + out_off,
                )
            } else {
                (
                    if go_right {
                        pos[u].0 + spec.nodes[u].width
                    } else {
                        pos[u].0
                    },
                    uy + out_off,
                )
            };
            let end_pt = if matches!(
                spec.nodes[v].shape_for_clip,
                NodeShape::Circle | NodeShape::DoubleCircle | NodeShape::Diamond
            ) {
                clip_ray_to_shape(
                    vx,
                    vy,
                    spec.nodes[v].width,
                    spec.nodes[v].height,
                    spec.nodes[v].shape_for_clip,
                    ux,
                    uy + in_off,
                )
            } else {
                (
                    if go_right {
                        pos[v].0
                    } else {
                        pos[v].0 + spec.nodes[v].width
                    },
                    vy + in_off,
                )
            };
            let sdx = end_pt.0 - start_pt.0;
            (
                start_pt,
                (start_pt.0 + sdx * 0.46, start_pt.1 + lateral_shift * 0.6),
                (end_pt.0 - sdx * 0.46, end_pt.1 + lateral_shift * 0.6),
                end_pt,
            )
        } else {
            let out_off = edge_out_offset[ei];
            let in_off = edge_in_offset[ei];
            let go_down = vy >= uy;
            let start_pt = if matches!(
                spec.nodes[u].shape_for_clip,
                NodeShape::Circle | NodeShape::DoubleCircle | NodeShape::Diamond
            ) {
                clip_ray_to_shape(
                    ux,
                    uy,
                    spec.nodes[u].width,
                    spec.nodes[u].height,
                    spec.nodes[u].shape_for_clip,
                    vx + out_off,
                    vy,
                )
            } else {
                (
                    ux + out_off,
                    if go_down {
                        pos[u].1 + spec.nodes[u].height
                    } else {
                        pos[u].1
                    },
                )
            };
            let end_pt = if matches!(
                spec.nodes[v].shape_for_clip,
                NodeShape::Circle | NodeShape::DoubleCircle | NodeShape::Diamond
            ) {
                clip_ray_to_shape(
                    vx,
                    vy,
                    spec.nodes[v].width,
                    spec.nodes[v].height,
                    spec.nodes[v].shape_for_clip,
                    ux + in_off,
                    uy,
                )
            } else {
                (
                    vx + in_off,
                    if go_down {
                        pos[v].1
                    } else {
                        pos[v].1 + spec.nodes[v].height
                    },
                )
            };
            let sdy = end_pt.1 - start_pt.1;
            (
                start_pt,
                (start_pt.0 + lateral_shift * 0.6, start_pt.1 + sdy * 0.46),
                (end_pt.0 + lateral_shift * 0.6, end_pt.1 - sdy * 0.46),
                end_pt,
            )
        };

        // Shorten shaft slightly at arrowhead tip so thick strokes don't poke past the point
        let end_dir = (p3.0 - c2.0, p3.1 - c2.1);
        let start_dir = (p0.0 - c1.0, p0.1 - c1.1);
        let trim_end = if matches!(e.end_arrow, ArrowEnd::Arrow | ArrowEnd::HollowTriangle) {
            4.5 * scale
        } else {
            0.0
        };
        let trim_start = if matches!(e.start_arrow, ArrowEnd::Arrow | ArrowEnd::HollowTriangle) {
            4.5 * scale
        } else {
            0.0
        };
        let shaft_p0 = nudge_along(p0, (-start_dir.0, -start_dir.1), trim_start);
        let shaft_p3 = nudge_along(p3, (-end_dir.0, -end_dir.1), trim_end);

        ops.push(CanvasOp::StrokePath {
            cmds: vec![
                DrawCmd::MoveTo(shaft_p0.0, shaft_p0.1),
                DrawCmd::CubicTo {
                    c1_x: c1.0,
                    c1_y: c1.1,
                    c2_x: c2.0,
                    c2_y: c2.1,
                    to_x: shaft_p3.0,
                    to_y: shaft_p3.1,
                },
            ],
            width: stroke_w,
            color: theme.edge_stroke,
            dash,
        });

        emit_arrow_marker(
            &mut ops,
            p3.0,
            p3.1,
            end_dir.0,
            end_dir.1,
            e.end_arrow,
            theme.edge_stroke,
            theme.canvas_bg,
            scale,
        );
        emit_arrow_marker(
            &mut ops,
            p0.0,
            p0.1,
            start_dir.0,
            start_dir.1,
            e.start_arrow,
            theme.edge_stroke,
            theme.canvas_bg,
            scale,
        );

        if let Some(ref lbl) = e.label {
            let mid = eval_cubic(p0, c1, c2, p3, 0.5);
            deferred_labels.push((mid.0, mid.1, lbl.clone()));
        }
    }

    // 9. Paint nodes
    for (u, node) in spec.nodes.into_iter().enumerate() {
        let (x, y) = pos[u];
        let w = node.width;
        let h = node.height;
        let _ = &node.id;

        match node.body {
            LayeredNodeBody::Flow {
                text,
                shape,
                fill,
                border,
                stroke_w,
            } => {
                emit_node_shape(&mut ops, x, y, w, h, shape, fill, border, stroke_w, scale);
                let text_y_offset = if shape == NodeShape::Cylinder {
                    5.0 * scale
                } else {
                    0.0
                };
                emit_centered_text(&mut ops, text, x, y + text_y_offset, w, h - text_y_offset);
            }
            LayeredNodeBody::StateMarker(kind) => match kind {
                StateNodeKind::Start => {
                    ops.push(CanvasOp::Quad {
                        x,
                        y,
                        width: w,
                        height: h,
                        fill: theme.start_end_fill,
                        border_color: transparent_black(),
                        border_width: 0.0,
                        corner_radius: w * 0.5,
                    });
                }
                StateNodeKind::End => {
                    ops.push(CanvasOp::Quad {
                        x,
                        y,
                        width: w,
                        height: h,
                        fill: theme.canvas_bg,
                        border_color: theme.start_end_fill,
                        border_width: 2.0 * scale,
                        corner_radius: w * 0.5,
                    });
                    let inset = 5.0 * scale;
                    ops.push(CanvasOp::Quad {
                        x: x + inset,
                        y: y + inset,
                        width: (w - inset * 2.0).max(4.0),
                        height: (h - inset * 2.0).max(4.0),
                        fill: theme.start_end_fill,
                        border_color: transparent_black(),
                        border_width: 0.0,
                        corner_radius: (w - inset * 2.0) * 0.5,
                    });
                }
                StateNodeKind::Choice => {
                    emit_node_shape(
                        &mut ops,
                        x,
                        y,
                        w,
                        h,
                        NodeShape::Diamond,
                        theme.decision_bg,
                        theme.decision_border,
                        1.5 * scale,
                        scale,
                    );
                }
                StateNodeKind::ForkJoin => {
                    ops.push(CanvasOp::Quad {
                        x,
                        y,
                        width: w,
                        height: h,
                        fill: theme.start_end_fill,
                        border_color: transparent_black(),
                        border_width: 0.0,
                        corner_radius: 3.0 * scale,
                    });
                }
                StateNodeKind::Normal => {}
            },
            LayeredNodeBody::StateCard { title, desc } => {
                let r = 11.0 * scale;
                ops.push(CanvasOp::Quad {
                    x,
                    y,
                    width: w,
                    height: h,
                    fill: theme.node_bg,
                    border_color: theme.node_border,
                    border_width: 1.45 * scale,
                    corner_radius: r,
                });
                if let Some(d) = desc {
                    let pad_y = 10.0 * scale;
                    let title_h = title.height;
                    emit_centered_text(&mut ops, title, x, y + pad_y, w, title_h);
                    let div_y = y + pad_y + title_h + 5.0 * scale;
                    ops.push(CanvasOp::StrokePath {
                        cmds: vec![
                            DrawCmd::MoveTo(x + 1.0, div_y),
                            DrawCmd::LineTo(x + w - 1.0, div_y),
                        ],
                        width: 1.0 * scale,
                        color: theme.subgraph_border,
                        dash: None,
                    });
                    emit_centered_text(
                        &mut ops,
                        d,
                        x + 10.0 * scale,
                        div_y + 5.0 * scale,
                        w - 20.0 * scale,
                        h - (div_y - y) - pad_y,
                    );
                } else {
                    emit_centered_text(&mut ops, title, x, y, w, h);
                }
            }
            LayeredNodeBody::UmlClass {
                annotation,
                name,
                fields,
                methods,
            } => {
                let pad_x = 14.0 * scale;
                let sec_pad_y = 7.0 * scale;
                let r = 7.0 * scale;
                let header_h = sec_pad_y * 2.0
                    + name.height
                    + annotation.as_ref().map_or(0.0, |a| a.height + 2.0 * scale);

                // Outer box
                ops.push(CanvasOp::Quad {
                    x,
                    y,
                    width: w,
                    height: h,
                    fill: theme.node_bg,
                    border_color: theme.node_border,
                    border_width: 1.4 * scale,
                    corner_radius: r,
                });
                // Tinted header band
                ops.push(CanvasOp::Quad {
                    x: x + 1.0,
                    y: y + 1.0,
                    width: w - 2.0,
                    height: header_h - 1.0,
                    fill: theme.header_accent_bg,
                    border_color: transparent_black(),
                    border_width: 0.0,
                    corner_radius: (r - 1.0).max(2.0),
                });

                let mut cy = y + sec_pad_y;
                if let Some(ann) = annotation {
                    let ah = ann.height;
                    emit_centered_text(&mut ops, ann, x, cy, w, ah);
                    cy += ah + 2.0 * scale;
                }
                let nh = name.height;
                emit_centered_text(&mut ops, name, x, cy, w, nh);
                let mut cur_y = y + header_h;

                if !fields.is_empty() {
                    ops.push(CanvasOp::StrokePath {
                        cmds: vec![
                            DrawCmd::MoveTo(x + 1.0, cur_y),
                            DrawCmd::LineTo(x + w - 1.0, cur_y),
                        ],
                        width: 1.0 * scale,
                        color: theme.node_border.opacity(0.45),
                        dash: None,
                    });
                    cur_y += sec_pad_y;
                    for (fi, f) in fields.into_iter().enumerate() {
                        if fi > 0 {
                            cur_y += 3.0 * scale;
                        }
                        let fh = f.height;
                        emit_left_text(&mut ops, f, x + pad_x, cur_y);
                        cur_y += fh;
                    }
                    cur_y += sec_pad_y;
                }

                if !methods.is_empty() {
                    ops.push(CanvasOp::StrokePath {
                        cmds: vec![
                            DrawCmd::MoveTo(x + 1.0, cur_y),
                            DrawCmd::LineTo(x + w - 1.0, cur_y),
                        ],
                        width: 1.0 * scale,
                        color: theme.node_border.opacity(0.45),
                        dash: None,
                    });
                    cur_y += sec_pad_y;
                    for (mi, m) in methods.into_iter().enumerate() {
                        if mi > 0 {
                            cur_y += 3.0 * scale;
                        }
                        let mh = m.height;
                        emit_left_text(&mut ops, m, x + pad_x, cur_y);
                        cur_y += mh;
                    }
                }
            }
            LayeredNodeBody::ErEntity {
                name,
                rows,
                col_type_w,
                col_name_w,
            } => {
                let pad_x = 14.0 * scale;
                let col_gap = 12.0 * scale;
                let sec_pad_y = 7.0 * scale;
                let r = 7.0 * scale;
                let header_h = sec_pad_y * 2.0 + name.height;

                ops.push(CanvasOp::Quad {
                    x,
                    y,
                    width: w,
                    height: h,
                    fill: theme.node_bg,
                    border_color: theme.cylinder_border,
                    border_width: 1.4 * scale,
                    corner_radius: r,
                });
                ops.push(CanvasOp::Quad {
                    x: x + 1.0,
                    y: y + 1.0,
                    width: w - 2.0,
                    height: header_h - 1.0,
                    fill: theme.cylinder_bg,
                    border_color: transparent_black(),
                    border_width: 0.0,
                    corner_radius: (r - 1.0).max(2.0),
                });
                emit_centered_text(&mut ops, name, x, y, w, header_h);

                if !rows.is_empty() {
                    let mut cur_y = y + header_h;
                    ops.push(CanvasOp::StrokePath {
                        cmds: vec![
                            DrawCmd::MoveTo(x + 1.0, cur_y),
                            DrawCmd::LineTo(x + w - 1.0, cur_y),
                        ],
                        width: 1.0 * scale,
                        color: theme.cylinder_border.opacity(0.45),
                        dash: None,
                    });
                    cur_y += sec_pad_y;
                    for (ri, (t_blk, n_blk, k_blk)) in rows.into_iter().enumerate() {
                        if ri > 0 {
                            cur_y += 4.0 * scale;
                        }
                        let rh = t_blk.height.max(n_blk.height);
                        emit_left_text(&mut ops, t_blk, x + pad_x, cur_y);
                        emit_left_text(&mut ops, n_blk, x + pad_x + col_type_w + col_gap, cur_y);
                        if let Some(kb) = k_blk {
                            emit_left_text(
                                &mut ops,
                                kb,
                                x + pad_x + col_type_w + col_gap + col_name_w + col_gap,
                                cur_y,
                            );
                        }
                        cur_y += rh;
                    }
                }
            }
        }
    }

    // 10. Paint edge label pills on top so they are always crisp & legible
    for (mx, my, lbl) in deferred_labels {
        emit_edge_label(&mut ops, mx, my, &lbl, theme, scale, shaper);
    }

    MermaidCanvas {
        width: total_w.ceil(),
        height: total_h.ceil(),
        ops,
    }
}

fn barycenter(neighbors: &[usize], order: &[usize], fallback: f32) -> f32 {
    if neighbors.is_empty() {
        return fallback;
    }
    let sum: f32 = neighbors.iter().map(|&n| order[n] as f32).sum();
    sum / neighbors.len() as f32
}

fn nudge_along(pt: (f32, f32), dir: (f32, f32), dist: f32) -> (f32, f32) {
    if dist <= 0.0 {
        return pt;
    }
    let len = (dir.0 * dir.0 + dir.1 * dir.1).sqrt();
    if len < 1e-4 {
        return pt;
    }
    (pt.0 + dir.0 / len * dist, pt.1 + dir.1 / len * dist)
}
