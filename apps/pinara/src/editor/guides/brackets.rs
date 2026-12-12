use std::{
    cell::RefCell,
    collections::HashSet,
    ops::Range,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use gpui_kit::component::input::EditorState;
use gpui_kit::{App, Entity, Task, Window};

use super::GuideSettings;

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_PAIRS: usize = 262_144;
const MAX_VISIBLE_PAIRS: usize = 128;
const MAX_GUIDE_LOOKUPS: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Pair {
    pub open: usize,
    pub close: usize,
}

#[derive(Default)]
pub(super) struct BracketCache {
    key: Option<(usize, String)>,
    index: BracketIndex,
    job: Option<ScanJob>,
}

#[derive(Default)]
struct BracketIndex {
    pairs: Vec<Pair>,
    endpoints: Vec<(usize, usize)>,
    parents: Vec<Option<usize>>,
}

impl BracketIndex {
    fn new(mut pairs: Vec<Pair>) -> Self {
        pairs.sort_unstable_by_key(|pair| pair.open);
        let mut endpoints: Vec<_> = pairs
            .iter()
            .enumerate()
            .flat_map(|(index, pair)| [(pair.open, index), (pair.close, index)])
            .collect();
        endpoints.sort_unstable_by_key(|(offset, _)| *offset);
        let mut open: Vec<usize> = Vec::new();
        let parents = pairs
            .iter()
            .enumerate()
            .map(|(index, pair)| {
                while open
                    .last()
                    .is_some_and(|&parent| pairs[parent].close < pair.open)
                {
                    open.pop();
                }
                let parent = open.last().copied();
                open.push(index);
                parent
            })
            .collect();
        Self {
            pairs,
            endpoints,
            parents,
        }
    }
}

struct ScanJob {
    cancelled: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for ScanJob {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl BracketCache {
    #[cfg(test)]
    pub(super) fn install(&mut self, pairs: Vec<Pair>) {
        self.index = BracketIndex::new(pairs);
    }

    pub(super) fn adjacent(&self, cursor: usize) -> Option<Pair> {
        [Some(cursor), cursor.checked_sub(1)]
            .into_iter()
            .flatten()
            .find_map(|offset| {
                self.index
                    .endpoints
                    .binary_search_by_key(&offset, |(offset, _)| *offset)
                    .ok()
                    .map(|index| self.index.pairs[self.index.endpoints[index].1])
            })
    }

    pub(super) fn enclosing(&self, cursor: usize) -> Option<Pair> {
        self.enclosing_index(cursor)
            .map(|index| self.index.pairs[index])
    }

    fn enclosing_index(&self, cursor: usize) -> Option<usize> {
        let end = self
            .index
            .endpoints
            .partition_point(|(offset, _)| *offset < cursor);
        let &(offset, index) = self.index.endpoints.get(end.checked_sub(1)?)?;
        let pair = self.index.pairs[index];
        if offset == pair.open {
            Some(index)
        } else {
            self.index.parents[index]
        }
    }

    pub(super) fn visible_scopes(
        &self,
        ranges: &[Range<usize>],
        current: Option<Pair>,
        all: bool,
    ) -> Vec<Pair> {
        let current = current.filter(|pair| {
            ranges.iter().take(MAX_GUIDE_LOOKUPS).any(|range| {
                range.start < range.end && pair.open < range.end && pair.close >= range.start
            })
        });
        let mut result: Vec<_> = current.into_iter().collect();
        if !all {
            return result;
        }
        let mut seen = HashSet::new();
        let mut remaining = MAX_GUIDE_LOOKUPS;
        // shortcut: cap visible scopes and index visits, raise only after rendering profiling.
        for range in ranges {
            if remaining == 0 || result.len() == MAX_VISIBLE_PAIRS {
                break;
            }
            remaining -= 1;
            if range.start >= range.end {
                continue;
            }
            let mut enclosing = self.enclosing_index(range.start);
            while let Some(index) = enclosing {
                if remaining == 0 || result.len() == MAX_VISIBLE_PAIRS {
                    return result;
                }
                remaining -= 1;
                if !seen.insert(index) {
                    break;
                }
                let pair = self.index.pairs[index];
                if Some(pair) != current {
                    result.push(pair);
                }
                enclosing = self.index.parents[index];
            }
            let start = self
                .index
                .endpoints
                .partition_point(|(offset, _)| *offset < range.start);
            for &(_, index) in self.index.endpoints[start..]
                .iter()
                .take_while(|(offset, _)| *offset < range.end)
            {
                if remaining == 0 || result.len() == MAX_VISIBLE_PAIRS {
                    return result;
                }
                remaining -= 1;
                if seen.insert(index) && Some(self.index.pairs[index]) != current {
                    result.push(self.index.pairs[index]);
                }
            }
        }
        result
    }
}

pub(super) fn refresh(
    editor: &Entity<EditorState>,
    settings: &GuideSettings,
    shared: &Rc<RefCell<BracketCache>>,
    window: &Window,
    cx: &App,
) {
    let state = editor.read(cx);
    let language = state.language_name().to_string();
    let supported = matches!(language.as_str(), "c" | "cpp" | "json" | "text");
    if (!settings.highlight_brackets && !settings.bracket_guides)
        || state.is_composing()
        || !supported
    {
        *shared.borrow_mut() = BracketCache::default();
        return;
    }
    let key = (state.display_map().version(), language);
    if shared.borrow().key.as_ref() == Some(&key) {
        return;
    }
    if !settings.bracket_guides
        && ![Some(state.cursor()), state.cursor().checked_sub(1)]
            .into_iter()
            .flatten()
            .any(|offset| {
                offset < state.text().len() && b"()[]{}".contains(&state.text().byte(offset))
            })
    {
        *shared.borrow_mut() = BracketCache::default();
        return;
    }
    *shared.borrow_mut() = BracketCache {
        key: Some(key.clone()),
        ..Default::default()
    };
    // shortcut: very large or costly documents omit bracket decoration, use a syntax service for larger inputs.
    if state.text().len() > MAX_BYTES {
        return;
    }
    let text = state.text().clone();
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel = cancelled.clone();
    let background = cx.background_executor().spawn(async move {
        let deadline = Instant::now() + Duration::from_millis(200);
        let mut source = String::with_capacity(text.len());
        for chunk in text.chunks() {
            if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
                return None;
            }
            source.push_str(chunk);
        }
        let pairs = scan(&source, || {
            cancel.load(Ordering::Relaxed) || Instant::now() >= deadline
        })?;
        let index = BracketIndex::new(pairs);
        (!cancel.load(Ordering::Relaxed) && Instant::now() < deadline).then_some(index)
    });
    let weak = Rc::downgrade(shared);
    let editor = editor.downgrade();
    let task = window.spawn(cx, async move |cx| {
        let Some(index) = background.await else {
            return;
        };
        let Some(shared) = weak.upgrade() else { return };
        let _ = cx.update(|window, cx| {
            let Some(editor) = editor.upgrade() else {
                return;
            };
            if editor.read(cx).display_map().version() != key.0
                || shared.borrow().key.as_ref() != Some(&key)
            {
                return;
            }
            shared.borrow_mut().index = index;
            editor.update(cx, |_, cx| cx.notify());
            window.refresh();
        });
    });
    shared.borrow_mut().job = Some(ScanJob {
        cancelled,
        _task: task,
    });
}

pub(super) fn scan(source: &str, mut cancelled: impl FnMut() -> bool) -> Option<Vec<Pair>> {
    let bytes = source.as_bytes();
    let mut stack = Vec::new();
    let mut pairs = Vec::new();
    let mut offset = 0;
    let mut next_check = 0;
    while offset < bytes.len() {
        if offset >= next_check {
            if cancelled() || pairs.len() + stack.len() >= MAX_PAIRS {
                return None;
            }
            next_check = offset + 4096;
        }
        match bytes[offset] {
            b'R' if bytes.get(offset + 1) == Some(&b'"') => {
                let start = offset + 2;
                let delimiter_end =
                    (start..bytes.len().min(start + 17)).find(|&index| bytes[index] == b'(');
                if let Some(end) = delimiter_end {
                    let delimiter = &bytes[start..end];
                    if delimiter
                        .iter()
                        .all(|byte| !byte.is_ascii_whitespace() && !b"()\\".contains(byte))
                    {
                        offset = end + 1;
                        while offset < bytes.len() {
                            if offset % 4096 == 0 && cancelled() {
                                return None;
                            }
                            if bytes[offset] == b')'
                                && bytes.get(offset + 1..offset + 1 + delimiter.len())
                                    == Some(delimiter)
                                && bytes.get(offset + 1 + delimiter.len()) == Some(&b'"')
                            {
                                offset += delimiter.len() + 2;
                                break;
                            }
                            offset += 1;
                        }
                        continue;
                    }
                }
                offset += 1;
            }
            quote @ (b'"' | b'\'') => {
                offset += 1;
                while offset < bytes.len() {
                    if offset >= next_check {
                        if cancelled() {
                            return None;
                        }
                        next_check = offset + 4096;
                    }
                    let byte = bytes[offset];
                    offset += 1;
                    if byte == b'\\' {
                        offset = (offset + 1).min(bytes.len());
                    } else if byte == quote {
                        break;
                    }
                }
            }
            b'/' if bytes.get(offset + 1) == Some(&b'/') => {
                offset += 2;
                while offset < bytes.len() {
                    if offset % 4096 == 0 && cancelled() {
                        return None;
                    }
                    if bytes[offset] == b'\n' {
                        let previous = if offset > 0 && bytes[offset - 1] == b'\r' {
                            offset - 1
                        } else {
                            offset
                        };
                        if previous == 0 || bytes[previous - 1] != b'\\' {
                            break;
                        }
                    }
                    offset += 1;
                }
            }
            b'/' if bytes.get(offset + 1) == Some(&b'*') => {
                offset += 2;
                while offset < bytes.len() {
                    if offset % 4096 == 0 && cancelled() {
                        return None;
                    }
                    if bytes[offset] == b'*' && bytes.get(offset + 1) == Some(&b'/') {
                        offset += 2;
                        break;
                    }
                    offset += 1;
                }
            }
            open @ (b'(' | b'[' | b'{') => {
                stack.push((open, offset));
                offset += 1;
            }
            close @ (b')' | b']' | b'}') => {
                if let Some((open, start)) = stack.pop()
                    && matches!((open, close), (b'(', b')') | (b'[', b']') | (b'{', b'}'))
                {
                    pairs.push(Pair {
                        open: start,
                        close: offset,
                    });
                } else {
                    stack.clear();
                }
                offset += 1;
            }
            _ => offset += 1,
        }
    }
    (!cancelled()).then_some(pairs)
}
