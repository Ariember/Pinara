use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px, rems,
};
use pinara_core::{
    CompilerProfileSpec, HostToolKind, InstallTarget, ToolCandidate, ToolDetectionEntry, ToolKind,
    ToolPathSource, ToolProbeStatus, ToolchainProbeReport, USER_TOOLS_SCHEMA_VERSION,
    UserToolsConfig, strip_windows_verbatim_prefix, tr,
};
use pinara_engine::{
    persistence::ToolsConfigStore, process::CancelToken, tools::ToolDiscoveryOptions,
};

use crate::app::PinaraWorkbench;
use crate::icons::PinaraIcon;
use crate::panels::quick_install::{render_quick_install_controls, render_quick_install_feedback};
use crate::ui::{self, Tag};

const CARD_RADIUS: f32 = 12.0;

const SHARED_PRIMARY_TOOLS: &[ToolKind] = &[
    ToolKind::Cmake,
    ToolKind::Ninja,
    ToolKind::ArmGcc,
    ToolKind::Clangd,
    ToolKind::ArmGdb,
    ToolKind::OpenOcd,
];

/// State owned by `PinaraWorkbench` for M1 / R-02 tool detection & user toolchain settings.
pub struct ToolsSettingsState {
    pub open: bool,
    pub store: ToolsConfigStore,
    pub discovery_override: Option<ToolDiscoveryOptions>,
    pub saved_config: UserToolsConfig,
    pub draft_config: UserToolsConfig,
    pub config_existed_on_disk: bool,
    pub migrated_from_schema: Option<u32>,
    pub config_loaded: bool,
    pub config_load_error: Option<String>,
    pub dirty: bool,
    pub saving: bool,
    pub last_save_notice: Option<String>,
    pub probing_all: bool,
    pub probe_epoch: u64,
    pub active_probe_cancel: Option<CancelToken>,
    pub probe_task: Task<()>,
    pub single_probe_epochs: BTreeMap<ToolKind, u64>,
    pub single_probe_cancels: BTreeMap<ToolKind, CancelToken>,
    pub single_probe_tasks: BTreeMap<ToolKind, Task<()>>,
    pub probing_single: HashSet<ToolKind>,
    pub report: Option<ToolchainProbeReport>,
    pub esp_idf: pinara_engine::cmake::esp_idf::EspIdfProbe,
    pub pack_mem_cache: pinara_engine::packs::CmsisPackMemoryCache,
    pub path_inputs: BTreeMap<ToolKind, Entity<InputState>>,
    pub suppress_input_events: bool,
}

impl ToolsSettingsState {
    pub fn new(
        config_dir: Option<PathBuf>,
        discovery_override: Option<ToolDiscoveryOptions>,
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) -> (Self, Vec<Subscription>) {
        let store = match config_dir {
            Some(dir) => ToolsConfigStore::new(dir),
            None => ToolsConfigStore::default_platform_store(),
        };

        let mut path_inputs = BTreeMap::new();
        let mut subscriptions = Vec::with_capacity(ToolKind::ALL.len());

        for &kind in ToolKind::ALL {
            let placeholder = tr!(
                "settings.tools.auto_detect_placeholder",
                exe = kind.executable_name()
            );
            let input_state = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            let sub = cx.subscribe_in(
                &input_state,
                window,
                move |wb, entity, event, window, cx| match event {
                    InputEvent::Change => {
                        if wb.tools_settings.suppress_input_events {
                            return;
                        }
                        let text = entity.read(cx).value().to_string();
                        wb.on_tool_path_input_changed(kind, text, cx);
                    }
                    InputEvent::PressEnter { .. } => {
                        wb.verify_single_tool(kind, window, cx);
                    }
                    InputEvent::Blur => {
                        if wb.tools_settings.suppress_input_events {
                            return;
                        }
                        if wb
                            .tools_settings
                            .draft_config
                            .configured_path(kind)
                            .is_none()
                            && entity.read(cx).value().trim().is_empty()
                        {
                            let display = wb.tools_settings.effective_input_value(kind);
                            if !display.is_empty() {
                                wb.tools_settings
                                    .sync_single_input(kind, display, window, cx);
                            }
                        }
                    }
                    InputEvent::Focus => {}
                },
            );
            path_inputs.insert(kind, input_state);
            subscriptions.push(sub);
        }

        let state = Self {
            open: false,
            store,
            discovery_override,
            saved_config: UserToolsConfig::default(),
            draft_config: UserToolsConfig::default(),
            config_existed_on_disk: false,
            migrated_from_schema: None,
            config_loaded: false,
            config_load_error: None,
            dirty: false,
            saving: false,
            last_save_notice: None,
            probing_all: false,
            probe_epoch: 0,
            active_probe_cancel: None,
            probe_task: Task::ready(()),
            single_probe_epochs: BTreeMap::new(),
            single_probe_cancels: BTreeMap::new(),
            single_probe_tasks: BTreeMap::new(),
            probing_single: HashSet::new(),
            report: None,
            esp_idf: Default::default(),
            pack_mem_cache: pinara_engine::packs::CmsisPackMemoryCache::new(),
            path_inputs,
            suppress_input_events: false,
        };

        (state, subscriptions)
    }

    pub fn refresh_placeholders(&self, window: &mut Window, cx: &mut Context<PinaraWorkbench>) {
        for (&kind, input) in &self.path_inputs {
            let placeholder = tr!(
                "settings.tools.auto_detect_placeholder",
                exe = kind.executable_name()
            );
            input.update(cx, |state, cx| {
                state.set_placeholder(placeholder, window, cx);
            });
        }
    }

    pub fn cancel_all_probes(&mut self) {
        if let Some(token) = self.active_probe_cancel.take() {
            token.cancel();
        }
        self.probing_all = false;
        self.probe_task = Task::ready(());

        for (_, token) in std::mem::take(&mut self.single_probe_cancels) {
            token.cancel();
        }
        self.single_probe_tasks.clear();
        self.probing_single.clear();
    }

    pub fn recompute_dirty(&mut self) {
        self.dirty = self.draft_config != self.saved_config;
    }

    pub fn auto_detected_display_path(&self, kind: ToolKind) -> Option<String> {
        let entry = self.report.as_ref()?.entry(kind)?;
        if entry.configured_path.is_some() {
            return None;
        }
        let active = entry.active.as_ref().filter(|c| c.status.is_available())?;
        Some(
            strip_windows_verbatim_prefix(&active.path)
                .to_string_lossy()
                .into_owned(),
        )
    }

    pub fn effective_input_value(&self, kind: ToolKind) -> String {
        if let Some(configured) = self.draft_config.configured_path(kind) {
            strip_windows_verbatim_prefix(configured)
                .to_string_lossy()
                .into_owned()
        } else {
            self.auto_detected_display_path(kind).unwrap_or_default()
        }
    }

    pub fn sync_inputs_from_draft(
        &mut self,
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) {
        self.suppress_input_events = true;
        for &kind in ToolKind::ALL {
            let value = self.effective_input_value(kind);
            if let Some(input) = self.path_inputs.get(&kind) {
                input.update(cx, |state, cx| {
                    if state.value().as_ref() != value {
                        state.set_value(value, window, cx);
                    }
                });
            }
        }
        self.suppress_input_events = false;
    }

    pub fn sync_single_input(
        &mut self,
        kind: ToolKind,
        value: String,
        window: &mut Window,
        cx: &mut Context<PinaraWorkbench>,
    ) {
        self.suppress_input_events = true;
        if let Some(input) = self.path_inputs.get(&kind) {
            input.update(cx, |state, cx| {
                if state.value().as_ref() != value {
                    state.set_value(value, window, cx);
                }
            });
        }
        self.suppress_input_events = false;
    }

    pub fn build_discovery_options(
        &self,
        working_dir: PathBuf,
        epoch: u64,
    ) -> ToolDiscoveryOptions {
        let mut opts = match &self.discovery_override {
            Some(base) => base.clone(),
            None => ToolDiscoveryOptions::for_working_dir(working_dir),
        };
        opts.probe_epoch = epoch;
        if self.discovery_override.is_none() {
            opts.timeout = Duration::from_secs(self.draft_config.effective_timeout_secs());
        }
        opts
    }

    pub fn single_probe_timeout(&self) -> Duration {
        if let Some(override_opts) = &self.discovery_override {
            override_opts.timeout
        } else {
            Duration::from_secs(self.draft_config.effective_timeout_secs())
        }
    }

    pub fn is_any_probing(&self) -> bool {
        self.probing_all || !self.probing_single.is_empty()
    }

    pub fn status_bar_summary(&self) -> String {
        if self.probing_all {
            return tr!("settings.tools.status_bar_probing").to_string();
        }
        if self.config_load_error.is_some() {
            return tr!("settings.tools.status_bar_config_error").to_string();
        }
        if let Some(report) = &self.report {
            let counts = report.summary_counts();
            if counts.invalid > 0 {
                return tr!(
                    "settings.tools.status_bar_invalid",
                    ready = counts.ready,
                    total = counts.total,
                    invalid = counts.invalid
                );
            }
            if counts.missing > 0 {
                return tr!(
                    "settings.tools.status_bar_missing",
                    ready = counts.ready,
                    total = counts.total,
                    missing = counts.missing
                );
            }
            return tr!(
                "settings.tools.status_bar_all_ready",
                ready = counts.ready,
                total = counts.total
            );
        }
        tr!("settings.tools.status_bar_unchecked").to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CompactPath {
    /// Shortened directory prefix ending with path separator (or empty if no parent).
    dir_prefix: String,
    /// Final file or folder name.
    leaf: String,
    /// Full normalized path for tooltip and clipboard copy.
    full: String,
}

impl CompactPath {
    fn combined(&self) -> String {
        if self.dir_prefix.is_empty() {
            self.leaf.clone()
        } else {
            format!("{}{}", self.dir_prefix, self.leaf)
        }
    }
}

fn user_home_dir() -> Option<&'static Path> {
    static HOME: OnceLock<Option<PathBuf>> = OnceLock::new();
    HOME.get_or_init(|| {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    })
    .as_deref()
}

fn format_compact_path(path: &Path, max_dir_chars: usize) -> CompactPath {
    format_compact_path_with_home(path, user_home_dir(), max_dir_chars)
}

fn format_compact_path_with_home(
    path: &Path,
    home_dir: Option<&Path>,
    max_dir_chars: usize,
) -> CompactPath {
    let normalized = strip_windows_verbatim_prefix(path);
    let full = normalized.to_string_lossy().into_owned();
    let trimmed = full.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return CompactPath {
            dir_prefix: String::new(),
            leaf: full.clone(),
            full,
        };
    }

    let sep = if trimmed.contains('\\') { '\\' } else { '/' };
    let display_str = replace_home_prefix(trimmed, home_dir, sep);

    let Some(split_idx) = display_str.rfind(['\\', '/']) else {
        return CompactPath {
            dir_prefix: String::new(),
            leaf: display_str,
            full,
        };
    };

    let raw_parent = &display_str[..split_idx];
    let leaf = display_str[split_idx + 1..].to_string();
    if raw_parent.is_empty() {
        return CompactPath {
            dir_prefix: sep.to_string(),
            leaf,
            full,
        };
    }

    let compact_parent = compact_directory_str(raw_parent, sep, max_dir_chars);
    let dir_prefix = if compact_parent.ends_with(sep) {
        compact_parent
    } else {
        format!("{compact_parent}{sep}")
    };

    CompactPath {
        dir_prefix,
        leaf,
        full,
    }
}

fn replace_home_prefix(path_str: &str, home_dir: Option<&Path>, sep: char) -> String {
    let Some(home) = home_dir else {
        return path_str.to_string();
    };
    let home_norm = strip_windows_verbatim_prefix(home);
    let home_str = home_norm.to_string_lossy();
    let home_trimmed = home_str.trim_end_matches(['\\', '/']);
    if home_trimmed.is_empty() {
        return path_str.to_string();
    }

    let is_windows_style = sep == '\\' || home_trimmed.contains('\\');
    let matches_home = if is_windows_style {
        path_str
            .get(..home_trimmed.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(home_trimmed))
    } else {
        path_str.starts_with(home_trimmed)
    };

    if !matches_home {
        return path_str.to_string();
    }

    let rest = &path_str[home_trimmed.len()..];
    if rest.is_empty() {
        "~".to_string()
    } else if rest.starts_with(['\\', '/']) {
        format!("~{rest}")
    } else {
        path_str.to_string()
    }
}

fn compact_directory_str(dir: &str, sep: char, max_chars: usize) -> String {
    let is_unix_abs = dir.starts_with('/');
    let raw_segments: Vec<&str> = dir
        .split(['\\', '/'])
        .filter(|seg| !seg.is_empty())
        .collect();

    if raw_segments.is_empty() {
        return dir.to_string();
    }

    let cleaned: Vec<String> = raw_segments
        .iter()
        .map(|seg| clean_path_segment(seg))
        .collect();
    let sep_str = sep.to_string();

    let joined_all = join_segments(&cleaned, is_unix_abs, &sep_str);
    if joined_all.chars().count() <= max_chars || cleaned.len() <= 2 {
        return joined_all;
    }

    let first_is_drive = cleaned[0].len() == 2 && cleaned[0].ends_with(':');
    let head_len = if first_is_drive && cleaned.len() >= 4 && cleaned[1].chars().count() <= 16 {
        2
    } else {
        1
    };

    let head = join_segments(&cleaned[..head_len], is_unix_abs, &sep_str);
    let last_idx = cleaned.len() - 1;
    let last = truncate_segment(&cleaned[last_idx], 26);

    // Include one extra trailing parent when the final dir is a generic folder like `bin`/`config`.
    let candidate_with_two = if last_idx > head_len + 1 && is_generic_dir_name(&cleaned[last_idx]) {
        let prev = truncate_segment(&cleaned[last_idx - 1], 24);
        let combined = format!("{head}{sep_str}…{sep_str}{prev}{sep_str}{last}");
        if combined.chars().count() <= max_chars {
            Some(combined)
        } else {
            None
        }
    } else {
        None
    };

    if let Some(best) = candidate_with_two {
        return best;
    }

    let candidate_one = format!("{head}{sep_str}…{sep_str}{last}");
    if candidate_one.chars().count() <= max_chars || head_len == 1 {
        return candidate_one;
    }

    // Fall back to drive-only anchor (`E:\…\bin`) if drive + first folder still exceeds budget.
    let short_head = join_segments(&cleaned[..1], is_unix_abs, &sep_str);
    format!("{short_head}{sep_str}…{sep_str}{last}")
}

fn join_segments(segments: &[String], is_unix_abs: bool, sep: &str) -> String {
    let body = segments.join(sep);
    if is_unix_abs {
        format!("/{body}")
    } else {
        body
    }
}

fn clean_path_segment(seg: &str) -> String {
    if let Some((pkg, _)) = seg.split_once("_Microsoft.Winget.Source_") {
        return format!("{}…", truncate_chars(pkg, 22));
    }
    seg.to_string()
}

fn truncate_segment(seg: &str, max_chars: usize) -> String {
    if seg.chars().count() <= max_chars {
        return seg.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    format!("{}…", truncate_chars(seg, keep))
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn is_generic_dir_name(seg: &str) -> bool {
    matches!(
        seg.to_ascii_lowercase().as_str(),
        "bin" | "cmd" | "config" | "scripts" | "links" | "libexec" | "tools"
    )
}

fn short_source_label(source: ToolPathSource) -> &'static str {
    match source {
        ToolPathSource::ConfiguredManual => tr!("settings.tools.source_manual"),
        ToolPathSource::PathEnv => tr!("settings.tools.source_path"),
        ToolPathSource::ExtraSearchDir => tr!("settings.tools.source_extra"),
        ToolPathSource::KeilToolsIni => tr!("settings.tools.source_keil_ini"),
        ToolPathSource::CommonInstallDir => tr!("settings.tools.source_auto"),
    }
}

fn concise_probe_error(status: &ToolProbeStatus) -> String {
    match status {
        ToolProbeStatus::NotFound { path } => tr!(
            "settings.tools.probe_err_not_found",
            path = format_compact_path(path, 30).combined()
        ),
        ToolProbeStatus::NotAFile { path } => tr!(
            "settings.tools.probe_err_not_a_file",
            path = format_compact_path(path, 26).combined()
        ),
        ToolProbeStatus::WrongTool {
            expected,
            detected_summary,
            ..
        } => {
            if detected_summary.trim().is_empty() {
                tr!(
                    "settings.tools.probe_err_wrong_tool",
                    tool = expected.display_name()
                )
            } else {
                tr!(
                    "settings.tools.probe_err_wrong_tool_detected",
                    tool = expected.display_name(),
                    detected = truncate_segment(detected_summary.trim(), 36)
                )
            }
        }
        ToolProbeStatus::ExecutionFailed { detail, .. } => tr!(
            "settings.tools.probe_err_exec_failed",
            detail = truncate_segment(detail.trim(), 48)
        ),
        ToolProbeStatus::TimedOut { timeout_ms, .. } => {
            let secs = (*timeout_ms as f64 / 1000.0).ceil() as u64;
            tr!("settings.tools.probe_err_timed_out", secs = secs)
        }
        ToolProbeStatus::Cancelled => tr!("settings.tools.probe_err_cancelled").to_string(),
        ToolProbeStatus::Missing => tr!("settings.tools.probe_err_missing").to_string(),
        ToolProbeStatus::Available => tr!("settings.tools.probe_status_ready").to_string(),
    }
}

/// Renders Toolchain settings inside the Settings modal's right pane.
#[inline(never)]
pub fn render_tools_settings_embedded(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let header = render_tools_header(wb, cx);
    let alerts = render_tools_alerts(wb, cx);
    let resolution_card = render_project_resolution_card(wb, cx);
    let compiler_profiles_group = render_compiler_profiles_section(wb, cx);
    let shared_and_st_group = render_shared_and_st_section(wb, cx);
    let cmsis_packs_group = render_cmsis_packs_section(wb, cx);
    let search_dirs_bar = render_extra_search_dirs_bar(wb, cx);
    let footer = render_tools_footer(wb, cx);

    v_flex()
        .id("tools-settings-embedded-scroll-body")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scrollbar()
        .px(px(20.))
        .pt(px(2.))
        .pb(px(24.))
        .gap(px(14.))
        .child(header)
        .children(alerts)
        .child(resolution_card)
        .child(compiler_profiles_group)
        .child(shared_and_st_group)
        .child(wb.render_cubemx_settings_card(cx))
        .child(cmsis_packs_group)
        .child(search_dirs_bar)
        .child(footer)
        .into_any_element()
}

#[inline(never)]
fn render_project_resolution_card(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted_fg = theme.muted_foreground;
    let group_bg = theme.group_box;
    let border_color = theme.border.opacity(0.75);
    let success_fg = theme.success;
    let warning_fg = theme.warning;
    let mono_font = theme.mono_font_family.clone();

    let has_workspace = wb.workspace_root_path().is_some();
    let is_esp = wb.cmake_project.project_config.build.is_esp_idf();
    let active_target = wb.active_toolchain_target_name();
    let scope_badge = if !has_workspace {
        tr!("settings.tools.resolution_scope_global").to_string()
    } else if let Some(ref t) = active_target {
        tr!("settings.tools.resolution_scope_target", target = t)
    } else {
        tr!("settings.tools.resolution_scope_project").to_string()
    };

    let selection = wb.active_target_toolchain_selection();
    let profiles = wb.discovered_compiler_profiles(None);

    let req_text = match selection
        .requirement
        .preferred_version_prefix
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        Some(_) => selection.requirement.summary_label(),
        None => tr!(
            "settings.tools.resolution_req_unconstrained",
            family = selection.requirement.family.short_badge()
        ),
    };

    let req_control: AnyElement = if has_workspace && !is_esp {
        let view = cx.entity();
        let target_for_menu = active_target.clone();
        let profiles_for_req = profiles.clone();
        let current_family = selection.requirement.family;
        let current_prefix = selection.requirement.preferred_version_prefix.clone();
        ui::select_button("btn-tools-project-req-menu")
            .xsmall()
            .label(req_text)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                menu = ui::choice_menu(menu);
                menu = menu.item(PopupMenuItem::label(tr!(
                    "settings.tools.resolution_req_menu_title"
                )));
                let v_clear = view.clone();
                let t_clear = target_for_menu.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr!("settings.tools.resolution_req_auto"))
                        .checked(current_prefix.is_none())
                        .on_click(move |_, window, cx| {
                            v_clear.update(cx, |this, cx| {
                                this.update_project_toolchain_compiler_requirement(
                                    t_clear.clone(),
                                    None,
                                    None,
                                    window,
                                    cx,
                                );
                            });
                        }),
                );
                let mut seen_prefixes = HashSet::new();
                for prof in &profiles_for_req {
                    let mut segs = prof.detected_version.split('.');
                    let prefix = match (segs.next(), segs.next()) {
                        (Some(maj), Some(min)) => format!("{maj}.{min}"),
                        _ => prof.detected_version.clone(),
                    };
                    if !seen_prefixes.insert((prof.family, prefix.clone())) {
                        continue;
                    }
                    let v = view.clone();
                    let t = target_for_menu.clone();
                    let fam = prof.family;
                    let checked =
                        current_family == fam && current_prefix.as_deref() == Some(prefix.as_str());
                    let item_label = tr!(
                        "settings.tools.resolution_req_lock_family_ver",
                        family = fam.short_badge(),
                        prefix = &prefix
                    );
                    menu = menu.item(PopupMenuItem::new(item_label).checked(checked).on_click(
                        move |_, window, cx| {
                            v.update(cx, |this, cx| {
                                this.update_project_toolchain_compiler_requirement(
                                    t.clone(),
                                    Some(fam),
                                    Some(prefix.clone()),
                                    window,
                                    cx,
                                );
                            });
                        },
                    ));
                }
                menu
            })
            .into_any_element()
    } else {
        div()
            .text_xs()
            .text_color(fg)
            .child(req_text)
            .into_any_element()
    };

    let local_label = match &selection.resolved_profile {
        Some(prof) => format!(
            "{} · v{} · {}",
            prof.profile_id,
            prof.detected_version,
            format_compact_path(&prof.compiler_c, 22).combined()
        ),
        None => match &selection.local_requested_profile_id {
            Some(missing_id) => tr!(
                "settings.tools.resolution_local_bound_missing",
                profile_id = missing_id
            ),
            None => tr!("settings.tools.resolution_local_none").to_string(),
        },
    };

    let local_control: AnyElement = if has_workspace && !is_esp {
        let view = cx.entity();
        let target_for_local = active_target.clone();
        let local_pinned = wb
            .cmake_project
            .local_config
            .profile_for_target(active_target.as_deref())
            .map(|(id, _)| id.to_string());
        let family_profiles: Vec<CompilerProfileSpec> = profiles
            .iter()
            .filter(|p| p.family == selection.requirement.family)
            .cloned()
            .collect();
        ui::select_button("btn-tools-local-profile-menu")
            .xsmall()
            .label(local_label)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                menu = ui::choice_menu(menu);
                menu = menu.item(PopupMenuItem::label(tr!(
                    "settings.tools.resolution_local_menu_title"
                )));
                let v_auto = view.clone();
                let t_auto = target_for_local.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr!("settings.tools.resolution_local_auto"))
                        .checked(local_pinned.is_none())
                        .on_click(move |_, window, cx| {
                            v_auto.update(cx, |this, cx| {
                                this.select_target_local_toolchain_profile(
                                    t_auto.clone(),
                                    None,
                                    window,
                                    cx,
                                );
                            });
                        }),
                );
                for prof in &family_profiles {
                    let v = view.clone();
                    let t = target_for_local.clone();
                    let pid = prof.profile_id.clone();
                    let checked = local_pinned
                        .as_deref()
                        .is_some_and(|cur| cur.eq_ignore_ascii_case(&pid));
                    let compact = format_compact_path(&prof.compiler_c, 24);
                    menu = menu.item(
                        PopupMenuItem::new(format!(
                            "{} · v{} · {}",
                            prof.profile_id,
                            prof.detected_version,
                            compact.combined()
                        ))
                        .checked(checked)
                        .on_click(move |_, window, cx| {
                            v.update(cx, |this, cx| {
                                this.select_target_local_toolchain_profile(
                                    t.clone(),
                                    Some(pid.clone()),
                                    window,
                                    cx,
                                );
                            });
                        }),
                    );
                }
                menu
            })
            .into_any_element()
    } else {
        div()
            .text_xs()
            .font_family(mono_font.clone())
            .text_color(if selection.resolved_profile.is_some() {
                fg
            } else {
                warning_fg
            })
            .truncate()
            .child(local_label)
            .into_any_element()
    };

    let (adopted_color, adopted_text) = if is_esp {
        (
            muted_fg,
            tr!("settings.tools.resolution_adopted_esp").to_string(),
        )
    } else if let Some(verif) = wb.active_cmake_toolchain_verification() {
        if verif.is_fully_consistent() {
            let compiler_leaf = match &verif.c_status {
                pinara_core::ToolchainConsistencyStatus::Matched { compiler_path, .. } => {
                    format_compact_path(compiler_path, 22).combined()
                }
                _ => "arm-none-eabi-gcc".to_string(),
            };
            let ninja_note = if verif.make_program_matched == Some(true) {
                tr!("settings.tools.resolution_adopted_ninja_ok")
            } else {
                ""
            };
            (
                success_fg,
                tr!(
                    "settings.tools.resolution_adopted_verified",
                    compiler = compiler_leaf,
                    ninja_note = ninja_note
                ),
            )
        } else {
            let detail = verif.discrepancy_messages().join(" · ");
            (
                warning_fg,
                tr!(
                    "settings.tools.resolution_adopted_mismatch",
                    detail = truncate_segment(&detail, 64)
                ),
            )
        }
    } else {
        (
            muted_fg,
            tr!("settings.tools.resolution_adopted_pending").to_string(),
        )
    };

    v_flex()
        .id("tools-project-resolution-card")
        .w_full()
        .gap(px(6.))
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted_fg)
                        .child(tr!("settings.tools.resolution_title")),
                )
                .child(Tag::secondary().small().child(scope_badge)),
        )
        .child(
            v_flex()
                .w_full()
                .rounded(px(CARD_RADIUS))
                .bg(group_bg)
                .overflow_hidden()
                .px(px(14.))
                .py(px(10.))
                .gap(px(8.))
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            h_flex()
                                .gap(px(6.))
                                .items_center()
                                .flex_shrink_0()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted_fg)
                                        .child(tr!("settings.tools.resolution_row_requirement")),
                                )
                                .child(
                                    Tag::secondary()
                                        .small()
                                        .child(selection.requirement_source.label()),
                                ),
                        )
                        .child(div().min_w_0().child(req_control)),
                )
                .child(div().w_full().h(px(1.)).bg(border_color))
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            h_flex()
                                .gap(px(6.))
                                .items_center()
                                .flex_shrink_0()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted_fg)
                                        .child(tr!("settings.tools.resolution_row_local")),
                                )
                                .child(
                                    Tag::secondary()
                                        .small()
                                        .child(selection.selection_source.label()),
                                ),
                        )
                        .child(div().min_w_0().child(local_control)),
                )
                .child(div().w_full().h(px(1.)).bg(border_color))
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(muted_fg)
                                .child(tr!("settings.tools.resolution_row_adopted")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_right()
                                .text_xs()
                                .text_color(adopted_color)
                                .truncate()
                                .child(adopted_text),
                        ),
                )
                .when_some(selection.warning, |card, warn| {
                    card.child(div().w_full().text_xs().text_color(warning_fg).child(warn))
                }),
        )
        .into_any_element()
}

#[inline(never)]
fn render_compiler_profiles_section(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let ts = &wb.tools_settings;
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted_fg = theme.muted_foreground;
    let group_bg = theme.group_box;
    let divider_color = theme.border.opacity(0.75);
    let mono_font = theme.mono_font_family.clone();

    let profiles = ts
        .report
        .as_ref()
        .map(|r| r.compiler_profiles.clone())
        .unwrap_or_default();
    let keil_mdk = ts.report.as_ref().and_then(|r| r.keil_mdk.clone());
    let manual_keil_set = ts.draft_config.keil_mdk_root.is_some();

    let section_header = h_flex()
        .w_full()
        .justify_between()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_xs()
                .text_color(muted_fg)
                .child(tr!("settings.tools.group_compiler_profiles")),
        )
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .child(
                    Button::new("btn-tools-locate-keil-mdk")
                        .ghost()
                        .xsmall()
                        .icon(PinaraIcon::FolderOpen)
                        .tooltip(tr!("settings.tools.btn_locate_keil_mdk_tooltip"))
                        .label(tr!("settings.tools.btn_locate_keil_mdk"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.browse_keil_mdk_root(window, cx);
                        })),
                )
                .when(manual_keil_set, |row| {
                    row.child(
                        Button::new("btn-tools-clear-keil-mdk")
                            .ghost()
                            .with_size(px(ui::ICON_BTN_TINY))
                            .icon(PinaraIcon::Undo)
                            .tooltip(tr!("settings.tools.btn_clear_keil_mdk_tooltip"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_keil_mdk_root(None, window, cx);
                            })),
                    )
                })
                .child(
                    Button::new("btn-tools-add-compiler-dir")
                        .ghost()
                        .xsmall()
                        .icon(PinaraIcon::FolderOpen)
                        .tooltip(tr!("settings.tools.btn_add_compiler_dir_tooltip"))
                        .label(tr!("settings.tools.btn_add_compiler_dir"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.browse_manual_compiler_dir(window, cx);
                        })),
                ),
        );

    let keil_banner = keil_mdk.map(|mdk| {
        let compact = format_compact_path(&mdk.root_dir, 32);
        let tip = compact.full.clone();
        let meta_badge = match mdk.mdk_version.as_deref() {
            Some(ver) => tr!(
                "settings.tools.keil_banner_root",
                ver = ver,
                origin = mdk.origin.label()
            ),
            None => tr!(
                "settings.tools.keil_banner_root_no_ver",
                origin = mdk.origin.label()
            ),
        };
        let status_tag = match mdk.status {
            pinara_core::KeilMdkStatus::ReadyBoth => {
                Tag::success().small().child(mdk.status.label())
            }
            pinara_core::KeilMdkStatus::Ac6ReadyAc5Missing
            | pinara_core::KeilMdkStatus::Ac5ReadyAc6Missing => {
                Tag::info().small().child(mdk.status.label())
            }
            _ => Tag::warning().small().child(mdk.status.label()),
        };
        h_flex()
            .id("tools-keil-mdk-banner")
            .w_full()
            .px(px(14.))
            .py(px(9.))
            .justify_between()
            .items_center()
            .gap_2()
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .child(
                h_flex()
                    .gap(px(8.))
                    .items_center()
                    .min_w_0()
                    .child(status_tag)
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .truncate()
                            .child(meta_badge),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .font_family(mono_font.clone())
                    .text_color(muted_fg)
                    .truncate()
                    .child(compact.combined()),
            )
            .into_any_element()
    });

    let mut rows: Vec<AnyElement> = Vec::new();
    if let Some(banner) = keil_banner {
        rows.push(banner);
        rows.push(
            div()
                .w_full()
                .px(px(14.))
                .child(div().w_full().h(px(1.)).bg(divider_color))
                .into_any_element(),
        );
    }

    if profiles.is_empty() {
        rows.push(
            div()
                .w_full()
                .px(px(14.))
                .py(px(12.))
                .text_xs()
                .text_color(muted_fg)
                .child(tr!("settings.tools.compiler_profiles_empty"))
                .into_any_element(),
        );
    } else {
        for (idx, prof) in profiles.iter().enumerate() {
            if idx > 0 {
                rows.push(
                    div()
                        .w_full()
                        .px(px(14.))
                        .child(div().w_full().h(px(1.)).bg(divider_color))
                        .into_any_element(),
                );
            }
            let is_default = ts
                .draft_config
                .default_profiles
                .get(&prof.family)
                .is_some_and(|id| id.eq_ignore_ascii_case(&prof.profile_id));
            let compact = format_compact_path(&prof.compiler_c, 34);
            let full_tip = format!("{}\n{}", prof.raw_version_line, compact.full);
            let companions = if prof.family.is_gnu() {
                let mut extras = Vec::new();
                if prof.compiler_cxx.is_some() {
                    extras.push("g++");
                }
                if prof.objcopy_or_fromelf.is_some() {
                    extras.push("objcopy");
                }
                let ext_str = if extras.is_empty() {
                    "gcc".to_string()
                } else {
                    extras.join(" · ")
                };
                tr!("settings.tools.profile_companions_gnu", extras = ext_str)
            } else {
                let extras = if prof.objcopy_or_fromelf.is_some() {
                    " · fromelf"
                } else {
                    ""
                };
                tr!("settings.tools.profile_companions_keil", extras = extras)
            };

            let family = prof.family;
            let pid_for_click = prof.profile_id.clone();

            rows.push(
                v_flex()
                    .id(SharedString::from(format!(
                        "compiler-prof-{}",
                        prof.profile_id
                    )))
                    .w_full()
                    .px(px(14.))
                    .py(px(10.))
                    .gap(px(4.))
                    .tooltip(move |window, cx| Tooltip::new(full_tip.clone()).build(window, cx))
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .items_center()
                                    .min_w_0()
                                    .child(
                                        Tag::secondary().small().child(prof.family.short_badge()),
                                    )
                                    .child(
                                        div()
                                            .text_size(rems(13. / 16.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(fg)
                                            .truncate()
                                            .child(prof.profile_id.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_family(mono_font.clone())
                                            .text_color(muted_fg)
                                            .child(format!("v{}", prof.detected_version)),
                                    )
                                    .when(is_default, |el| {
                                        el.child(
                                            Tag::success()
                                                .small()
                                                .child(tr!("settings.tools.profile_tag_default")),
                                        )
                                    }),
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "btn-prof-default-{}",
                                    prof.profile_id
                                )))
                                .ghost()
                                .xsmall()
                                .label(if is_default {
                                    tr!("settings.tools.btn_clear_default_profile")
                                } else {
                                    tr!("settings.tools.btn_set_default_profile")
                                })
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        let next = (!is_default).then(|| pid_for_click.clone());
                                        this.set_user_default_compiler_profile(
                                            family, next, window, cx,
                                        );
                                    },
                                )),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(11.5))
                                    .font_family(mono_font.clone())
                                    .text_color(muted_fg)
                                    .truncate()
                                    .child(compact.combined()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.))
                                    .text_color(muted_fg)
                                    .child(format!(
                                        "{} · {}",
                                        short_source_label(prof.source),
                                        companions
                                    )),
                            ),
                    )
                    .into_any_element(),
            );
        }
    }

    v_flex()
        .w_full()
        .gap(px(6.))
        .child(section_header)
        .child(
            v_flex()
                .w_full()
                .rounded(px(CARD_RADIUS))
                .bg(group_bg)
                .overflow_hidden()
                .children(rows),
        )
        .child(render_esp_version(wb, cx))
        .into_any_element()
}

#[inline(never)]
fn render_shared_and_st_section(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let shared_group = render_tools_group(
        tr!("settings.tools.group_shared_and_st_tools"),
        SHARED_PRIMARY_TOOLS,
        wb,
        cx,
    );
    let st_card = render_extended_st_subcard(wb, cx);
    v_flex()
        .w_full()
        .gap(px(10.))
        .child(shared_group)
        .child(st_card)
        .into_any_element()
}

#[inline(never)]
fn render_extended_st_subcard(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let ts = &wb.tools_settings;
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted_fg = theme.muted_foreground;
    let success_fg = theme.success;
    let group_bg = theme.group_box;
    let divider_color = theme.border.opacity(0.75);
    let mono_font = theme.mono_font_family.clone();

    let report = ts.report.as_ref();
    let st = report.map(|r| &r.st_ecosystem);

    let mut status_items: Vec<(String, bool, String, Option<String>)> = Vec::new();
    for kind in [
        HostToolKind::GnuMake,
        HostToolKind::KeilUv4,
        HostToolKind::Stm32CubeMx,
        HostToolKind::Stm32CubeProgrammerCli,
        HostToolKind::StLinkGdbServer,
    ] {
        let det = report.and_then(|r| r.host_tools.get(&kind));
        let ready = det.is_some_and(|d| d.available);
        let badge = if let Some(d) = det
            && d.available
        {
            d.version
                .as_deref()
                .map(|v| format!("v{v}"))
                .unwrap_or_else(|| tr!("settings.tools.st_item_ready").to_string())
        } else if let Some(detail) = det.and_then(|d| d.detail.as_deref()) {
            tr!(
                "settings.tools.probe_err_exec_failed",
                detail = truncate_segment(detail, 48)
            )
        } else {
            tr!("settings.tools.st_item_missing").to_string()
        };
        let path_str = det
            .and_then(|d| d.path.as_deref())
            .map(|p| format_compact_path(p, 28).combined());
        status_items.push((kind.display_name().to_string(), ready, badge, path_str));
    }

    if let Some(st_rep) = st {
        let (ext_ready, ext_badge, ext_path) = match &st_rep.external_loaders_dir {
            Some(dir) => (
                true,
                tr!(
                    "settings.tools.st_external_loaders_count",
                    count = dir.file_count
                ),
                Some(format_compact_path(&dir.path, 28).combined()),
            ),
            None => (
                false,
                tr!("settings.tools.st_item_missing").to_string(),
                None,
            ),
        };
        status_items.push((
            tr!("settings.tools.st_external_loaders_label").to_string(),
            ext_ready,
            ext_badge,
            ext_path,
        ));

        let svd_total_files: usize = st_rep.svd_dirs.iter().map(|d| d.file_count).sum();
        let (svd_ready, svd_badge, svd_path) = if !st_rep.svd_dirs.is_empty() {
            (
                true,
                tr!(
                    "settings.tools.st_svd_files_count",
                    dirs = st_rep.svd_dirs.len(),
                    files = svd_total_files
                ),
                st_rep
                    .svd_dirs
                    .first()
                    .map(|d| format_compact_path(&d.path, 28).combined()),
            )
        } else {
            (
                false,
                tr!("settings.tools.st_item_missing").to_string(),
                None,
            )
        };
        status_items.push((
            tr!("settings.tools.st_svd_dirs_label").to_string(),
            svd_ready,
            svd_badge,
            svd_path,
        ));
    }

    let st_dirs = ts.draft_config.st_search_dirs.clone();

    v_flex()
        .id("tools-extended-st-subcard")
        .w_full()
        .rounded(px(CARD_RADIUS))
        .bg(group_bg)
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .px(px(14.))
                .py(px(9.))
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(tr!("settings.tools.st_subcard_title")),
                )
                .child(
                    Button::new("btn-tools-locate-st-dir")
                        .ghost()
                        .xsmall()
                        .icon(PinaraIcon::FolderOpen)
                        .tooltip(tr!("settings.tools.btn_locate_st_dir_tooltip"))
                        .label(tr!("settings.tools.btn_locate_st_dir"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.browse_st_search_dir(window, cx);
                        })),
                ),
        )
        .when(!st_dirs.is_empty(), |card| {
            card.child(
                h_flex()
                    .w_full()
                    .px(px(14.))
                    .pb(px(8.))
                    .gap(px(6.))
                    .flex_wrap()
                    .children(st_dirs.into_iter().enumerate().map(|(idx, dir)| {
                        let compact = format_compact_path(&dir, 24);
                        h_flex()
                            .pl(px(8.))
                            .pr(px(4.))
                            .py(px(2.))
                            .gap(px(4.))
                            .items_center()
                            .rounded_full()
                            .bg(muted_fg.opacity(0.10))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_family(mono_font.clone())
                                    .text_color(fg)
                                    .child(compact.combined()),
                            )
                            .child(
                                Button::new(SharedString::from(format!("btn-rm-st-dir-{idx}")))
                                    .ghost()
                                    .with_size(px(ui::ICON_BTN_TINY))
                                    .icon(PinaraIcon::Close)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.remove_st_search_dir(idx, window, cx);
                                    })),
                            )
                    })),
            )
        })
        .children(
            status_items
                .into_iter()
                .map(|(name, ready, badge, path_opt)| {
                    v_flex()
                        .w_full()
                        .child(
                            div()
                                .w_full()
                                .px(px(14.))
                                .child(div().w_full().h(px(1.)).bg(divider_color)),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .px(px(14.))
                                .py(px(8.))
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .child(
                                    h_flex()
                                        .gap(px(8.))
                                        .items_center()
                                        .min_w_0()
                                        .child(
                                            div().size(px(6.)).rounded_full().flex_shrink_0().bg(
                                                if ready {
                                                    success_fg
                                                } else {
                                                    muted_fg.opacity(0.45)
                                                },
                                            ),
                                        )
                                        .child(div().text_xs().text_color(fg).child(name))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(if ready {
                                                    success_fg
                                                } else {
                                                    muted_fg
                                                })
                                                .child(badge),
                                        ),
                                )
                                .when_some(path_opt, |row, p| {
                                    row.child(
                                        div()
                                            .max_w(px(240.))
                                            .text_size(px(11.))
                                            .font_family(mono_font.clone())
                                            .text_color(muted_fg)
                                            .truncate()
                                            .child(p),
                                    )
                                }),
                        )
                        .into_any_element()
                }),
        )
        .into_any_element()
}

#[inline(never)]
fn render_cmsis_packs_section(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let ts = &wb.tools_settings;
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted_fg = theme.muted_foreground;
    let group_bg = theme.group_box;
    let divider_color = theme.border.opacity(0.75);
    let mono_font = theme.mono_font_family.clone();

    let pack_index = ts.report.as_ref().map(|r| &r.cmsis_packs);
    let scan_ms = ts
        .report
        .as_ref()
        .map(|r| r.ecosystem_scan_duration_ms)
        .unwrap_or(0);
    let user_roots = ts.draft_config.cmsis_pack_roots.clone();

    let header = h_flex()
        .w_full()
        .justify_between()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_xs()
                .text_color(muted_fg)
                .child(tr!("settings.tools.group_cmsis_packs")),
        )
        .child(
            Button::new("btn-tools-locate-pack-root")
                .ghost()
                .xsmall()
                .icon(PinaraIcon::FolderOpen)
                .tooltip(tr!("settings.tools.btn_locate_pack_root_tooltip"))
                .label(tr!("settings.tools.btn_locate_pack_root"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.browse_cmsis_pack_root(window, cx);
                })),
        );

    let summary_text = match pack_index {
        Some(idx) if !idx.roots.is_empty() || !idx.entries.is_empty() => tr!(
            "settings.tools.packs_summary_counts",
            total = idx.total_pack_count(),
            dfp = idx.dfp_count(),
            unique = idx.unique_package_count(),
            ms = scan_ms
        ),
        _ => tr!("settings.tools.packs_empty_hint").to_string(),
    };

    let roots = pack_index.map(|i| i.roots.clone()).unwrap_or_default();
    let top_dfps: Vec<String> = pack_index
        .map(|idx| {
            let mut seen = HashSet::new();
            idx.entries
                .iter()
                .filter(|e| e.is_dfp && seen.insert(e.pack_id.package_key()))
                .take(8)
                .map(|e| e.pack_id.display_id())
                .collect()
        })
        .unwrap_or_default();

    v_flex()
        .id("tools-cmsis-packs-section")
        .w_full()
        .gap(px(6.))
        .child(header)
        .child(
            v_flex()
                .w_full()
                .rounded(px(CARD_RADIUS))
                .bg(group_bg)
                .overflow_hidden()
                .px(px(14.))
                .py(px(10.))
                .gap(px(8.))
                .child(div().text_xs().text_color(fg).child(summary_text))
                .when(!user_roots.is_empty(), |card| {
                    card.child(h_flex().w_full().gap(px(6.)).flex_wrap().children(
                        user_roots.into_iter().enumerate().map(|(idx, dir)| {
                            let compact = format_compact_path(&dir, 26);
                            h_flex()
                                .pl(px(8.))
                                .pr(px(4.))
                                .py(px(2.))
                                .gap(px(4.))
                                .items_center()
                                .rounded_full()
                                .bg(muted_fg.opacity(0.10))
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .font_family(mono_font.clone())
                                        .text_color(fg)
                                        .child(compact.combined()),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "btn-rm-pack-root-{idx}"
                                    )))
                                    .ghost()
                                    .with_size(px(ui::ICON_BTN_TINY))
                                    .icon(PinaraIcon::Close)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.remove_cmsis_pack_root(idx, window, cx);
                                    })),
                                )
                        }),
                    ))
                })
                .when(!roots.is_empty(), |card| {
                    card.child(div().w_full().h(px(1.)).bg(divider_color))
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(muted_fg)
                                .child(tr!("settings.tools.packs_roots_label")),
                        )
                        .children(roots.into_iter().map(|r| {
                            let compact = format_compact_path(&r.path, 34);
                            h_flex()
                                .w_full()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .child(
                                    h_flex()
                                        .gap(px(6.))
                                        .items_center()
                                        .min_w_0()
                                        .child(Tag::secondary().small().child(r.source.label()))
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .font_family(mono_font.clone())
                                                .text_color(muted_fg)
                                                .truncate()
                                                .child(compact.combined()),
                                        ),
                                )
                                .child(Tag::secondary().small().child(tr!(
                                    "settings.tools.packs_root_count_badge",
                                    count = r.pack_count
                                )))
                        }))
                })
                .when(!top_dfps.is_empty(), |card| {
                    card.child(
                        h_flex().w_full().gap(px(6.)).flex_wrap().children(
                            top_dfps
                                .into_iter()
                                .map(|id| Tag::secondary().small().child(id)),
                        ),
                    )
                })
                .child(div().w_full().h(px(1.)).bg(divider_color))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(muted_fg)
                        .child(tr!("settings.tools.packs_capability_notice")),
                ),
        )
        .into_any_element()
}

#[inline(never)]
fn render_esp_version(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let ts = &wb.tools_settings;
    let selected = ts.draft_config.esp_idf_installation.clone();
    let mut choices = vec![(None, tr!("settings.tools.esp_automatic").to_string())];
    choices.extend(
        ts.esp_idf
            .catalog
            .idf_installed
            .iter()
            .map(|entry| (Some(entry.id.clone()), entry.name.clone())),
    );
    let current = choices
        .iter()
        .find(|(id, _)| id == &selected)
        .map(|(_, label)| label.clone())
        .unwrap_or_else(|| {
            tr!(
                "settings.tools.esp_missing_installation",
                id = selected.as_deref().unwrap_or_default()
            )
        });
    let view = cx.entity();
    let button = ui::select_button("esp-idf-version")
        .small()
        .min_w(px(84.))
        .max_w(px(128.))
        .label(current)
        .disabled(ts.saving || !ts.config_loaded)
        .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
            menu = ui::choice_menu(menu).min_w(px(96.)).max_w(px(144.));
            for (id, label) in &choices {
                let view = view.clone();
                let choice = id.clone();
                menu = menu.item(
                    PopupMenuItem::new(label.clone())
                        .checked(id == &selected)
                        .on_click(move |_, _, cx| {
                            view.update(cx, |wb, cx| {
                                wb.tools_settings.draft_config.esp_idf_installation =
                                    choice.clone();
                                wb.tools_settings.recompute_dirty();
                                cx.notify();
                            })
                        }),
                );
            }
            menu
        });
    v_flex()
        .gap_1()
        .p_3()
        .rounded_md()
        .bg(cx.theme().group_box)
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .flex_wrap()
                .child(tr!("settings.tools.esp_version"))
                .child(button),
        )
        .when_some(ts.esp_idf.sdk.as_ref(), |row, sdk| {
            row.child(
                div()
                    .text_xs()
                    .child(tr!("settings.tools.esp_active", sdk = &sdk.label)),
            )
        })
        .when_some(ts.esp_idf.error.as_ref(), |row, error| {
            row.child(div().text_xs().child(error.clone()))
        })
        .into_any_element()
}

#[inline(never)]
fn render_tools_header(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let ts = &wb.tools_settings;
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let counts = ts.report.as_ref().map(|r| r.summary_counts());
    let is_probing = ts.is_any_probing();
    let can_save = !ts.saving
        && (ts.dirty
            || ts.migrated_from_schema.is_some()
            || ts.config_load_error.is_some()
            || !ts.config_existed_on_disk);

    let (dot_color, summary_text) = if is_probing {
        (muted_fg, tr!("settings.tools.header_probing").to_string())
    } else if let Some(c) = counts {
        let dot = if c.invalid > 0 {
            theme.danger
        } else if c.build_core_ready < c.build_core_total || c.missing > 0 {
            theme.warning
        } else {
            theme.success
        };
        let mut parts = vec![tr!(
            "settings.tools.header_ready_count",
            ready = c.ready,
            total = c.total
        )];
        if c.invalid > 0 {
            parts.push(tr!(
                "settings.tools.header_invalid_count",
                count = c.invalid
            ));
        }
        if c.missing > 0 {
            parts.push(tr!(
                "settings.tools.header_missing_count",
                count = c.missing
            ));
        }
        (dot, parts.join(" · "))
    } else {
        (muted_fg, tr!("settings.tools.header_unchecked").to_string())
    };

    h_flex()
        .w_full()
        .justify_between()
        .items_center()
        .gap_2()
        .child(
            h_flex()
                .gap(px(8.))
                .items_center()
                .min_w_0()
                .child(
                    div()
                        .size(px(7.))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(dot_color),
                )
                .child(
                    div()
                        .text_size(rems(13. / 16.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .truncate()
                        .child(summary_text),
                )
                .when(ts.dirty, |el| {
                    el.child(Tag::info().small().child(tr!("settings.tools.tag_unsaved")))
                }),
        )
        .child(
            h_flex()
                .gap_1p5()
                .items_center()
                .flex_shrink_0()
                .child(
                    Button::new("btn-tools-reprobe")
                        .ghost()
                        .small()
                        .icon(PinaraIcon::Refresh)
                        .disabled(ts.probing_all)
                        .tooltip(tr!("settings.tools.btn_reprobe_tooltip"))
                        .label(if ts.probing_all {
                            tr!("settings.tools.btn_probing")
                        } else {
                            tr!("settings.tools.btn_reprobe")
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start_toolchain_probe(window, cx);
                        })),
                )
                .when(is_probing, |el| {
                    el.child(
                        Button::new("btn-tools-cancel-probe")
                            .danger()
                            .small()
                            .label(tr!("settings.tools.btn_cancel"))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.cancel_toolchain_probe(cx);
                            })),
                    )
                })
                .child(
                    Button::new("btn-tools-save")
                        .primary()
                        .small()
                        .disabled(!can_save)
                        .tooltip(tr!("settings.tools.btn_save_tooltip"))
                        .label(if ts.saving {
                            tr!("settings.tools.btn_saving")
                        } else {
                            tr!("settings.tools.btn_save")
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.save_tools_config(window, cx);
                        })),
                ),
        )
        .into_any_element()
}

#[inline(never)]
fn render_tools_alerts(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> Option<AnyElement> {
    let ts = &wb.tools_settings;
    let has_drift = ts.report.as_ref().is_some_and(|r| r.has_version_drift());
    if ts.config_load_error.is_none()
        && !has_drift
        && ts.migrated_from_schema.is_none()
        && ts.last_save_notice.is_none()
    {
        return None;
    }

    let theme = cx.theme();
    let border_color = theme.border;
    let danger_color = theme.danger;
    let warning_color = theme.warning;
    let surface_bg = theme.group_box;

    let mut box_el = v_flex().w_full().gap(px(6.));

    if let Some(err) = &ts.config_load_error {
        let err_msg = tr!("settings.tools.alert_load_failed", error = err);
        box_el = box_el.child(
            h_flex()
                .w_full()
                .px(px(12.))
                .py(px(8.))
                .gap_2()
                .justify_between()
                .items_center()
                .bg(danger_color.opacity(0.08))
                .border_1()
                .border_color(danger_color.opacity(0.4))
                .rounded(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(danger_color)
                        .child(err_msg),
                )
                .child(
                    Button::new("btn-tools-reload-cfg")
                        .ghost()
                        .xsmall()
                        .label(tr!("settings.tools.btn_reload"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.reload_tools_config_from_disk(window, cx);
                        })),
                ),
        );
    }

    if has_drift {
        box_el = box_el.child(
            h_flex()
                .w_full()
                .px(px(12.))
                .py(px(8.))
                .items_center()
                .bg(warning_color.opacity(0.08))
                .border_1()
                .border_color(warning_color.opacity(0.4))
                .rounded(px(8.))
                .child(
                    div()
                        .text_xs()
                        .text_color(warning_color)
                        .child(tr!("settings.tools.alert_version_drift")),
                ),
        );
    }

    if let Some(from_ver) = ts.migrated_from_schema {
        box_el = box_el.child(
            div()
                .w_full()
                .px(px(12.))
                .py(px(7.))
                .text_xs()
                .text_color(theme.foreground)
                .bg(surface_bg)
                .border_1()
                .border_color(border_color)
                .rounded(px(8.))
                .child(tr!(
                    "settings.tools.alert_migrated_v1",
                    from = from_ver,
                    to = USER_TOOLS_SCHEMA_VERSION
                )),
        );
    }

    if let Some(notice) = &ts.last_save_notice {
        box_el = box_el.child(
            div()
                .w_full()
                .px(px(12.))
                .py(px(7.))
                .text_xs()
                .text_color(theme.foreground)
                .bg(surface_bg)
                .border_1()
                .border_color(border_color)
                .rounded(px(8.))
                .child(notice.clone()),
        );
    }

    Some(box_el.into_any_element())
}

#[inline(never)]
fn render_extra_search_dirs_bar(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let ts = &wb.tools_settings;
    let theme = cx.theme();
    let group_bg = theme.group_box;
    let border_color = theme.border;
    let muted_fg = theme.muted_foreground;
    let mono_font = theme.mono_font_family.clone();
    let timeout_secs = ts.draft_config.effective_timeout_secs();
    let dirs = ts.draft_config.extra_search_dirs.clone();
    let view = cx.entity();

    let header_row = h_flex()
        .w_full()
        .min_h(px(44.))
        .px(px(14.))
        .py(px(8.))
        .justify_between()
        .items_center()
        .gap_2()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(rems(13. / 16.))
                        .text_color(theme.foreground)
                        .child(tr!("settings.tools.extra_dirs_title")),
                )
                .when(dirs.is_empty(), |col| {
                    col.child(
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(tr!("settings.tools.extra_dirs_default_hint")),
                    )
                }),
        )
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .flex_shrink_0()
                .child(
                    ui::select_button("btn-tools-timeout-menu")
                        .xsmall()
                        .tooltip(tr!("settings.tools.timeout_tooltip"))
                        .label(tr!("settings.tools.timeout_label", secs = timeout_secs))
                        .dropdown_menu_with_anchor(
                            Anchor::TopRight,
                            move |mut menu, _window, _cx| {
                                menu = ui::choice_menu(menu);
                                menu = menu.item(PopupMenuItem::label(tr!(
                                    "settings.tools.timeout_tooltip"
                                )));
                                for secs in [3u64, 5, 10, 20] {
                                    let v = view.clone();
                                    menu =
                                        menu.item(
                                            PopupMenuItem::new(tr!(
                                                "settings.tools.timeout_option",
                                                secs = secs
                                            ))
                                            .checked(timeout_secs == secs)
                                            .on_click(move |_, _window, cx| {
                                                v.update(cx, |this, cx| {
                                                    this.set_tool_probe_timeout_secs(secs, cx);
                                                });
                                            }),
                                        );
                                }
                                menu
                            },
                        ),
                )
                .child(
                    Button::new("btn-tools-add-search-dir")
                        .ghost()
                        .small()
                        .compact()
                        .icon(PinaraIcon::FolderOpen)
                        .label(tr!("settings.tools.btn_add_dir"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.browse_tool_search_dir(window, cx);
                        })),
                ),
        );

    v_flex()
        .w_full()
        .rounded(px(CARD_RADIUS))
        .bg(group_bg)
        .overflow_hidden()
        .child(header_row)
        .when(!dirs.is_empty(), |card| {
            card.child(
                div()
                    .w_full()
                    .px(px(14.))
                    .child(div().w_full().h(px(1.)).bg(border_color.opacity(0.75))),
            )
            .child(
                h_flex()
                    .w_full()
                    .px(px(14.))
                    .py(px(10.))
                    .flex_wrap()
                    .gap(px(6.))
                    .children(dirs.into_iter().enumerate().map(|(idx, dir)| {
                        let compact = format_compact_path(&dir, 26);
                        let full_tip = compact.full.clone();
                        h_flex()
                            .id(SharedString::from(format!("search-dir-chip-{idx}")))
                            .max_w(px(260.))
                            .pl(px(10.))
                            .pr(px(4.))
                            .py(px(2.))
                            .gap(px(4.))
                            .items_center()
                            .bg(muted_fg.opacity(0.10))
                            .border_1()
                            .border_color(muted_fg.opacity(0.18))
                            .rounded_full()
                            .tooltip(move |window, cx| {
                                Tooltip::new(full_tip.clone()).build(window, cx)
                            })
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .items_center()
                                    .font_family(mono_font.clone())
                                    .text_size(px(11.5))
                                    .when(!compact.dir_prefix.is_empty(), |row| {
                                        row.child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_color(muted_fg)
                                                .child(compact.dir_prefix.clone()),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_color(theme.foreground)
                                            .child(compact.leaf.clone()),
                                    ),
                            )
                            .child(
                                Button::new(SharedString::from(format!("btn-rm-search-dir-{idx}")))
                                    .ghost()
                                    .with_size(px(ui::ICON_BTN_TINY))
                                    .icon(PinaraIcon::Close)
                                    .tooltip(tr!("settings.tools.btn_remove_dir_tooltip"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.remove_tool_search_dir(idx, window, cx);
                                    })),
                            )
                    })),
            )
        })
        .into_any_element()
}

#[inline(never)]
fn render_tools_group(
    title: &'static str,
    kinds: &[ToolKind],
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let group_bg = cx.theme().group_box;
    let divider_color = cx.theme().border.opacity(0.75);
    let muted_fg = cx.theme().muted_foreground;

    let mut children: Vec<AnyElement> = Vec::with_capacity(kinds.len() * 2);
    for (idx, &kind) in kinds.iter().enumerate() {
        if idx > 0 {
            children.push(
                div()
                    .w_full()
                    .px(px(14.))
                    .child(div().w_full().h(px(1.)).bg(divider_color))
                    .into_any_element(),
            );
        }
        children.push(render_tool_row(wb, kind, cx));
    }

    v_flex()
        .w_full()
        .gap(px(6.))
        .child(div().text_xs().text_color(muted_fg).child(title))
        .child(
            v_flex()
                .w_full()
                .rounded(px(CARD_RADIUS))
                .bg(group_bg)
                .overflow_hidden()
                .children(children),
        )
        .into_any_element()
}

#[inline(never)]
fn render_tool_row(
    wb: &PinaraWorkbench,
    kind: ToolKind,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let ts = &wb.tools_settings;
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted_fg = theme.muted_foreground;
    let success_fg = theme.success;
    let danger_fg = theme.danger;
    let warning_fg = theme.warning;
    let mono_font = theme.mono_font_family.clone();

    let entry: Option<&ToolDetectionEntry> = ts.report.as_ref().and_then(|r| r.entry(kind));
    let is_single_probing = ts.probing_single.contains(&kind) || ts.probing_all;
    let configured_path = ts
        .draft_config
        .configured_path(kind)
        .map(|p| p.to_path_buf());
    let input_entity = ts.path_inputs.get(&kind).cloned();

    let status = if is_single_probing {
        None
    } else {
        Some(
            entry
                .map(|e| e.effective_status())
                .unwrap_or(ToolProbeStatus::Missing),
        )
    };

    let dot_color = match &status {
        None | Some(ToolProbeStatus::Cancelled) => muted_fg,
        Some(ToolProbeStatus::Available) => success_fg,
        Some(ToolProbeStatus::Missing) => warning_fg,
        Some(_) => danger_fg,
    };

    let active_cand = entry.and_then(|e| e.active.as_ref());
    let active_version = active_cand.and_then(|c| c.version.clone());
    let version_drift = entry.and_then(|e| e.version_drift.clone());
    let candidates: Vec<ToolCandidate> = entry.map(|e| e.candidates.clone()).unwrap_or_default();
    let candidate_count = candidates.len();

    let detail_is_error = status.as_ref().is_some_and(|s| s.is_error());
    let extra_note = active_cand.and_then(|c| c.extra_note.clone());

    let inline_status: AnyElement = match &status {
        None => div()
            .text_xs()
            .text_color(muted_fg)
            .child(tr!("settings.tools.row_status_probing"))
            .into_any_element(),
        Some(ToolProbeStatus::Available) => {
            if let Some(ver) = active_version {
                div()
                    .text_xs()
                    .font_family(mono_font.clone())
                    .text_color(muted_fg)
                    .child(format!("v{ver}"))
                    .into_any_element()
            } else {
                div()
                    .text_xs()
                    .text_color(success_fg)
                    .child(tr!("settings.tools.row_status_ready"))
                    .into_any_element()
            }
        }
        Some(ToolProbeStatus::Missing) => div()
            .text_xs()
            .text_color(warning_fg)
            .child(tr!("settings.tools.row_status_not_found"))
            .into_any_element(),
        Some(ToolProbeStatus::Cancelled) => div()
            .text_xs()
            .text_color(muted_fg)
            .child(tr!("settings.tools.row_status_cancelled"))
            .into_any_element(),
        Some(err_status) => div()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(danger_fg)
            .child(err_status.short_badge())
            .into_any_element(),
    };

    let candidate_button = if candidate_count > 1 {
        let view = cx.entity();
        let active_path_cmp = active_cand.map(|c| c.path.clone());
        let menu_candidates = candidates.clone();
        Some(
            ui::select_button(SharedString::from(format!("btn-tool-cands-{}", kind.id())))
                .xsmall()
                .label(tr!(
                    "settings.tools.btn_switch_version",
                    count = candidate_count
                ))
                .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _window, _cx| {
                    menu = ui::choice_menu(menu);
                    menu = menu.item(PopupMenuItem::label(tr!(
                        "settings.tools.menu_select_version",
                        tool = kind.display_name()
                    )));
                    for cand in &menu_candidates {
                        let v = view.clone();
                        let path_clone = cand.path.clone();
                        let ver_text = cand
                            .version
                            .as_deref()
                            .map(|ver| format!("v{ver}"))
                            .unwrap_or_else(|| cand.status.short_badge().to_string());
                        let compact = format_compact_path(&cand.path, 26);
                        let item_label = format!(
                            "{} · {} · {}",
                            ver_text,
                            short_source_label(cand.source),
                            compact.combined()
                        );
                        let is_selected = active_path_cmp.as_deref() == Some(cand.path.as_path());
                        menu = menu.item(
                            PopupMenuItem::new(item_label)
                                .checked(is_selected)
                                .on_click(move |_, window, cx| {
                                    v.update(cx, |this, cx| {
                                        this.select_tool_candidate(
                                            kind,
                                            path_clone.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        );
                    }
                    menu
                })
                .into_any_element(),
        )
    } else {
        None
    };

    let install_target = InstallTarget::Tool(kind);
    let show_quick_install = matches!(status, Some(ToolProbeStatus::Missing))
        || wb.quick_install.is_installing(install_target);
    let quick_install_controls = show_quick_install.then(|| {
        render_quick_install_controls(
            &format!("tool-{}", kind.id()),
            install_target,
            Some(tr!("settings.install.quick_install")),
            false,
            wb,
            cx,
        )
    });
    let quick_install_feedback =
        render_quick_install_feedback(&format!("tool-{}", kind.id()), install_target, wb, cx);

    let detail_row =
        render_tool_detail_row(kind, is_single_probing, active_cand, status.as_ref(), cx);
    let note_row = extra_note
        .as_deref()
        .and_then(|note| render_extra_note_row(kind, note, cx));

    v_flex()
        .id(SharedString::from(format!("tool-card-{}", kind.id())))
        .w_full()
        .px(px(14.))
        .py(px(11.))
        .gap(px(8.))
        .when(detail_is_error, |el| el.bg(danger_fg.opacity(0.05)))
        // Row 1: Dot + Name + Version/Status + optional Version Drift / Multi-version switcher / Quick Install
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    h_flex()
                        .gap(px(8.))
                        .items_center()
                        .min_w_0()
                        .child(
                            div()
                                .size(px(7.))
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(dot_color),
                        )
                        .child(
                            div()
                                .text_size(rems(13. / 16.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(fg)
                                .child(kind.display_name()),
                        )
                        .child(inline_status)
                        .when_some(version_drift, |el, drift| {
                            el.child(Tag::warning().small().child(format!(
                                "{} → {}",
                                drift.previous_version, drift.current_version
                            )))
                        }),
                )
                .child(
                    h_flex()
                        .gap(px(4.))
                        .items_center()
                        .flex_shrink_0()
                        .children(quick_install_controls)
                        .children(candidate_button),
                ),
        )
        // Row 2: Manual path input + Browse + Verify + conditional Reset Auto
        .child(
            h_flex()
                .w_full()
                .gap(px(6.))
                .items_center()
                .when_some(input_entity, |el, state| {
                    el.child(div().flex_1().min_w_0().child(Input::new(&state).small()))
                })
                .child(
                    Button::new(SharedString::from(format!("btn-tool-browse-{}", kind.id())))
                        .ghost()
                        .small()
                        .compact()
                        .icon(PinaraIcon::FolderOpen)
                        .tooltip(tr!("settings.tools.btn_browse_tooltip"))
                        .label(tr!("settings.tools.btn_browse"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.browse_tool_executable(kind, window, cx);
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("btn-tool-verify-{}", kind.id())))
                        .ghost()
                        .small()
                        .compact()
                        .icon(PinaraIcon::Check)
                        .disabled(is_single_probing)
                        .tooltip(tr!("settings.tools.btn_verify_tooltip"))
                        .label(tr!("settings.tools.btn_verify"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.verify_single_tool(kind, window, cx);
                        })),
                )
                .when(configured_path.is_some(), |el| {
                    el.child(
                        Button::new(SharedString::from(format!("btn-tool-auto-{}", kind.id())))
                            .ghost()
                            .with_size(px(ui::ICON_BTN_TOOLBAR))
                            .icon(PinaraIcon::Undo)
                            .tooltip(tr!("settings.tools.btn_reset_auto_tooltip"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_tool_configured_path(kind, None, true, window, cx);
                            })),
                    )
                }),
        )
        // Row 3: Concise error or missing hint + optional install feedback / OpenOCD scripts note
        .children(detail_row)
        .children(quick_install_feedback)
        .children(note_row)
        .into_any_element()
}

#[inline(never)]
fn render_tool_detail_row(
    kind: ToolKind,
    is_probing: bool,
    active_cand: Option<&ToolCandidate>,
    status: Option<&ToolProbeStatus>,
    cx: &App,
) -> Option<AnyElement> {
    if is_probing {
        return None;
    }

    if let Some(active) = active_cand
        && active.status.is_available()
    {
        return None;
    }

    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let danger_fg = theme.danger;

    if let Some(active) = active_cand
        && active.status.is_error()
    {
        let short_msg = concise_probe_error(&active.status);
        let full_msg = active.status.detail_message();
        return Some(
            div()
                .id(SharedString::from(format!("tool-err-{}", kind.id())))
                .w_full()
                .min_w_0()
                .text_xs()
                .text_color(danger_fg)
                .truncate()
                .tooltip(move |window, cx| Tooltip::new(full_msg.clone()).build(window, cx))
                .child(short_msg)
                .into_any_element(),
        );
    }

    let hint = match status {
        Some(ToolProbeStatus::Available) | Some(ToolProbeStatus::Cancelled) | None => return None,
        Some(ToolProbeStatus::Missing) => tr!("settings.tools.detail_missing_hint"),
        Some(err) => {
            let short_msg = concise_probe_error(err);
            let full_msg = err.detail_message();
            return Some(
                div()
                    .id(SharedString::from(format!("tool-err-{}", kind.id())))
                    .w_full()
                    .min_w_0()
                    .text_xs()
                    .text_color(danger_fg)
                    .truncate()
                    .tooltip(move |window, cx| Tooltip::new(full_msg.clone()).build(window, cx))
                    .child(short_msg)
                    .into_any_element(),
            );
        }
    };

    Some(
        div()
            .text_xs()
            .text_color(muted_fg)
            .child(hint)
            .into_any_element(),
    )
}

#[inline(never)]
fn render_extra_note_row(kind: ToolKind, note: &str, cx: &App) -> Option<AnyElement> {
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let warning_fg = theme.warning;
    let mono_font = theme.mono_font_family.clone();

    let scripts_dir_path = note
        .strip_prefix("内置脚本目录: ")
        .or_else(|| note.strip_prefix("内置脚本目录："))
        .or_else(|| note.strip_prefix("Built-in scripts directory: "));

    if let Some(raw_path) = scripts_dir_path {
        let compact = format_compact_path(Path::new(raw_path.trim()), 34);
        let full_tip = tr!(
            "settings.tools.openocd_scripts_tooltip",
            path = &compact.full
        );
        return Some(
            h_flex()
                .id(SharedString::from(format!("tool-note-{}", kind.id())))
                .w_full()
                .min_w_0()
                .px(px(4.))
                .gap(px(6.))
                .items_center()
                .tooltip(move |window, cx| Tooltip::new(full_tip.clone()).build(window, cx))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.))
                        .text_color(muted_fg)
                        .child(tr!("settings.tools.openocd_scripts_label")),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .font_family(mono_font)
                        .text_size(px(11.))
                        .when(!compact.dir_prefix.is_empty(), |row| {
                            row.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(muted_fg.opacity(0.85))
                                    .child(compact.dir_prefix.clone()),
                            )
                        })
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(muted_fg)
                                .child(compact.leaf.clone()),
                        ),
                )
                .into_any_element(),
        );
    }

    let trimmed = note.trim();
    if trimmed.is_empty() {
        return None;
    }

    let trimmed_lower = trimmed.to_ascii_lowercase();
    let concise = if trimmed.contains("内置 OpenOCD scripts")
        || (trimmed_lower.contains("openocd")
            && trimmed_lower.contains("scripts")
            && trimmed_lower.contains("-s"))
    {
        tr!("settings.tools.openocd_missing_scripts_short").to_string()
    } else {
        truncate_segment(trimmed, 56)
    };
    let full_tip = trimmed.to_string();

    Some(
        div()
            .id(SharedString::from(format!("tool-note-{}", kind.id())))
            .w_full()
            .min_w_0()
            .px(px(4.))
            .text_size(px(11.))
            .text_color(warning_fg)
            .truncate()
            .tooltip(move |window, cx| Tooltip::new(full_tip.clone()).build(window, cx))
            .child(concise)
            .into_any_element(),
    )
}

#[inline(never)]
fn render_tools_footer(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let theme = cx.theme();
    let muted_fg = theme.muted_foreground;
    let mono_font = theme.mono_font_family.clone();
    let config_path = wb.tools_settings.store.config_path();
    let compact = format_compact_path(&config_path, 28);
    let full_for_copy = compact.full.clone();
    let tooltip_text = tr!("settings.tools.footer_config_tooltip", path = &compact.full);

    h_flex()
        .w_full()
        .px(px(4.))
        .pt(px(2.))
        .gap(px(6.))
        .items_center()
        .justify_between()
        .child(
            h_flex()
                .id("tools-config-file-path")
                .flex_1()
                .min_w_0()
                .gap(px(6.))
                .items_center()
                .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(muted_fg)
                        .child(tr!("settings.tools.footer_local_config")),
                )
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .font_family(mono_font)
                        .text_size(px(11.5))
                        .when(!compact.dir_prefix.is_empty(), |row| {
                            row.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(muted_fg.opacity(0.85))
                                    .child(compact.dir_prefix.clone()),
                            )
                        })
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(muted_fg)
                                .child(compact.leaf.clone()),
                        ),
                ),
        )
        .child(
            Button::new("btn-copy-tools-config-path")
                .ghost()
                .with_size(px(ui::ICON_BTN_TINY))
                .icon(PinaraIcon::Copy)
                .tooltip(tr!("settings.tools.footer_copy_config_tooltip"))
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.copy_text_to_clipboard(
                        full_for_copy.clone(),
                        tr!("settings.tools.footer_copied_config_path"),
                        cx,
                    );
                })),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_path_keeps_short_program_files_path_readable() {
        let p = Path::new(r"C:\Program Files\CMake\bin\cmake.exe");
        let home = Path::new(r"C:\Users\Administrator");
        let c = format_compact_path_with_home(p, Some(home), 38);
        assert_eq!(c.dir_prefix, r"C:\Program Files\CMake\bin\");
        assert_eq!(c.leaf, "cmake.exe");
        assert_eq!(c.full, r"C:\Program Files\CMake\bin\cmake.exe");
    }

    #[test]
    fn compact_path_shortens_winget_ninja_and_openocd_paths() {
        let home = Path::new(r"C:\Users\Administrator");

        let ninja = Path::new(
            r"C:\Users\Administrator\AppData\Local\Microsoft\WinGet\Packages\Ninja-build.Ninja_Microsoft.Winget.Source_8wekyb3d8bbwe\ninja.exe",
        );
        let nc = format_compact_path_with_home(ninja, Some(home), 38);
        assert_eq!(nc.leaf, "ninja.exe");
        assert_eq!(nc.dir_prefix, r"~\…\Ninja-build.Ninja…\");

        let openocd = Path::new(
            r"C:\Users\Administrator\AppData\Local\Microsoft\WinGet\Packages\xpack-dev-tools.openocd-xpack_Microsoft.Winget.Source_8wekyb3d8bbwe\xpack-openocd-0.12.0-7\bin\openocd.exe",
        );
        let oc = format_compact_path_with_home(openocd, Some(home), 38);
        assert_eq!(oc.leaf, "openocd.exe");
        assert_eq!(oc.dir_prefix, r"~\…\xpack-openocd-0.12.0-7\bin\");
    }

    #[test]
    fn compact_path_preserves_drive_anchor_for_long_toolchain_dir() {
        let home = Path::new(r"C:\Users\Administrator");
        let gcc =
            Path::new(r"E:\Toolchains\Arm GNU Toolchain arm-none-eabi\bin\arm-none-eabi-gcc.exe");
        let gc = format_compact_path_with_home(gcc, Some(home), 38);
        assert_eq!(gc.leaf, "arm-none-eabi-gcc.exe");
        assert_eq!(gc.dir_prefix, r"E:\Toolchains\…\bin\");
    }

    #[test]
    fn compact_path_compacts_appdata_config_file_and_strips_verbatim_prefix() {
        let home = Path::new(r"C:\Users\Administrator");
        let cfg = Path::new(r"\\?\C:\Users\Administrator\AppData\Roaming\Pinara\config\tools.toml");
        let cc = format_compact_path_with_home(cfg, Some(home), 28);
        assert_eq!(cc.leaf, "tools.toml");
        assert_eq!(cc.dir_prefix, r"~\…\Pinara\config\");
        assert_eq!(
            cc.full,
            r"C:\Users\Administrator\AppData\Roaming\Pinara\config\tools.toml"
        );
    }

    #[test]
    fn compact_path_handles_unix_home_paths() {
        let home = Path::new("/Users/alice");
        let p = Path::new("/Users/alice/.local/share/toolchains/arm/bin/arm-none-eabi-gcc");
        let c = format_compact_path_with_home(p, Some(home), 28);
        assert_eq!(c.leaf, "arm-none-eabi-gcc");
        assert_eq!(c.dir_prefix, "~/…/arm/bin/");
    }
}
