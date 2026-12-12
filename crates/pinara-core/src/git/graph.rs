use super::{GIT_GRAPH_COLORS, GitCommitInfo, GitGraphRow, GitGraphSegment};

#[derive(Debug, Clone)]
struct Pending {
    oid: String,
    line: u32,
    merge_into: Option<usize>,
}

/// Incremental graph layout for commits ordered before their parents.
#[derive(Debug, Clone, Default)]
pub struct GitGraph {
    lanes: Vec<Option<Pending>>,
    next_line: u32,
}

impl GitGraph {
    pub fn new() -> Self {
        Self::default()
    }

    fn new_line(&mut self) -> u32 {
        let line = self.next_line;
        self.next_line = self.next_line.wrapping_add(1);
        line
    }

    fn vacant_lane(&mut self) -> usize {
        if let Some(lane) = self.lanes.iter().position(Option::is_none) {
            lane
        } else {
            self.lanes.push(None);
            self.lanes.len() - 1
        }
    }

    pub fn push(&mut self, oid: &str, parents: &[impl AsRef<str>]) -> GitGraphRow {
        let lane = self
            .lanes
            .iter()
            .position(|pending| pending.as_ref().is_some_and(|pending| pending.oid == oid))
            .unwrap_or_else(|| self.vacant_lane());
        let line = match &self.lanes[lane] {
            Some(pending) => pending.line,
            None => self.new_line(),
        };
        let mut row = GitGraphRow {
            lane,
            color: (line % u32::from(GIT_GRAPH_COLORS)) as u8,
            line,
            up: Vec::new(),
            down: Vec::new(),
            width: self.lanes.len(),
        };

        // Join duplicate destinations one row later to preserve boundary line identities.
        for (from, slot) in self.lanes.iter_mut().enumerate() {
            let Some(pending) = slot else {
                continue;
            };
            let arrives = pending.oid == oid;
            row.up.push(GitGraphSegment {
                from,
                to: if arrives {
                    lane
                } else {
                    pending.merge_into.unwrap_or(from)
                },
                color: (pending.line % u32::from(GIT_GRAPH_COLORS)) as u8,
                line: pending.line,
                skips: !arrives,
            });
            if arrives || pending.merge_into.is_some() {
                *slot = None;
            }
        }

        for (from, pending) in self.lanes.iter().enumerate() {
            if let Some(pending) = pending {
                row.down.push(GitGraphSegment {
                    from,
                    to: from,
                    color: (pending.line % u32::from(GIT_GRAPH_COLORS)) as u8,
                    line: pending.line,
                    skips: true,
                });
            }
        }

        for (index, parent) in parents.iter().enumerate() {
            let parent = parent.as_ref();
            if parents[..index]
                .iter()
                .any(|earlier| earlier.as_ref() == parent)
            {
                continue;
            }
            let merge_into = self.lanes.iter().position(|pending| {
                pending
                    .as_ref()
                    .is_some_and(|pending| pending.oid == parent)
            });
            let (to, branch_line) = if index == 0 {
                (lane, line)
            } else {
                (self.vacant_lane(), self.new_line())
            };
            self.lanes[to] = Some(Pending {
                oid: parent.to_owned(),
                line: branch_line,
                merge_into,
            });
            row.down.push(GitGraphSegment {
                from: lane,
                to,
                color: (branch_line % u32::from(GIT_GRAPH_COLORS)) as u8,
                line: branch_line,
                skips: false,
            });
        }
        row.width = row.width.max(self.lanes.len());
        while self.lanes.last().is_some_and(Option::is_none) {
            self.lanes.pop();
        }
        row
    }
}

pub fn build_commit_graph(commits: &[GitCommitInfo]) -> Vec<GitGraphRow> {
    let mut graph = GitGraph::new();
    commits
        .iter()
        .map(|commit| graph.push(&commit.full_hash, &commit.parents))
        .collect()
}

/// Draws direct parent edges only when both endpoints occur in the iterator.
pub fn build_filtered_commit_graph<'a>(
    commits: impl Iterator<Item = (&'a str, &'a [String])>,
) -> Vec<GitGraphRow> {
    let commits: Vec<_> = commits.collect();
    let visible: std::collections::HashSet<_> = commits.iter().map(|(oid, _)| *oid).collect();
    let mut graph = GitGraph::new();
    let mut visible_parents = Vec::new();
    commits
        .into_iter()
        .map(|(oid, parents)| {
            visible_parents.clear();
            visible_parents.extend(
                parents
                    .iter()
                    .map(String::as_str)
                    .filter(|parent| visible.contains(*parent)),
            );
            graph.push(oid, &visible_parents)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{GitGraph, GitGraphRow};

    fn assert_boundary(previous: &GitGraphRow, current: &GitGraphRow) {
        for down in &previous.down {
            assert!(current.up.iter().any(|up| {
                up.from == down.to && up.line == down.line && up.color == down.color
            }));
        }
        for up in &current.up {
            assert!(previous.down.iter().any(|down| {
                down.to == up.from && down.line == up.line && down.color == up.color
            }));
            if up.skips {
                assert_ne!(up.to, current.lane);
                assert!(current.down.iter().any(|down| down.from == up.to));
            }
        }
    }

    #[test]
    fn shared_parent_stays_compact_with_distinct_tip_lines() {
        let mut graph = GitGraph::new();
        let mut previous = graph.push("tip-0", &["root"]);
        let root_line = previous.line;
        let mut lines = BTreeSet::from([root_line]);
        for index in 1..512 {
            let row = graph.push(&format!("tip-{index}"), &["root"]);
            assert!(row.width <= 3);
            assert!(row.up.len() + row.down.len() <= 4);
            assert!(lines.insert(row.line));
            assert_boundary(&previous, &row);
            previous = row;
        }
        let root = graph.push("root", &[] as &[&str]);
        assert_boundary(&previous, &root);
        assert_eq!(root.line, root_line);
        assert!(root.width <= 3);
        assert!(root.down.is_empty());
    }

    #[test]
    fn recurring_merge_parent_releases_duplicate_tracks() {
        let mut graph = GitGraph::new();
        let mut rows: Vec<_> = (0..256)
            .map(|index| {
                let next = (index + 1).to_string();
                graph.push(&index.to_string(), &[next.as_str(), "root"])
            })
            .collect();
        rows.push(graph.push("256", &["root"]));
        rows.push(graph.push("root", &[] as &[&str]));
        let mut merge_lines = BTreeSet::new();
        for row in &rows[..256] {
            assert_eq!(row.line, rows[0].line);
            let edge = row
                .down
                .iter()
                .find(|edge| edge.from == row.lane && edge.to != row.lane)
                .unwrap();
            assert_ne!(edge.line, row.line);
            assert!(merge_lines.insert(edge.line));
        }
        assert!(rows.iter().all(|row| row.width <= 3));
        assert!(rows.iter().all(|row| row.up.len() + row.down.len() <= 6));
        for pair in rows.windows(2) {
            assert_boundary(&pair[0], &pair[1]);
        }
        assert!(rows.last().unwrap().down.is_empty());
    }

    #[test]
    fn short_branches_join_a_shared_root_without_sharing_line_ids() {
        let mut graph = GitGraph::new();
        let mut previous = graph.push("main", &["root"]);
        let root_line = previous.line;
        let mut lines = BTreeSet::from([root_line]);
        for index in 0..256 {
            let middle = format!("middle-{index}");
            let tip = graph.push(&format!("tip-{index}"), &[middle.as_str()]);
            let branch = graph.push(&middle, &["root"]);
            assert!(tip.width <= 3 && branch.width <= 3);
            assert!(tip.up.len() + tip.down.len() <= 4);
            assert!(branch.up.len() + branch.down.len() <= 4);
            assert!(lines.insert(tip.line));
            assert_eq!(tip.line, branch.line);
            assert_eq!(tip.color, branch.color);
            assert_boundary(&previous, &tip);
            assert_boundary(&tip, &branch);
            previous = branch;
        }
        let root = graph.push("root", &[] as &[&str]);
        assert_boundary(&previous, &root);
        assert_eq!(root.line, root_line);
        assert!(root.width <= 3);
        assert!(root.down.is_empty());
    }

    #[test]
    fn diamond_converges_at_root_and_releases_lanes() {
        let mut graph = GitGraph::new();
        let merge = graph.push("M", &["A", "B"]);
        let left = graph.push("A", &["R"]);
        let right = graph.push("B", &["R"]);
        let root = graph.push("R", &[] as &[&str]);
        assert_eq!([merge.lane, left.lane, right.lane, root.lane], [0, 0, 1, 0]);
        assert_eq!(merge.down.len(), 2);
        assert!(
            root.up
                .iter()
                .any(|segment| segment.from == 1 && segment.to == 0)
        );
        assert!(root.down.is_empty());
        assert_eq!(merge.line, left.line);
        assert_eq!(left.line, root.line);
        assert_ne!(left.line, right.line);
        assert_ne!(merge.down[0].color, merge.down[1].color);
        for pair in [&merge, &left, &right, &root].windows(2) {
            assert_boundary(pair[0], pair[1]);
        }
        let isolated = graph.push("isolated", &[] as &[&str]);
        assert_eq!(isolated.width, 1);
        assert_ne!(isolated.line, root.line);
        assert_ne!(isolated.line, right.line);
        assert!(isolated.up.is_empty());
        assert!(isolated.down.is_empty());
    }
}
