use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::{Branch, CallDirection, CodeGraph, EdgeId, GraphView, NodeId};

pub const NODE_WIDTH: f32 = 206.;
pub const NODE_HEIGHT: f32 = 60.;
const COLUMN: f32 = NODE_WIDTH + 112.;
const ROW: f32 = NODE_HEIGHT + 44.;
const MARGIN: f32 = 18.;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GraphPoint {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct PlacedNode {
    pub id: NodeId,
    pub center: GraphPoint,
}

#[derive(Clone, Debug)]
pub struct PlacedEdge {
    pub id: EdgeId,
    /// A polyline in graph units from the caller's right port to the target's left port.
    pub points: Vec<GraphPoint>,
    pub label: GraphPoint,
}

#[derive(Debug, Default)]
pub struct GraphLayout {
    pub nodes: Vec<PlacedNode>,
    pub edges: Vec<PlacedEdge>,
    pub hidden: BTreeMap<Branch, usize>,
    pub size: GraphPoint,
}

impl GraphLayout {
    pub fn position(&self, id: NodeId) -> Option<GraphPoint> {
        self.nodes.iter().find(|n| n.id == id).map(|n| n.center)
    }
}

impl CodeGraph {
    /// A focused graph grows outwards in both directions, while the project view
    /// starts at every entry point, including disconnected components and cycles.
    pub fn layout(&self, view: &GraphView, cancelled: impl Fn() -> bool) -> Option<GraphLayout> {
        if cancelled() {
            return None;
        }
        let mut layout = GraphLayout::default();
        let mut edges = BTreeSet::new();
        let mut levels = vec![None; self.nodes.len()];
        let mut columns: BTreeMap<i32, Vec<NodeId>> = BTreeMap::new();
        let mut isolated = Vec::new();
        let mut queue = VecDeque::new();
        if let Some(root) = view.root {
            *levels.get_mut(root)? = Some(0);
            queue.push_back(root);
            while let Some(id) = queue.pop_front() {
                if cancelled() {
                    return None;
                }
                let level = levels[id]?;
                columns.entry(level).or_default().push(id);
                for direction in CallDirection::BOTH {
                    let branch = (id, direction);
                    let Some(&limit) = view.expanded.get(&branch) else {
                        continue;
                    };
                    let children = self.nodes[id].neighbors(direction);
                    if children.len() > limit {
                        layout.hidden.insert(branch, children.len() - limit);
                    }
                    for &neighbor in children.iter().take(limit) {
                        edges.insert(direction.endpoints(id, neighbor));
                        if levels[neighbor].is_none() {
                            levels[neighbor] = Some(
                                level
                                    + if direction == CallDirection::Incoming {
                                        -1
                                    } else {
                                        1
                                    },
                            );
                            queue.push_back(neighbor);
                        }
                    }
                }
            }
        } else {
            let mut pending = BTreeSet::new();
            let mut degree = Vec::with_capacity(self.nodes.len());
            for (id, node) in self.nodes.iter().enumerate() {
                degree.push(node.incoming.len());
                if node.degree() == 0 {
                    isolated.push(id);
                } else {
                    pending.insert(id);
                    if node.incoming.is_empty() {
                        queue.push_back(id);
                    }
                }
            }
            while let Some(&next) = pending.first() {
                if cancelled() {
                    return None;
                }
                // Break a cycle once. Edges to already placed nodes are routed back.
                let id = queue.pop_front().unwrap_or(next);
                pending.remove(&id);
                let level = levels[id].unwrap_or(0);
                columns.entry(level).or_default().push(id);
                for &child in &self.nodes[id].outgoing {
                    edges.insert((id, child));
                    if pending.contains(&child) {
                        levels[child] = Some(levels[child].unwrap_or(0).max(level + 1));
                        degree[child] -= 1;
                        if degree[child] == 0 {
                            queue.push_back(child);
                        }
                    }
                }
            }
        }
        let height = columns.values().map(Vec::len).max().unwrap_or_default();
        let mut positions = vec![GraphPoint::default(); self.nodes.len()];
        let mut place = |id: NodeId, column: usize, row: usize| {
            let center = GraphPoint {
                x: (column as f32 + 0.5) * COLUMN,
                y: MARGIN + (row as f32 + 0.5) * ROW,
            };
            positions[id] = center;
            layout.nodes.push(PlacedNode { id, center });
            layout.size.x = layout.size.x.max(center.x + COLUMN / 2.);
            layout.size.y = layout.size.y.max(center.y + ROW / 2. + MARGIN);
        };
        let width = columns
            .len()
            .max((isolated.len() as f32).sqrt().ceil() as usize)
            .max(1);
        for (column, ids) in columns.values().enumerate() {
            // Share horizontal gutters across columns so a long edge never cuts
            // through a card in a column with the opposite row-count parity.
            let start = (height - ids.len()) / 2;
            for (row, id) in ids.iter().enumerate() {
                place(*id, column, start + row);
            }
        }
        for (i, id) in isolated.into_iter().enumerate() {
            place(id, i % width, height + i / width);
        }
        // Precompute ports and routes once, never while dragging or zooming.
        for id @ (from, to) in edges {
            if cancelled() {
                return None;
            }
            let a = positions[from];
            let b = positions[to];
            let span = (b.x - a.x) / COLUMN;
            let y_offset = ((b.y - a.y) / ROW).clamp(-3., 3.) * 5.;
            let start = GraphPoint {
                x: a.x + NODE_WIDTH / 2.,
                y: a.y + y_offset,
            };
            let end = GraphPoint {
                x: b.x - NODE_WIDTH / 2.,
                y: b.y - y_offset,
            };
            let mut points = vec![start];
            let label = if span == 1. {
                // Cubic Bezier sampled in graph units. Keep the tangent horizontal at the arrow.
                let dx = end.x - start.x;
                for i in 1..16 {
                    let t = i as f32 / 16.;
                    let k = t * t * (3. - 2. * t);
                    points.push(GraphPoint {
                        x: start.x + (1.5 * t - 1.5 * t * t + t * t * t) * dx,
                        y: start.y + k * (end.y - start.y),
                    });
                }
                // Put counts near the end of a fan-out and near the beginning
                // of a fan-in. Crossings are most likely in the middle.
                let out = self.nodes[from].outgoing.len();
                let incoming = self.nodes[to].incoming.len();
                points[if out > incoming {
                    11
                } else if out < incoming {
                    5
                } else {
                    8
                }]
            } else {
                // Route across a row gutter for skip edges, recursion and back edges.
                let y = if span <= 0. {
                    a.y - ROW / 2.
                } else {
                    a.y + ROW / 2.
                };
                let right = start.x + 28.;
                let left = end.x - 28.;
                points.extend([
                    GraphPoint {
                        x: right,
                        y: start.y,
                    },
                    GraphPoint { x: right, y },
                    GraphPoint { x: left, y },
                    GraphPoint { x: left, y: end.y },
                ]);
                GraphPoint {
                    x: (right + left) / 2.,
                    y,
                }
            };
            points.push(end);
            layout.edges.push(PlacedEdge { id, points, label });
        }
        Some(layout)
    }
}
