use std::collections::{HashSet, VecDeque};

use gpui_kit::ScrollHandle;
use pinara_core::DocumentId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SplitDirection {
    Right,
    Down,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PaneNode {
    Leaf(u64),
    Split {
        id: u64,
        direction: SplitDirection,
        first: Box<Self>,
        second: Box<Self>,
    },
}

impl PaneNode {
    pub fn contains_split(&self, split_id: u64) -> bool {
        match self {
            Self::Leaf(_) => false,
            Self::Split {
                id, first, second, ..
            } => {
                *id == split_id || first.contains_split(split_id) || second.contains_split(split_id)
            }
        }
    }

    fn split(&mut self, pane: u64, next: u64, split_id: u64, direction: SplitDirection) -> bool {
        match self {
            Self::Leaf(id) if *id == pane => {
                *self = Self::Split {
                    id: split_id,
                    direction,
                    first: Box::new(Self::Leaf(pane)),
                    second: Box::new(Self::Leaf(next)),
                };
                true
            }
            Self::Split { first, second, .. } => {
                first.split(pane, next, split_id, direction)
                    || second.split(pane, next, split_id, direction)
            }
            _ => false,
        }
    }

    fn retain(self, panes: &HashSet<u64>) -> Option<Self> {
        match self {
            Self::Leaf(id) => panes.contains(&id).then_some(Self::Leaf(id)),
            Self::Split {
                id,
                direction,
                first,
                second,
            } => match (first.retain(panes), second.retain(panes)) {
                (Some(first), Some(second)) => Some(Self::Split {
                    id,
                    direction,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (first, second) => first.or(second),
            },
        }
    }
}

pub(super) struct EditorPane {
    pub id: u64,
    pub tabs: Vec<DocumentId>,
    pub active: Option<DocumentId>,
    pub scroll: ScrollHandle,
}

impl EditorPane {
    fn new(id: u64, tabs: Vec<DocumentId>, active: Option<DocumentId>) -> Self {
        Self {
            id,
            tabs,
            active,
            scroll: ScrollHandle::new(),
        }
    }

    fn remove(&mut self, doc: DocumentId) {
        if let Some(index) = self.tabs.iter().position(|id| *id == doc) {
            self.tabs.remove(index);
            if self.active == Some(doc) {
                self.active = self.tabs.get(index).or_else(|| self.tabs.last()).copied();
            }
        }
    }
}

pub(super) struct PaneModel {
    pub groups: Vec<EditorPane>,
    pub root: PaneNode,
    pub focused: u64,
    pub expanded: bool,
    pub pinned: HashSet<DocumentId>,
    pub recent: VecDeque<DocumentId>,
    next_id: u64,
    last_active: Option<DocumentId>,
    cycling_recent: bool,
}

impl Default for PaneModel {
    fn default() -> Self {
        Self {
            groups: vec![EditorPane::new(0, Vec::new(), None)],
            root: PaneNode::Leaf(0),
            focused: 0,
            expanded: false,
            pinned: HashSet::new(),
            recent: VecDeque::new(),
            next_id: 1,
            last_active: None,
            cycling_recent: false,
        }
    }
}

impl PaneModel {
    pub fn group(&self, id: u64) -> Option<&EditorPane> {
        self.groups.iter().find(|pane| pane.id == id)
    }

    pub fn owner(&self, doc: DocumentId) -> Option<u64> {
        self.groups
            .iter()
            .find(|pane| pane.tabs.contains(&doc))
            .map(|pane| pane.id)
    }

    pub fn active(&self) -> Option<DocumentId> {
        self.group(self.focused).and_then(|pane| pane.active)
    }

    pub fn all_tabs(&self) -> Vec<DocumentId> {
        self.groups
            .iter()
            .flat_map(|pane| pane.tabs.iter().copied())
            .collect()
    }

    pub fn sync(&mut self, open: &[DocumentId], active: Option<DocumentId>) {
        let open_set: HashSet<_> = open.iter().copied().collect();
        for pane in &mut self.groups {
            pane.tabs.retain(|id| open_set.contains(id));
            if pane.active.is_some_and(|id| !pane.tabs.contains(&id)) {
                pane.active = pane.tabs.first().copied();
            }
        }
        self.pinned.retain(|id| open_set.contains(id));
        self.recent.retain(|id| open_set.contains(id));
        let known: HashSet<_> = self.all_tabs().into_iter().collect();
        let focused = self
            .groups
            .iter()
            .position(|pane| pane.id == self.focused)
            .unwrap_or(0);
        for id in open.iter().copied().filter(|id| !known.contains(id)) {
            self.groups[focused].tabs.push(id);
            self.recent.push_front(id);
        }
        self.prune_empty();
        if let Some(active) = active {
            self.activate(active);
        }
    }

    pub fn activate(&mut self, doc: DocumentId) -> bool {
        let Some(pane) = self.groups.iter_mut().find(|pane| pane.tabs.contains(&doc)) else {
            return false;
        };
        self.focused = pane.id;
        pane.active = Some(doc);
        if self.last_active != Some(doc) {
            self.cycling_recent = false;
            self.recent.retain(|id| *id != doc);
            self.recent.push_front(doc);
            self.last_active = Some(doc);
        }
        true
    }

    pub fn remove(&mut self, doc: DocumentId) -> Option<DocumentId> {
        for pane in &mut self.groups {
            pane.remove(doc);
        }
        self.pinned.remove(&doc);
        self.recent.retain(|id| *id != doc);
        self.prune_empty();
        self.active()
    }

    fn prune_empty(&mut self) {
        if self.groups.iter().any(|pane| !pane.tabs.is_empty()) {
            self.groups.retain(|pane| !pane.tabs.is_empty());
        } else {
            self.groups.truncate(1);
        }
        if self.group(self.focused).is_none() {
            self.focused = self.groups[0].id;
        }
        let ids = self.groups.iter().map(|pane| pane.id).collect();
        self.root = self
            .root
            .clone()
            .retain(&ids)
            .unwrap_or(PaneNode::Leaf(self.focused));
        if self.groups.len() == 1 {
            self.expanded = false;
        }
    }

    /// Moves the existing editor. The caller first supplies another document when its group has one tab.
    pub fn split(&mut self, doc: DocumentId, direction: SplitDirection) -> bool {
        let Some(index) = self.groups.iter().position(|pane| pane.tabs.contains(&doc)) else {
            return false;
        };
        if self.groups[index].tabs.len() < 2 {
            return false;
        }
        let source = self.groups[index].id;
        let destination = self.next_id;
        let split_id = self.next_id + 1;
        if !self.root.split(source, destination, split_id, direction) {
            return false;
        }
        self.next_id += 2;
        self.groups[index].remove(doc);
        self.groups.insert(
            index + 1,
            EditorPane::new(destination, vec![doc], Some(doc)),
        );
        self.focused = destination;
        self.expanded = false;
        self.activate(doc);
        true
    }

    pub fn cycle_pane(&self, backwards: bool) -> Option<DocumentId> {
        let index = self
            .groups
            .iter()
            .position(|pane| pane.id == self.focused)?;
        let next = if backwards {
            (index + self.groups.len() - 1) % self.groups.len()
        } else {
            (index + 1) % self.groups.len()
        };
        self.groups[next].active
    }

    pub fn cycle_tab(&self, backwards: bool) -> Option<DocumentId> {
        let pane = self.group(self.focused)?;
        let current = pane.tabs.iter().position(|id| Some(*id) == pane.active)?;
        let next = if backwards {
            (current + pane.tabs.len() - 1) % pane.tabs.len()
        } else {
            (current + 1) % pane.tabs.len()
        };
        pane.tabs.get(next).copied()
    }

    pub fn cycle_recent(&mut self, backwards: bool) -> Option<DocumentId> {
        let active = self.active()?;
        let current = self.recent.iter().position(|id| *id == active)?;
        let next = if backwards {
            (current + self.recent.len() - 1) % self.recent.len()
        } else {
            (current + 1) % self.recent.len()
        };
        let target = self.recent[next];
        // Keep the order stable until Control is released or another action selects a tab.
        self.last_active = Some(target);
        self.cycling_recent = true;
        Some(target)
    }

    pub fn finish_recent_cycle(&mut self) {
        if std::mem::take(&mut self.cycling_recent)
            && let Some(active) = self.active()
        {
            self.recent.retain(|id| *id != active);
            self.recent.push_front(active);
        }
    }

    pub fn merge_all(&mut self) {
        let active = self.active();
        let mut tabs = self.all_tabs();
        tabs.sort_by_key(|id| !self.pinned.contains(id));
        self.groups = vec![EditorPane::new(self.focused, tabs, active)];
        self.root = PaneNode::Leaf(self.focused);
        self.expanded = false;
    }

    pub fn toggle_pin(&mut self, doc: DocumentId) {
        if self.owner(doc).is_none() {
            return;
        }
        if !self.pinned.remove(&doc) {
            self.pinned.insert(doc);
        }
        for pane in &mut self.groups {
            pane.tabs.sort_by_key(|id| !self.pinned.contains(id));
        }
    }

    pub fn move_tab(&mut self, doc: DocumentId, pane_id: u64, before: Option<DocumentId>) -> bool {
        if before == Some(doc) || self.owner(doc).is_none() {
            return false;
        }
        let Some(target) = self.group(pane_id) else {
            return false;
        };
        if before.is_some_and(|id| !target.tabs.contains(&id)) {
            return false;
        }
        for pane in &mut self.groups {
            pane.remove(doc);
        }
        let target = self
            .groups
            .iter_mut()
            .find(|pane| pane.id == pane_id)
            .unwrap();
        let requested = before
            .and_then(|id| target.tabs.iter().position(|tab| *tab == id))
            .unwrap_or(target.tabs.len());
        let pinned_count = target
            .tabs
            .iter()
            .take_while(|id| self.pinned.contains(id))
            .count();
        let index = if self.pinned.contains(&doc) {
            requested.min(pinned_count)
        } else {
            requested.max(pinned_count)
        };
        target.tabs.insert(index, doc);
        target.active = Some(doc);
        self.focused = pane_id;
        self.prune_empty();
        self.activate(doc);
        true
    }
}
