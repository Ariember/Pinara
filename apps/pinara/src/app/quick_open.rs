//! Workspace file, tab, symbol and command selection.

mod history;
mod languages;
mod query;
mod scan;
mod sources;
mod view;

#[cfg(test)]
#[path = "quick_open/tests/mod.rs"]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, ScrollStrategy, Subscription,
    Task, UniformListScrollHandle, Window,
};
use pinara_core::{ColumnUnit, DocumentId, FilePathKey, WorkspaceEpoch, tr};
use pinara_engine::process::CancelToken;

use super::PinaraWorkbench;
use super::commands::Command;
use history::{NavigationHistory, NavigationLocation};
use query::{Mode, Query};

const MAX_RESULTS: usize = 200;
const MAX_QUERY_CHARACTERS: usize = 512;
const SOURCE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
enum Target {
    File(PathBuf),
    Tab(DocumentId),
    Symbol {
        document: DocumentId,
        version: u64,
        line: u32,
    },
    Command(Command),
    Language {
        document: DocumentId,
        id: Option<&'static str>,
    },
    Line(DocumentId),
}

#[derive(Clone)]
struct Candidate {
    label: String,
    detail: String,
    search_path: String,
    shortcut: Option<String>,
    badge: Option<String>,
    priority: usize,
    target: Target,
}

struct Worker {
    cancel: CancelToken,
    _task: Task<()>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct Replay {
    target: NavigationLocation,
    previous: NavigationHistory,
}

#[derive(Default)]
pub(super) struct QuickOpen {
    open: bool,
    input: Option<Entity<InputState>>,
    _input_subscription: Option<Subscription>,
    return_focus: Option<FocusHandle>,
    query: Query,
    candidates: Arc<Vec<Candidate>>,
    results: Vec<usize>,
    total_matches: usize,
    selected: usize,
    scroll: UniformListScrollHandle,
    source_generation: u64,
    search_generation: u64,
    epoch: Option<WorkspaceEpoch>,
    source_worker: Option<Worker>,
    search_worker: Option<Worker>,
    source_loading: bool,
    filtering: bool,
    history: NavigationHistory,
    replay: Option<Replay>,
    suppress_navigation_recording: bool,
}

impl QuickOpen {
    pub(super) fn cancel(&mut self) {
        self.open = false;
        self.cancel_workers();
        self.candidates = Arc::default();
        self.results.clear();
        self.return_focus = None;
    }

    fn accepts(&self, epoch: WorkspaceEpoch, source: u64, search: Option<u64>) -> bool {
        self.open
            && self.epoch == Some(epoch)
            && self.source_generation == source
            && search.is_none_or(|search| search == self.search_generation)
    }

    fn composing(&self, cx: &App) -> bool {
        self.input
            .as_ref()
            .is_some_and(|input| input.read(cx).is_composing())
    }

    fn cancel_workers(&mut self) {
        self.source_worker = None;
        self.search_worker = None;
        self.source_loading = false;
        self.filtering = false;
        self.source_generation = self.source_generation.wrapping_add(1);
        self.search_generation = self.search_generation.wrapping_add(1);
    }
}

impl PinaraWorkbench {
    pub(super) fn open_quick_open(
        &mut self,
        prefix: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_navigation_epoch();
        if !self.quick_open.open {
            self.quick_open.return_focus = window.focused(cx);
        }
        if self.quick_open.input.is_none() {
            let input = cx.new(|cx| {
                crate::language::input(window, cx, || tr!("workbench.quick_open.placeholder"))
            });
            let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
                if !this.quick_open.open {
                    return;
                }
                match event {
                    InputEvent::Change => this.refresh_quick_open_query(cx),
                    InputEvent::PressEnter { .. } => this.accept_quick_open(window, cx),
                    _ => {}
                }
            });
            self.quick_open.input = Some(input);
            self.quick_open._input_subscription = Some(subscription);
        }
        self.quick_open.open = true;
        self.quick_open.query = Query::parse(prefix);
        if let Some(input) = self.quick_open.input.clone() {
            input.update(cx, |state, cx| {
                state.set_value(prefix.to_string(), window, cx);
                state.focus(window, cx);
            });
        }
        self.prepare_quick_open_source(cx);
        let view = cx.entity().downgrade();
        let generation = self.quick_open.source_generation;
        window.defer(cx, move |window, cx| {
            let _ = view.update(cx, |this, cx| {
                if this.quick_open.open
                    && this.quick_open.source_generation == generation
                    && let Some(input) = this.quick_open.input.clone()
                {
                    input.update(cx, |state, cx| state.focus(window, cx));
                }
            });
        });
        cx.notify();
    }

    pub(super) fn is_quick_open(&self) -> bool {
        self.quick_open.open
    }

    pub(super) fn dismiss_quick_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.quick_open.open {
            return false;
        }
        if !self.quick_open.composing(cx) {
            self.close_quick_open(window, cx);
        }
        true
    }

    pub(super) fn cancel_quick_open(&mut self, cx: &mut Context<Self>) {
        self.quick_open.cancel();
        cx.notify();
    }

    fn close_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.quick_open.return_focus.take();
        self.cancel_quick_open(cx);
        if let Some(focus) = focus {
            focus.focus(window, cx);
        }
    }

    pub(super) fn render_quick_open(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        view::render(self, cx)
    }

    fn refresh_quick_open_query(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.quick_open.input.as_ref() else {
            return;
        };
        let query = Query::parse(&input.read(cx).value());
        let changed_mode = query.mode != self.quick_open.query.mode;
        self.quick_open.query = query;
        if changed_mode {
            self.prepare_quick_open_source(cx);
        } else {
            self.filter_quick_open(cx);
        }
    }

    fn filter_quick_open(&mut self, cx: &mut Context<Self>) {
        self.quick_open.search_worker = None;
        self.quick_open.search_generation = self.quick_open.search_generation.wrapping_add(1);
        self.quick_open.results.clear();
        self.quick_open.total_matches = 0;
        self.quick_open.selected = 0;
        self.quick_open.filtering = false;
        if self.quick_open.query.invalid_location
            || self.quick_open.query.text.chars().count() > MAX_QUERY_CHARACTERS
        {
            cx.notify();
            return;
        }
        let query = self.quick_open.query.text.clone();
        let candidates = self.quick_open.candidates.clone();
        if candidates.len() <= 500 {
            let (results, total) = ranked_matches(&query, &candidates, &CancelToken::new());
            self.quick_open.results = results;
            self.quick_open.total_matches = total;
            self.quick_open
                .scroll
                .scroll_to_item(0, ScrollStrategy::Top);
            cx.notify();
            return;
        }
        let epoch = self.workspace_epoch;
        let source = self.quick_open.source_generation;
        let search = self.quick_open.search_generation;
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runtime.handle().spawn(async move {
            tokio::select! {
                _ = worker_cancel.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_millis(35)) => {}
            }
            let filter_cancel = worker_cancel.clone();
            let job = tokio::task::spawn_blocking(move || {
                ranked_matches(&query, &candidates, &filter_cancel)
            });
            let result = tokio::select! {
                _ = worker_cancel.cancelled() => return,
                result = tokio::time::timeout(SOURCE_TIMEOUT, job) => match result {
                    Ok(result) => result.map_err(|error| error.to_string()),
                    Err(_) => {
                        worker_cancel.cancel();
                        Err(tr!("workbench.quick_open.scan_timeout").to_string())
                    }
                },
            };
            let _ = tx.send(result);
        });
        self.quick_open.filtering = true;
        let task = cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else { return };
            let _ = this.update(cx, |this, cx| {
                if this.workspace_epoch != epoch
                    || !this.quick_open.accepts(epoch, source, Some(search))
                {
                    return;
                }
                this.quick_open.filtering = false;
                this.quick_open.search_worker = None;
                match result {
                    Ok((results, total)) => {
                        this.quick_open.results = results;
                        this.quick_open.total_matches = total;
                        this.quick_open
                            .scroll
                            .scroll_to_item(0, ScrollStrategy::Top);
                    }
                    Err(error) => this
                        .notices
                        .error(tr!("workbench.quick_open.search_failed", error = error)),
                }
                cx.notify();
            });
        });
        self.quick_open.search_worker = Some(Worker {
            cancel,
            _task: task,
        });
        cx.notify();
    }

    fn move_quick_open_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.quick_open.results.len();
        if len == 0 || self.quick_open.composing(cx) {
            return;
        }
        self.quick_open.selected =
            (self.quick_open.selected as isize + delta).rem_euclid(len as isize) as usize;
        self.quick_open
            .scroll
            .scroll_to_item(self.quick_open.selected, ScrollStrategy::Center);
        cx.notify();
    }

    fn accept_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.quick_open.open
            || self.quick_open.filtering
            || self.quick_open.composing(cx)
            || self.quick_open.epoch != Some(self.workspace_epoch)
        {
            return;
        }
        let Some(candidate) = self
            .quick_open
            .results
            .get(self.quick_open.selected)
            .and_then(|index| self.quick_open.candidates.get(*index))
            .cloned()
        else {
            return;
        };
        let location = self.quick_open.query.location;
        if let Target::Symbol {
            document, version, ..
        } = candidate.target
            && (!self
                .tabs
                .get(&document)
                .is_some_and(|tab| tab.meta.version == version)
                || self.tab_strip.active_id() != Some(document))
        {
            self.prepare_quick_open_source(cx);
            self.notices
                .warning(tr!("workbench.quick_open.symbol_stale").to_string());
            return;
        }
        if let Target::Language { document, .. } = candidate.target
            && (!self.tabs.contains_key(&document) || self.tab_strip.active_id() != Some(document))
        {
            self.prepare_quick_open_source(cx);
            self.notices
                .warning(tr!("workbench.quick_open.language_document_changed").into());
            return;
        }
        self.close_quick_open(window, cx);
        if !matches!(
            candidate.target,
            Target::Command(_) | Target::Language { .. }
        ) {
            self.record_navigation(cx);
            self.quick_open.suppress_navigation_recording = true;
        }
        match candidate.target {
            Target::Command(command) => command.run(self, window, cx),
            Target::Language { document, id } => match id {
                Some(id) => self.set_tab_language(document, id, cx),
                None => self.set_tab_language_auto(document, cx),
            },
            Target::File(path) => {
                if let Some(location) = location {
                    self.navigate_to_location(
                        path,
                        true,
                        Some(location.line),
                        location.column,
                        ColumnUnit::Char,
                        window,
                        cx,
                    );
                } else {
                    self.open_path(path, window, cx);
                }
            }
            Target::Tab(document) | Target::Line(document) => {
                if self.tabs.contains_key(&document) {
                    self.activate_tab(document, window, cx);
                    if let Some(location) = location {
                        self.jump_active_editor_to_line(
                            location.line,
                            location.column,
                            ColumnUnit::Char,
                            window,
                            cx,
                        );
                    }
                }
            }
            Target::Symbol { document, line, .. } => {
                self.activate_tab(document, window, cx);
                self.jump_active_editor_to_line(line, None, ColumnUnit::Char, window, cx);
            }
        }
        self.quick_open.suppress_navigation_recording = false;
    }

    fn ensure_navigation_epoch(&mut self) {
        if self.quick_open.epoch != Some(self.workspace_epoch) {
            self.quick_open.cancel_workers();
            self.quick_open.epoch = Some(self.workspace_epoch);
            self.quick_open.history = NavigationHistory::default();
            self.quick_open.replay = None;
        }
    }

    fn navigation_location(&self, cx: &App) -> Option<NavigationLocation> {
        let tab = self.active_tab()?;
        let position = tab.editor.cursor_position(cx);
        Some(NavigationLocation {
            document: tab.meta.id,
            path: (!tab.meta.is_untitled).then(|| tab.meta.path.clone()),
            line: position.line + 1,
            column: position.character + 1,
        })
    }

    pub(super) fn record_navigation(&mut self, cx: &App) {
        self.ensure_navigation_epoch();
        if self.quick_open.suppress_navigation_recording || self.quick_open.replay.is_some() {
            return;
        }
        if let Some(location) = self.navigation_location(cx) {
            self.quick_open.history.record(location);
        }
    }

    pub(super) fn finish_navigation(&mut self, succeeded: bool, cx: &App) {
        let Some(replay) = self.quick_open.replay.take() else {
            return;
        };
        let landed = self.navigation_location(cx).is_some_and(|location| {
            location.document == replay.target.document
                || location
                    .path
                    .as_ref()
                    .zip(replay.target.path.as_ref())
                    .is_some_and(|(a, b)| FilePathKey::from_path(a) == FilePathKey::from_path(b))
        });
        if !succeeded || !landed {
            self.quick_open.history = replay.previous;
        }
    }

    pub(super) fn navigate_history(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_navigation_epoch();
        if self.quick_open.replay.is_some() {
            return;
        }
        let current = self.navigation_location(cx);
        let previous = self.quick_open.history.clone();
        let target = self.quick_open.history.step(forward, current, |target| {
            target.path.is_some() || self.tabs.contains_key(&target.document)
        });
        let Some(target) = target else {
            self.report_warning(tr!("workbench.quick_open.history_end").to_string());
            cx.notify();
            return;
        };
        self.close_quick_open(window, cx);
        self.quick_open.replay = Some(Replay {
            target: target.clone(),
            previous,
        });
        self.quick_open.suppress_navigation_recording = true;
        let document = self
            .tabs
            .contains_key(&target.document)
            .then_some(target.document)
            .or_else(|| {
                target
                    .path
                    .as_ref()
                    .and_then(|path| self.tab_strip.find_by_path(path))
            });
        if let Some(document) = document {
            self.activate_tab(document, window, cx);
            self.jump_active_editor_to_line(
                target.line,
                Some(target.column),
                ColumnUnit::Char,
                window,
                cx,
            );
            self.finish_navigation(true, cx);
        } else if let Some(path) = target.path {
            self.navigate_to_location(
                path,
                true,
                Some(target.line),
                Some(target.column),
                ColumnUnit::Char,
                window,
                cx,
            );
            if self.pending_opens.is_empty() {
                self.finish_navigation(false, cx);
            }
        }
        self.quick_open.suppress_navigation_recording = false;
        cx.notify();
    }
}

fn display_path(path: &Path, root: Option<&Path>) -> String {
    root.and_then(|root| pinara_core::relative_path_components(root, path))
        .map(|parts| parts.join("/"))
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn ranked_matches(
    query: &str,
    candidates: &[Candidate],
    cancel: &CancelToken,
) -> (Vec<usize>, usize) {
    let mut matches = Vec::new();
    let absolute_query = Path::new(query).is_absolute();
    let mut query = query::FuzzyQuery::new(query);
    for (index, candidate) in candidates.iter().enumerate() {
        if index % 64 == 0 && cancel.is_cancelled() {
            return (Vec::new(), 0);
        }
        let path =
            if matches!(candidate.target, Target::File(_) | Target::Tab(_)) && !absolute_query {
                &candidate.detail
            } else {
                &candidate.search_path
            };
        if let Some(score) = query.score(&candidate.label, path) {
            matches.push((index, score));
        }
    }
    let compare = |(a, score_a): &(usize, i64), (b, score_b): &(usize, i64)| {
        score_b
            .cmp(score_a)
            .then_with(|| candidates[*a].priority.cmp(&candidates[*b].priority))
            .then_with(|| candidates[*a].label.cmp(&candidates[*b].label))
            .then_with(|| candidates[*a].detail.cmp(&candidates[*b].detail))
            // Preserve the original stable order when all ranking fields tie.
            .then_with(|| a.cmp(b))
    };
    let total = matches.len();
    if total > MAX_RESULTS {
        matches.select_nth_unstable_by(MAX_RESULTS, compare);
        matches.truncate(MAX_RESULTS);
    }
    matches.sort_unstable_by(compare);
    (matches.into_iter().map(|(index, _)| index).collect(), total)
}
