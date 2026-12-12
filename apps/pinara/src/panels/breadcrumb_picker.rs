//! Bottom status bar interactive breadcrumbs & upward directory picker (`上拉列表`).
//!
//! - Renders `<ProjectFolder> › <dir>... › <filename>` on the left of the bottom status bar.
//! - Clicking any folder segment opens an upward `Popover` (`Anchor::BottomLeft`) listing that
//!   folder's subdirectories and files, with `✓` marking the child along the active file's path.
//! - Clicking the leaf filename segment opens an upward `Popover` (`Anchor::BottomLeft`) listing
//!   its parent directory's entries, with `✓` marking the active file.
//! - Clicking a folder inside the upward list drills into that directory asynchronously; clicking
//!   a file closes the popover and switches/opens that file in `PinaraWorkbench`.
//! - Zero blocking filesystem I/O on the UI thread: all directory scans run on `EngineRuntime`
//!   via `scan_directory_shallow(..., DirectoryScanOptions::for_breadcrumb_picker(), cancel)`
//!   with `CancelToken`, 5s timeout, and `workspace_epoch` + `request_epoch` stale-result guards.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme as _, Selectable, h_flex,
    popover::{Popover, PopoverState},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _,
    Task, Window, div, px, rems,
};
use pinara_core::{
    BreadcrumbSegment, DirectoryListing, FileEntryKind, FilePathKey, FileTreeEntry, PinaraError,
    WorkspaceTree, active_child_in_directory, build_breadcrumb_segments, clean_workspace_path,
    relative_path_components, tr,
};
use pinara_engine::{
    process::CancelToken,
    workspace::{DirectoryScanOptions, scan_directory_shallow},
};

use crate::app::PinaraWorkbench;
use crate::icons::PinaraIcon;
use crate::ui;

const MAX_CACHED_BREADCRUMB_DIRS: usize = 32;
const MAX_VISIBLE_BREADCRUMB_SEGMENTS: usize = 6;
const BREADCRUMB_SCAN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct CachedBreadcrumbListing {
    pub entries: Vec<FileTreeEntry>,
    pub truncated: bool,
    pub total_seen: usize,
}

/// Async state & bounded directory cache for the bottom status bar upward breadcrumb picker.
pub struct BreadcrumbPickerState {
    pub open_segment_ix: Option<usize>,
    pub initial_dir: Option<PathBuf>,
    pub current_dir: Option<PathBuf>,
    pub initial_active_child_path: Option<PathBuf>,
    pub entries: Vec<FileTreeEntry>,
    pub truncated: bool,
    pub total_seen: usize,
    pub loading: bool,
    pub error: Option<String>,
    pub request_epoch: u64,
    active_cancel: Option<CancelToken>,
    active_task: Option<Task<()>>,
    cache: HashMap<FilePathKey, CachedBreadcrumbListing>,
    cache_order: VecDeque<FilePathKey>,
}

impl Default for BreadcrumbPickerState {
    fn default() -> Self {
        Self::new()
    }
}

impl BreadcrumbPickerState {
    pub fn new() -> Self {
        Self {
            open_segment_ix: None,
            initial_dir: None,
            current_dir: None,
            initial_active_child_path: None,
            entries: Vec::new(),
            truncated: false,
            total_seen: 0,
            loading: false,
            error: None,
            request_epoch: 0,
            active_cancel: None,
            active_task: None,
            cache: HashMap::new(),
            cache_order: VecDeque::new(),
        }
    }

    pub fn cancel_in_flight(&mut self) {
        if let Some(cancel) = self.active_cancel.take() {
            cancel.cancel();
        }
        self.active_task = None;
        self.loading = false;
    }

    pub fn close(&mut self) {
        self.cancel_in_flight();
        self.open_segment_ix = None;
        self.initial_dir = None;
        self.current_dir = None;
        self.initial_active_child_path = None;
        self.entries.clear();
        self.truncated = false;
        self.total_seen = 0;
        self.error = None;
        self.request_epoch = self.request_epoch.saturating_add(1);
    }

    pub fn reset_for_workspace(&mut self) {
        self.close();
        self.invalidate_cache();
    }

    pub fn invalidate_cache(&mut self) {
        self.cache.clear();
        self.cache_order.clear();
    }

    pub fn store_cached(&mut self, key: FilePathKey, listing: CachedBreadcrumbListing) {
        if let std::collections::hash_map::Entry::Occupied(mut occupied) =
            self.cache.entry(key.clone())
        {
            occupied.insert(listing);
            return;
        }
        while self.cache.len() >= MAX_CACHED_BREADCRUMB_DIRS {
            if let Some(oldest) = self.cache_order.pop_front() {
                self.cache.remove(&oldest);
            } else {
                break;
            }
        }
        self.cache_order.push_back(key.clone());
        self.cache.insert(key, listing);
    }

    /// Prepares state to display `dir` (seeding immediately from cache when available) and
    /// allocates a monotonically increasing `request_epoch` for the async refresh scan.
    pub fn prepare_directory_scan(&mut self, dir: PathBuf) -> (PathBuf, u64) {
        self.cancel_in_flight();
        let clean_dir = clean_workspace_path(&dir);
        let dir_key = FilePathKey::from_path(&clean_dir);
        self.current_dir = Some(clean_dir.clone());
        self.error = None;

        if let Some(cached) = self.cache.get(&dir_key) {
            self.entries = cached.entries.clone();
            self.truncated = cached.truncated;
            self.total_seen = cached.total_seen;
        } else {
            self.entries.clear();
            self.truncated = false;
            self.total_seen = 0;
        }
        self.loading = true;
        self.request_epoch = self.request_epoch.saturating_add(1);
        (clean_dir, self.request_epoch)
    }

    /// Applies an async `scan_directory_shallow` completion if `req_epoch` and `target_dir_key`
    /// still match the active picker view. Returns `true` when UI state changed.
    pub fn apply_scan_result(
        &mut self,
        req_epoch: u64,
        target_dir_key: &FilePathKey,
        result: Result<DirectoryListing, PinaraError>,
    ) -> bool {
        if self.request_epoch != req_epoch {
            return false;
        }
        let current_matches = self
            .current_dir
            .as_deref()
            .is_some_and(|cur| &FilePathKey::from_path(cur) == target_dir_key);
        if !current_matches {
            return false;
        }

        self.active_cancel = None;
        self.active_task = None;
        self.loading = false;

        match result {
            Ok(mut listing) => {
                WorkspaceTree::sort_entries(&mut listing.entries);
                self.entries = listing.entries.clone();
                self.truncated = listing.truncated;
                self.total_seen = listing.total_seen;
                self.error = None;
                self.store_cached(
                    listing.directory_key,
                    CachedBreadcrumbListing {
                        entries: listing.entries,
                        truncated: listing.truncated,
                        total_seen: listing.total_seen,
                    },
                );
                true
            }
            Err(PinaraError::Cancelled(_)) => false,
            Err(err) => {
                self.error = Some(err.to_string());
                true
            }
        }
    }
}

impl PinaraWorkbench {
    /// Resolves the bottom status bar breadcrumb segments following the workspace fallback chain:
    /// 1) Open `WorkspaceTree` (`(&ws.root_path, Some(&ws.root_name))`)
    /// 2) When `self.workspace` is `None`, `git_panel.snapshot` `repo_root` if the active saved
    ///    file lies inside that Git repository
    /// 3) `None` (`build_breadcrumb_segments` still yields `<ParentFolder> › <FileName>` for
    ///    standalone saved files)
    pub fn resolved_status_breadcrumbs(&self) -> Vec<BreadcrumbSegment> {
        let active_tab = self.active_tab_ref();
        let workspace_root: Option<(&Path, Option<&str>)> =
            if let Some(ws) = self.workspace_tree_ref() {
                Some((ws.root_path.as_path(), Some(ws.root_name.as_str())))
            } else if let (Some(snap), Some(tab)) = (
                self.git_panel.snapshot.as_ref(),
                active_tab.filter(|t| !t.meta.is_untitled),
            ) {
                relative_path_components(&snap.repo_root, &tab.meta.path)
                    .is_some()
                    .then_some((snap.repo_root.as_path(), None))
            } else {
                None
            };

        let display_name = active_tab.map(|t| t.meta.display_name());
        let active_file = active_tab
            .zip(display_name.as_deref())
            .map(|(tab, disp)| (tab.meta.path.as_path(), tab.meta.is_untitled, disp));

        build_breadcrumb_segments(workspace_root, active_file)
    }

    pub(crate) fn open_breadcrumb_picker(
        &mut self,
        segment_ix: usize,
        dir_path: PathBuf,
        active_child_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clean_initial = clean_workspace_path(&dir_path);
        self.breadcrumb_picker.open_segment_ix = Some(segment_ix);
        self.breadcrumb_picker.initial_dir = Some(clean_initial.clone());
        self.breadcrumb_picker.initial_active_child_path =
            active_child_path.map(|p| clean_workspace_path(&p));
        let (clean_dir, req_epoch) = self.breadcrumb_picker.prepare_directory_scan(clean_initial);
        self.spawn_breadcrumb_directory_scan(clean_dir, req_epoch, window, cx);
        cx.notify();
    }

    pub(crate) fn navigate_breadcrumb_picker_dir(
        &mut self,
        dir_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.breadcrumb_picker.open_segment_ix.is_none() {
            return;
        }
        let (clean_dir, req_epoch) = self.breadcrumb_picker.prepare_directory_scan(dir_path);
        self.spawn_breadcrumb_directory_scan(clean_dir, req_epoch, window, cx);
        cx.notify();
    }

    pub(crate) fn close_breadcrumb_picker(&mut self, cx: &mut Context<Self>) {
        if self.breadcrumb_picker.open_segment_ix.is_some() || self.breadcrumb_picker.loading {
            self.breadcrumb_picker.close();
            cx.notify();
        }
    }

    fn spawn_breadcrumb_directory_scan(
        &mut self,
        clean_dir: PathBuf,
        req_epoch: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ws_epoch = self.workspace_epoch_current();
        let target_dir_key = FilePathKey::from_path(&clean_dir);
        let cancel = CancelToken::new();
        self.breadcrumb_picker.active_cancel = Some(cancel.clone());

        let handle = self.runtime.handle();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let dir_for_scan = clean_dir;
        let cancel_for_timeout = cancel.clone();
        handle.spawn(async move {
            let res = match tokio::time::timeout(
                BREADCRUMB_SCAN_TIMEOUT,
                scan_directory_shallow(
                    dir_for_scan.clone(),
                    DirectoryScanOptions::for_breadcrumb_picker(),
                    cancel,
                ),
            )
            .await
            {
                Ok(inner) => inner,
                Err(_) => {
                    cancel_for_timeout.cancel();
                    Err(PinaraError::FileIo {
                        path: dir_for_scan,
                        source: std::io::Error::from(std::io::ErrorKind::TimedOut),
                    })
                }
            };
            let _ = tx.send(res);
        });

        let task = cx.spawn_in(window, async move |this, window| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update_in(window, |this, _window, cx| {
                if this.workspace_epoch_current() != ws_epoch {
                    return;
                }
                if this
                    .breadcrumb_picker
                    .apply_scan_result(req_epoch, &target_dir_key, result)
                {
                    cx.notify();
                }
            });
        });
        self.breadcrumb_picker.active_task = Some(task);
    }
}

/// Condenses ultra-deep paths (`> 6` segments) into `[Root, "…", ...last_4]` so the leading
/// project folder name and trailing directories + leaf filename always remain visible and clickable.
pub fn visible_breadcrumb_segments(
    segments: &[BreadcrumbSegment],
) -> Vec<(usize, BreadcrumbSegment)> {
    if segments.len() <= MAX_VISIBLE_BREADCRUMB_SEGMENTS {
        return segments.iter().cloned().enumerate().collect();
    }
    let tail_start = segments.len() - (MAX_VISIBLE_BREADCRUMB_SEGMENTS - 2);
    let collapsed_target = &segments[tail_start - 1];
    let mut out = Vec::with_capacity(MAX_VISIBLE_BREADCRUMB_SEGMENTS);
    out.push((0, segments[0].clone()));
    out.push((
        tail_start - 1,
        BreadcrumbSegment {
            label: "…".to_string(),
            dir_path: collapsed_target.dir_path.clone(),
            active_child_path: collapsed_target.active_child_path.clone(),
            is_file: false,
        },
    ));
    for (ix, seg) in segments.iter().enumerate().skip(tail_start) {
        out.push((ix, seg.clone()));
    }
    out
}

/// Resolves the `FilePathKey` inside `current_dir` that lies on the active tab's file path
/// (or falls back to `initial_active_child` when `current_dir` matches `initial_dir`).
pub fn resolve_active_entry_key(
    current_dir: Option<&Path>,
    initial_dir: Option<&Path>,
    initial_active_child: Option<&Path>,
    active_file_path: Option<&Path>,
) -> Option<FilePathKey> {
    let cur = current_dir?;
    if let Some(active_file) = active_file_path
        && let Some(child) = active_child_in_directory(cur, active_file)
    {
        return Some(FilePathKey::from_path(&child));
    }
    let is_initial =
        initial_dir.is_some_and(|init| FilePathKey::from_path(init) == FilePathKey::from_path(cur));
    if is_initial {
        initial_active_child.map(FilePathKey::from_path)
    } else {
        None
    }
}

#[derive(IntoElement)]
struct BreadcrumbSegmentTrigger {
    id: SharedString,
    label: SharedString,
    text_color: Hsla,
    hover_bg: Hsla,
    active_bg: Hsla,
    selected: bool,
    is_open: bool,
}

impl BreadcrumbSegmentTrigger {
    fn new(
        id: SharedString,
        label: SharedString,
        text_color: Hsla,
        hover_bg: Hsla,
        active_bg: Hsla,
    ) -> Self {
        Self {
            id,
            label,
            text_color,
            hover_bg,
            active_bg,
            selected: false,
            is_open: false,
        }
    }
}

impl Selectable for BreadcrumbSegmentTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }

    fn open(mut self, open: bool) -> Self {
        self.is_open = open;
        self
    }

    fn is_open(&self) -> bool {
        self.is_open
    }
}

impl RenderOnce for BreadcrumbSegmentTrigger {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let active = self.is_open || self.selected;
        let hover_bg = self.hover_bg;
        div()
            .id(self.id)
            .px(px(5.))
            .py(px(2.))
            .rounded(px(4.))
            .max_w(px(220.))
            .truncate()
            .text_xs()
            .text_color(self.text_color)
            .cursor_pointer()
            .when(active, |s| s.bg(self.active_bg))
            .when(!active, move |s| s.hover(move |s| s.bg(hover_bg)))
            .child(self.label)
    }
}

/// Renders the interactive breadcrumb bar in the left slot of the bottom status bar.
#[inline(never)]
pub fn render_status_breadcrumbs(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let all_segments = wb.resolved_status_breadcrumbs();
    if all_segments.is_empty() {
        return div().into_any_element();
    }

    let visible = visible_breadcrumb_segments(&all_segments);
    let last_visible_pos = visible.len().saturating_sub(1);

    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let fg = theme.foreground;
    let accent_bg = theme.accent;
    let border_color = theme.border;
    let open_ix = wb.breadcrumb_picker.open_segment_ix;
    let view = cx.entity();

    let mut row = h_flex()
        .max_w(px(620.))
        .min_w_0()
        .overflow_hidden()
        .items_center()
        .gap(px(2.));

    for (pos, (seg_ix, seg)) in visible.into_iter().enumerate() {
        if pos > 0 {
            row = row.child(
                PinaraIcon::ChevronRight
                    .sized(11.5)
                    .text_color(muted_fg.opacity(0.65)),
            );
        }

        let is_leaf_emphasis = pos == last_visible_pos && (seg.is_file || last_visible_pos > 0);
        let text_color = if is_leaf_emphasis { fg } else { muted_fg };
        let label = SharedString::from(seg.label);

        if let Some(dir_path) = seg.dir_path {
            let is_open = open_ix == Some(seg_ix);
            let active_child = seg.active_child_path;
            let trigger = BreadcrumbSegmentTrigger::new(
                SharedString::from(format!("status-crumb-{seg_ix}")),
                label,
                text_color,
                accent_bg,
                accent_bg,
            )
            .open(is_open);

            let view_open = view.clone();
            let view_body = view.clone();
            let popover = Popover::new(("status-crumb-popover", seg_ix))
                .anchor(Anchor::BottomLeft)
                .offset(px(5.))
                .appearance(true)
                .overlay_closable(true)
                .p(px(5.))
                .rounded(px(8.))
                .border_1()
                .border_color(border_color)
                .open(is_open)
                .on_open_change(move |next_open, window, cx| {
                    let open_now = *next_open;
                    let dir = dir_path.clone();
                    let child = active_child.clone();
                    view_open.update(cx, |this, cx| {
                        if open_now {
                            this.open_breadcrumb_picker(seg_ix, dir, child, window, cx);
                        } else if this.breadcrumb_picker.open_segment_ix == Some(seg_ix) {
                            this.close_breadcrumb_picker(cx);
                        }
                    });
                })
                .trigger(trigger)
                .content(move |_, window, popover_cx| {
                    let popover_entity = popover_cx.entity();
                    let v = view_body.clone();
                    v.update(popover_cx, |this, cx| {
                        render_breadcrumb_picker_popover_body(this, popover_entity, window, cx)
                    })
                })
                .into_any_element();
            row = row.child(popover);
        } else {
            row = row.child(
                div()
                    .id(SharedString::from(format!("status-crumb-plain-{seg_ix}")))
                    .px(px(5.))
                    .py(px(2.))
                    .rounded(px(4.))
                    .max_w(px(220.))
                    .truncate()
                    .text_xs()
                    .text_color(text_color)
                    .child(label),
            );
        }
    }

    row.into_any_element()
}

#[inline(never)]
fn render_breadcrumb_picker_popover_body(
    wb: &PinaraWorkbench,
    popover_entity: Entity<PopoverState>,
    _window: &mut Window,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let ui_font_family = theme.font_family.clone();
    let ui_font_weight = ui::resolved_ui_font_weight(&wb.settings_ui.config);
    let fg = theme.foreground;
    let muted_fg = theme.muted_foreground;
    let border_color = theme.border;
    let hover_bg = theme.accent;

    let picker = &wb.breadcrumb_picker;
    let active_file_path = wb
        .active_tab_ref()
        .filter(|t| !t.meta.is_untitled)
        .map(|t| t.meta.path.as_path());
    let active_key = resolve_active_entry_key(
        picker.current_dir.as_deref(),
        picker.initial_dir.as_deref(),
        picker.initial_active_child_path.as_deref(),
        active_file_path,
    );

    let drilled_parent: Option<(PathBuf, String)> = match (&picker.current_dir, &picker.initial_dir)
    {
        (Some(cur), Some(init)) if FilePathKey::from_path(cur) != FilePathKey::from_path(init) => {
            cur.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|parent| {
                    let cur_name = cur
                        .file_name()
                        .and_then(|n| n.to_str())
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| cur.display().to_string());
                    (parent.to_path_buf(), cur_name)
                })
        }
        _ => None,
    };

    let max_chars = picker
        .entries
        .iter()
        .map(|e| e.name.chars().count())
        .max()
        .unwrap_or(18);
    let card_w = (max_chars as f32 * 7.8 + 86.0).clamp(226.0, 320.0);

    let scroll_key = picker
        .current_dir
        .as_deref()
        .map(|p| FilePathKey::from_path(p).as_str().to_string())
        .unwrap_or_default();

    let view = cx.entity();
    let mut list = v_flex().w_full().gap(px(1.));

    if let Some((parent_dir, current_folder_name)) = drilled_parent {
        let v_up = view.clone();
        list = list
            .child(
                h_flex()
                    .id("breadcrumb-picker-parent-row")
                    .w_full()
                    .h(px(26.))
                    .px(px(6.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(move |_, window, cx| {
                        let target = parent_dir.clone();
                        v_up.update(cx, |this, cx| {
                            this.navigate_breadcrumb_picker_dir(target, window, cx);
                        });
                    })
                    .child(div().w(px(16.)).flex_shrink_0())
                    .child(
                        div()
                            .size(px(18.))
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .child(
                                PinaraIcon::FolderOpen
                                    .sized(16.)
                                    .text_color(muted_fg.opacity(0.92)),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(rems(13.0 / 16.0))
                            .text_color(fg)
                            .truncate()
                            .child(".."),
                    )
                    .child(
                        div()
                            .max_w(px(110.))
                            .text_size(rems(11.5 / 16.0))
                            .text_color(muted_fg)
                            .truncate()
                            .child(current_folder_name),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .px(px(6.))
                    .py(px(3.))
                    .child(div().w_full().h(px(1.)).bg(border_color)),
            );
    }

    if picker.loading && picker.entries.is_empty() {
        list = list.child(
            div()
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .text_xs()
                .text_color(muted_fg)
                .child(tr!("workbench.window.breadcrumb_loading")),
        );
    } else if let Some(err) = picker
        .error
        .as_deref()
        .filter(|_| picker.entries.is_empty())
    {
        list = list.child(
            div()
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .text_xs()
                .text_color(theme.danger)
                .child(tr!("workbench.window.breadcrumb_load_failed", err = err)),
        );
    } else if picker.entries.is_empty() {
        list = list.child(
            div()
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .text_xs()
                .text_color(muted_fg)
                .child(tr!("workbench.window.breadcrumb_empty_dir")),
        );
    } else {
        let mut folder_count = 0usize;
        let mut file_count = 0usize;
        for entry in &picker.entries {
            match entry.kind {
                FileEntryKind::Directory => folder_count += 1,
                FileEntryKind::File => file_count += 1,
            }
        }

        for (folder_ix, entry) in picker
            .entries
            .iter()
            .filter(|e| e.kind == FileEntryKind::Directory)
            .enumerate()
        {
            let is_checked = active_key.as_ref() == Some(&entry.key);
            list = list.child(render_breadcrumb_folder_row(
                folder_ix,
                entry,
                is_checked,
                fg,
                muted_fg,
                hover_bg,
                view.clone(),
            ));
        }

        if folder_count > 0 && file_count > 0 {
            list = list.child(
                div()
                    .w_full()
                    .px(px(6.))
                    .py(px(4.))
                    .child(div().w_full().h(px(1.)).bg(border_color)),
            );
        }

        for (file_ix, entry) in picker
            .entries
            .iter()
            .filter(|e| e.kind == FileEntryKind::File)
            .enumerate()
        {
            let is_checked = active_key.as_ref() == Some(&entry.key);
            list = list.child(render_breadcrumb_file_row(
                file_ix,
                entry,
                is_checked,
                fg,
                hover_bg,
                view.clone(),
                popover_entity.clone(),
                cx,
            ));
        }

        if picker.truncated {
            list = list.child(
                div()
                    .w_full()
                    .px(px(10.))
                    .pt(px(4.))
                    .pb(px(2.))
                    .text_xs()
                    .text_color(muted_fg)
                    .child(tr!(
                        "workbench.window.breadcrumb_truncated",
                        shown = picker.entries.len(),
                        total = picker.total_seen
                    )),
            );
        }
    }

    v_flex()
        .id("breadcrumb-picker-body")
        .w(px(card_w))
        .font_family(ui_font_family)
        .font_weight(ui_font_weight)
        .child(
            v_flex()
                .id(SharedString::from(format!(
                    "breadcrumb-picker-scroll:{scroll_key}"
                )))
                .w_full()
                .max_h(px(380.))
                .overflow_y_scrollbar()
                .child(list),
        )
        .into_any_element()
}

#[inline(never)]
fn render_breadcrumb_folder_row(
    ix: usize,
    entry: &FileTreeEntry,
    is_checked: bool,
    fg: Hsla,
    muted_fg: Hsla,
    hover_bg: Hsla,
    wb_entity: Entity<PinaraWorkbench>,
) -> AnyElement {
    let target_dir = entry.path.clone();
    let name = SharedString::from(entry.name.clone());

    h_flex()
        .id(("breadcrumb-folder-row", ix))
        .w_full()
        .h(px(26.))
        .px(px(6.))
        .gap(px(6.))
        .items_center()
        .rounded(px(5.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_, window, cx| {
            let next_dir = target_dir.clone();
            wb_entity.update(cx, |this, cx| {
                this.navigate_breadcrumb_picker_dir(next_dir, window, cx);
            });
        })
        .child(
            div()
                .w(px(16.))
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .when(is_checked, |g| {
                    g.child(PinaraIcon::Check.sized(12.5).text_color(fg))
                }),
        )
        .child(
            div()
                .size(px(18.))
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .child(
                    PinaraIcon::Folder
                        .sized(16.)
                        .text_color(muted_fg.opacity(0.92)),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(rems(13.0 / 16.0))
                .text_color(fg)
                .truncate()
                .child(name),
        )
        .child(
            PinaraIcon::ChevronRight
                .sized(11.5)
                .text_color(muted_fg.opacity(0.65)),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn render_breadcrumb_file_row(
    ix: usize,
    entry: &FileTreeEntry,
    is_checked: bool,
    fg: Hsla,
    hover_bg: Hsla,
    wb_entity: Entity<PinaraWorkbench>,
    popover_entity: Entity<PopoverState>,
    cx: &App,
) -> AnyElement {
    let target_file = entry.path.clone();
    let icon = ui::file_type_icon(&entry.name, cx);
    let name = SharedString::from(entry.name.clone());

    h_flex()
        .id(("breadcrumb-file-row", ix))
        .w_full()
        .h(px(26.))
        .px(px(6.))
        .gap(px(6.))
        .items_center()
        .rounded(px(5.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_, window, cx| {
            let path = target_file.clone();
            popover_entity.update(cx, |pstate, cx| pstate.dismiss(window, cx));
            wb_entity.update(cx, |this, cx| {
                this.close_breadcrumb_picker(cx);
                this.open_path(path, window, cx);
            });
        })
        .child(
            div()
                .w(px(16.))
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .when(is_checked, |g| {
                    g.child(PinaraIcon::Check.sized(12.5).text_color(fg))
                }),
        )
        .child(icon)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(rems(13.0 / 16.0))
                .text_color(fg)
                .truncate()
                .child(name),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_state_rejects_stale_epochs_and_caches_sorted_entries() {
        let mut state = BreadcrumbPickerState::new();
        let root = PathBuf::from(r"E:\code\Pinara");
        let sub = PathBuf::from(r"E:\code\Pinara\target");

        let (clean_root, epoch_1) = state.prepare_directory_scan(root.clone());
        assert_eq!(clean_root, root);
        assert!(state.loading);

        // User rapidly drills into `target` before `epoch_1` finishes
        let (_, epoch_2) = state.prepare_directory_scan(sub.clone());
        assert!(epoch_2 > epoch_1);

        let root_listing = DirectoryListing {
            directory: root.clone(),
            directory_key: FilePathKey::from_path(&root),
            entries: vec![FileTreeEntry::new(
                root.join("README.md"),
                "README.md".to_string(),
                FileEntryKind::File,
                false,
            )],
            truncated: false,
            total_seen: 1,
        };
        assert!(
            !state.apply_scan_result(epoch_1, &FilePathKey::from_path(&root), Ok(root_listing)),
            "stale scan epoch must be discarded"
        );
        assert!(state.loading, "in-flight epoch_2 must remain loading");

        let sub_listing = DirectoryListing {
            directory: sub.clone(),
            directory_key: FilePathKey::from_path(&sub),
            entries: vec![
                FileTreeEntry::new(
                    sub.join("z.log"),
                    "z.log".to_string(),
                    FileEntryKind::File,
                    false,
                ),
                FileTreeEntry::new(
                    sub.join("debug"),
                    "debug".to_string(),
                    FileEntryKind::Directory,
                    false,
                ),
                FileTreeEntry::new(
                    sub.join("a.log"),
                    "a.log".to_string(),
                    FileEntryKind::File,
                    false,
                ),
            ],
            truncated: false,
            total_seen: 3,
        };
        assert!(state.apply_scan_result(epoch_2, &FilePathKey::from_path(&sub), Ok(sub_listing)));
        assert!(!state.loading);
        let names: Vec<&str> = state.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["debug", "a.log", "z.log"]);

        // Re-opening `sub` seeds entries immediately from cache while kicking off background refresh
        let (_, epoch_3) = state.prepare_directory_scan(sub);
        assert!(epoch_3 > epoch_2);
        assert!(state.loading);
        assert_eq!(state.entries.len(), 3);
    }

    #[test]
    fn resolve_active_entry_key_tracks_active_branch_across_drilled_subdirectories() {
        let root = Path::new(r"E:\code\Pinara");
        let target = Path::new(r"E:\code\Pinara\target");
        let apps = Path::new(r"E:\code\Pinara\apps");
        let active_file = Path::new(r"e:\CODE\pinara\target\d05-final-suite.log");

        // Viewing root -> `target` folder gets checkmark
        assert_eq!(
            resolve_active_entry_key(Some(root), Some(root), None, Some(active_file)),
            Some(FilePathKey::from_path(target))
        );

        // Drilled into `target` -> `d05-final-suite.log` file gets checkmark
        assert_eq!(
            resolve_active_entry_key(Some(target), Some(root), None, Some(active_file)),
            Some(FilePathKey::from_path(active_file))
        );

        // Drilled into sibling `apps` -> no checkmark
        assert_eq!(
            resolve_active_entry_key(Some(apps), Some(root), None, Some(active_file)),
            None
        );
    }

    #[test]
    fn visible_breadcrumb_segments_preserves_project_root_and_leaf_on_deep_paths() {
        let segs: Vec<BreadcrumbSegment> = ["Pinara", "a", "b", "c", "d", "e", "f", "main.c"]
            .into_iter()
            .enumerate()
            .map(|(ix, name)| BreadcrumbSegment {
                label: name.to_string(),
                dir_path: Some(PathBuf::from(format!(r"E:\Pinara\{ix}"))),
                active_child_path: None,
                is_file: ix == 7,
            })
            .collect();

        let vis = visible_breadcrumb_segments(&segs);
        assert_eq!(vis.len(), MAX_VISIBLE_BREADCRUMB_SEGMENTS);
        let labels: Vec<&str> = vis.iter().map(|(_, s)| s.label.as_str()).collect();
        assert_eq!(labels, vec!["Pinara", "…", "d", "e", "f", "main.c"]);
    }
}
