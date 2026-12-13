use std::path::PathBuf;

use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Task, div, px,
};
#[cfg(test)]
use pinara_core::LspProcessConfig;
use pinara_core::{
    DerivedDatabaseOrigin, InstallTarget, LspLifecycleStatus, LspPositionEncoding, LspSessionId,
    ToolKind, describe_header_inference, tr,
};
use pinara_engine::lsp::LspServiceHandle;

use crate::app::PinaraWorkbench;
use crate::icons::PinaraIcon;
use crate::panels::quick_install::{render_quick_install_controls, render_quick_install_feedback};
use crate::ui::Tag;

/// State owned by `PinaraWorkbench` for M2 / L-03 language service lifecycle, binding metadata,
/// indexing progress, and the status popover.
pub struct LspWorkbenchState {
    pub service: LspServiceHandle,
    pub _event_task: Task<()>,
    pub next_session_id: u64,
    pub active_session_id: Option<LspSessionId>,

    pub status: LspLifecycleStatus,
    pub indexing_message: Option<String>,
    pub active_indexing_tokens: usize,

    pub bound_target_key: Option<String>,
    pub bound_preset: Option<String>,
    pub bound_target: Option<String>,
    pub bound_compile_commands_dir: Option<PathBuf>,
    pub editor_compile_db: Option<pinara_core::CmakeCompileCommandsStatus>,
    pub compile_commands_entry_count: usize,
    pub conflicting_files: Vec<String>,
    pub query_drivers: Vec<PathBuf>,
    pub derived_origin: Option<DerivedDatabaseOrigin>,

    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub position_encoding: LspPositionEncoding,
    pub resynced_documents: usize,

    pub unavailable_reason: Option<String>,
    pub actionable_hint: Option<String>,
    pub last_error: Option<String>,
    pub status_open: bool,

    #[cfg(test)]
    pub test_process_override: Option<LspProcessConfig>,
}

impl LspWorkbenchState {
    pub fn new(service: LspServiceHandle, event_task: Task<()>) -> Self {
        Self {
            service,
            _event_task: event_task,
            next_session_id: 1,
            active_session_id: None,
            status: LspLifecycleStatus::SyntaxHighlightOnly,
            indexing_message: None,
            active_indexing_tokens: 0,
            bound_target_key: None,
            bound_preset: None,
            bound_target: None,
            bound_compile_commands_dir: None,
            editor_compile_db: None,
            compile_commands_entry_count: 0,
            conflicting_files: Vec::new(),
            query_drivers: Vec::new(),
            derived_origin: None,
            server_name: None,
            server_version: None,
            position_encoding: LspPositionEncoding::Utf16,
            resynced_documents: 0,
            unavailable_reason: Some(tr!("panels.lsp.untrusted_or_no_cmake").to_string()),
            actionable_hint: None,
            last_error: None,
            status_open: false,
            #[cfg(test)]
            test_process_override: None,
        }
    }

    pub fn alloc_session_id(&mut self) -> LspSessionId {
        let id = LspSessionId(self.next_session_id);
        self.next_session_id = self.next_session_id.saturating_add(1);
        id
    }

    pub fn clear_binding(&mut self) {
        self.active_session_id = None;
        self.status = LspLifecycleStatus::SyntaxHighlightOnly;
        self.indexing_message = None;
        self.active_indexing_tokens = 0;
        self.bound_target_key = None;
        self.bound_preset = None;
        self.bound_target = None;
        self.bound_compile_commands_dir = None;
        self.compile_commands_entry_count = 0;
        self.conflicting_files.clear();
        self.query_drivers.clear();
        self.derived_origin = None;
        self.server_name = None;
        self.server_version = None;
        self.resynced_documents = 0;
        self.last_error = None;
    }

    pub fn reset_for_workspace(&mut self) {
        // Tabs survive folder switches. Keep the actor's committed buffers for scoped replay.
        self.service.stop_session_nowait();
        self.editor_compile_db = None;
        self.clear_binding();
        self.status_open = false;
        self.unavailable_reason = Some(tr!("panels.lsp.workspace_switched").to_string());
        self.actionable_hint = None;
    }

    /// Status bar badge strictly surfacing Section 6.1 lifecycle states:
    /// `语法高亮可用` / `语言服务启动中` / `索引中` / `语言服务就绪` / `语言服务失败`.
    pub fn status_bar_label(&self) -> String {
        format!("LSP: {}", self.status.label())
    }

    pub fn status_bar_tooltip(&self) -> String {
        match &self.status {
            LspLifecycleStatus::SyntaxHighlightOnly | LspLifecycleStatus::Stopped => self
                .unavailable_reason
                .clone()
                .unwrap_or_else(|| tr!("panels.lsp.tooltip_syntax_only").to_string()),
            LspLifecycleStatus::Starting => tr!("panels.lsp.tooltip_starting").to_string(),
            LspLifecycleStatus::Indexing => self
                .indexing_message
                .as_deref()
                .map(|m| tr!("panels.lsp.tooltip_indexing_msg", message = m))
                .unwrap_or_else(|| tr!("panels.lsp.tooltip_indexing_default").to_string()),
            LspLifecycleStatus::Ready => {
                let server = self.server_name.as_deref().unwrap_or("clangd");
                let enc = self.position_encoding.as_lsp_str().to_uppercase();
                let dir = self
                    .bound_compile_commands_dir
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| tr!("panels.lsp.default_dir").to_string());
                tr!(
                    "panels.lsp.tooltip_ready",
                    server = server,
                    encoding = enc,
                    dir = dir
                )
            }
            LspLifecycleStatus::ShuttingDown => tr!("panels.lsp.tooltip_shutting_down").to_string(),
            LspLifecycleStatus::Failed { reason } => {
                tr!("panels.lsp.tooltip_failed", reason = reason)
            }
        }
    }
}

#[inline(never)]
pub fn render_lsp_status_button(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let lsp = &wb.lsp_state;
    let color = match lsp.status {
        LspLifecycleStatus::Ready => cx.theme().success,
        LspLifecycleStatus::Failed { .. } => cx.theme().danger,
        LspLifecycleStatus::Starting | LspLifecycleStatus::Indexing => cx.theme().info,
        LspLifecycleStatus::ShuttingDown => cx.theme().warning,
        _ => cx.theme().muted_foreground,
    };
    let button = Button::new("status-lsp-summary")
        .ghost()
        .with_size(px(crate::panels::status_bar::STATUS_BAR_BTN_SIZE))
        .icon(Icon::new(PinaraIcon::Lsp).text_color(color))
        .tooltip(format!(
            "{} · {}",
            lsp.status_bar_label(),
            lsp.status_bar_tooltip()
        ));
    let view = cx.entity();
    crate::ui::popover("lsp-status-popover", cx)
        .anchor(gpui_kit::Anchor::BottomRight)
        .trigger(button)
        .open(lsp.status_open)
        .on_open_change(cx.listener(|this, open: &bool, window, cx| {
            this.lsp_state.status_open = *open;
            if *open && this.ready_tool_path(ToolKind::Clangd).is_none() {
                this.ensure_package_managers_detected(window, cx);
            }
            cx.notify();
        }))
        .content(move |_, _, cx| {
            view.update(cx, |wb, cx| {
                v_flex()
                    .id("lsp-status-details")
                    .w(px(440.))
                    .gap_1()
                    .font_family(cx.theme().font_family.clone())
                    .font_weight(crate::ui::resolved_ui_font_weight(&wb.settings_ui.config))
                    .child(render_lsp_toolbar(wb, cx))
                    .child(render_lsp_binding_summary(wb, cx))
            })
        })
        .into_any_element()
}

fn lsp_detail(id: &'static str, text: String) -> impl IntoElement {
    div()
        .id(id)
        .min_w_0()
        .max_w_full()
        .truncate()
        .text_xs()
        .child(text.clone())
        .tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
}

#[inline(never)]
fn render_lsp_toolbar(wb: &PinaraWorkbench, cx: &mut Context<PinaraWorkbench>) -> AnyElement {
    let lsp = &wb.lsp_state;
    let border_color = cx.theme().border;
    let status_tag = match &lsp.status {
        LspLifecycleStatus::SyntaxHighlightOnly | LspLifecycleStatus::Stopped => {
            Tag::secondary().small().child(lsp.status.label())
        }
        LspLifecycleStatus::Starting => {
            Tag::info().small().child(tr!("panels.lsp.status_starting"))
        }
        LspLifecycleStatus::Indexing => {
            Tag::info().small().child(tr!("panels.lsp.status_indexing"))
        }
        LspLifecycleStatus::Ready => {
            Tag::success()
                .small()
                .child(if lsp.bound_compile_commands_dir.is_none() {
                    tr!("panels.lsp.basic_ready")
                } else {
                    tr!("panels.lsp.status_ready")
                })
        }
        LspLifecycleStatus::ShuttingDown => Tag::warning()
            .small()
            .child(tr!("panels.lsp.status_shutting_down")),
        LspLifecycleStatus::Failed { .. } => {
            Tag::danger().small().child(tr!("panels.lsp.status_failed"))
        }
    };

    let clangd_target = InstallTarget::Tool(ToolKind::Clangd);
    let show_clangd_install = wb.ready_tool_path(ToolKind::Clangd).is_none()
        || wb.quick_install.is_installing(clangd_target);
    let clangd_install_ctrl = show_clangd_install.then(|| {
        render_quick_install_controls(
            "panel-lsp-clangd",
            clangd_target,
            Some(tr!("panels.lsp.install_clangd")),
            true,
            wb,
            cx,
        )
    });

    h_flex()
        .w_full()
        .px_3()
        .py_1()
        .gap_2()
        .justify_between()
        .items_center()
        .flex_wrap()
        .border_b_1()
        .border_color(border_color)
        .child(
            h_flex()
                .min_w_0()
                .max_w_full()
                .gap_2()
                .items_center()
                .child(status_tag)
                .when_some(lsp.derived_origin, |row, origin| {
                    row.child(Tag::warning().xsmall().child(origin.badge_label()))
                })
                .when_some(lsp.server_name.as_ref(), |row, name| {
                    let ver = lsp
                        .server_version
                        .as_deref()
                        .map(|v| format!(" {v}"))
                        .unwrap_or_default();
                    let server = format!("{name}{ver}");
                    let encoding = lsp.position_encoding.as_lsp_str().to_uppercase();
                    let meta = tr!(
                        "panels.lsp.server_meta",
                        server = server,
                        encoding = encoding,
                        count = lsp.resynced_documents
                    );
                    row.child(lsp_detail("lsp-server-meta", meta))
                })
                .when_some(lsp.indexing_message.as_ref(), |row, msg| {
                    row.child(
                        div()
                            .min_w_0()
                            .text_color(cx.theme().info)
                            .child(lsp_detail(
                                "lsp-progress",
                                tr!("panels.lsp.progress", message = msg),
                            )),
                    )
                }),
        )
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .children(clangd_install_ctrl)
                .child(
                    Button::new("btn-lsp-restart")
                        .primary()
                        .xsmall()
                        .label(tr!("panels.lsp.btn_restart"))
                        .tooltip(tr!("panels.lsp.tooltip_restart"))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.restart_lsp_server(cx);
                        })),
                )
                .child(
                    Button::new("btn-lsp-stop")
                        .ghost()
                        .xsmall()
                        .label(tr!("panels.lsp.btn_stop"))
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.stop_lsp_server(cx);
                        })),
                )
                .child(
                    Button::new("btn-lsp-open-tools")
                        .ghost()
                        .small()
                        .compact()
                        .icon(PinaraIcon::Settings)
                        .label(tr!("panels.lsp.btn_toolchain_settings"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.lsp_state.status_open = false;
                            this.open_tool_settings(window, cx);
                        })),
                ),
        )
        .into_any_element()
}

#[inline(never)]
fn render_lsp_binding_summary(
    wb: &PinaraWorkbench,
    cx: &mut Context<PinaraWorkbench>,
) -> AnyElement {
    let lsp = &wb.lsp_state;
    let border_color = cx.theme().border;
    let muted_fg = cx.theme().muted_foreground;
    let warning_fg = cx.theme().warning;

    let binding_line = if let Some(dir) = &lsp.bound_compile_commands_dir
        && lsp.bound_preset.is_none()
        && lsp.derived_origin.is_none()
    {
        tr!(
            "panels.lsp.editor_database",
            dir = dir.display(),
            count = lsp.compile_commands_entry_count
        )
    } else if let Some(dir) = &lsp.bound_compile_commands_dir {
        let preset = lsp.bound_preset.as_deref().unwrap_or("-");
        let target = lsp.bound_target.as_deref().unwrap_or("-");
        let drivers = if lsp.query_drivers.is_empty() {
            tr!("panels.lsp.none").to_string()
        } else {
            lsp.query_drivers
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        tr!(
            "panels.lsp.binding_info",
            dir = dir.display(),
            count = lsp.compile_commands_entry_count,
            preset = preset,
            target = target,
            drivers = drivers
        )
    } else if lsp.status.is_active() {
        tr!("panels.lsp.basic_detail").to_string()
    } else if let Some(reason) = &lsp.unavailable_reason {
        if let Some(hint) = &lsp.actionable_hint {
            tr!("panels.lsp.reason_with_hint", reason = reason, hint = hint)
        } else {
            reason.clone()
        }
    } else {
        tr!("panels.lsp.not_bound").to_string()
    };

    let header_note = wb.active_tab_path().and_then(|p| {
        describe_header_inference(
            p,
            lsp.bound_preset.as_deref(),
            lsp.bound_target.as_deref(),
            lsp.bound_compile_commands_dir.as_deref(),
            &lsp.conflicting_files,
        )
    });

    let clangd_feedback = render_quick_install_feedback(
        "panel-lsp-clangd",
        InstallTarget::Tool(ToolKind::Clangd),
        wb,
        cx,
    );

    v_flex()
        .w_full()
        .px_3()
        .py_1()
        .gap_0p5()
        .border_b_1()
        .border_color(border_color)
        .text_xs()
        .child(
            div()
                .min_w_0()
                .text_color(muted_fg)
                .child(lsp_detail("lsp-binding", binding_line)),
        )
        .when_some(lsp.derived_origin, |col, origin| {
            col.child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .flex_wrap()
                    .child(
                        div()
                            .text_color(muted_fg)
                            .child(tr!("panels.lsp.derived_index_row_label")),
                    )
                    .child(Tag::warning().xsmall().child(origin.badge_label()))
                    .child(div().text_color(warning_fg).child(origin.boundary_notice())),
            )
        })
        .children(clangd_feedback)
        .when(!lsp.conflicting_files.is_empty(), |col| {
            let samples = lsp
                .conflicting_files
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            col.child(div().text_color(warning_fg).child(tr!(
                "panels.lsp.conflict_warning",
                count = lsp.conflicting_files.len(),
                samples = samples
            )))
        })
        .when_some(header_note, |col, note| {
            col.child(div().text_color(muted_fg).child(note.summary))
        })
        .into_any_element()
}
