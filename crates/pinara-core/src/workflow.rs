use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::artifact::BuildArtifact;
use crate::build::{
    BuildFailureKind, BuildProviderKind, BuildRunSummary, BuildStatus, BuildTargetIdentity,
};
use crate::flash::{ProbeKind, ProbeSelector};
use crate::project::{DEFAULT_BUILD_PROVIDER, ESP_IDF_PROVIDER, WorkspaceTrustState};
pub use crate::project::{KEIL_UVPROJX_PROVIDER, MAKEFILE_PROVIDER};
use crate::serial::SerialPortInfo;
use crate::task::{TaskId, WorkspaceEpoch, WorkspaceId};
use crate::workspace::FilePathKey;

/// Active build provider kind used by CubeMX post-regeneration refresh and the top-bar intent
/// workflow. Designed as a clean integration seam for `B2-01..04` (`Makefile` & `KeilUvprojx`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowProviderKind {
    Cmake,
    EspIdf,
    Makefile,
    KeilUvprojx,
    Custom(String),
}

impl WorkflowProviderKind {
    pub fn from_provider_id(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(DEFAULT_BUILD_PROVIDER) {
            Self::Cmake
        } else if trimmed.eq_ignore_ascii_case(ESP_IDF_PROVIDER) {
            Self::EspIdf
        } else if trimmed.eq_ignore_ascii_case(MAKEFILE_PROVIDER)
            || trimmed.eq_ignore_ascii_case("make")
            || trimmed.eq_ignore_ascii_case("gnu-make")
        {
            Self::Makefile
        } else if trimmed.eq_ignore_ascii_case(KEIL_UVPROJX_PROVIDER)
            || trimmed.eq_ignore_ascii_case("keil")
            || trimmed.eq_ignore_ascii_case("uvprojx")
            || trimmed.eq_ignore_ascii_case("mdk-arm")
        {
            Self::KeilUvprojx
        } else {
            Self::Custom(trimmed.to_string())
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Cmake => DEFAULT_BUILD_PROVIDER,
            Self::EspIdf => ESP_IDF_PROVIDER,
            Self::Makefile => MAKEFILE_PROVIDER,
            Self::KeilUvprojx => KEIL_UVPROJX_PROVIDER,
            Self::Custom(id) => id.as_str(),
        }
    }

    pub fn display_name(&self) -> &str {
        match self {
            Self::Cmake => crate::tr!("core.workflow.provider_cmake"),
            Self::EspIdf => crate::tr!("core.workflow.provider_esp_idf"),
            Self::Makefile => crate::tr!("core.workflow.provider_makefile"),
            Self::KeilUvprojx => crate::tr!("core.workflow.provider_keil"),
            Self::Custom(id) => id.as_str(),
        }
    }

    pub fn uses_cmake_pipeline(&self) -> bool {
        matches!(self, Self::Cmake | Self::EspIdf)
    }

    pub fn uses_derived_compile_db(&self) -> bool {
        matches!(self, Self::Makefile | Self::KeilUvprojx)
    }

    pub fn to_build_provider_kind(&self) -> Option<BuildProviderKind> {
        match self {
            Self::Cmake => Some(BuildProviderKind::Cmake),
            Self::EspIdf => Some(BuildProviderKind::EspIdf),
            Self::Makefile => Some(BuildProviderKind::Makefile),
            Self::KeilUvprojx => Some(BuildProviderKind::KeilUvprojx),
            Self::Custom(_) => None,
        }
    }
}

impl From<BuildProviderKind> for WorkflowProviderKind {
    fn from(kind: BuildProviderKind) -> Self {
        match kind {
            BuildProviderKind::Cmake => Self::Cmake,
            BuildProviderKind::EspIdf => Self::EspIdf,
            BuildProviderKind::Makefile => Self::Makefile,
            BuildProviderKind::KeilUvprojx => Self::KeilUvprojx,
        }
    }
}

/// Provider-neutral target key identifying the active firmware build entry when a workflow starts.
///
/// Maps directly onto `CMake` (`<preset>` + `<target>`), `ESP-IDF`, `Makefile` (`Makefile` + goal),
/// and `Keil .uvprojx` (`<path.uvprojx>` + `<TargetName>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WorkflowTargetKey {
    pub provider: WorkflowProviderKind,
    pub project_file: Option<PathBuf>,
    pub configuration: Option<String>,
    pub target_name: Option<String>,
}

impl WorkflowTargetKey {
    pub fn cmake(configure_preset: Option<String>, target_name: Option<String>) -> Self {
        Self {
            provider: WorkflowProviderKind::Cmake,
            project_file: Some(PathBuf::from("CMakeLists.txt")),
            configuration: configure_preset,
            target_name,
        }
    }

    pub fn esp_idf(configure_preset: Option<String>, target_name: Option<String>) -> Self {
        Self {
            provider: WorkflowProviderKind::EspIdf,
            project_file: Some(PathBuf::from("CMakeLists.txt")),
            configuration: configure_preset,
            target_name,
        }
    }

    pub fn makefile(project_file: impl Into<PathBuf>, goal: Option<String>) -> Self {
        Self {
            provider: WorkflowProviderKind::Makefile,
            project_file: Some(project_file.into()),
            configuration: goal.clone(),
            target_name: goal,
        }
    }

    pub fn keil_uvprojx(project_file: impl Into<PathBuf>, target_name: impl Into<String>) -> Self {
        let target = target_name.into();
        Self {
            provider: WorkflowProviderKind::KeilUvprojx,
            project_file: Some(project_file.into()),
            configuration: Some(target.clone()),
            target_name: Some(target),
        }
    }

    pub fn from_build_target_identity(identity: &BuildTargetIdentity) -> Self {
        match identity.provider {
            BuildProviderKind::Cmake | BuildProviderKind::EspIdf => {
                let (preset_raw, target_raw) = identity
                    .target_key
                    .split_once("::")
                    .unwrap_or((identity.target_key.as_str(), ""));
                let configuration = (!preset_raw.is_empty()).then(|| preset_raw.to_string());
                let target_name = (!target_raw.is_empty()).then(|| target_raw.to_string());
                Self {
                    provider: WorkflowProviderKind::from(identity.provider),
                    project_file: Some(identity.project_file.clone()),
                    configuration,
                    target_name,
                }
            }
            BuildProviderKind::KeilUvprojx => {
                Self::keil_uvprojx(identity.project_file.clone(), identity.target_key.clone())
            }
            BuildProviderKind::Makefile => Self::makefile(
                identity.project_file.clone(),
                Some(identity.target_key.clone()),
            ),
        }
    }

    pub fn to_build_target_identity(&self) -> Option<BuildTargetIdentity> {
        match self.provider {
            WorkflowProviderKind::Cmake => {
                let preset = self.configuration.as_deref()?;
                let file = self
                    .project_file
                    .as_deref()
                    .unwrap_or_else(|| Path::new("CMakeLists.txt"));
                Some(BuildTargetIdentity::for_cmake_with_file(
                    file,
                    preset,
                    self.target_name.as_deref(),
                ))
            }
            WorkflowProviderKind::EspIdf => {
                let preset = self.configuration.as_deref()?;
                Some(BuildTargetIdentity::for_esp_idf(
                    preset,
                    self.target_name.as_deref(),
                ))
            }
            WorkflowProviderKind::KeilUvprojx => {
                let target = self
                    .target_name
                    .as_deref()
                    .or(self.configuration.as_deref())?
                    .trim();
                if target.is_empty() {
                    return None;
                }
                let file = self
                    .project_file
                    .as_deref()
                    .unwrap_or_else(|| Path::new("project.uvprojx"));
                Some(BuildTargetIdentity::for_keil(file, target))
            }
            WorkflowProviderKind::Makefile => {
                let goal = self
                    .target_name
                    .as_deref()
                    .or(self.configuration.as_deref())
                    .unwrap_or("all");
                let file = self
                    .project_file
                    .as_deref()
                    .unwrap_or_else(|| Path::new("Makefile"));
                Some(BuildTargetIdentity::for_makefile(file, goal))
            }
            WorkflowProviderKind::Custom(_) => None,
        }
    }

    pub fn same_identity(&self, other: &Self) -> bool {
        self.provider == other.provider
            && self.project_file.as_deref().map(FilePathKey::from_path)
                == other.project_file.as_deref().map(FilePathKey::from_path)
            && self.configuration == other.configuration
            && self.target_name == other.target_name
    }

    pub fn matches_artifact(&self, artifact: &BuildArtifact) -> bool {
        if let Some(art_identity) = artifact.target_identity.as_ref() {
            match self.provider {
                WorkflowProviderKind::Cmake | WorkflowProviderKind::EspIdf => {
                    let provider_ok =
                        Some(art_identity.provider) == self.provider.to_build_provider_kind();
                    let file_ok = self.project_file.as_deref().is_none_or(|p| {
                        FilePathKey::from_path(p)
                            == FilePathKey::from_path(&art_identity.project_file)
                    });
                    let preset_ok =
                        self.configuration.as_deref() == Some(artifact.configure_preset.as_str());
                    let target_ok = match self.target_name.as_deref() {
                        Some(target) => artifact.target_name.as_deref() == Some(target),
                        None => true,
                    };
                    return provider_ok && file_ok && preset_ok && target_ok;
                }
                WorkflowProviderKind::Makefile | WorkflowProviderKind::KeilUvprojx => {
                    return self
                        .to_build_target_identity()
                        .is_some_and(|expected| art_identity.matches(&expected));
                }
                WorkflowProviderKind::Custom(_) => {}
            }
        }

        match self.provider {
            WorkflowProviderKind::Cmake | WorkflowProviderKind::EspIdf => {
                self.configuration.as_deref() == Some(artifact.configure_preset.as_str())
                    && match self.target_name.as_deref() {
                        Some(target) => artifact.target_name.as_deref() == Some(target),
                        None => true,
                    }
            }
            // Legacy artifacts without an entry identity predate Keil and Makefile support.
            WorkflowProviderKind::Makefile | WorkflowProviderKind::KeilUvprojx => false,
            WorkflowProviderKind::Custom(_) => {
                let cfg_ok = match self.configuration.as_deref() {
                    Some(cfg) if !artifact.configure_preset.is_empty() => {
                        artifact.configure_preset == cfg
                    }
                    _ => true,
                };
                let target_ok = match self.target_name.as_deref() {
                    Some(target) => artifact.target_name.as_deref() == Some(target),
                    None => true,
                };
                cfg_ok && target_ok
            }
        }
    }
}

/// Planned background action when STM32CubeMX finishes regenerating workspace files (`B2-05`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CubeMxRefreshPlan {
    /// Workspace is untrusted or lacks an active configure preset: strictly read-only rescan only.
    ReadonlyRescanOnly,
    /// Active provider is CMake / ESP-IDF: run background Reconfigure + File API refresh + clangd reload.
    CmakeReconfigureAndReloadClangd,
    /// Active provider is Keil `.uvprojx` / `Makefile`: rescan project descriptor, rebuild
    /// `.pinara/derived/` cleaned `compile_commands.json`, and notify `clangd` to reload.
    RebuildDerivedCompileDbAndReloadClangd { provider: WorkflowProviderKind },
}

pub fn plan_cubemx_provider_refresh(
    trust_state: WorkspaceTrustState,
    provider: &WorkflowProviderKind,
    has_active_configuration: bool,
) -> CubeMxRefreshPlan {
    if !trust_state.is_trusted() {
        return CubeMxRefreshPlan::ReadonlyRescanOnly;
    }
    if provider.uses_cmake_pipeline() {
        if has_active_configuration {
            CubeMxRefreshPlan::CmakeReconfigureAndReloadClangd
        } else {
            CubeMxRefreshPlan::ReadonlyRescanOnly
        }
    } else {
        CubeMxRefreshPlan::RebuildDerivedCompileDbAndReloadClangd {
            provider: provider.clone(),
        }
    }
}

/// Top-bar single-click user intent actions (`W2-01` §5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowIntent {
    /// Save modified workspace files -> on-demand configure -> build active target.
    Build,
    /// Save -> on-demand configure -> build -> verify fresh snapshot -> flash & reset-run.
    FlashAndRun,
    /// Save -> on-demand configure -> build -> verify fresh snapshot & DWARF -> download & halt at entry.
    DebugMain,
}

impl WorkflowIntent {
    pub fn label(self) -> &'static str {
        match self {
            Self::Build => crate::tr!("core.workflow.intent_build"),
            Self::FlashAndRun => crate::tr!("core.workflow.intent_flash_run"),
            Self::DebugMain => crate::tr!("core.workflow.intent_debug_main"),
        }
    }

    pub fn continues_to_device(self) -> bool {
        matches!(self, Self::FlashAndRun | Self::DebugMain)
    }

    pub fn requires_debug_symbols(self) -> bool {
        matches!(self, Self::DebugMain)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct WorkflowRunId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStage {
    SavingDocuments,
    ConfiguringAndBuilding,
    VerifyingArtifact,
    RefreshingProbes,
    SuspendingSerial,
    Flashing,
    LaunchingDebug,
}

impl WorkflowStage {
    pub fn label(self) -> &'static str {
        match self {
            Self::SavingDocuments => crate::tr!("core.workflow.stage_saving_documents"),
            Self::ConfiguringAndBuilding => {
                crate::tr!("core.workflow.stage_configuring_and_building")
            }
            Self::VerifyingArtifact => crate::tr!("core.workflow.stage_verifying_artifact"),
            Self::RefreshingProbes => crate::tr!("core.workflow.stage_refreshing_probes"),
            Self::SuspendingSerial => crate::tr!("core.workflow.stage_suspending_serial"),
            Self::Flashing => crate::tr!("core.workflow.stage_flashing"),
            Self::LaunchingDebug => crate::tr!("core.workflow.stage_launching_debug"),
        }
    }
}

/// Structured fuse-abort reason explaining why a top-bar workflow halted without touching hardware.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowAbortReason {
    WorkspaceClosedOrSwitched,
    UntrustedWorkspace,
    TargetChangedMidRun,
    SaveBlockedOrFailed {
        detail: String,
    },
    ConfigureOrBuildFailed {
        failure_kind: Option<BuildFailureKind>,
        detail: String,
    },
    BuildCancelled,
    BuildTimedOut,
    StaleOrMissingArtifact {
        detail: String,
    },
    SourceModifiedDuringBuild,
    MissingDebugInfo,
    DevicePreflightFailed {
        detail: String,
    },
    FlashFailed {
        detail: String,
    },
    DebugLaunchFailed {
        detail: String,
    },
    CancelledByUser,
}

impl WorkflowAbortReason {
    pub fn message(&self) -> String {
        match self {
            Self::WorkspaceClosedOrSwitched => {
                crate::tr!("core.workflow.abort_workspace_closed").to_string()
            }
            Self::UntrustedWorkspace => {
                crate::tr!("core.workflow.abort_untrusted_workspace").to_string()
            }
            Self::TargetChangedMidRun => {
                crate::tr!("core.workflow.abort_target_changed").to_string()
            }
            Self::SaveBlockedOrFailed { detail } => {
                crate::tr!("core.workflow.abort_save_blocked", detail = detail)
            }
            Self::ConfigureOrBuildFailed { detail, .. } => {
                crate::tr!("core.workflow.abort_build_failed", detail = detail)
            }
            Self::BuildCancelled => crate::tr!("core.workflow.abort_build_cancelled").to_string(),
            Self::BuildTimedOut => crate::tr!("core.workflow.abort_build_timed_out").to_string(),
            Self::StaleOrMissingArtifact { detail } => {
                crate::tr!("core.workflow.abort_stale_artifact", detail = detail)
            }
            Self::SourceModifiedDuringBuild => {
                crate::tr!("core.workflow.abort_source_modified_during_build").to_string()
            }
            Self::MissingDebugInfo => {
                crate::tr!("core.workflow.abort_missing_debug_info").to_string()
            }
            Self::DevicePreflightFailed { detail } => {
                crate::tr!("core.workflow.abort_device_preflight", detail = detail)
            }
            Self::FlashFailed { detail } => {
                crate::tr!("core.workflow.abort_flash_failed", detail = detail)
            }
            Self::DebugLaunchFailed { detail } => {
                crate::tr!("core.workflow.abort_debug_failed", detail = detail)
            }
            Self::CancelledByUser => {
                crate::tr!("core.workflow.abort_cancelled_by_user").to_string()
            }
        }
    }
}

/// Bound workspace trust authorization request created when an untrusted workspace blocks a
/// top-bar workflow intent (`W2-01` §0.2 / Item 3).
///
/// Binds the exact `(workspace_id, workspace_epoch, target_key, intent)` selected when the user
/// clicked the button so switching target/preset/entry before granting trust invalidates it instead
/// of silently building or flashing the newly selected target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingTrustWorkflowRequest {
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub target_key: WorkflowTargetKey,
    pub intent: WorkflowIntent,
}

impl PendingTrustWorkflowRequest {
    pub fn matches_live_context(
        &self,
        current_workspace_id: Option<WorkspaceId>,
        current_workspace_epoch: WorkspaceEpoch,
        current_target_key: &WorkflowTargetKey,
    ) -> bool {
        current_workspace_id == Some(self.workspace_id)
            && current_workspace_epoch == self.workspace_epoch
            && self.target_key.same_identity(current_target_key)
    }
}

/// Immutable identity stamp of an in-flight workflow run used to prevent stale task callbacks
/// or residual older firmware builds from ever reaching OpenOCD / ESP-IDF flash / GDB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRunIdentity {
    pub run_id: WorkflowRunId,
    pub intent: WorkflowIntent,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub target_key: WorkflowTargetKey,
    /// Lower bound recorded when the workflow started: any build summary with
    /// `task_id.0 < min_fresh_build_task_id.0` predates this workflow and MUST be rejected.
    pub min_fresh_build_task_id: TaskId,
    /// Exact `TaskId` assigned when this workflow dispatched its build step.
    pub dispatched_build_task_id: Option<TaskId>,
    /// Monotonic workspace source/build-descriptor input generation captured when the build step
    /// started (`None` before build dispatch). Any input edit or filesystem change that advances
    /// the live workspace input generation beyond this value immediately invalidates device launch.
    pub bound_input_version: Option<u64>,
}

impl WorkflowRunIdentity {
    pub fn matches_live_context(
        &self,
        current_workspace_id: Option<WorkspaceId>,
        current_workspace_epoch: WorkspaceEpoch,
        current_target_key: &WorkflowTargetKey,
    ) -> Result<(), WorkflowAbortReason> {
        if current_workspace_id != Some(self.workspace_id)
            || current_workspace_epoch != self.workspace_epoch
        {
            return Err(WorkflowAbortReason::WorkspaceClosedOrSwitched);
        }
        if !self.target_key.same_identity(current_target_key) {
            return Err(WorkflowAbortReason::TargetChangedMidRun);
        }
        Ok(())
    }

    pub fn verify_input_version(&self, live_input_version: u64) -> Result<(), WorkflowAbortReason> {
        if let Some(bound) = self.bound_input_version
            && bound != live_input_version
        {
            return Err(WorkflowAbortReason::SourceModifiedDuringBuild);
        }
        Ok(())
    }
}

/// Strictly verifies that `summary` came from THIS workflow run's fresh build task, succeeded,
/// was not dirtied mid-build, and produced an eligible snapshot artifact for `FlashAndRun` / `DebugMain`.
///
/// Guarantees that a residual `last_successful_build`, an old `last_run`, or an untouched `.elf`/`.axf`
/// left on disk from a prior build can NEVER pass into the device stage.
pub fn verify_fresh_build_for_device<'a>(
    identity: &WorkflowRunIdentity,
    current_workspace_id: Option<WorkspaceId>,
    current_workspace_epoch: WorkspaceEpoch,
    current_target_key: &WorkflowTargetKey,
    summary: Option<&'a BuildRunSummary>,
    require_artifact_snapshot: bool,
) -> Result<Option<&'a BuildArtifact>, WorkflowAbortReason> {
    identity.matches_live_context(
        current_workspace_id,
        current_workspace_epoch,
        current_target_key,
    )?;

    let Some(expected_task_id) = identity.dispatched_build_task_id else {
        return Err(WorkflowAbortReason::StaleOrMissingArtifact {
            detail: crate::tr!("core.workflow.build_not_dispatched").to_string(),
        });
    };

    let Some(summary) = summary else {
        return Err(WorkflowAbortReason::StaleOrMissingArtifact {
            detail: crate::tr!("core.workflow.missing_build_summary").to_string(),
        });
    };

    if summary.workspace_id != identity.workspace_id
        || summary.workspace_epoch != identity.workspace_epoch
    {
        return Err(WorkflowAbortReason::WorkspaceClosedOrSwitched);
    }

    if summary.task_id != expected_task_id || summary.task_id.0 < identity.min_fresh_build_task_id.0
    {
        return Err(WorkflowAbortReason::StaleOrMissingArtifact {
            detail: crate::tr!(
                "core.workflow.mismatched_build_task",
                actual = summary.task_id.0,
                expected = expected_task_id.0
            ),
        });
    }

    match &summary.status {
        BuildStatus::Succeeded | BuildStatus::SucceededWithWarnings => {}
        BuildStatus::Failed { kind, headline } => {
            return Err(WorkflowAbortReason::ConfigureOrBuildFailed {
                failure_kind: Some(*kind),
                detail: headline.clone(),
            });
        }
        BuildStatus::Cancelled { .. } => return Err(WorkflowAbortReason::BuildCancelled),
        BuildStatus::TimedOut { .. } => return Err(WorkflowAbortReason::BuildTimedOut),
        BuildStatus::Idle | BuildStatus::Running { .. } => {
            return Err(WorkflowAbortReason::StaleOrMissingArtifact {
                detail: crate::tr!("core.workflow.build_not_completed").to_string(),
            });
        }
    }

    if let Some(sum_identity) = summary.target_identity.as_ref() {
        match identity.target_key.provider {
            WorkflowProviderKind::KeilUvprojx | WorkflowProviderKind::Makefile => {
                let Some(expected) = identity.target_key.to_build_target_identity() else {
                    return Err(WorkflowAbortReason::TargetChangedMidRun);
                };
                if !sum_identity.matches(&expected) {
                    return Err(WorkflowAbortReason::TargetChangedMidRun);
                }
            }
            WorkflowProviderKind::Cmake | WorkflowProviderKind::EspIdf => {
                if Some(sum_identity.provider)
                    != identity.target_key.provider.to_build_provider_kind()
                {
                    return Err(WorkflowAbortReason::TargetChangedMidRun);
                }
                if let Some(expected_preset) = identity.target_key.configuration.as_deref()
                    && summary.preset_name != expected_preset
                {
                    return Err(WorkflowAbortReason::TargetChangedMidRun);
                }
            }
            WorkflowProviderKind::Custom(_) => {}
        }
    }

    if summary.source_modified_during_build {
        return Err(WorkflowAbortReason::SourceModifiedDuringBuild);
    }

    if !require_artifact_snapshot {
        return Ok(summary.artifact.as_ref());
    }

    let Some(artifact) = summary.artifact.as_ref() else {
        return Err(WorkflowAbortReason::StaleOrMissingArtifact {
            detail: crate::tr!("core.workflow.missing_firmware_snapshot").to_string(),
        });
    };

    if artifact.source_state.modified_during_build {
        return Err(WorkflowAbortReason::SourceModifiedDuringBuild);
    }

    if !identity.target_key.matches_artifact(artifact) {
        return Err(WorkflowAbortReason::TargetChangedMidRun);
    }

    if artifact.elf_sha256.trim().is_empty() || artifact.snapshot_elf_path.as_os_str().is_empty() {
        return Err(WorkflowAbortReason::StaleOrMissingArtifact {
            detail: crate::tr!("core.workflow.empty_snapshot_identity").to_string(),
        });
    }

    if identity.intent.requires_debug_symbols() && !artifact.supports_full_source_debug() {
        return Err(WorkflowAbortReason::MissingDebugInfo);
    }

    Ok(Some(artifact))
}

/// Describes the hardware channel about to be claimed by a flash/debug operation so the Serial
/// Monitor can suspend **only** a session bound to the same physical device identity (`W2-01` §5.4.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SerialDeviceConflictTarget {
    /// Flashing directly over a serial port (e.g. ESP-IDF `idf.py -p COMx flash` or UART ISP).
    DirectPort(SerialPortInfo),
    /// Flashing/resetting via a composite USB debug probe (ST-LINK V2-1/V3 or CMSIS-DAP / DAPLink)
    /// whose CDC virtual COM port shares the physical USB adapter.
    CompositeProbe {
        probe: ProbeSelector,
        /// `true` when the host currently enumerates only one probe of `probe.probe_kind`.
        single_probe_of_kind: bool,
    },
}

/// Determines whether an active `SerialPortInfo` belongs to the same physical device as `target`.
///
/// - Never disconnects an unrelated USB-UART adapter (e.g. CP2102 / CH340 / FTDI on another board).
/// - For `DirectPort`: matches non-empty PnP `device_id` case-insensitively (surviving COM alias changes),
///   falling back to `port_name` only when either side lacks a `device_id`.
/// - For `CompositeProbe`: matches when the probe's USB serial token appears on a segment boundary in
///   `connected_port.device_id`, OR when `single_probe_of_kind` is true and `connected_port` is an
///   identified composite virtual COM port of that exact probe family (ST-LINK VCP or CMSIS-DAP/DAPLink CDC).
pub fn serial_port_matches_conflict_target(
    connected_port: &SerialPortInfo,
    target: &SerialDeviceConflictTarget,
) -> bool {
    match target {
        SerialDeviceConflictTarget::DirectPort(target_port) => {
            if !connected_port.device_id.is_empty() && !target_port.device_id.is_empty() {
                connected_port
                    .device_id
                    .eq_ignore_ascii_case(&target_port.device_id)
            } else {
                !connected_port.port_name.is_empty()
                    && connected_port
                        .port_name
                        .eq_ignore_ascii_case(&target_port.port_name)
            }
        }
        SerialDeviceConflictTarget::CompositeProbe {
            probe,
            single_probe_of_kind,
        } => {
            if let Some(serial) = probe
                .raw_serial
                .as_deref()
                .map(str::trim)
                .filter(|s| s.len() >= 4)
            {
                if device_id_contains_serial_token(&connected_port.device_id, serial) {
                    return true;
                }
                if extract_verifiable_usb_serial(&connected_port.device_id).is_some() {
                    return false;
                }
            }
            if *single_probe_of_kind {
                return is_composite_probe_vcp(connected_port, probe.probe_kind);
            }
            false
        }
    }
}

fn extract_verifiable_usb_serial(device_id: &str) -> Option<&str> {
    let trimmed = device_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = trimmed.split(['\\', '/']);
    let bus = parts.next()?.trim();
    let _hw_id = parts.next()?.trim();
    let instance = parts.next()?.trim();
    if !bus.eq_ignore_ascii_case("USB") || instance.len() < 4 || instance.contains('&') {
        return None;
    }
    instance
        .bytes()
        .any(|b| b.is_ascii_alphanumeric())
        .then_some(instance)
}

fn device_id_contains_serial_token(device_id: &str, serial: &str) -> bool {
    if device_id.is_empty() || serial.is_empty() {
        return false;
    }
    let hay = device_id.to_ascii_lowercase();
    let needle = serial.to_ascii_lowercase();
    for (idx, _) in hay.match_indices(&needle) {
        let before_ok = idx == 0
            || matches!(
                hay.as_bytes()[idx - 1],
                b'\\' | b'/' | b'&' | b'#' | b'_' | b':'
            );
        let end = idx + needle.len();
        let after_ok = end == hay.len()
            || matches!(
                hay.as_bytes()[end],
                b'\\' | b'/' | b'&' | b'#' | b'_' | b':'
            );
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

fn is_composite_probe_vcp(port: &SerialPortInfo, kind: ProbeKind) -> bool {
    let id_upper = port.device_id.to_ascii_uppercase();
    let friendly_lower = port
        .friendly_name
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();

    match kind {
        ProbeKind::StLink => {
            // STMicroelectronics VID 0x0483 composite ST-LINK V2-1 / V3 PIDs exposing Virtual COM Port
            const STLINK_VCP_PIDS: &[&str] = &[
                "VID_0483&PID_374B",
                "VID_0483&PID_374E",
                "VID_0483&PID_374F",
                "VID_0483&PID_3752",
                "VID_0483&PID_3753",
                "VID_0483&PID_3754",
                "VID_0483&PID_3757",
            ];
            STLINK_VCP_PIDS.iter().any(|sig| id_upper.contains(sig))
                || friendly_lower.contains("stlink virtual com")
                || friendly_lower.contains("st-link virtual com")
        }
        ProbeKind::CmsisDap => {
            // Arm mbed / DAPLink composite VID:PID (0D28:0204), Keil ULINK/CMSIS-DAP (C251), or explicit CDC name
            id_upper.contains("VID_0D28&PID_0204")
                || id_upper.contains("VID_C251&")
                || friendly_lower.contains("cmsis-dap")
                || friendly_lower.contains("daplink")
                || friendly_lower.contains("mbed serial")
        }
        ProbeKind::JLink => {
            id_upper.contains("VID_1366&")
                || friendly_lower.contains("j-link")
                || friendly_lower.contains("jlink")
        }
        ProbeKind::Custom => false,
    }
}

/// Parsed, deterministic ESP-IDF `flasher_args.json` specification (`ESP-IDF 5.5.3` `flash` contract).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EspFlasherArgsSpec {
    pub chip: String,
    pub before: String,
    pub after: String,
    pub stub: bool,
    pub write_flash_args: Vec<String>,
    /// Deterministically ordered `(offset, relative_file_path)` pairs inside the build directory.
    pub flash_files: Vec<(String, PathBuf)>,
}

#[derive(Deserialize)]
struct RawEspFlasherArgs {
    #[serde(default)]
    write_flash_args: Vec<String>,
    flash_files: BTreeMap<String, String>,
    extra_esptool_args: RawExtraEsptoolArgs,
}

#[derive(Deserialize)]
struct RawExtraEsptoolArgs {
    chip: String,
    #[serde(default = "default_esptool_before")]
    before: String,
    #[serde(default = "default_esptool_after")]
    after: String,
    #[serde(default = "default_esptool_stub")]
    stub: bool,
}

fn default_esptool_before() -> String {
    "default_reset".to_string()
}

fn default_esptool_after() -> String {
    "hard_reset".to_string()
}

fn default_esptool_stub() -> bool {
    true
}

fn parse_flash_offset_sort_key(raw: &str) -> u64 {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).unwrap_or(u64::MAX)
    } else {
        s.parse::<u64>().unwrap_or(u64::MAX)
    }
}

fn validate_relative_flash_file_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(crate::tr!("core.workflow.esp_empty_path").to_string());
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(crate::tr!(
            "core.workflow.esp_relative_path",
            path = trimmed
        ));
    }
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(crate::tr!("core.workflow.esp_path_escapes", path = trimmed));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(crate::tr!("core.workflow.esp_invalid_path", path = trimmed));
    }
    Ok(normalized)
}

/// Parses and validates `<build_dir>/flasher_args.json` produced by an ESP-IDF build.
pub fn parse_esp_flasher_args_json(bytes: &[u8]) -> Result<EspFlasherArgsSpec, String> {
    let parsed: RawEspFlasherArgs = serde_json::from_slice(bytes)
        .map_err(|e| crate::tr!("core.workflow.esp_invalid_manifest", error = e))?;
    let chip = parsed.extra_esptool_args.chip.trim().to_string();
    if chip.is_empty() {
        return Err(crate::tr!("core.workflow.esp_missing_chip").to_string());
    }
    if parsed.flash_files.is_empty() {
        return Err(crate::tr!("core.workflow.esp_no_images").to_string());
    }
    let mut flash_files = Vec::with_capacity(parsed.flash_files.len());
    for (offset, rel_raw) in parsed.flash_files {
        let trimmed_offset = offset.trim().to_string();
        if trimmed_offset.is_empty() {
            return Err(crate::tr!("core.workflow.esp_empty_offset").to_string());
        }
        let rel_path = validate_relative_flash_file_path(&rel_raw)?;
        flash_files.push((trimmed_offset, rel_path));
    }
    flash_files.sort_by(|(off_a, path_a), (off_b, path_b)| {
        parse_flash_offset_sort_key(off_a)
            .cmp(&parse_flash_offset_sort_key(off_b))
            .then_with(|| off_a.cmp(off_b))
            .then_with(|| path_a.cmp(path_b))
    });

    Ok(EspFlasherArgsSpec {
        chip,
        before: parsed.extra_esptool_args.before.trim().to_string(),
        after: parsed.extra_esptool_args.after.trim().to_string(),
        stub: parsed.extra_esptool_args.stub,
        write_flash_args: parsed.write_flash_args,
        flash_files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::{
        BUILD_ARTIFACT_SCHEMA_VERSION, DiagnosticsSummary, ElfDebugInfo, SourceStateSummary,
    };
    use crate::build::BuildActionKind;

    fn sample_artifact(
        preset: &str,
        target: &str,
        dwarf: bool,
        dirty_mid_build: bool,
    ) -> BuildArtifact {
        BuildArtifact {
            schema_version: BUILD_ARTIFACT_SCHEMA_VERSION,
            artifact_id: format!("art-{preset}-{target}"),
            workspace_root: PathBuf::from(r"E:\ws"),
            target_identity: None,
            target_id: Some(target.into()),
            target_name: Some(target.into()),
            configure_preset: preset.into(),
            toolchain_fingerprint: "arm-none-eabi-gcc 15.3.1".into(),
            build_directory: PathBuf::from(r"E:\ws\build\Debug"),
            original_elf_path: PathBuf::from(r"E:\ws\build\Debug\app.elf"),
            snapshot_elf_path: PathBuf::from(r"E:\cache\snapshots\deadbeef.elf"),
            elf_sha256: "deadbeefcafebabe".into(),
            elf_byte_len: 4096,
            build_started_at_ms: 100,
            build_finished_at_ms: 200,
            source_state: SourceStateSummary {
                configured_this_run: false,
                modified_during_build: dirty_mid_build,
            },
            configuration_digest: "cfg1".into(),
            debug_info: ElfDebugInfo {
                sections_parsed: true,
                has_debug_info: dwarf,
                has_debug_line: dwarf,
                split_debug_reference: false,
                ..Default::default()
            },
            diagnostics: DiagnosticsSummary::default(),
            build_configuration: None,
            memory_usage: None,
            program_image: None,
            load_segments: Vec::new(),
        }
    }

    fn sample_summary(
        task_id: u64,
        status: BuildStatus,
        artifact: Option<BuildArtifact>,
    ) -> BuildRunSummary {
        BuildRunSummary {
            task_id: TaskId(task_id),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(3),
            action: BuildActionKind::Build,
            target_identity: None,
            preset_name: "Debug".into(),
            target_name: Some("f103_app".into()),
            build_dir: PathBuf::from(r"E:\ws\build\Debug"),
            parallel_jobs: 2,
            configured_this_run: false,
            status,
            started_at_ms: 100,
            finished_at_ms: 200,
            duration_ms: 100,
            command_line_display: "cmake --build".into(),
            exit_code: Some(0),
            verified_elf: None,
            artifact,
            source_modified_during_build: false,
            stdout_truncated: false,
            stderr_truncated: false,
            job_cleanup_error: None,
        }
    }

    #[test]
    fn fresh_build_gate_rejects_older_task_ids_failed_builds_and_target_switches() {
        let target_key = WorkflowTargetKey::cmake(Some("Debug".into()), Some("f103_app".into()));
        let identity = WorkflowRunIdentity {
            run_id: WorkflowRunId(1),
            intent: WorkflowIntent::FlashAndRun,
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(3),
            target_key: target_key.clone(),
            min_fresh_build_task_id: TaskId(10),
            dispatched_build_task_id: Some(TaskId(10)),
            bound_input_version: Some(1),
        };

        // 1) Old successful summary from TaskId(9) MUST be rejected even though status == Succeeded!
        let stale_summary = sample_summary(
            9,
            BuildStatus::Succeeded,
            Some(sample_artifact("Debug", "f103_app", true, false)),
        );
        assert!(matches!(
            verify_fresh_build_for_device(
                &identity,
                Some(WorkspaceId(1)),
                WorkspaceEpoch(3),
                &target_key,
                Some(&stale_summary),
                true,
            ),
            Err(WorkflowAbortReason::StaleOrMissingArtifact { .. })
        ));

        // 2) Failed build from TaskId(10) MUST fuse-abort with ConfigureOrBuildFailed
        let failed_summary = sample_summary(
            10,
            BuildStatus::Failed {
                kind: BuildFailureKind::CompileFailed,
                headline: "main.c:12: error: expected expression".into(),
            },
            None,
        );
        assert!(matches!(
            verify_fresh_build_for_device(
                &identity,
                Some(WorkspaceId(1)),
                WorkspaceEpoch(3),
                &target_key,
                Some(&failed_summary),
                true,
            ),
            Err(WorkflowAbortReason::ConfigureOrBuildFailed {
                failure_kind: Some(BuildFailureKind::CompileFailed),
                ..
            })
        ));

        // 3) Target changed mid-run MUST abort
        let switched_target =
            WorkflowTargetKey::cmake(Some("Release".into()), Some("f103_app".into()));
        let fresh_summary = sample_summary(
            10,
            BuildStatus::Succeeded,
            Some(sample_artifact("Debug", "f103_app", true, false)),
        );
        assert_eq!(
            verify_fresh_build_for_device(
                &identity,
                Some(WorkspaceId(1)),
                WorkspaceEpoch(3),
                &switched_target,
                Some(&fresh_summary),
                true,
            ),
            Err(WorkflowAbortReason::TargetChangedMidRun)
        );

        // 4) Stripped artifact rejected for DebugMain, accepted for FlashAndRun
        let stripped_summary = sample_summary(
            10,
            BuildStatus::Succeeded,
            Some(sample_artifact("Debug", "f103_app", false, false)),
        );
        assert!(
            verify_fresh_build_for_device(
                &identity,
                Some(WorkspaceId(1)),
                WorkspaceEpoch(3),
                &target_key,
                Some(&stripped_summary),
                true,
            )
            .is_ok()
        );
        let debug_identity = WorkflowRunIdentity {
            intent: WorkflowIntent::DebugMain,
            ..identity
        };
        assert_eq!(
            verify_fresh_build_for_device(
                &debug_identity,
                Some(WorkspaceId(1)),
                WorkspaceEpoch(3),
                &target_key,
                Some(&stripped_summary),
                true,
            ),
            Err(WorkflowAbortReason::MissingDebugInfo)
        );
    }

    #[test]
    fn fresh_build_gate_accepts_warning_success_and_enforces_keil_makefile_target_identities() {
        // Keil UV4 exit code 1 (`SucceededWithWarnings`) with real `BuildTargetIdentity`
        let keil_id = BuildTargetIdentity::for_keil("MDK-ARM/Demo.uvprojx", "App_AC5");
        let keil_key = WorkflowTargetKey::from_build_target_identity(&keil_id);
        assert!(!keil_key.matches_artifact(&sample_artifact("App_AC5", "App_AC5", true, false)));
        let mut keil_art = sample_artifact("Keil (AC5)", "App_AC5", true, false);
        keil_art.target_identity = Some(keil_id.clone());
        let mut keil_summary = sample_summary(
            21,
            BuildStatus::SucceededWithWarnings,
            Some(keil_art.clone()),
        );
        keil_summary.target_identity = Some(keil_id);
        keil_summary.preset_name = "Keil (AC5)".into();
        keil_summary.target_name = Some("App_AC5".into());

        let wf_keil = WorkflowRunIdentity {
            run_id: WorkflowRunId(7),
            intent: WorkflowIntent::FlashAndRun,
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(3),
            target_key: keil_key.clone(),
            min_fresh_build_task_id: TaskId(21),
            dispatched_build_task_id: Some(TaskId(21)),
            bound_input_version: Some(1),
        };
        let verified_keil = verify_fresh_build_for_device(
            &wf_keil,
            Some(WorkspaceId(1)),
            WorkspaceEpoch(3),
            &keil_key,
            Some(&keil_summary),
            true,
        )
        .expect("Keil exit-1 warning build must be accepted for FlashAndRun");
        assert_eq!(verified_keil, Some(&keil_art));

        // Different Keil target in same `.uvprojx` MUST be rejected
        let other_keil_key = WorkflowTargetKey::keil_uvprojx("MDK-ARM/Demo.uvprojx", "Bootloader");
        let wf_wrong_keil = WorkflowRunIdentity {
            target_key: other_keil_key.clone(),
            ..wf_keil
        };
        assert_eq!(
            verify_fresh_build_for_device(
                &wf_wrong_keil,
                Some(WorkspaceId(1)),
                WorkspaceEpoch(3),
                &other_keil_key,
                Some(&keil_summary),
                true,
            ),
            Err(WorkflowAbortReason::TargetChangedMidRun)
        );

        // Makefile with `TARGET = demo` built via goal `all` matches `BuildTargetIdentity::for_makefile("Makefile", "all")`
        let make_id = BuildTargetIdentity::for_makefile("Makefile", "all");
        let make_key = WorkflowTargetKey::from_build_target_identity(&make_id);
        assert!(!make_key.matches_artifact(&sample_artifact("all", "all", true, false)));
        let mut make_art = sample_artifact("Makefile (all)", "demo", true, false);
        make_art.target_identity = Some(make_id.clone());
        let mut make_summary =
            sample_summary(22, BuildStatus::SucceededWithWarnings, Some(make_art));
        make_summary.target_identity = Some(make_id);
        make_summary.preset_name = "Makefile (all)".into();
        make_summary.target_name = Some("demo".into());

        let wf_make = WorkflowRunIdentity {
            run_id: WorkflowRunId(8),
            intent: WorkflowIntent::DebugMain,
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(3),
            target_key: make_key.clone(),
            min_fresh_build_task_id: TaskId(22),
            dispatched_build_task_id: Some(TaskId(22)),
            bound_input_version: Some(1),
        };
        assert!(
            verify_fresh_build_for_device(
                &wf_make,
                Some(WorkspaceId(1)),
                WorkspaceEpoch(3),
                &make_key,
                Some(&make_summary),
                true,
            )
            .is_ok()
        );
    }

    #[test]
    fn provider_refresh_planner_honors_trust_and_active_provider() {
        assert_eq!(
            plan_cubemx_provider_refresh(
                WorkspaceTrustState::Untrusted,
                &WorkflowProviderKind::Cmake,
                true,
            ),
            CubeMxRefreshPlan::ReadonlyRescanOnly
        );
        assert_eq!(
            plan_cubemx_provider_refresh(
                WorkspaceTrustState::Trusted,
                &WorkflowProviderKind::Cmake,
                true,
            ),
            CubeMxRefreshPlan::CmakeReconfigureAndReloadClangd
        );
        assert_eq!(
            plan_cubemx_provider_refresh(
                WorkspaceTrustState::Trusted,
                &WorkflowProviderKind::from_provider_id("keil-uvprojx"),
                false,
            ),
            CubeMxRefreshPlan::RebuildDerivedCompileDbAndReloadClangd {
                provider: WorkflowProviderKind::KeilUvprojx,
            }
        );
        assert_eq!(
            plan_cubemx_provider_refresh(
                WorkspaceTrustState::Trusted,
                &WorkflowProviderKind::from_provider_id("makefile"),
                false,
            ),
            CubeMxRefreshPlan::RebuildDerivedCompileDbAndReloadClangd {
                provider: WorkflowProviderKind::Makefile,
            }
        );
    }

    #[test]
    fn serial_conflict_matching_distinguishes_same_device_from_unrelated_uart() {
        let cp2102_a = SerialPortInfo {
            port_name: "COM5".into(),
            device_id: r"USB\VID_10C4&PID_EA60\0001".into(),
            friendly_name: Some("Silicon Labs CP210x USB to UART Bridge (COM5)".into()),
        };
        let cp2102_reassigned = SerialPortInfo {
            port_name: "COM11".into(),
            device_id: r"usb\vid_10c4&pid_ea60\0001".into(),
            friendly_name: None,
        };
        let ch340_other = SerialPortInfo {
            port_name: "COM5".into(),
            device_id: r"USB\VID_1A86&PID_7523\6&2A3B4C5D&0&2".into(),
            friendly_name: Some("USB-SERIAL CH340 (COM5)".into()),
        };

        // Direct port matches by PnP device_id even if COM number moved, and rejects different device_id on same COM5
        let direct = SerialDeviceConflictTarget::DirectPort(cp2102_a.clone());
        assert!(serial_port_matches_conflict_target(
            &cp2102_reassigned,
            &direct
        ));
        assert!(!serial_port_matches_conflict_target(&ch340_other, &direct));

        // Composite DAPLink matches by USB serial token OR single-probe composite VCP, never touching CP2102/CH340
        let dap_vcp = SerialPortInfo {
            port_name: "COM8".into(),
            device_id: r"USB\VID_0D28&PID_0204&MI_01\07000001066eff55".into(),
            friendly_name: Some("CMSIS-DAP v2 CDC Serial Port (COM8)".into()),
        };
        let dap_probe = ProbeSelector {
            probe_kind: ProbeKind::CmsisDap,
            raw_serial: Some("07000001066eff55".into()),
        };
        let probe_target = SerialDeviceConflictTarget::CompositeProbe {
            probe: dap_probe,
            single_probe_of_kind: false,
        };
        assert!(serial_port_matches_conflict_target(&dap_vcp, &probe_target));
        assert!(!serial_port_matches_conflict_target(
            &cp2102_a,
            &probe_target
        ));
        assert!(!serial_port_matches_conflict_target(
            &ch340_other,
            &probe_target
        ));

        // Confirmed serial mismatch MUST override single-probe family fallback!
        let other_dap_vcp = SerialPortInfo {
            port_name: "COM9".into(),
            device_id: r"USB\VID_0D28&PID_0204&MI_01\0700000199887766".into(),
            friendly_name: Some("CMSIS-DAP v2 CDC Serial Port (COM9)".into()),
        };
        let single_dap_target = SerialDeviceConflictTarget::CompositeProbe {
            probe: ProbeSelector {
                probe_kind: ProbeKind::CmsisDap,
                raw_serial: Some("07000001066eff55".into()),
            },
            single_probe_of_kind: true,
        };
        assert!(
            !serial_port_matches_conflict_target(&other_dap_vcp, &single_dap_target),
            "different verifiable USB serial must NEVER fall back to family match even when single_probe_of_kind is true"
        );

        // Windows usbccgp.sys synthesized child instance ID (contains '&') still falls back when single_probe_of_kind is true
        let parent_prefix_dap_vcp = SerialPortInfo {
            port_name: "COM10".into(),
            device_id: r"USB\VID_0D28&PID_0204&MI_01\7&1A2B3C4D&0&0001".into(),
            friendly_name: Some("CMSIS-DAP v2 CDC Serial Port (COM10)".into()),
        };
        assert!(serial_port_matches_conflict_target(
            &parent_prefix_dap_vcp,
            &single_dap_target
        ));
    }

    #[test]
    fn parses_esp_flasher_args_and_rejects_traversal_or_empty_files() {
        let raw = br#"{
            "write_flash_args": ["--flash_mode", "dio", "--flash_size", "2MB", "--flash_freq", "40m"],
            "flash_files": {
                "0x10000": "pinara_esp.bin",
                "0x1000": "bootloader/bootloader.bin",
                "0x8000": "partition_table/partition-table.bin"
            },
            "extra_esptool_args": {
                "after": "hard_reset",
                "before": "default_reset",
                "stub": true,
                "chip": "esp32"
            }
        }"#;
        let spec = parse_esp_flasher_args_json(raw).expect("valid flasher_args.json");
        assert_eq!(spec.chip, "esp32");
        assert_eq!(spec.before, "default_reset");
        assert_eq!(spec.after, "hard_reset");
        assert!(spec.stub);
        assert_eq!(
            spec.flash_files,
            vec![
                (
                    "0x1000".into(),
                    PathBuf::from("bootloader").join("bootloader.bin")
                ),
                (
                    "0x8000".into(),
                    PathBuf::from("partition_table").join("partition-table.bin")
                ),
                ("0x10000".into(), PathBuf::from("pinara_esp.bin")),
            ]
        );

        let escaped = br#"{
            "flash_files": { "0x10000": "../outside.bin" },
            "extra_esptool_args": { "chip": "esp32" }
        }"#;
        assert!(parse_esp_flasher_args_json(escaped).is_err());
    }
}
