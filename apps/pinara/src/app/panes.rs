//! Editor groups retain the workbench's single editor and document identity for each tab.

mod model;
mod paths;
mod preview;
mod tabs;
#[cfg(test)]
mod tests;

use super::*;
use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel, v_resizable};
use model::{PaneModel, PaneNode, SplitDirection};

const CLOSED_TAB_HISTORY_LIMIT: usize = 32;

struct ClosedTab {
    path: PathBuf,
    encoding: TextEncoding,
}

#[derive(Default)]
pub(super) struct EditorPanes {
    model: PaneModel,
    closed: VecDeque<ClosedTab>,
    trim_scheduled: bool,
    resizes: HashMap<u64, Entity<ResizableState>>,
    previews: HashSet<DocumentId>,
    pending_preview: Option<preview::PendingPreview>,
    stale_previews: HashMap<FilePathKey, preview::PendingPreview>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaneCommand {
    SplitRight,
    SplitDown,
    MergeAll,
    NextPane,
    PreviousPane,
    ExpandPane,
    ClosePane,
    NextTab,
    PreviousTab,
    RecentNext,
    RecentPrevious,
    KeepPreview,
    CopyFileName,
    CopyAbsolutePath,
    CopyRelativePath,
    RevealInTree,
    CloseTab,
    CloseOthers,
    CloseLeft,
    CloseRight,
    CloseSaved,
    CloseAll,
    TogglePin,
    ReopenClosed,
    Tab1,
    Tab2,
    Tab3,
    Tab4,
    Tab5,
    Tab6,
    Tab7,
    Tab8,
    Tab9,
}

impl PaneCommand {
    pub(super) const ALL: &[Self] = &[
        Self::SplitRight,
        Self::SplitDown,
        Self::MergeAll,
        Self::NextPane,
        Self::PreviousPane,
        Self::ExpandPane,
        Self::ClosePane,
        Self::NextTab,
        Self::PreviousTab,
        Self::RecentNext,
        Self::RecentPrevious,
        Self::KeepPreview,
        Self::CopyFileName,
        Self::CopyAbsolutePath,
        Self::CopyRelativePath,
        Self::RevealInTree,
        Self::CloseTab,
        Self::CloseOthers,
        Self::CloseLeft,
        Self::CloseRight,
        Self::CloseSaved,
        Self::CloseAll,
        Self::TogglePin,
        Self::ReopenClosed,
        Self::Tab1,
        Self::Tab2,
        Self::Tab3,
        Self::Tab4,
        Self::Tab5,
        Self::Tab6,
        Self::Tab7,
        Self::Tab8,
        Self::Tab9,
    ];

    pub(super) fn id(self) -> &'static str {
        match self {
            Self::SplitRight => "workbench.panes.split_right",
            Self::SplitDown => "workbench.panes.split_down",
            Self::MergeAll => "workbench.panes.merge_all",
            Self::NextPane => "workbench.panes.next_pane",
            Self::PreviousPane => "workbench.panes.previous_pane",
            Self::ExpandPane => "workbench.panes.expand_pane",
            Self::ClosePane => "workbench.panes.close_pane",
            Self::NextTab => "workbench.panes.next_tab",
            Self::PreviousTab => "workbench.panes.previous_tab",
            Self::RecentNext => "workbench.panes.recent_next",
            Self::RecentPrevious => "workbench.panes.recent_previous",
            Self::KeepPreview => "workbench.panes.keep_preview",
            Self::CopyFileName => "workbench.panes.copy_file_name",
            Self::CopyAbsolutePath => "workbench.panes.copy_absolute_path",
            Self::CopyRelativePath => "workbench.panes.copy_relative_path",
            Self::RevealInTree => "workbench.panes.reveal_in_tree",
            Self::CloseTab => "workbench.panes.close_tab",
            Self::CloseOthers => "workbench.panes.close_others",
            Self::CloseLeft => "workbench.panes.close_left",
            Self::CloseRight => "workbench.panes.close_right",
            Self::CloseSaved => "workbench.panes.close_saved",
            Self::CloseAll => "workbench.panes.close_all",
            Self::TogglePin => "workbench.panes.toggle_pin",
            Self::ReopenClosed => "workbench.panes.reopen_closed",
            Self::Tab1 => "workbench.panes.tab_1",
            Self::Tab2 => "workbench.panes.tab_2",
            Self::Tab3 => "workbench.panes.tab_3",
            Self::Tab4 => "workbench.panes.tab_4",
            Self::Tab5 => "workbench.panes.tab_5",
            Self::Tab6 => "workbench.panes.tab_6",
            Self::Tab7 => "workbench.panes.tab_7",
            Self::Tab8 => "workbench.panes.tab_8",
            Self::Tab9 => "workbench.panes.tab_9",
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::SplitRight => pinara_core::tr!("workbench.panes.split_right"),
            Self::SplitDown => pinara_core::tr!("workbench.panes.split_down"),
            Self::MergeAll => pinara_core::tr!("workbench.panes.merge_all"),
            Self::NextPane => pinara_core::tr!("workbench.panes.next_pane"),
            Self::PreviousPane => pinara_core::tr!("workbench.panes.previous_pane"),
            Self::ExpandPane => pinara_core::tr!("workbench.panes.expand_pane"),
            Self::ClosePane => pinara_core::tr!("workbench.panes.close_pane"),
            Self::NextTab => pinara_core::tr!("workbench.panes.next_tab"),
            Self::PreviousTab => pinara_core::tr!("workbench.panes.previous_tab"),
            Self::RecentNext => pinara_core::tr!("workbench.panes.recent_next"),
            Self::RecentPrevious => pinara_core::tr!("workbench.panes.recent_previous"),
            Self::KeepPreview => pinara_core::tr!("workbench.panes.keep_preview"),
            Self::CopyFileName => pinara_core::tr!("workbench.panes.copy_file_name"),
            Self::CopyAbsolutePath => pinara_core::tr!("workbench.panes.copy_absolute_path"),
            Self::CopyRelativePath => pinara_core::tr!("workbench.panes.copy_relative_path"),
            Self::RevealInTree => pinara_core::tr!("workbench.panes.reveal_in_tree"),
            Self::CloseTab => pinara_core::tr!("workbench.panes.close_tab"),
            Self::CloseOthers => pinara_core::tr!("workbench.panes.close_others"),
            Self::CloseLeft => pinara_core::tr!("workbench.panes.close_left"),
            Self::CloseRight => pinara_core::tr!("workbench.panes.close_right"),
            Self::CloseSaved => pinara_core::tr!("workbench.panes.close_saved"),
            Self::CloseAll => pinara_core::tr!("workbench.panes.close_all"),
            Self::TogglePin => pinara_core::tr!("workbench.panes.toggle_pin"),
            Self::ReopenClosed => pinara_core::tr!("workbench.panes.reopen_closed"),
            Self::Tab1 => pinara_core::tr!("workbench.panes.tab_1"),
            Self::Tab2 => pinara_core::tr!("workbench.panes.tab_2"),
            Self::Tab3 => pinara_core::tr!("workbench.panes.tab_3"),
            Self::Tab4 => pinara_core::tr!("workbench.panes.tab_4"),
            Self::Tab5 => pinara_core::tr!("workbench.panes.tab_5"),
            Self::Tab6 => pinara_core::tr!("workbench.panes.tab_6"),
            Self::Tab7 => pinara_core::tr!("workbench.panes.tab_7"),
            Self::Tab8 => pinara_core::tr!("workbench.panes.tab_8"),
            Self::Tab9 => pinara_core::tr!("workbench.panes.tab_9"),
        }
    }

    pub(super) fn key(self) -> Option<&'static str> {
        match self {
            Self::SplitRight => Some("ctrl-\\"),
            Self::SplitDown => Some("ctrl-k ctrl-\\"),
            Self::MergeAll => Some("ctrl-k u"),
            Self::NextPane => Some("ctrl-k right"),
            Self::PreviousPane => Some("ctrl-k left"),
            Self::NextTab => Some("ctrl-pagedown"),
            Self::PreviousTab => Some("ctrl-pageup"),
            Self::RecentNext => Some("ctrl-tab"),
            Self::RecentPrevious => Some("ctrl-shift-tab"),
            Self::CloseTab => Some("ctrl-w"),
            Self::ReopenClosed => Some("ctrl-shift-t"),
            Self::Tab1 => Some("alt-1"),
            Self::Tab2 => Some("alt-2"),
            Self::Tab3 => Some("alt-3"),
            Self::Tab4 => Some("alt-4"),
            Self::Tab5 => Some("alt-5"),
            Self::Tab6 => Some("alt-6"),
            Self::Tab7 => Some("alt-7"),
            Self::Tab8 => Some("alt-8"),
            Self::Tab9 => Some("alt-9"),
            _ => None,
        }
    }

    pub(super) fn run(
        self,
        wb: &mut PinaraWorkbench,
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) {
        wb.sync_editor_panes();
        if !matches!(self, Self::RecentNext | Self::RecentPrevious) {
            wb.panes.model.finish_recent_cycle();
        }
        match self {
            Self::RecentNext | Self::RecentPrevious => {
                if let Some(id) = wb.panes.model.cycle_recent(self == Self::RecentPrevious) {
                    wb.activate_tab(id, window, cx);
                }
            }
            Self::KeepPreview => {
                if let Some(id) = wb.tab_strip.active_id() {
                    wb.promote_pane_preview(id);
                    cx.notify();
                }
            }
            Self::CopyFileName | Self::CopyAbsolutePath | Self::CopyRelativePath => {
                if let Some(id) = wb.tab_strip.active_id() {
                    wb.copy_pane_tab_path(id, self, cx);
                }
            }
            Self::RevealInTree => wb.locate_active_file_in_tree(window, cx),
            Self::SplitRight => wb.split_editor_pane(SplitDirection::Right, window, cx),
            Self::SplitDown => wb.split_editor_pane(SplitDirection::Down, window, cx),
            Self::MergeAll => {
                if wb.tabs.values().any(|tab| tab.editor.is_composing(cx)) {
                    wb.report_warning(
                        pinara_core::tr!("workbench.panes.finish_composition").into(),
                    );
                    cx.notify();
                    return;
                }
                wb.panes.model.merge_all();
                wb.apply_pane_tab_order();
                if let Some(id) = wb.tab_strip.active_id() {
                    wb.activate_tab(id, window, cx);
                }
                cx.notify();
            }
            Self::NextPane | Self::PreviousPane => {
                if let Some(id) = wb.panes.model.cycle_pane(self == Self::PreviousPane) {
                    wb.activate_tab(id, window, cx);
                }
            }
            Self::ExpandPane => {
                if wb.panes.model.groups.len() > 1 {
                    wb.panes.model.expanded = !wb.panes.model.expanded;
                    cx.notify();
                }
            }
            Self::NextTab | Self::PreviousTab => {
                if let Some(id) = wb.panes.model.cycle_tab(self == Self::PreviousTab) {
                    wb.activate_tab(id, window, cx);
                }
            }
            Self::TogglePin => {
                if let Some(id) = wb.tab_strip.active_id() {
                    wb.toggle_pane_tab_pin(id, cx);
                }
            }
            Self::ReopenClosed => wb.reopen_closed_pane_tab(window, cx),
            Self::Tab1
            | Self::Tab2
            | Self::Tab3
            | Self::Tab4
            | Self::Tab5
            | Self::Tab6
            | Self::Tab7
            | Self::Tab8
            | Self::Tab9 => {
                let index = match self {
                    Self::Tab1 => 0,
                    Self::Tab2 => 1,
                    Self::Tab3 => 2,
                    Self::Tab4 => 3,
                    Self::Tab5 => 4,
                    Self::Tab6 => 5,
                    Self::Tab7 => 6,
                    Self::Tab8 => 7,
                    _ => 8,
                };
                let id = wb
                    .panes
                    .model
                    .group(wb.panes.model.focused)
                    .and_then(|pane| pane.tabs.get(index))
                    .copied();
                if let Some(id) = id {
                    wb.activate_tab(id, window, cx);
                }
            }
            _ => {
                if let Some(id) = wb.tab_strip.active_id() {
                    wb.close_pane_tabs(self, id, window, cx);
                }
            }
        }
    }
}

impl PinaraWorkbench {
    pub(super) fn on_pane_tab_activated(&mut self, doc_id: DocumentId) {
        self.sync_editor_panes();
        if let Some(pane) = self
            .panes
            .model
            .owner(doc_id)
            .and_then(|id| self.panes.model.group(id))
            && let Some(index) = pane.tabs.iter().position(|id| *id == doc_id)
        {
            pane.scroll.scroll_to_item(index);
        }
    }

    pub(super) fn pane_tab_closing(&mut self, doc_id: DocumentId) -> Option<DocumentId> {
        self.sync_editor_panes();
        self.remember_closed_pane_tab(doc_id);
        self.panes.previews.remove(&doc_id);
        self.panes.model.remove(doc_id)
    }

    pub(super) fn render_workbench_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.panes.model.groups.len() > 1 {
            self.render_pane_title(cx)
        } else {
            self.render_document_tabs(None, cx)
        }
    }

    #[inline(never)]
    pub(super) fn render_editor_panes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.sync_editor_panes();
        self.panes.previews.retain(|id| {
            self.settings_ui.config.preview_tabs
                && self.tabs.get(id).is_some_and(|tab| !tab.meta.is_dirty())
                && !self.panes.model.pinned.contains(id)
        });
        self.schedule_pane_tab_limit(window, cx);
        let show_tabs = self.panes.model.groups.len() > 1;
        let layout = if self.panes.model.expanded {
            PaneNode::Leaf(self.panes.model.focused)
        } else {
            self.panes.model.root.clone()
        };
        self.render_pane_layout(&layout, show_tabs, window, cx)
    }

    fn sync_editor_panes(&mut self) {
        self.panes
            .model
            .sync(&self.tab_strip.all_tab_ids(), self.tab_strip.active_id());
        self.panes
            .resizes
            .retain(|id, _| self.panes.model.root.contains_split(*id));
    }

    fn apply_pane_tab_order(&mut self) {
        let active = self.tab_strip.active_id();
        let mut records: HashMap<_, _> = self
            .tab_strip
            .tabs()
            .iter()
            .cloned()
            .map(|tab| (tab.doc_id, tab))
            .collect();
        let mut strip = TabStripModel::new();
        for id in self.panes.model.all_tabs() {
            let Some(tab) = records.remove(&id) else {
                continue;
            };
            if tab.is_untitled {
                strip.open_untitled(id, tab.path.to_string_lossy().into_owned());
            } else {
                strip.open_or_activate(id, tab.path);
            }
            strip.set_dirty(id, tab.dirty);
        }
        debug_assert!(records.is_empty());
        if let Some(active) = active {
            strip.set_active(active);
        }
        self.tab_strip = strip;
    }

    fn split_editor_pane(
        &mut self,
        direction: SplitDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_editor_panes();
        let Some(doc_id) = self.tab_strip.active_id() else {
            return;
        };
        if self
            .tabs
            .get(&doc_id)
            .is_some_and(|tab| tab.editor.is_composing(cx))
        {
            self.report_warning(pinara_core::tr!("workbench.panes.finish_composition").into());
            cx.notify();
            return;
        }
        if self
            .panes
            .model
            .group(self.panes.model.focused)
            .is_some_and(|pane| pane.tabs.len() == 1)
        {
            self.new_untitled_tab(window, cx);
            self.sync_editor_panes();
        }
        if self.panes.model.split(doc_id, direction) {
            self.promote_pane_preview(doc_id);
            self.apply_pane_tab_order();
            self.activate_tab(doc_id, window, cx);
        }
    }

    fn focus_editor_pane(&mut self, pane_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(doc_id) = self.panes.model.group(pane_id).and_then(|pane| pane.active) {
            self.activate_tab(doc_id, window, cx);
        }
    }

    fn move_pane_tab(
        &mut self,
        doc_id: DocumentId,
        pane_id: u64,
        before: Option<DocumentId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .tabs
            .get(&doc_id)
            .is_some_and(|tab| tab.editor.is_composing(cx))
        {
            self.report_warning(pinara_core::tr!("workbench.panes.finish_composition").into());
            cx.notify();
            return;
        }
        self.sync_editor_panes();
        if self.panes.model.move_tab(doc_id, pane_id, before) {
            self.promote_pane_preview(doc_id);
            self.apply_pane_tab_order();
            self.activate_tab(doc_id, window, cx);
        }
    }

    fn toggle_pane_tab_pin(&mut self, doc_id: DocumentId, cx: &mut Context<Self>) {
        self.sync_editor_panes();
        self.panes.model.toggle_pin(doc_id);
        self.promote_pane_preview(doc_id);
        self.apply_pane_tab_order();
        cx.notify();
    }

    fn close_pane_tabs(
        &mut self,
        command: PaneCommand,
        doc_id: DocumentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_editor_panes();
        if command == PaneCommand::CloseAll {
            let ids = self
                .tab_strip
                .all_tab_ids()
                .into_iter()
                .filter(|id| !self.panes.model.pinned.contains(id))
                .collect();
            self.request_close_tabs(ids, window, cx);
            return;
        }
        let Some(pane) = self
            .panes
            .model
            .owner(doc_id)
            .and_then(|id| self.panes.model.group(id))
        else {
            return;
        };
        let current = pane.tabs.iter().position(|id| *id == doc_id).unwrap();
        let ids = pane
            .tabs
            .iter()
            .enumerate()
            .filter_map(|(index, &id)| {
                let selected = match command {
                    PaneCommand::CloseTab => id == doc_id,
                    PaneCommand::CloseOthers => id != doc_id,
                    PaneCommand::CloseLeft => index < current,
                    PaneCommand::CloseRight => index > current,
                    PaneCommand::CloseSaved => self
                        .tabs
                        .get(&id)
                        .is_some_and(|tab| !tab.meta.is_dirty() && !tab.is_saving),
                    PaneCommand::ClosePane => true,
                    _ => false,
                };
                let explicit = matches!(command, PaneCommand::CloseTab | PaneCommand::ClosePane);
                (selected && (explicit || !self.panes.model.pinned.contains(&id))).then_some(id)
            })
            .collect();
        self.request_close_tabs(ids, window, cx);
    }

    fn remember_closed_pane_tab(&mut self, doc_id: DocumentId) {
        if self.panes.previews.contains(&doc_id) {
            return;
        }
        let Some(tab) = self.tabs.get(&doc_id).filter(|tab| !tab.meta.is_untitled) else {
            return;
        };
        let key = FilePathKey::from_path(&tab.meta.path);
        self.panes
            .closed
            .retain(|closed| FilePathKey::from_path(&closed.path) != key);
        self.panes.closed.push_front(ClosedTab {
            path: tab.meta.path.clone(),
            encoding: tab.meta.encoding,
        });
        self.panes.closed.truncate(CLOSED_TAB_HISTORY_LIMIT);
    }

    fn reopen_closed_pane_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(closed) = self.panes.closed.pop_front() else {
            self.report_warning(pinara_core::tr!("workbench.panes.no_closed_file").into());
            cx.notify();
            return;
        };
        if let Some(id) = self.tab_strip.find_by_path(&closed.path) {
            self.activate_tab(id, window, cx);
        } else {
            self.open_or_reload_path(closed.path, None, Some(closed.encoding), window, cx);
        }
    }

    fn trim_pane_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_editor_panes();
        let limit = usize::from(self.settings_ui.config.max_tabs);
        if limit == 0
            || self.tabs.len() <= limit
            || self.pending_close.is_some()
            || self.save_as_prompt_open
            || !self.pending_save_as_queue.is_empty()
        {
            return;
        }
        let visible: HashSet<_> = self
            .panes
            .model
            .groups
            .iter()
            .filter_map(|pane| pane.active)
            .collect();
        let candidates: Vec<_> = self
            .panes
            .model
            .recent
            .iter()
            .rev()
            .copied()
            .filter(|id| {
                !self.panes.model.pinned.contains(id)
                    && !visible.contains(id)
                    && !self.format_tasks.contains_key(id)
                    && self.tabs.get(id).is_some_and(|tab| {
                        !tab.meta.is_dirty()
                            && !tab.is_saving
                            && tab.pending_reload.is_none()
                            && !tab.editor.is_composing(cx)
                    })
            })
            .collect();
        for id in candidates {
            if self.tabs.len() <= limit {
                break;
            }
            self.force_close_tab(id, window, cx);
        }
    }

    fn schedule_pane_tab_limit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panes.trim_scheduled
            || self.settings_ui.config.max_tabs == 0
            || self.tabs.len() <= usize::from(self.settings_ui.config.max_tabs)
        {
            return;
        }
        self.panes.trim_scheduled = true;
        let view = cx.entity();
        window.defer(cx, move |window, cx| {
            view.update(cx, |wb, cx| {
                wb.panes.trim_scheduled = false;
                wb.trim_pane_tabs(window, cx);
            });
        });
    }

    #[inline(never)]
    fn render_pane_layout(
        &mut self,
        node: &PaneNode,
        show_tabs: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            PaneNode::Leaf(id) => self.render_editor_pane(*id, show_tabs, window, cx),
            PaneNode::Split {
                id,
                direction,
                first,
                second,
            } => {
                let first = self.render_pane_layout(first, show_tabs, window, cx);
                let second = self.render_pane_layout(second, show_tabs, window, cx);
                let group = match direction {
                    SplitDirection::Right => h_resizable(("editor-split", *id)),
                    SplitDirection::Down => v_resizable(("editor-split", *id)),
                };
                let state = self
                    .panes
                    .resizes
                    .entry(*id)
                    .or_insert_with(|| cx.new(|_| ResizableState::default()));
                group
                    .with_state(state)
                    .child(
                        resizable_panel()
                            .size_range(px(80.)..Pixels::MAX)
                            .child(first),
                    )
                    .child(
                        resizable_panel()
                            .size_range(px(80.)..Pixels::MAX)
                            .child(second),
                    )
                    .into_any_element()
            }
        }
    }

    #[inline(never)]
    fn render_editor_pane(
        &mut self,
        pane_id: u64,
        show_tabs: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.panes.model.group(pane_id).and_then(|pane| pane.active);
        let focused = self.panes.model.focused == pane_id;
        let header = show_tabs.then(|| self.render_pane_header(pane_id, cx));
        let body = active
            .map(|doc_id| self.render_pane_document(doc_id, cx))
            .unwrap_or_else(|| self.render_editor_welcome_view(cx));
        v_flex()
            .id(("editor-pane", pane_id))
            .test_support()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .when(show_tabs, |pane| {
                pane.border_t_2().border_color(if focused {
                    cx.theme().primary
                } else {
                    cx.theme().border
                })
            })
            .children(header)
            .child(
                div()
                    .id(("editor-pane-body", pane_id))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(body),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_pane_document(&mut self, doc_id: DocumentId, cx: &mut Context<Self>) -> AnyElement {
        let border_color = cx.theme().border;
        let view_menu = cx.entity();
        let background = self.background_layer(cx);
        let Some(tab) = self.tabs.get_mut(&doc_id) else {
            return div().into_any_element();
        };
        let editor = div()
            .id(("editor-live-context-host", doc_id.0))
            .test_support()
            .key_context("PinaraEditor")
            .on_modifiers_changed(cx.listener(
                |wb, event: &gpui_kit::ModifiersChangedEvent, _, _| {
                    if !event.modifiers.control {
                        wb.panes.model.finish_recent_cycle();
                    }
                },
            ))
            .size_full()
            .child(tab.editor.render_with_background(
                tab.meta.disk_metadata.read_only,
                background,
                cx,
            ))
            .relative()
            .child(Self::editor_wheel_layer(cx))
            .child(Self::editor_drag_layer(doc_id, cx))
            .capture_action(
                cx.listener(move |wb, _: &gpui_kit::base::input::Paste, window, cx| {
                    wb.inspect_untitled_paste(doc_id, window, cx);
                }),
            )
            .capture_action(cx.listener(|wb, _: &IndentInline, window, cx| {
                if let Some(tab) = wb.active_tab()
                    && tab.editor.complete_on_tab(window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|wb, _: &EditorMoveUp, window, cx| {
                if let Some(tab) = wb.active_tab()
                    && tab.editor.select_prev_prediction(window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|wb, _: &EditorMoveDown, window, cx| {
                if let Some(tab) = wb.active_tab()
                    && tab.editor.select_next_prediction(window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|wb, _: &EditorEscape, window, cx| {
                if let Some(tab) = wb.active_tab()
                    && tab.editor.dismiss_prediction(window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .capture_any_mouse_down(cx.listener(move |wb, event, window, cx| {
                wb.panes.model.finish_recent_cycle();
                if wb.tab_strip.active_id() != Some(doc_id) {
                    wb.activate_tab(doc_id, window, cx);
                }
                if let Some(tab) = wb.active_tab() {
                    tab.editor.clear_prediction(cx);
                }
                wb.on_breakpoint_gutter(event, cx);
            }))
            .context_menu(move |menu, window, cx| {
                build_editor_context_menu(view_menu.clone(), doc_id, menu, window, cx)
            })
            .into_any_element();
        let (left, right) = if tab.disk_snapshot.is_some() {
            return self.render_comparison(doc_id, editor, cx);
        } else if self.settings_ui.config.align_delimited
            && crate::editor::delimited::supports(&tab.meta.path)
        {
            (editor, tab.table.render(&tab.editor, &tab.meta, cx))
        } else if tab.editor.language_id() == "markdown"
            && let Some(preview) = &mut tab.markdown_preview
        {
            (editor, preview.render(&tab.editor, &tab.meta, cx))
        } else {
            return editor;
        };
        let pane = |body| {
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_hidden()
                .child(body)
        };
        h_flex()
            .size_full()
            .child(pane(left))
            .child(div().w(px(1.)).h_full().bg(border_color))
            .child(pane(right))
            .into_any_element()
    }
}
