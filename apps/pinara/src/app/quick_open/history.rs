use std::path::PathBuf;

use pinara_core::{DocumentId, FilePathKey};

const MAX_HISTORY: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NavigationLocation {
    pub document: DocumentId,
    pub path: Option<PathBuf>,
    pub line: u32,
    pub column: u32,
}

impl NavigationLocation {
    pub fn same_position(&self, other: &Self) -> bool {
        self.line == other.line
            && self.column == other.column
            && (self.document == other.document
                || self
                    .path
                    .as_ref()
                    .zip(other.path.as_ref())
                    .is_some_and(|(a, b)| FilePathKey::from_path(a) == FilePathKey::from_path(b)))
    }
}

#[derive(Clone, Default)]
pub(super) struct NavigationHistory {
    back: Vec<NavigationLocation>,
    forward: Vec<NavigationLocation>,
}

impl NavigationHistory {
    pub fn record(&mut self, location: NavigationLocation) {
        push_distinct(&mut self.back, location);
        self.forward.clear();
    }

    pub fn step(
        &mut self,
        forward: bool,
        current: Option<NavigationLocation>,
        mut available: impl FnMut(&NavigationLocation) -> bool,
    ) -> Option<NavigationLocation> {
        let (from, to) = if forward {
            (&mut self.forward, &mut self.back)
        } else {
            (&mut self.back, &mut self.forward)
        };
        while let Some(target) = from.pop() {
            if !available(&target)
                || current
                    .as_ref()
                    .is_some_and(|current| current.same_position(&target))
            {
                continue;
            }
            if let Some(current) = current {
                push_distinct(to, current);
            }
            return Some(target);
        }
        None
    }

    #[cfg(test)]
    pub fn lengths(&self) -> (usize, usize) {
        (self.back.len(), self.forward.len())
    }
}

fn push_distinct(items: &mut Vec<NavigationLocation>, location: NavigationLocation) {
    if items
        .last()
        .is_some_and(|last| last.same_position(&location))
    {
        return;
    }
    items.push(location);
    if items.len() > MAX_HISTORY {
        items.remove(0);
    }
}
