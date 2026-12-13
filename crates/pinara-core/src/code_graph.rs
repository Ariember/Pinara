//! Static source relations in one language server session and build configuration.
//! A site may be an address taken by the caller. It is never an execution count.
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::{FilePathKey, LspRange};

mod flow;
mod flow_layout;
mod layout;
mod paths;
mod protocol;
mod sequence;
mod sequence_layout;

pub use flow::{ControlFlow, FlowBranch, FlowEdge, FlowError, FlowKind, FlowNode, MAX_FLOW_NODES};
pub use flow_layout::FLOW_WIDTH;
pub use layout::{GraphLayout, GraphPoint, NODE_HEIGHT, NODE_WIDTH, PlacedEdge, PlacedNode};
pub use paths::{MAX_PATH_CHECKS, MAX_PATH_HOPS, MAX_PATHS, PathLimit, PathSearch};
pub use protocol::{
    CallItem, CallNeighbor, FunctionPosition, parse_call_items, parse_call_neighbors,
    parse_function_positions,
};
pub use sequence::{
    SequenceEvent, SequenceFunction, SequenceKind, SequenceLink, SequenceSite, TaskSequence,
};
pub use sequence_layout::SEQUENCE_WIDTH;

pub type NodeId = usize;
pub type EdgeId = (NodeId, NodeId);
pub type Branch = (NodeId, CallDirection);
pub const BRANCH_PAGE: usize = 12;

/// The graph can read files without opening tabs. Only local, absolute paths
/// are eligible, including when the server sends a file URI with an authority.
pub fn is_local_graph_path(path: &std::path::Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        matches!(path.components().next(), Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    }
    #[cfg(not(windows))]
    {
        !path.as_os_str().as_encoded_bytes().starts_with(b"//")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CallDirection {
    Incoming,
    Outgoing,
}

impl CallDirection {
    pub const BOTH: [Self; 2] = [Self::Incoming, Self::Outgoing];

    pub fn endpoints(self, node: NodeId, neighbor: NodeId) -> EdgeId {
        match self {
            Self::Incoming => (neighbor, node),
            Self::Outgoing => (node, neighbor),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SymbolKey {
    file: FilePathKey,
    selection: LspRange,
    kind: u32,
    name: String,
    detail: Option<String>,
}

#[derive(Debug, Clone)]
pub struct GraphNode {
    pub item: Arc<CallItem>,
    /// documentSymbol can supply signatures missing from the call hierarchy.
    pub signature: Option<String>,
    incoming: Vec<NodeId>,
    outgoing: Vec<NodeId>,
}

impl GraphNode {
    pub fn neighbors(&self, direction: CallDirection) -> &[NodeId] {
        match direction {
            CallDirection::Incoming => &self.incoming,
            CallDirection::Outgoing => &self.outgoing,
        }
    }

    pub fn degree(&self) -> usize {
        self.incoming.len() + self.outgoing.len()
    }
}

#[derive(Debug, Default, Clone)]
pub struct CodeGraph {
    ids: HashMap<SymbolKey, NodeId>,
    nodes: Vec<GraphNode>,
    // Both incomingCalls and outgoingCalls report ranges in the source (caller) file.
    sites: BTreeMap<EdgeId, Vec<LspRange>>,
}

impl CodeGraph {
    pub fn nodes(&self) -> &[GraphNode] {
        &self.nodes
    }

    pub fn sites(&self, edge: EdgeId) -> &[LspRange] {
        self.sites.get(&edge).map_or(&[], Vec::as_slice)
    }

    pub fn edge_count(&self) -> usize {
        self.sites.len()
    }

    pub fn insert(&mut self, item: Arc<CallItem>, signature: Option<String>) -> NodeId {
        let key = SymbolKey {
            file: FilePathKey::from_path(&item.path),
            selection: item.selection,
            kind: item.kind,
            name: item.name.clone(),
            detail: item.detail.clone(),
        };
        if let Some(&id) = self.ids.get(&key) {
            if signature.is_some() {
                self.nodes[id].signature = signature;
            }
            return id;
        }
        let id = self.nodes.len();
        self.ids.insert(key, id);
        self.nodes.push(GraphNode {
            signature: signature.or_else(|| item.detail.clone()),
            item,
            incoming: Vec::new(),
            outgoing: Vec::new(),
        });
        id
    }

    pub fn connect(&mut self, branch: Branch, calls: impl IntoIterator<Item = CallNeighbor>) {
        for call in calls {
            let other = self.insert(call.item, None);
            let (from, to) = branch.1.endpoints(branch.0, other);
            let sites = self.sites.entry((from, to)).or_insert_with(|| {
                self.nodes[from].outgoing.push(to);
                self.nodes[to].incoming.push(from);
                Vec::new()
            });
            sites.extend(call.sites);
            sites.sort_unstable_by_key(|r| (r.start, r.end));
            sites.dedup();
        }
    }
}

/// Only expanded branches contribute to reachability in a focused graph.
/// Collapsing a branch keeps shared descendants reachable through other parents.
#[derive(Debug, Clone, Default)]
pub struct GraphView {
    pub root: Option<NodeId>,
    pub expanded: BTreeMap<Branch, usize>,
}

impl GraphView {
    pub fn focused(root: NodeId) -> Self {
        Self {
            root: Some(root),
            expanded: CallDirection::BOTH
                .into_iter()
                .map(|d| ((root, d), BRANCH_PAGE))
                .collect(),
        }
    }
}
