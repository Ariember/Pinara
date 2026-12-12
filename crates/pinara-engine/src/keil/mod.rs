pub mod ninja_gen;
pub mod uv4_runner;

use std::path::PathBuf;
use std::time::Duration;

use pinara_core::{
    BuildActionKind, KeilBuildBackendMode, ProviderToolchainPaths, TaskId, UvprojxProject,
    UvprojxTarget, WorkspaceEpoch, WorkspaceId, WorkspaceTrustState,
};
use tokio::sync::mpsc;

use crate::cmake::{BuildDirLockRegistry, BuildEvent, BuildLogBatch, BuildRunOutcome};
use crate::persistence::ArtifactStore;
use crate::process::CancelToken;

pub use ninja_gen::{
    KeilNinjaAdmission, KeilNinjaPlan, evaluate_keil_ninja_admission, generate_keil_build_ninja,
    run_keil_derived_ninja_pipeline,
};
pub use uv4_runner::{
    DEFAULT_KEIL_BUILD_TIMEOUT, Uv4ExitVerdict, detect_uv4_invoked_compiler_line,
    map_uv4_exit_code, run_keil_uv4_pipeline,
};

/// Unified build request for a Keil `.uvprojx` `<Target>` (`B2-03` P0 `UV4 -b` or `B2-06` P1 derived Ninja).
#[derive(Debug, Clone)]
pub struct KeilBuildRequest {
    pub task_id: TaskId,
    pub workspace_id: WorkspaceId,
    pub workspace_epoch: WorkspaceEpoch,
    pub trust_state: WorkspaceTrustState,
    pub action: BuildActionKind,
    pub backend_mode: KeilBuildBackendMode,
    pub workspace_root: PathBuf,
    pub project: UvprojxProject,
    pub target: UvprojxTarget,
    pub toolchains: ProviderToolchainPaths,
    pub parallel_jobs: usize,
    pub build_timeout: Duration,
    pub log_batch_interval: Duration,
    pub artifact_store: Option<ArtifactStore>,
    pub memory_layout: pinara_core::MemoryLayoutSpec,
    pub flash_config: Option<pinara_core::ProjectFlashConfig>,
}

/// Dispatches a Keil `.uvprojx` build:
/// - In `KeilBuildBackendMode::Uv4` (P0 default), runs `UV4.exe -b/-r` directly;
/// - In `KeilBuildBackendMode::DerivedNinja` (P1 opt-in), runs static pre-flight admission first:
///   if unsupported features exist, routes to `UV4 -b` *before* starting Ninja; once Ninja starts,
///   NEVER silently re-runs `UV4 -b` on failure (Red Line #8).
pub async fn run_keil_build_pipeline(
    request: KeilBuildRequest,
    lock_registry: BuildDirLockRegistry,
    cancel: CancelToken,
    event_tx: mpsc::UnboundedSender<BuildEvent>,
    log_tx: mpsc::Sender<BuildLogBatch>,
) -> BuildRunOutcome {
    match request.backend_mode {
        KeilBuildBackendMode::Uv4 => {
            run_keil_uv4_pipeline(request, lock_registry, cancel, event_tx, log_tx).await
        }
        KeilBuildBackendMode::DerivedNinja => {
            run_keil_derived_ninja_pipeline(request, lock_registry, cancel, event_tx, log_tx).await
        }
    }
}
