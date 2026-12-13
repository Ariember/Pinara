use super::{
    GraphLayout, GraphPoint, NODE_HEIGHT, PlacedEdge, PlacedNode, SequenceKind, TaskSequence,
};

pub const SEQUENCE_WIDTH: f32 = 256.;
const COLUMN: f32 = SEQUENCE_WIDTH + 94.;
const ROW: f32 = NODE_HEIGHT + 62.;
const TRACK: f32 = 30.;

impl TaskSequence {
    /// One column per entry, one forward rank per source step. Queue cycles
    /// can occur across loop iterations. Keep local order and route any
    /// backwards messages through the gutters instead of reordering a task.
    pub fn layout(&self) -> GraphLayout {
        let mut lanes = Vec::new();
        let mut previous = vec![None; self.events.len()];
        let mut incoming = vec![Vec::new(); self.events.len()];
        let mut last = vec![None; self.events.len()];
        for (id, event) in self.events.iter().enumerate() {
            if event.lane == id {
                lanes.push(id);
            }
            previous[id] = last[event.lane].replace(id);
        }
        for edge in &self.links {
            incoming[edge.to].push(edge.from);
        }
        let mut priority = vec![2; self.events.len()];
        for event in &self.events {
            priority[event.lane] = priority[event.lane].min(match event.kind {
                SequenceKind::CreateTask | SequenceKind::Register => 0,
                SequenceKind::Send => 1,
                _ => 2,
            });
        }
        lanes.sort_by_key(|&lane| priority[lane]);
        let mut columns = vec![0; self.events.len()];
        for (i, &lane) in lanes.iter().enumerate() {
            columns[lane] = i;
        }
        let mut ranks = vec![None; self.events.len()];
        let mut left = self.events.len();
        let mut height = 0;
        while left > 0 {
            let mut pending = None;
            let mut progress = false;
            for id in 0..self.events.len() {
                if ranks[id].is_some() || previous[id].is_some_and(|prev| ranks[prev].is_none()) {
                    continue;
                }
                let mut rank = previous[id]
                    .and_then(|prev| ranks[prev])
                    .map_or(0, |r| r + 1);
                if incoming[id].iter().any(|&from| ranks[from].is_none()) {
                    pending.get_or_insert((id, rank));
                    continue;
                }
                for &from in &incoming[id] {
                    rank = rank.max(ranks[from].unwrap() + 1);
                }
                ranks[id] = Some(rank);
                height = height.max(rank + 1);
                left -= 1;
                progress = true;
            }
            if !progress && let Some((id, rank)) = pending {
                ranks[id] = Some(rank);
                height = height.max(rank + 1);
                left -= 1;
            }
        }
        // Reserve a hit target for every candidate, including repeated sends
        // from the same lane. The top gap also fits a backwards registration.
        let mut tracks = vec![0usize; height];
        for edge in &self.links {
            tracks[ranks[edge.to].unwrap()] += 1;
        }
        let mut bottom = 0.;
        let mut rows = Vec::with_capacity(height);
        for (rank, &count) in tracks.iter().enumerate() {
            if rank == 0 && count > 0 {
                bottom += TRACK;
            }
            bottom += count.saturating_sub(1) as f32 * TRACK;
            rows.push(bottom + ROW / 2.);
            bottom += ROW;
        }
        let mut layout = GraphLayout {
            size: GraphPoint {
                x: lanes.len() as f32 * COLUMN,
                y: bottom,
            },
            ..Default::default()
        };
        for (id, e) in self.events.iter().enumerate() {
            let center = GraphPoint {
                x: (columns[e.lane] as f32 + 0.5) * COLUMN,
                y: rows[ranks[id].unwrap()],
            };
            layout.nodes.push(PlacedNode { id, center });
        }
        for link in &self.links {
            let a = layout.nodes[link.from].center;
            let b = layout.nodes[link.to].center;
            let dir = if a.x <= b.x { 1. } else { -1. };
            let start = GraphPoint {
                x: a.x + dir * SEQUENCE_WIDTH / 2.,
                y: a.y,
            };
            let gutter = a.x + dir * (SEQUENCE_WIDTH / 2. + 26.);
            let track = &mut tracks[ranks[link.to].unwrap()];
            *track -= 1;
            let across = b.y - ROW / 2. - *track as f32 * TRACK;
            let label = GraphPoint {
                x: (gutter + b.x) / 2.,
                y: across,
            };
            layout.edges.push(PlacedEdge {
                id: (link.from, link.to),
                points: vec![
                    start,
                    GraphPoint { x: gutter, y: a.y },
                    GraphPoint {
                        x: gutter,
                        y: across,
                    },
                    GraphPoint { x: b.x, y: across },
                    GraphPoint {
                        x: b.x,
                        y: b.y - NODE_HEIGHT / 2.,
                    },
                ],
                label,
            });
        }
        layout
    }
}
