use std::collections::VecDeque;

use super::{CodeGraph, NodeId};

pub const MAX_PATHS: usize = 20;
pub const MAX_PATH_HOPS: usize = 16;
pub const MAX_PATH_CHECKS: usize = 200_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathLimit {
    Results,
    Hops,
    EdgeChecks,
    Interrupted,
}

#[derive(Debug, Default)]
pub struct PathSearch {
    pub paths: Vec<Vec<NodeId>>,
    pub truncated: Option<PathLimit>,
}

impl CodeGraph {
    /// Directed, simple paths between distinct symbols in this snapshot, shortest first.
    /// Branch visibility and the number of source sites do not affect the search.
    pub fn find_paths(
        &self,
        start: NodeId,
        end: NodeId,
        mut stop: impl FnMut() -> bool,
    ) -> PathSearch {
        let mut paths = Vec::new();
        let mut checks = 0;
        let check = || {
            if checks == MAX_PATH_CHECKS {
                return Err(PathLimit::EdgeChecks);
            }
            if stop() {
                return Err(PathLimit::Interrupted);
            }
            checks += 1;
            Ok(())
        };
        let truncated = self.collect_paths(start, end, check, &mut paths).err();
        PathSearch { paths, truncated }
    }

    fn collect_paths(
        &self,
        start: NodeId,
        end: NodeId,
        mut check: impl FnMut() -> Result<(), PathLimit>,
        paths: &mut Vec<Vec<NodeId>>,
    ) -> Result<(), PathLimit> {
        // Reverse BFS gives a lower bound for each remaining suffix. No simple path
        // can revisit the start, so its predecessors need not be scanned.
        let mut distance = vec![usize::MAX; self.nodes.len()];
        distance[end] = 0;
        let mut queue = VecDeque::from([end]);
        while let Some(id) = queue.pop_front() {
            if id == start {
                continue;
            }
            for &caller in &self.nodes[id].incoming {
                check()?;
                if distance[caller] == usize::MAX {
                    distance[caller] = distance[id] + 1;
                    queue.push_back(caller);
                }
            }
        }

        // Visit one length at a time, in the graph's stable neighbor order. Keep
        // only the current prefix on the stack, even for a very wide diamond.
        let mut hops = distance[start];
        while hops != usize::MAX {
            if hops > MAX_PATH_HOPS {
                return Err(PathLimit::Hops);
            }
            let mut next_hops = usize::MAX;
            let mut path = vec![start];
            let mut stack = vec![self.nodes[start].outgoing.iter()];
            while let Some(edges) = stack.last_mut() {
                let Some(&next) = edges.next() else {
                    stack.pop();
                    path.pop();
                    continue;
                };
                check()?;
                if distance[next] == usize::MAX || path.contains(&next) {
                    continue;
                }
                let minimum = path.len() + distance[next];
                if minimum > hops {
                    next_hops = next_hops.min(minimum);
                } else if next == end {
                    if path.len() == hops {
                        // The limit alone is not evidence that a result was omitted.
                        if paths.len() == MAX_PATHS {
                            return Err(PathLimit::Results);
                        }
                        let mut result = path.clone();
                        result.push(end);
                        paths.push(result);
                    }
                } else {
                    path.push(next);
                    stack.push(self.nodes[next].outgoing.iter());
                }
            }
            hops = next_hops;
        }
        Ok(())
    }
}
