use super::{
    ControlFlow, FlowBranch, GraphLayout, GraphPoint, NODE_HEIGHT, PlacedEdge, PlacedNode,
};

pub const FLOW_WIDTH: f32 = 262.;
const COLUMN: f32 = FLOW_WIDTH + 56.;
const ROW: f32 = NODE_HEIGHT + 58.;
const SIDE: f32 = 42.;

impl ControlFlow {
    /// Assign a row after every forward predecessor, keeping the two arms of
    /// an if side by side. Loop and goto back edges do not increase the rank.
    /// The edge order is preserved so each wire retains its branch label.
    pub fn layout(&self) -> GraphLayout {
        let mut outgoing = vec![Vec::new(); self.nodes.len()];
        for edge in &self.edges {
            outgoing[edge.from].push(edge.to);
        }
        let mut rank = vec![0; self.nodes.len()];
        let mut rows = Vec::<Vec<usize>>::new();
        for (from, targets) in outgoing.iter().enumerate() {
            if from > 0 && rank[from] == 0 {
                // Reachable only via a later goto or case.
                rank[from] = rank[from - 1] + 1;
            }
            let row = rank[from];
            if row == rows.len() {
                rows.push(Vec::new());
            }
            rows[row].push(from);
            for &to in targets {
                if to > from {
                    rank[to] = rank[to].max(row + 1);
                }
            }
        }
        let width = rows.iter().map(Vec::len).max().unwrap_or(0) as f32 * COLUMN + 2. * SIDE;
        let mut positions = vec![GraphPoint::default(); self.nodes.len()];
        let mut layout = GraphLayout {
            size: GraphPoint {
                x: width,
                y: rows.len() as f32 * ROW,
            },
            ..GraphLayout::default()
        };
        for (row, ids) in rows.iter().enumerate() {
            let left = (width - ids.len() as f32 * COLUMN) / 2.;
            for (column, &id) in ids.iter().enumerate() {
                let center = GraphPoint {
                    x: left + (column as f32 + 0.5) * COLUMN,
                    y: (row as f32 + 0.5) * ROW,
                };
                positions[id] = center;
                layout.nodes.push(PlacedNode { id, center });
            }
        }
        for edge in &self.edges {
            let (from, to) = (edge.from, edge.to);
            let (a, b) = (positions[from], positions[to]);
            let backwards = rank[to] <= rank[from];
            // Parallel loops should each turn around their nearest outside
            // margin instead of crossing the other loop's incoming arrows.
            let left = if backwards {
                a.x + b.x <= width
            } else {
                match edge.branch {
                    FlowBranch::True => true,
                    FlowBranch::False | FlowBranch::NoMatch => false,
                    _ => a.x < width / 2.,
                }
            };
            let side = match edge.branch {
                FlowBranch::True => -1.,
                FlowBranch::False | FlowBranch::NoMatch => 1.,
                FlowBranch::Case => ((b.x - a.x) / COLUMN).clamp(-1., 1.),
                FlowBranch::Next => 0.,
            };
            let start = GraphPoint {
                x: a.x + side * 58.,
                y: a.y + NODE_HEIGHT / 2.,
            };
            let end = GraphPoint {
                x: b.x
                    + if backwards {
                        if left { -58. } else { 58. }
                    } else {
                        ((a.x - b.x) / COLUMN).clamp(-1., 1.) * 64.
                    },
                y: b.y - NODE_HEIGHT / 2.,
            };
            let mut points = vec![start];
            let label = GraphPoint {
                x: start.x,
                y: start.y + 15.,
            };
            if rank[to] == rank[from] + 1 {
                if start.x != end.x {
                    let y = (start.y + end.y) / 2.;
                    points.extend([GraphPoint { x: start.x, y }, GraphPoint { x: end.x, y }]);
                }
            } else {
                // Use the margins for long edges so even a very wide switch
                // between the endpoints cannot obscure a return or back edge.
                let lane = 12. + (to % 5) as f32 * 9.;
                let x = if left { lane } else { width - lane };
                let y1 = start.y + 29.;
                let y2 = end.y - 18.;
                points.extend([
                    GraphPoint { x: start.x, y: y1 },
                    GraphPoint { x, y: y1 },
                    GraphPoint { x, y: y2 },
                    GraphPoint { x: end.x, y: y2 },
                ]);
            }
            points.push(end);
            layout.edges.push(PlacedEdge {
                id: (from, to),
                points,
                label,
            });
        }
        layout
    }
}
