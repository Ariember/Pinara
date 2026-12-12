//! Top-bar three-intent async workflow pipeline (`Build`, `Flash & Run`, `Debug`),
//! task-identity stale-result protection, strict failure fuse (anti-stale-firmware guarantee),
//! and pluggable non-CMake build provider bridge (`W2-01` / Development Plan v0.2 §5.4).

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    Task, Window, div, px,
};
use pinara_core::{
    BuildActionKind, BuildArtifact, BuildFailureKind, BuildRunSummary, BuildStage, BuildStatus,
    PendingTrustWorkflowRequest, ProjectConfig, TaskId, ToolKind, WorkflowAbortReason,
    WorkflowIntent, WorkflowProviderKind, WorkflowRunId, WorkflowRunIdentity, WorkflowStage,
    WorkflowTargetKey, WorkspaceEpoch, WorkspaceId, strip_windows_verbatim_prefix, tr,
    verify_fresh_build_for_device,
};
use pinara_engine::{
    cmake::{
        BuildRunOutcome,
        esp_idf::{EspFlashManifest, EspIdf},
    },
    debug::DebugMode,
    persistence::{ArtifactStore, current_unix_ms},
    process::CancelToken,
};

use super::{PinaraWorkbench, SaveStart};
use crate::icons::PinaraIcon;
use crate::panels::build_output::ResultsTab;
use crate::ui;

#[cfg(test)]
mod tests;

/// Pluggable build driver interface for integrating non-CMake providers (`Keil .uvprojx`,
/// `CubeMX Makefile` from `B2-02..04`) into the top-bar `Build` / `Flash & Run` / `Debug`
/// workflow pipeline without duplicating save, fuse, probe, or serial-avoidance orchestration.
#[allow(dead_code)]
pub trait WorkflowBuildProviderDriver: Send + Sync {
    fn provider_kind(&self) -> WorkflowProviderKind;

    fn resolve_target_key(
        &self,
        workspace_root: &Path,
        project_config: &ProjectConfig,
    ) -> WorkflowTargetKey;

    fn preflight(
        &self,
        workspace_root: &Path,
        project_config: &ProjectConfig,
        target_key: &WorkflowTargetKey,
    ) -> Result<(), String>;

    #[allow(clippy::too_many_arguments)]
    fn run_build(
        &self,
        task_id: TaskId,
        workspace_id: WorkspaceId,
        workspace_epoch: WorkspaceEpoch,
        workspace_root: PathBuf,
        target_key: WorkflowTargetKey,
        parallel_jobs: usize,
        artifact_store: ArtifactStore,
        cancel: CancelToken,
    ) -> Pin<Box<dyn Future<Output = BuildRunOutcome> + Send>>;
}

/// Terminal outcome record of a top-bar workflow invocation (exposed for UI feedback and tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowOutcomeRecord {
    pub run_id: WorkflowRunId,
    pub intent: WorkflowIntent,
    pub target_key: WorkflowTargetKey,
    pub succeeded: bool,
    pub abort_reason: Option<WorkflowAbortReason>,
    pub verified_artifact_id: Option<String>,
}

pub struct ActiveWorkflowRun {
    pub identity: WorkflowRunIdentity,
    pub stage: WorkflowStage,
    pub cancel: CancelToken,
    pub bound_esp_sdk: Option<EspIdf>,
    pub bound_esp_build_dir: Option<PathBuf>,
    subtask_stops: Vec<Box<dyn FnOnce() + Send>>,
}

impl ActiveWorkflowRun {
    fn new(
        identity: WorkflowRunIdentity,
        stage: WorkflowStage,
        cancel: CancelToken,
        bound_esp_sdk: Option<EspIdf>,
        bound_esp_build_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            identity,
            stage,
            cancel,
            bound_esp_sdk,
            bound_esp_build_dir,
            subtask_stops: Vec::new(),
        }
    }

    pub(in crate::app) fn register_subtask_stop(&mut self, stop: impl FnOnce() + Send + 'static) {
        self.subtask_stops.push(Box::new(stop));
    }

    fn disarm_subtask_stops(&mut self) {
        self.subtask_stops.clear();
    }

    fn stop_all(&mut self) {
        self.cancel.cancel();
        for stop in self.subtask_stops.drain(..) {
            stop();
        }
    }
}

impl Drop for ActiveWorkflowRun {
    fn drop(&mut self) {
        for stop in self.subtask_stops.drain(..) {
            stop();
        }
    }
}

#[derive(Default)]
pub struct WorkflowPipelineState {
    next_run_id: u64,
    pub active_run: Option<ActiveWorkflowRun>,
    pub pending_save_run_id: Option<WorkflowRunId>,
    save_timeout_task: Option<Task<()>>,
    pub pending_trust_request: Option<PendingTrustWorkflowRequest>,
    pub last_outcome: Option<WorkflowOutcomeRecord>,
    external_drivers: HashMap<WorkflowProviderKind, Arc<dyn WorkflowBuildProviderDriver>>,
}

impl WorkflowPipelineState {
    pub fn new() -> Self {
        Self {
            next_run_id: 1,
            active_run: None,
            pending_save_run_id: None,
            save_timeout_task: None,
            pending_trust_request: None,
            last_outcome: None,
            external_drivers: HashMap::new(),
        }
    }

    fn alloc_run_id(&mut self) -> WorkflowRunId {
        let id = WorkflowRunId(self.next_run_id.max(1));
        self.next_run_id = id.0.saturating_add(1);
        id
    }

    pub fn cancel_active(&mut self) {
        self.pending_save_run_id = None;
        self.save_timeout_task = None;
        if let Some(mut run) = self.active_run.take() {
            run.stop_all();
        }
    }

    pub fn reset_for_workspace(&mut self) {
        self.cancel_active();
        self.pending_trust_request = None;
        self.last_outcome = None;
    }
}

impl Drop for WorkflowPipelineState {
    fn drop(&mut self) {
        self.cancel_active();
    }
}

impl PinaraWorkbench {
    /// Registers an external provider build driver (e.g. `KeilUvprojx` or `Makefile`) with the
    /// workbench workflow pipeline.
    #[allow(dead_code)]
    pub fn register_workflow_build_driver(&mut self, driver: Arc<dyn WorkflowBuildProviderDriver>) {
        self.workflow_state
            .external_drivers
            .insert(driver.provider_kind(), driver);
    }

    pub fn is_workflow_running(&self) -> bool {
        self.workflow_state.active_run.is_some()
    }

    pub fn active_workflow_stage(&self) -> Option<(WorkflowIntent, WorkflowStage)> {
        self.workflow_state
            .active_run
            .as_ref()
            .map(|r| (r.identity.intent, r.stage))
    }

    #[allow(dead_code)]
    pub fn last_workflow_outcome(&self) -> Option<&WorkflowOutcomeRecord> {
        self.workflow_state.last_outcome.as_ref()
    }

    #[allow(dead_code)]
    pub fn workflow_pending_trust_intent(&self) -> Option<WorkflowIntent> {
        self.workflow_state
            .pending_trust_request
            .as_ref()
            .map(|r| r.intent)
    }

    #[allow(dead_code)]
    pub fn workflow_pending_trust_request(&self) -> Option<&PendingTrustWorkflowRequest> {
        self.workflow_state.pending_trust_request.as_ref()
    }

    /// Invalidates any pending untrusted workflow or build action when target, preset, entry,
    /// or device profile changes so granting trust later never executes against a different target.
    pub(crate) fn invalidate_pending_trust_requests(&mut self) {
        self.workflow_state.pending_trust_request = None;
        self.build_panel.trust_gate_pending_action = None;
    }

    /// Computes the active provider-neutral `WorkflowTargetKey` for the current workspace.
    pub fn active_workflow_target_key(&self) -> WorkflowTargetKey {
        let cfg = &self.cmake_project.project_config;
        let provider = self
            .active_build_provider()
            .map(WorkflowProviderKind::from)
            .unwrap_or_else(|| WorkflowProviderKind::from_provider_id(&cfg.build.provider));
        if let Some(ws_root) = self.workspace_root_path()
            && let Some(driver) = self.workflow_state.external_drivers.get(&provider)
        {
            return driver.resolve_target_key(&strip_windows_verbatim_prefix(ws_root), cfg);
        }
        if self.cmake_project.ambiguous_entries {
            return WorkflowTargetKey {
                provider: WorkflowProviderKind::Custom("ambiguous".into()),
                project_file: None,
                configuration: None,
                target_name: None,
            };
        }
        if let Some(identity) = self.active_build_target_identity() {
            return WorkflowTargetKey::from_build_target_identity(&identity);
        }
        match provider {
            WorkflowProviderKind::Cmake => WorkflowTargetKey::cmake(
                self.cmake_project.selected_preset.clone(),
                self.cmake_project.selected_target.clone(),
            ),
            WorkflowProviderKind::EspIdf => WorkflowTargetKey::esp_idf(
                self.cmake_project.selected_preset.clone(),
                self.cmake_project.selected_target.clone(),
            ),
            WorkflowProviderKind::Makefile => {
                let project_file = self
                    .active_project_entry()
                    .map(|e| e.project_file.clone())
                    .or_else(|| cfg.build.project_file.as_deref().map(PathBuf::from))
                    .unwrap_or_else(|| PathBuf::from("Makefile"));
                let goal = self
                    .cmake_project
                    .active_makefile_goal()
                    .map(str::to_string)
                    .or_else(|| cfg.build.target.clone());
                WorkflowTargetKey::makefile(project_file, goal)
            }
            WorkflowProviderKind::KeilUvprojx => {
                let project_file = self
                    .active_project_entry()
                    .map(|e| e.project_file.clone())
                    .or_else(|| cfg.build.project_file.as_deref().map(PathBuf::from))
                    .or_else(|| cfg.build.configure_preset.as_deref().map(PathBuf::from))
                    .unwrap_or_else(|| PathBuf::from("project.uvprojx"));
                let target_name = self
                    .cmake_project
                    .active_keil_target()
                    .map(|t| t.target_name.clone())
                    .or_else(|| cfg.build.target.clone())
                    .unwrap_or_default();
                WorkflowTargetKey::keil_uvprojx(project_file, target_name)
            }
            WorkflowProviderKind::Custom(_) => WorkflowTargetKey {
                provider,
                project_file: cfg.build.project_file.as_deref().map(PathBuf::from),
                configuration: cfg.build.configure_preset.clone(),
                target_name: cfg.build.target.clone(),
            },
        }
    }

    fn preflight_active_provider_for_workflow(
        &self,
        intent: WorkflowIntent,
        target_key: &WorkflowTargetKey,
    ) -> Result<(), (WorkflowAbortReason, ResultsTab)> {
        let Some(ws_root) = self
            .workspace_root_path()
            .map(strip_windows_verbatim_prefix)
        else {
            return Err((
                WorkflowAbortReason::ConfigureOrBuildFailed {
                    failure_kind: None,
                    detail: tr!("workbench.build.build_open_project_first").to_string(),
                },
                ResultsTab::Output,
            ));
        };
        if let Some(driver) = self
            .workflow_state
            .external_drivers
            .get(&target_key.provider)
        {
            return driver
                .preflight(&ws_root, &self.cmake_project.project_config, target_key)
                .map_err(|detail| {
                    (
                        WorkflowAbortReason::ConfigureOrBuildFailed {
                            failure_kind: None,
                            detail,
                        },
                        ResultsTab::Output,
                    )
                });
        }
        if !self.cmake_project.ambiguous_entries
            && matches!(target_key.provider, WorkflowProviderKind::Custom(_))
        {
            return Err((
                WorkflowAbortReason::ConfigureOrBuildFailed {
                    failure_kind: None,
                    detail: pinara_core::tr!(
                        "core.project.err_build_provider_unsupported",
                        provider = target_key.provider.id()
                    ),
                },
                ResultsTab::Output,
            ));
        }
        if intent.continues_to_device()
            && !self.cmake_project.ambiguous_entries
            && !self.active_target_is_executable()
        {
            let focus_tab = if intent == WorkflowIntent::DebugMain {
                ResultsTab::Debug
            } else {
                ResultsTab::Flash
            };
            return Err((
                WorkflowAbortReason::DevicePreflightFailed {
                    detail: self.non_executable_target_error().to_string(),
                },
                focus_tab,
            ));
        }
        self.active_provider_build_preflight().map_err(|detail| {
            (
                WorkflowAbortReason::ConfigureOrBuildFailed {
                    failure_kind: None,
                    detail,
                },
                ResultsTab::Output,
            )
        })
    }

    /// Primary entrypoint for the three top-bar intent buttons (`W2-01` §5.4):
    /// - `WorkflowIntent::Build` (**「构建」**)
    /// - `WorkflowIntent::FlashAndRun` (**「烧录运行」**)
    /// - `WorkflowIntent::DebugMain` (**「调试」**)
    ///
    /// Enforces serial execution (`Save dirty workspace files -> On-demand Configure -> Build ->
    /// Fresh Snapshot Verification -> Probe/Serial Avoidance -> Flash or Debug`), fusing immediately
    /// on any error, timeout, cancellation, or mid-run workspace/target switch.
    pub fn trigger_workflow_intent(
        &mut self,
        intent: WorkflowIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_key = self.active_workflow_target_key();

        let Some(ws_id) = self.workspace.as_ref().map(|w| w.workspace_id) else {
            self.results_tab = Some(ResultsTab::Output);
            let reason = WorkflowAbortReason::WorkspaceClosedOrSwitched;
            let msg = tr!("workbench.build.build_open_project_first").to_string();
            let run_id = self.workflow_state.alloc_run_id();
            self.workflow_state.last_outcome = Some(WorkflowOutcomeRecord {
                run_id,
                intent,
                target_key,
                succeeded: false,
                abort_reason: Some(reason),
                verified_artifact_id: None,
            });
            self.report_warning(msg);
            cx.notify();
            return;
        };

        if self.is_workflow_running()
            || self.is_building()
            || self.cmake_project.configuring
            || self.flash_panel.is_running()
        {
            self.report_warning(tr!("workbench.workflow.status_workflow_busy").to_string());
            cx.notify();
            return;
        }

        if intent == WorkflowIntent::DebugMain && self.debug_panel.has_active_session() {
            self.open_results_tab(ResultsTab::Debug, cx);
            let msg = tr!("workbench.workflow.status_workflow_debug_already_active").to_string();
            let run_id = self.workflow_state.alloc_run_id();
            self.workflow_state.last_outcome = Some(WorkflowOutcomeRecord {
                run_id,
                intent,
                target_key,
                succeeded: false,
                abort_reason: Some(WorkflowAbortReason::DebugLaunchFailed {
                    detail: msg.clone(),
                }),
                verified_artifact_id: None,
            });
            self.report_warning(msg);
            cx.notify();
            return;
        }

        if !self.cmake_project.trust_state.is_trusted() {
            self.results_tab = Some(ResultsTab::Output);
            self.workflow_state.pending_trust_request = Some(PendingTrustWorkflowRequest {
                workspace_id: ws_id,
                workspace_epoch: self.workspace_epoch,
                target_key: target_key.clone(),
                intent,
            });
            self.build_panel.trust_gate_pending_action = Some(BuildActionKind::Build);
            let msg = tr!(
                "workbench.build.build_untrusted_blocked",
                action = intent.label()
            );
            self.build_panel.log_buffer.push_system(
                BuildStage::Preflight,
                tr!("workbench.build.log_trust_gate", msg = &msg),
                current_unix_ms(),
            );
            let run_id = self.workflow_state.alloc_run_id();
            self.workflow_state.last_outcome = Some(WorkflowOutcomeRecord {
                run_id,
                intent,
                target_key,
                succeeded: false,
                abort_reason: Some(WorkflowAbortReason::UntrustedWorkspace),
                verified_artifact_id: None,
            });
            self.status_notice = msg;
            cx.notify();
            return;
        }

        self.invalidate_pending_trust_requests();

        let run_id = self.workflow_state.alloc_run_id();
        let min_fresh_build_task_id = TaskId(self.next_task_id);
        let identity = WorkflowRunIdentity {
            run_id,
            intent,
            workspace_id: ws_id,
            workspace_epoch: self.workspace_epoch,
            target_key: target_key.clone(),
            min_fresh_build_task_id,
            dispatched_build_task_id: None,
            bound_input_version: None,
        };
        let (bound_esp_sdk, bound_esp_build_dir) =
            if target_key.provider == WorkflowProviderKind::EspIdf {
                let sdk = self.selected_esp_sdk().ok();
                let bld = sdk.as_ref().and_then(|s| {
                    self.workspace_root_path()
                        .map(|root| s.build_dir(&strip_windows_verbatim_prefix(root)))
                });
                (sdk, bld)
            } else {
                (None, None)
            };

        if let Err((abort_reason, focus_tab)) =
            self.preflight_active_provider_for_workflow(intent, &target_key)
        {
            self.results_tab = Some(focus_tab);
            let err_msg = abort_reason.message();
            self.build_panel.log_buffer.push_system(
                BuildStage::Preflight,
                tr!("workbench.build.log_error", msg = &err_msg),
                current_unix_ms(),
            );
            self.workflow_state.active_run = Some(ActiveWorkflowRun::new(
                identity,
                WorkflowStage::ConfiguringAndBuilding,
                CancelToken::new(),
                bound_esp_sdk,
                bound_esp_build_dir,
            ));
            self.abort_active_workflow(run_id, abort_reason, focus_tab, cx);
            return;
        }

        let cancel = CancelToken::new();
        self.workflow_state.active_run = Some(ActiveWorkflowRun::new(
            identity,
            WorkflowStage::SavingDocuments,
            cancel,
            bound_esp_sdk,
            bound_esp_build_dir,
        ));
        self.results_tab = Some(ResultsTab::Output);
        self.update_workflow_stage_notice(WorkflowStage::SavingDocuments, cx);
        self.start_workflow_save_phase(run_id, window, cx);
    }

    fn cleanup_workflow_save_wait(&mut self) {
        self.workflow_state.pending_save_run_id = None;
        self.workflow_state.save_timeout_task = None;
        self.build_panel.pending_save_doc_ids.clear();
        self.build_panel.pending_build_after_save = None;
        if !self.build_panel.running {
            self.build_panel.current_stage = BuildStage::Idle;
            self.build_panel.current_action = None;
        }
    }

    fn terminate_workflow_subtasks(
        &mut self,
        run_id: WorkflowRunId,
        mut run: ActiveWorkflowRun,
        cx: &mut Context<Self>,
    ) {
        if self.workflow_state.pending_save_run_id == Some(run_id)
            || run.stage == WorkflowStage::SavingDocuments
        {
            self.cleanup_workflow_save_wait();
        } else {
            self.workflow_state.pending_save_run_id = None;
            self.workflow_state.save_timeout_task = None;
        }
        run.stop_all();
        if self.is_building()
            && (run.identity.dispatched_build_task_id == self.build_panel.current_task_id
                || run.stage == WorkflowStage::ConfiguringAndBuilding)
        {
            self.cancel_build(cx);
        }
        if self.flash_panel.workflow_run_id == Some(run_id) && self.flash_panel.is_running() {
            self.flash_panel.cancel();
        }
        if self
            .debug_panel
            .workflow_launch
            .as_ref()
            .is_some_and(|(id, _)| *id == run_id)
        {
            self.debug_panel.workflow_launch = None;
            self.debug_panel.stop_default();
        }
        self.stop_esp_workflow_debug_launch(run_id);
    }

    /// Cancels any active top-bar workflow run and stops its underlying build/flash/debug subtask.
    pub fn cancel_workflow_intent(&mut self, cx: &mut Context<Self>) {
        let Some(run) = self.workflow_state.active_run.take() else {
            self.workflow_state.pending_save_run_id = None;
            self.workflow_state.save_timeout_task = None;
            if self.is_building() {
                self.cancel_build(cx);
            } else if self.flash_panel.is_running() {
                self.flash_panel.cancel();
            }
            self.drain_deferred_cubemx_regeneration_headless(cx);
            return;
        };
        let run_id = run.identity.run_id;
        let intent = run.identity.intent;
        let target_key = run.identity.target_key.clone();
        self.terminate_workflow_subtasks(run_id, run, cx);

        let reason = WorkflowAbortReason::CancelledByUser;
        let msg = reason.message();
        self.workflow_state.last_outcome = Some(WorkflowOutcomeRecord {
            run_id,
            intent,
            target_key,
            succeeded: false,
            abort_reason: Some(reason),
            verified_artifact_id: None,
        });
        self.report_info(msg.clone());
        self.push_log(tr!("workbench.workflow.log_workflow_event", msg = &msg));
        self.drain_deferred_cubemx_regeneration_headless(cx);
        cx.notify();
    }

    /// Resumes a workflow intent that was gated on workspace trust iff the active workspace,
    /// epoch, and target identity still match what the user selected when requesting the action.
    pub(crate) fn maybe_resume_pending_trust_workflow(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(request) = self.workflow_state.pending_trust_request.take() else {
            return false;
        };
        self.build_panel.trust_gate_pending_action = None;
        let live_ws_id = self.workspace.as_ref().map(|w| w.workspace_id);
        let live_target = self.active_workflow_target_key();
        if !request.matches_live_context(live_ws_id, self.workspace_epoch, &live_target) {
            return false;
        }
        self.trigger_workflow_intent(request.intent, window, cx);
        true
    }

    fn update_workflow_stage_notice(&mut self, stage: WorkflowStage, cx: &mut Context<Self>) {
        if let Some(active) = self.workflow_state.active_run.as_mut() {
            active.stage = stage;
            self.status_notice = tr!(
                "workbench.workflow.status_workflow_stage",
                intent = active.identity.intent.label(),
                stage = stage.label()
            );
            cx.notify();
        }
    }

    fn abort_active_workflow(
        &mut self,
        run_id: WorkflowRunId,
        reason: WorkflowAbortReason,
        focus_tab: ResultsTab,
        cx: &mut Context<Self>,
    ) {
        if !self
            .workflow_state
            .active_run
            .as_ref()
            .is_some_and(|r| r.identity.run_id == run_id)
        {
            return;
        }
        let Some(taken) = self.workflow_state.active_run.take() else {
            return;
        };
        let intent = taken.identity.intent;
        let target_key = taken.identity.target_key.clone();
        let min_task = taken.identity.min_fresh_build_task_id;
        self.terminate_workflow_subtasks(run_id, taken, cx);

        let msg = reason.message();
        match &reason {
            WorkflowAbortReason::BuildCancelled | WorkflowAbortReason::CancelledByUser => self
                .notices
                .push(crate::ui::BannerTone::Info, msg.clone(), None),
            WorkflowAbortReason::FlashFailed { .. } if self.flash_panel.warning.is_some() => {}
            WorkflowAbortReason::ConfigureOrBuildFailed { .. }
            | WorkflowAbortReason::BuildTimedOut
                if self
                    .build_panel
                    .last_run
                    .as_ref()
                    .is_some_and(|r| r.task_id.0 >= min_task.0 && !r.status.is_success()) => {}
            _ => self.notices.error(msg.clone()),
        }
        self.workflow_state.last_outcome = Some(WorkflowOutcomeRecord {
            run_id,
            intent,
            target_key,
            succeeded: false,
            abort_reason: Some(reason),
            verified_artifact_id: None,
        });
        self.results_tab = Some(focus_tab);
        self.status_notice = msg.clone();
        self.push_log(tr!("workbench.workflow.log_workflow_event", msg = &msg));
        self.drain_deferred_cubemx_regeneration_headless(cx);
        cx.notify();
    }

    fn complete_active_workflow(
        &mut self,
        run_id: WorkflowRunId,
        verified_artifact_id: Option<String>,
        done_notice: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self
            .workflow_state
            .active_run
            .as_ref()
            .is_some_and(|r| r.identity.run_id == run_id)
        {
            return;
        }
        let Some(mut completed) = self.workflow_state.active_run.take() else {
            return;
        };
        // Disarm subtask stops so an interactive DebugMain session halted at `main` stays live!
        completed.disarm_subtask_stops();
        let intent = completed.identity.intent;
        let target_key = completed.identity.target_key.clone();
        self.workflow_state.pending_save_run_id = None;
        self.workflow_state.save_timeout_task = None;
        self.workflow_state.last_outcome = Some(WorkflowOutcomeRecord {
            run_id,
            intent,
            target_key,
            succeeded: true,
            abort_reason: None,
            verified_artifact_id,
        });
        if let Some(msg) = done_notice {
            self.status_notice = msg.clone();
            self.push_log(tr!("workbench.workflow.log_workflow_event", msg = &msg));
        }
        self.drain_deferred_cubemx_regeneration_headless(cx);
        cx.notify();
    }

    /// Stage 1: Always saves dirty workspace tabs before building (`W2-01` §5.4.1).
    /// Immediately fuse-aborts if any tab save is blocked, requires an interactive prompt
    /// (e.g. mixed line endings, lossy encoding, external save conflict), or fails on disk.
    fn start_workflow_save_phase(
        &mut self,
        run_id: WorkflowRunId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(is_match) = self
            .workflow_state
            .active_run
            .as_ref()
            .map(|r| r.identity.run_id == run_id && !r.cancel.is_cancelled())
        else {
            return;
        };
        if !is_match {
            return;
        }

        let live_ws_id = self.workspace.as_ref().map(|w| w.workspace_id);
        let live_target = self.active_workflow_target_key();
        if let Some(err) = self.workflow_state.active_run.as_ref().and_then(|r| {
            r.identity
                .matches_live_context(live_ws_id, self.workspace_epoch, &live_target)
                .err()
        }) {
            self.abort_active_workflow(run_id, err, ResultsTab::Output, cx);
            return;
        }

        let required: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|(&id, tab)| {
                (!tab.meta.is_untitled
                    && self.is_path_in_workspace(&tab.meta.path)
                    && (tab.meta.is_dirty()
                        || tab.is_saving
                        || tab.editor.is_composing(cx)
                        || self.format_tasks.contains_key(&id)))
                .then_some(id)
            })
            .collect();

        if required.is_empty() {
            self.workflow_state.pending_save_run_id = None;
            self.workflow_state.save_timeout_task = None;
            self.dispatch_workflow_build_phase(run_id, window, cx);
            return;
        }

        let arm_deadline = self.workflow_state.pending_save_run_id != Some(run_id)
            || self.workflow_state.save_timeout_task.is_none();
        self.workflow_state.pending_save_run_id = Some(run_id);
        if arm_deadline {
            let save_timeout = self.workflow_save_timeout;
            let ws_epoch = self.workspace_epoch;
            self.workflow_state.save_timeout_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(save_timeout).await;
                let _ = this.update(cx, |this, cx| {
                    if this.workspace_epoch != ws_epoch
                        || this.workflow_state.pending_save_run_id != Some(run_id)
                    {
                        return;
                    }
                    this.on_workflow_save_timed_out(run_id, save_timeout, cx);
                });
            }));
        }
        self.build_panel.pending_save_doc_ids = required.iter().copied().collect();
        self.build_panel.pending_build_after_save = Some(BuildActionKind::Build);
        self.build_panel.current_stage = BuildStage::SavingUnsaved;
        self.build_panel.current_action = Some(BuildActionKind::Build);
        let msg = tr!(
            "workbench.build.build_waiting_unsaved",
            count = required.len()
        );
        self.build_panel.log_buffer.push_system(
            BuildStage::SavingUnsaved,
            msg.clone(),
            current_unix_ms(),
        );
        self.status_notice = msg;
        cx.notify();

        for id in required {
            if self.format_tasks.contains_key(&id) && !self.tabs[&id].editor.is_composing(cx) {
                continue;
            }
            if matches!(
                self.save_document_with_options(id, false, false, window, cx),
                SaveStart::Blocked | SaveStart::Prompted
            ) {
                self.on_document_save_settled_for_build(id, true, window, cx);
                return;
            }
        }
    }

    fn on_workflow_save_timed_out(
        &mut self,
        run_id: WorkflowRunId,
        timeout_dur: std::time::Duration,
        cx: &mut Context<Self>,
    ) {
        if !self
            .workflow_state
            .active_run
            .as_ref()
            .is_some_and(|r| r.identity.run_id == run_id)
        {
            return;
        }
        let secs = format!("{:.1}", timeout_dur.as_secs_f64());
        let detail = tr!(
            "workbench.workflow.err_save_phase_timed_out",
            seconds = secs
        );
        let now = current_unix_ms();
        self.build_panel.log_buffer.push_system(
            BuildStage::SavingUnsaved,
            tr!("workbench.build.log_error", msg = &detail),
            now,
        );
        let (preset_name, target_label_for_fail, build_dir) = self.active_build_banner_labels();
        let ws_id = self
            .workspace
            .as_ref()
            .map(|w| w.workspace_id)
            .unwrap_or(WorkspaceId(0));
        let task_id = TaskId(self.next_task_id);
        self.next_task_id += 1;
        self.build_panel.last_run = Some(BuildRunSummary {
            task_id,
            workspace_id: ws_id,
            workspace_epoch: self.workspace_epoch,
            action: BuildActionKind::Build,
            target_identity: self.active_build_target_identity(),
            preset_name,
            target_name: Some(target_label_for_fail).filter(|s| !s.is_empty()),
            build_dir,
            parallel_jobs: self.build_panel.parallel_jobs,
            configured_this_run: false,
            status: BuildStatus::Failed {
                kind: BuildFailureKind::UnsavedSaveFailed,
                headline: detail.clone(),
            },
            started_at_ms: now,
            finished_at_ms: now,
            duration_ms: timeout_dur.as_millis() as u64,
            command_line_display: String::new(),
            exit_code: None,
            verified_elf: None,
            artifact: None,
            source_modified_during_build: false,
            stdout_truncated: false,
            stderr_truncated: false,
            job_cleanup_error: None,
        });
        self.cleanup_workflow_save_wait();
        self.abort_active_workflow(
            run_id,
            WorkflowAbortReason::SaveBlockedOrFailed { detail },
            ResultsTab::Output,
            cx,
        );
    }

    pub(crate) fn on_workflow_save_failed(&mut self, headline: String, cx: &mut Context<Self>) {
        let Some(run_id) = self.workflow_state.pending_save_run_id else {
            return;
        };
        self.cleanup_workflow_save_wait();
        if !self
            .workflow_state
            .active_run
            .as_ref()
            .is_some_and(|r| r.identity.run_id == run_id)
        {
            return;
        }
        self.abort_active_workflow(
            run_id,
            WorkflowAbortReason::SaveBlockedOrFailed { detail: headline },
            ResultsTab::Output,
            cx,
        );
    }

    pub(crate) fn on_workflow_saves_settled(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(run_id) = self.workflow_state.pending_save_run_id else {
            return false;
        };
        if !self
            .workflow_state
            .active_run
            .as_ref()
            .is_some_and(|r| r.identity.run_id == run_id)
        {
            self.workflow_state.pending_save_run_id = None;
            return false;
        }
        // Re-check in case another tab became dirty while earlier saves ran
        self.start_workflow_save_phase(run_id, window, cx);
        true
    }

    /// Binds an initially unselected (`None`) target key when this workflow's own on-demand
    /// CMake Configure / File API step auto-discovers the default executable target.
    pub(crate) fn on_workflow_build_target_auto_resolved(
        &mut self,
        was_unselected: bool,
        resolved_target: Option<&str>,
    ) {
        let current_task_id = self.build_panel.current_task_id;
        if !was_unselected || current_task_id.is_none() {
            return;
        }
        if let Some(active) = self.workflow_state.active_run.as_mut()
            && active.identity.dispatched_build_task_id == current_task_id
            && active.identity.target_key.target_name.is_none()
        {
            active.identity.target_key.target_name = resolved_target.map(str::to_string);
        }
    }

    pub(crate) fn on_workflow_target_switched_mid_run(&mut self, cx: &mut Context<Self>) {
        if let Some(run_id) = self
            .workflow_state
            .active_run
            .as_ref()
            .map(|r| r.identity.run_id)
        {
            self.abort_active_workflow(
                run_id,
                WorkflowAbortReason::TargetChangedMidRun,
                ResultsTab::Output,
                cx,
            );
        }
    }

    pub(crate) fn on_workflow_build_cancelled_from_panel(&mut self, cx: &mut Context<Self>) {
        if let Some(run_id) = self
            .workflow_state
            .active_run
            .as_ref()
            .map(|r| r.identity.run_id)
        {
            self.abort_active_workflow(
                run_id,
                WorkflowAbortReason::BuildCancelled,
                ResultsTab::Output,
                cx,
            );
        }
    }

    fn dispatch_workflow_build_phase(
        &mut self,
        run_id: WorkflowRunId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let live_ws_id = self.workspace.as_ref().map(|w| w.workspace_id);
        let live_target = self.active_workflow_target_key();
        let Some((intent, check_res)) = self.workflow_state.active_run.as_ref().map(|r| {
            let res = if r.identity.run_id != run_id || r.cancel.is_cancelled() {
                Err(WorkflowAbortReason::CancelledByUser)
            } else {
                r.identity
                    .matches_live_context(live_ws_id, self.workspace_epoch, &live_target)
            };
            (r.identity.intent, res)
        }) else {
            return;
        };
        if let Err(reason) = check_res {
            self.abort_active_workflow(run_id, reason, ResultsTab::Output, cx);
            return;
        }

        if let Err((abort_reason, focus_tab)) =
            self.preflight_active_provider_for_workflow(intent, &live_target)
        {
            self.abort_active_workflow(run_id, abort_reason, focus_tab, cx);
            return;
        }

        self.workflow_state.pending_save_run_id = None;
        self.workflow_state.save_timeout_task = None;
        self.update_workflow_stage_notice(WorkflowStage::ConfiguringAndBuilding, cx);

        let bound_input_ver = self.current_workspace_input_version();
        if let Some(active) = self
            .workflow_state
            .active_run
            .as_mut()
            .filter(|r| r.identity.run_id == run_id)
        {
            active.identity.bound_input_version = Some(bound_input_ver);
        }

        if let Some(driver) = self
            .workflow_state
            .external_drivers
            .get(&live_target.provider)
            .cloned()
        {
            self.execute_external_driver_build_for_workflow(run_id, driver, window, cx);
            return;
        }

        // Unified production build pipeline across CMake, ESP-IDF, Keil `.uvprojx`, and `Makefile`:
        // Record the exact `TaskId` that `execute_build_pipeline_for_workflow` is about to allocate!
        let expected_build_task_id = TaskId(self.next_task_id);
        if let Some(active) = self
            .workflow_state
            .active_run
            .as_mut()
            .filter(|r| r.identity.run_id == run_id)
        {
            active.identity.dispatched_build_task_id = Some(expected_build_task_id);
        }

        self.execute_build_pipeline_for_workflow(BuildActionKind::Build, Some(run_id), window, cx);

        // Verify `execute_build_pipeline_for_workflow` actually started that exact task
        if self.build_panel.current_task_id != Some(expected_build_task_id) {
            self.abort_active_workflow(
                run_id,
                WorkflowAbortReason::ConfigureOrBuildFailed {
                    failure_kind: None,
                    detail: self.status_notice.clone(),
                },
                ResultsTab::Output,
                cx,
            );
        }
    }

    fn execute_external_driver_build_for_workflow(
        &mut self,
        run_id: WorkflowRunId,
        driver: Arc<dyn WorkflowBuildProviderDriver>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((ws_id, source_dir)) = self
            .workspace
            .as_ref()
            .map(|w| (w.workspace_id, strip_windows_verbatim_prefix(&w.root_path)))
        else {
            self.abort_active_workflow(
                run_id,
                WorkflowAbortReason::WorkspaceClosedOrSwitched,
                ResultsTab::Output,
                cx,
            );
            return;
        };

        let task_id = TaskId(self.next_task_id);
        self.next_task_id += 1;
        let ws_epoch = self.workspace_epoch;
        let target_key = self.active_workflow_target_key();
        if let Some(active) = self
            .workflow_state
            .active_run
            .as_mut()
            .filter(|r| r.identity.run_id == run_id)
        {
            active.identity.dispatched_build_task_id = Some(task_id);
        }

        self.build_panel.build_epoch = self.build_panel.build_epoch.saturating_add(1);
        let build_epoch = self.build_panel.build_epoch;
        let cancel = CancelToken::new();
        self.build_panel.active_cancel = Some(cancel.clone());
        self.success_notice = None;
        self.build_panel.running = true;
        self.build_panel.started_at_ms = current_unix_ms();
        let initial_input_version = self.current_workspace_input_version();
        self.build_panel.current_stage = BuildStage::Build;
        self.build_panel.current_action = Some(BuildActionKind::Build);
        self.build_panel.current_task_id = Some(task_id);
        let (_, _, active_build_dir) = self.active_build_banner_labels();
        self.build_panel.source_modified_during_build = false;
        if let Some(watcher) = &self.file_watcher {
            watcher.set_active_build_dir(Some(active_build_dir));
            watcher.set_build_in_progress(true);
        }

        let parallel_jobs = self.build_panel.parallel_jobs;
        let store = self.artifact_store.clone();
        let fut = driver.run_build(
            task_id,
            ws_id,
            ws_epoch,
            source_dir,
            target_key,
            parallel_jobs,
            store,
            cancel,
        );
        let job = self.runtime.handle().spawn(fut);
        self.build_panel.build_task = cx.spawn_in(window, async move |this, window| {
            let Ok(mut outcome) = job.await else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                if this.workspace_epoch != ws_epoch || this.build_panel.build_epoch != build_epoch {
                    return;
                }
                if let Some(watcher) = &this.file_watcher {
                    watcher.set_build_in_progress(false);
                }
                outcome.summary.source_modified_during_build |=
                    this.build_panel.source_modified_during_build
                        || initial_input_version != this.current_workspace_input_version();
                if let Some(artifact) = outcome.summary.artifact.as_mut()
                    && outcome.summary.source_modified_during_build
                {
                    artifact.source_state.modified_during_build = true;
                }
                this.build_panel.running = false;
                this.build_panel.active_cancel = None;
                this.build_panel.current_task_id = None;
                this.build_panel.current_stage = BuildStage::Completed;
                if outcome.summary.status.is_success() {
                    this.build_panel.last_successful_build = Some(outcome.summary.clone());
                    this.build_panel.artifact_pin = outcome
                        .summary
                        .artifact
                        .as_ref()
                        .map(|a| this.artifact_store.pin(&a.elf_sha256));
                }
                let summary = outcome.summary;
                let finished_task_id = summary.task_id;
                this.apply_build_diagnostics(outcome.diagnostics, cx);
                this.record_build_result(summary, cx);
                this.on_workflow_build_finished(Some(run_id), finished_task_id, window, cx);
                this.drain_deferred_cubemx_regeneration(window, cx);
                cx.notify();
            });
        });
    }

    /// Stage 4: Invoked immediately when a build finishes (or is cancelled) to verify freshness
    /// and either complete (`Build`) or gate transition into `FlashAndRun` / `DebugMain`.
    pub(crate) fn on_workflow_build_finished(
        &mut self,
        workflow_run_id: Option<WorkflowRunId>,
        finished_task_id: TaskId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(expected_run_id) = workflow_run_id else {
            return;
        };
        let Some((run_id, identity, is_cancelled)) = self
            .workflow_state
            .active_run
            .as_ref()
            .filter(|r| {
                r.identity.run_id == expected_run_id
                    && r.identity.dispatched_build_task_id == Some(finished_task_id)
            })
            .map(|r| {
                (
                    r.identity.run_id,
                    r.identity.clone(),
                    r.cancel.is_cancelled(),
                )
            })
        else {
            return;
        };

        if is_cancelled {
            self.abort_active_workflow(
                run_id,
                WorkflowAbortReason::CancelledByUser,
                ResultsTab::Output,
                cx,
            );
            return;
        }

        self.update_workflow_stage_notice(WorkflowStage::VerifyingArtifact, cx);

        let live_ws_id = self.workspace.as_ref().map(|w| w.workspace_id);
        let live_target = self.active_workflow_target_key();
        let is_esp = live_target.provider == WorkflowProviderKind::EspIdf;
        let has_external_driver = self
            .workflow_state
            .external_drivers
            .contains_key(&live_target.provider);
        if identity.intent.continues_to_device()
            && !is_esp
            && !has_external_driver
            && !self.active_target_is_executable()
        {
            let focus_tab = if identity.intent == WorkflowIntent::DebugMain {
                ResultsTab::Debug
            } else {
                ResultsTab::Flash
            };
            self.abort_active_workflow(
                run_id,
                WorkflowAbortReason::DevicePreflightFailed {
                    detail: self.non_executable_target_error().to_string(),
                },
                focus_tab,
                cx,
            );
            return;
        }
        if let Err(reason) = identity.verify_input_version(self.current_workspace_input_version()) {
            self.abort_active_workflow(run_id, reason, ResultsTab::Output, cx);
            return;
        }
        let require_artifact_snapshot = identity.intent.continues_to_device();

        let verified = verify_fresh_build_for_device(
            &identity,
            live_ws_id,
            self.workspace_epoch,
            &live_target,
            self.build_panel.last_run.as_ref(),
            require_artifact_snapshot,
        )
        .map(|opt| opt.cloned());

        match verified {
            Err(reason) => {
                let has_diagnostics = !self.build_panel.diagnostics.collection.items.is_empty();
                let focus_tab = match &reason {
                    WorkflowAbortReason::MissingDebugInfo => ResultsTab::Debug,
                    WorkflowAbortReason::ConfigureOrBuildFailed { .. } if has_diagnostics => {
                        ResultsTab::Problems
                    }
                    _ => ResultsTab::Output,
                };
                self.abort_active_workflow(run_id, reason, focus_tab, cx);
            }
            Ok(maybe_artifact) => {
                if identity.intent == WorkflowIntent::Build {
                    let art_id = maybe_artifact
                        .as_ref()
                        .map(|a| a.artifact_id.clone())
                        .or_else(|| {
                            self.build_panel
                                .last_run
                                .as_ref()
                                .and_then(|r| r.artifact.as_ref())
                                .map(|a| a.artifact_id.clone())
                        });
                    self.complete_active_workflow(run_id, art_id, None, cx);
                    return;
                }

                self.continue_workflow_to_device(run_id, maybe_artifact, window, cx);
            }
        }
    }

    fn continue_workflow_to_device(
        &mut self,
        run_id: WorkflowRunId,
        verified_artifact: Option<BuildArtifact>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((
            intent,
            target_key,
            bound_input_version,
            wf_cancel,
            bound_esp_sdk,
            bound_esp_build_dir,
        )) = self
            .workflow_state
            .active_run
            .as_ref()
            .filter(|r| r.identity.run_id == run_id)
            .map(|r| {
                (
                    r.identity.intent,
                    r.identity.target_key.clone(),
                    r.identity.bound_input_version,
                    r.cancel.clone(),
                    r.bound_esp_sdk.clone(),
                    r.bound_esp_build_dir.clone(),
                )
            })
        else {
            return;
        };

        if let Some(expected_ver) = bound_input_version
            && expected_ver != self.current_workspace_input_version()
        {
            self.abort_active_workflow(
                run_id,
                WorkflowAbortReason::SourceModifiedDuringBuild,
                ResultsTab::Output,
                cx,
            );
            return;
        }

        // Branch A: ESP-IDF provider (bound to the exact SDK, build_dir, and verified artifact!)
        if target_key.provider == WorkflowProviderKind::EspIdf {
            let Some(artifact) = verified_artifact else {
                self.abort_active_workflow(
                    run_id,
                    WorkflowAbortReason::StaleOrMissingArtifact {
                        detail: tr!("devices.flash.err_build_current_target").to_string(),
                    },
                    ResultsTab::Output,
                    cx,
                );
                return;
            };
            let (Some(sdk), Some(build_dir)) = (bound_esp_sdk, bound_esp_build_dir) else {
                self.abort_active_workflow(
                    run_id,
                    WorkflowAbortReason::DevicePreflightFailed {
                        detail: tr!("workbench.build.esp_env_missing").to_string(),
                    },
                    ResultsTab::Output,
                    cx,
                );
                return;
            };
            if self.selected_esp_sdk().ok().as_ref() != Some(&sdk) {
                self.abort_active_workflow(
                    run_id,
                    WorkflowAbortReason::TargetChangedMidRun,
                    ResultsTab::Output,
                    cx,
                );
                return;
            }

            match intent {
                WorkflowIntent::FlashAndRun => {
                    self.results_tab = Some(ResultsTab::Flash);
                    let snapshot_root = self.artifact_store.root_dir().to_path_buf();
                    let ws_epoch = self.workspace_epoch;
                    let cancel_for_capture = wf_cancel.clone();
                    let capture_job = self.runtime.handle().spawn(async move {
                        tokio::select! {
                            _ = cancel_for_capture.cancelled() => None,
                            res = EspFlashManifest::capture(sdk, build_dir, &artifact, &snapshot_root) => Some(res),
                        }
                    });
                    cx.spawn(async move |this, cx| {
                        let outcome = match capture_job.await {
                            Ok(Some(res)) => res,
                            Ok(None) => return,
                            Err(err) => Err(err.to_string()),
                        };
                        let _ = this.update(cx, |this, cx| {
                            if this.workspace_epoch != ws_epoch {
                                this.abort_active_workflow(
                                    run_id,
                                    WorkflowAbortReason::WorkspaceClosedOrSwitched,
                                    ResultsTab::Flash,
                                    cx,
                                );
                                return;
                            }
                            let live_ws_id = this.workspace.as_ref().map(|w| w.workspace_id);
                            let live_target = this.active_workflow_target_key();
                            let live_ver = this.current_workspace_input_version();
                            let Some(check_res) = this
                                .workflow_state
                                .active_run
                                .as_ref()
                                .filter(|r| r.identity.run_id == run_id)
                                .map(|r| {
                                    if r.cancel.is_cancelled() {
                                        Err(WorkflowAbortReason::CancelledByUser)
                                    } else {
                                        r.identity
                                            .matches_live_context(
                                                live_ws_id,
                                                this.workspace_epoch,
                                                &live_target,
                                            )
                                            .and_then(|()| {
                                                r.identity.verify_input_version(live_ver)
                                            })
                                    }
                                })
                            else {
                                return;
                            };
                            if let Err(reason) = check_res {
                                this.abort_active_workflow(run_id, reason, ResultsTab::Flash, cx);
                                return;
                            }

                            match outcome {
                                Ok(manifest) => {
                                    this.update_workflow_stage_notice(WorkflowStage::Flashing, cx);
                                    let flash_cancel = CancelToken::new();
                                    if let Some(active) = this
                                        .workflow_state
                                        .active_run
                                        .as_mut()
                                        .filter(|r| r.identity.run_id == run_id)
                                    {
                                        let c = flash_cancel.clone();
                                        active.register_subtask_stop(move || c.cancel());
                                    }
                                    if let Err(reason) = this
                                        .start_esp_flash_with_manifest_for_workflow(
                                            run_id,
                                            manifest,
                                            bound_input_version,
                                            flash_cancel,
                                            cx,
                                        )
                                    {
                                        this.abort_active_workflow(
                                            run_id,
                                            reason,
                                            ResultsTab::Flash,
                                            cx,
                                        );
                                    }
                                }
                                Err(detail) => {
                                    this.abort_active_workflow(
                                        run_id,
                                        WorkflowAbortReason::StaleOrMissingArtifact {
                                            detail: tr!(
                                                "workbench.workflow.err_esp_flash_manifest_invalid",
                                                detail = detail
                                            ),
                                        },
                                        ResultsTab::Flash,
                                        cx,
                                    );
                                }
                            }
                        });
                    })
                    .detach();
                }
                WorkflowIntent::DebugMain => {
                    self.results_tab = Some(ResultsTab::Debug);
                    self.update_workflow_stage_notice(WorkflowStage::LaunchingDebug, cx);
                    if let Err(err) = self.start_esp_gdb_for_workflow(
                        run_id,
                        sdk,
                        build_dir,
                        artifact.artifact_id,
                        window,
                        cx,
                    ) {
                        self.abort_active_workflow(
                            run_id,
                            WorkflowAbortReason::DevicePreflightFailed { detail: err },
                            ResultsTab::Debug,
                            cx,
                        );
                    }
                }
                WorkflowIntent::Build => {}
            }
            return;
        }

        // Branch B: STM32 / OpenOCD (+ Arm GDB MI3 for DebugMain)
        let Some(artifact) = verified_artifact else {
            self.abort_active_workflow(
                run_id,
                WorkflowAbortReason::StaleOrMissingArtifact {
                    detail: tr!("devices.flash.err_build_current_target").to_string(),
                },
                ResultsTab::Output,
                cx,
            );
            return;
        };

        let target_tab = if intent == WorkflowIntent::DebugMain {
            ResultsTab::Debug
        } else {
            ResultsTab::Flash
        };

        if let Err(reason) = self.flash_project_preflight() {
            self.abort_active_workflow(
                run_id,
                WorkflowAbortReason::DevicePreflightFailed {
                    detail: reason.to_string(),
                },
                target_tab,
                cx,
            );
            return;
        }

        if intent == WorkflowIntent::DebugMain {
            if self.ready_tool_path(ToolKind::ArmGdb).is_none() {
                self.abort_active_workflow(
                    run_id,
                    WorkflowAbortReason::DevicePreflightFailed {
                        detail: tr!("devices.debug.err_detect_arm_gdb").to_string(),
                    },
                    ResultsTab::Debug,
                    cx,
                );
                return;
            }
            if self
                .cmake_project
                .project_config
                .debug
                .as_ref()
                .is_some_and(|cfg| cfg.backend != "gdb-mi")
            {
                self.abort_active_workflow(
                    run_id,
                    WorkflowAbortReason::DevicePreflightFailed {
                        detail: tr!("devices.debug.err_select_gdb_mi").to_string(),
                    },
                    ResultsTab::Debug,
                    cx,
                );
                return;
            }
        }

        // Always obtain a fresh pure-USB probe inventory before every device dispatch, sharing
        // one coalesced enumeration with the Flash panel (`W2-01` / Item 4).
        self.update_workflow_stage_notice(WorkflowStage::RefreshingProbes, cx);
        let ws_epoch = self.workspace_epoch;
        let probe_rx = self.refresh_probes_shared(cx);
        let wait_job = self.runtime.handle().spawn(async move {
            tokio::select! {
                _ = wf_cancel.cancelled() => None,
                res = probe_rx => Some(res.unwrap_or_else(|e| Err(e.to_string()))),
            }
        });
        cx.spawn_in(window, async move |this, window| {
            let Some(outcome) = wait_job.await.ok().flatten() else {
                return;
            };
            let _ = this.update_in(window, |this, window, cx| {
                if this.workspace_epoch != ws_epoch {
                    this.abort_active_workflow(
                        run_id,
                        WorkflowAbortReason::WorkspaceClosedOrSwitched,
                        target_tab,
                        cx,
                    );
                    return;
                }
                match outcome {
                    Ok(()) => {
                        this.dispatch_verified_stm32_device_step(run_id, artifact, window, cx);
                    }
                    Err(err) => {
                        this.abort_active_workflow(
                            run_id,
                            WorkflowAbortReason::DevicePreflightFailed { detail: err },
                            target_tab,
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    pub(in crate::app) fn dispatch_verified_stm32_device_step(
        &mut self,
        run_id: WorkflowRunId,
        artifact: BuildArtifact,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let live_ws_id = self.workspace.as_ref().map(|w| w.workspace_id);
        let live_target = self.active_workflow_target_key();
        let live_input_ver = self.current_workspace_input_version();
        let Some((intent, bound_input_ver, check_res)) = self
            .workflow_state
            .active_run
            .as_ref()
            .filter(|r| r.identity.run_id == run_id)
            .map(|r| {
                let res = if r.cancel.is_cancelled() {
                    Err(WorkflowAbortReason::CancelledByUser)
                } else {
                    r.identity
                        .matches_live_context(live_ws_id, self.workspace_epoch, &live_target)
                        .and_then(|()| r.identity.verify_input_version(live_input_ver))
                };
                (r.identity.intent, r.identity.bound_input_version, res)
            })
        else {
            return;
        };

        let target_tab = if intent == WorkflowIntent::DebugMain {
            ResultsTab::Debug
        } else {
            ResultsTab::Flash
        };

        if let Err(reason) = check_res {
            self.abort_active_workflow(run_id, reason, target_tab, cx);
            return;
        }

        if matches!(
            self.workspace_probe_resolution(),
            Ok(pinara_engine::flash::ProbeResolution::NeedsUserChoice(_))
        ) {
            self.ensure_probe_or_prompt(
                super::flash::probes::PendingProbeAction::Workflow(run_id, Box::new(artifact)),
                cx,
            );
            return;
        }
        // An unconfigured project may be launched from the toolbar without
        // ever opening Flash. Resolve the selected probe before preflight.
        if self.flash_profile_id().is_none() && self.active_target_chip().is_none() {
            self.try_hotplug_check(cx);
        }
        if let Some(cancel) = self.flash_panel.probe_check.cancel.clone()
            && let Some(task) = self.flash_panel.probe_check.task.take()
        {
            if let Some(run) = self.workflow_state.active_run.as_mut() {
                run.register_subtask_stop(move || cancel.cancel());
            }
            cx.spawn_in(window, async move |this, window| {
                task.await;
                let _ = this.update_in(window, |this, window, cx| {
                    if this.active_target_chip().is_none() {
                        let detail =
                            this.flash_panel.warning.clone().unwrap_or_else(|| {
                                tr!("devices.flash.err_select_profile").to_owned()
                            });
                        this.abort_active_workflow(
                            run_id,
                            WorkflowAbortReason::DevicePreflightFailed { detail },
                            target_tab,
                            cx,
                        );
                        return;
                    }
                    this.dispatch_verified_stm32_device_step(run_id, artifact, window, cx);
                });
            })
            .detach();
            return;
        }
        let artifact_id = artifact.artifact_id.clone();
        match intent {
            WorkflowIntent::FlashAndRun => {
                self.results_tab = Some(ResultsTab::Flash);
                self.update_workflow_stage_notice(WorkflowStage::Flashing, cx);
                let start_msg = tr!(
                    "workbench.workflow.status_workflow_flash_started",
                    artifact = &artifact_id
                );
                self.status_notice = start_msg.clone();
                self.push_log(tr!(
                    "workbench.workflow.log_workflow_event",
                    msg = &start_msg
                ));
                let flash_cancel = CancelToken::new();
                if let Some(active) = self
                    .workflow_state
                    .active_run
                    .as_mut()
                    .filter(|r| r.identity.run_id == run_id)
                {
                    let c = flash_cancel.clone();
                    active.register_subtask_stop(move || c.cancel());
                }
                if let Err(err) = self.start_flash_with_verified_artifact(
                    artifact,
                    Some(true),
                    Some(run_id),
                    bound_input_ver,
                    Some(flash_cancel),
                    cx,
                ) {
                    self.abort_active_workflow(
                        run_id,
                        WorkflowAbortReason::DevicePreflightFailed { detail: err },
                        ResultsTab::Flash,
                        cx,
                    );
                }
            }
            WorkflowIntent::DebugMain => {
                self.results_tab = Some(ResultsTab::Debug);
                self.update_workflow_stage_notice(WorkflowStage::LaunchingDebug, cx);
                let stop_at = self
                    .cmake_project
                    .project_config
                    .debug
                    .as_ref()
                    .and_then(|d| d.stop_at.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| Some("main".to_string()));
                let start_msg = tr!(
                    "workbench.workflow.status_workflow_debug_started",
                    artifact = &artifact_id
                );
                self.status_notice = start_msg.clone();
                self.push_log(tr!(
                    "workbench.workflow.log_workflow_event",
                    msg = &start_msg
                ));
                let debug_launch_cancel = CancelToken::new();
                match self.start_debug_with_verified_artifact(
                    artifact,
                    DebugMode::Launch { stop_at },
                    Some(run_id),
                    bound_input_ver,
                    Some(debug_launch_cancel),
                    window,
                    cx,
                ) {
                    Ok(stop_handle) => {
                        if let Some(active) = self
                            .workflow_state
                            .active_run
                            .as_mut()
                            .filter(|r| r.identity.run_id == run_id)
                        {
                            active.register_subtask_stop(move || stop_handle.stop_default());
                        }
                    }
                    Err(err) => {
                        self.abort_active_workflow(
                            run_id,
                            WorkflowAbortReason::DevicePreflightFailed { detail: err },
                            ResultsTab::Debug,
                            cx,
                        );
                    }
                }
            }
            WorkflowIntent::Build => {}
        }
    }

    pub(in crate::app) fn on_workflow_flash_finished(
        &mut self,
        run_id: WorkflowRunId,
        artifact_id: String,
        outcome: Result<(), WorkflowAbortReason>,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            Ok(()) => {
                let done_msg = tr!(
                    "workbench.workflow.status_workflow_flash_done",
                    artifact = &artifact_id
                );
                self.complete_active_workflow(run_id, Some(artifact_id), Some(done_msg), cx);
            }
            Err(reason) => {
                let focus_tab = match &reason {
                    WorkflowAbortReason::SourceModifiedDuringBuild
                    | WorkflowAbortReason::StaleOrMissingArtifact { .. } => ResultsTab::Output,
                    _ => ResultsTab::Flash,
                };
                self.abort_active_workflow(run_id, reason, focus_tab, cx);
            }
        }
    }

    pub(in crate::app) fn on_workflow_debug_launch_settled(
        &mut self,
        run_id: WorkflowRunId,
        artifact_id: String,
        outcome: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            Ok(()) => {
                self.complete_active_workflow(run_id, Some(artifact_id), None, cx);
            }
            Err(err) => {
                self.abort_active_workflow(
                    run_id,
                    WorkflowAbortReason::DebugLaunchFailed { detail: err },
                    ResultsTab::Debug,
                    cx,
                );
            }
        }
    }

    /// Renders the converged top-bar controls (`B2-05` CubeMX `.ioc` button + `W2-01` three
    /// single-click intent buttons:「构建」「烧录运行」「调试」+ active Stop button).
    #[inline(never)]
    pub(crate) fn render_toolbar_workflow_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        if !self.settings_ui.config.embedded_module_enabled {
            return div().into_any_element();
        }

        let has_workspace = self.workspace.is_some();
        let busy = self.is_workflow_running()
            || self.is_building()
            || self.cmake_project.configuring
            || self.flash_panel.is_running();
        let debug_active = self.debug_panel.has_active_session();
        let active_intent = self.active_workflow_stage().map(|(intent, _)| intent);

        let build_btn = Button::new("btn-toolbar-build")
            .ghost()
            .with_size(px(ui::ICON_BTN_HEADER))
            .icon(PinaraIcon::Build)
            .accessibility_label(tr!("workbench.workflow.btn_build"))
            .disabled(!has_workspace || busy)
            .loading(active_intent == Some(WorkflowIntent::Build))
            .tooltip(tr!("workbench.workflow.tooltip_build"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.trigger_workflow_intent(WorkflowIntent::Build, window, cx);
            }));

        let flash_run_btn = Button::new("btn-toolbar-flash-run")
            .ghost()
            .with_size(px(ui::ICON_BTN_HEADER))
            .icon(PinaraIcon::Download)
            .accessibility_label(tr!("workbench.workflow.btn_flash_run"))
            .disabled(!has_workspace || busy)
            .loading(active_intent == Some(WorkflowIntent::FlashAndRun))
            .tooltip(tr!("workbench.workflow.tooltip_flash_run"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.trigger_workflow_intent(WorkflowIntent::FlashAndRun, window, cx);
            }));

        let debug_run_btn = Button::new("btn-toolbar-debug-run")
            .ghost()
            .with_size(px(ui::ICON_BTN_HEADER))
            .icon(PinaraIcon::Play)
            .accessibility_label(tr!("workbench.workflow.btn_debug_main"))
            .disabled(!has_workspace || busy || debug_active)
            .loading(active_intent == Some(WorkflowIntent::DebugMain))
            .tooltip(tr!("workbench.workflow.tooltip_debug_main"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.trigger_workflow_intent(WorkflowIntent::DebugMain, window, cx);
            }));

        h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_0p5()
            .occlude()
            .when_some(self.render_toolbar_cubemx_button(cx), |row, btn| {
                row.child(btn)
            })
            .child(build_btn)
            .child(flash_run_btn)
            .child(debug_run_btn)
            .when(busy, |row| {
                row.child(
                    Button::new("btn-toolbar-workflow-cancel")
                        .danger()
                        .xsmall()
                        .compact()
                        .h(px(ui::ICON_BTN_HEADER))
                        .icon(PinaraIcon::Stop)
                        .label(tr!("workbench.workflow.btn_stop_workflow"))
                        .tooltip(tr!("workbench.workflow.tooltip_stop_workflow"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.cancel_workflow_intent(cx);
                        })),
                )
            })
            .into_any_element()
    }
}
