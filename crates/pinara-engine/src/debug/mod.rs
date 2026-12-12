mod control;
mod inspection;
pub mod live;
pub mod svd_loader;

pub use crate::persistence::MAX_WATCH_EXPRESSIONS;
pub use inspection::{
    FaultInspectionSnapshot, FaultSourceResolution, FormattedMemoryRow, FrameContext,
    LocalVariable, MEMORY_DEFAULT_PAGE_SIZE, MEMORY_MAX_PAGE_SIZE, MEMORY_MIN_PAGE_SIZE,
    MemoryPageData, MemorySegment, MemoryViewMode, SVD_READ_BATCH_SIZE, StackFrame, StopId,
    StopOverview, SvdRegisterReadSpec, WATCH_DEFAULT_PAGE_SIZE, WATCH_MAX_PAGE_SIZE,
    WatchChildItem, WatchChildPage, WatchChildSegment, WatchEntrySnapshot,
    validate_readonly_expression,
};
pub mod gdb_mi;
pub use control::{
    BoundBreakpoint, BreakpointCommand, BreakpointEdit, DebugCommand, DebugControls, DebugEvent,
    RunAction, SourceLine,
};
pub use live::{
    LiveWatchResolvedTarget, LiveWatchSample, LiveWatchValueKind, MAX_LIVE_WATCH_ITEM_BYTES,
    MAX_LIVE_WATCH_ITEMS, OpenOcdTclClient, RttBridge, RttSessionConfig, RttStatus,
};
pub use svd_loader::{
    LoadedSvdCatalog, discover_local_svd_candidates, load_svd_catalog, resolve_preferred_svd_asset,
};
mod session;
mod transport;
pub use session::{
    DebugMode, DebugRequest, DebugState, RoutedDebugRequest, StopPolicy, run_debug_session,
    run_interactive_debug_session, run_interactive_debug_session_with_mi_observer,
    run_routed_interactive_debug_session, run_routed_interactive_debug_session_with_mi_observer,
    verify_multi_segment_openocd_report,
};

/// Runs the production GDB MI3 + OpenOCD Tcl/RTT command loop over supplied async MI pipes
/// and an optional OpenOCD `tcl port` endpoint (used for deterministic protocol simulation tests).
pub async fn run_simulated_inspection_session(
    session_id: pinara_core::TaskId,
    gdb_stdin: impl tokio::io::AsyncWrite + Send + 'static,
    gdb_stdout: impl tokio::io::AsyncRead + Send + 'static,
    tcl_addr: Option<std::net::SocketAddr>,
    elf_bytes: std::sync::Arc<Vec<u8>>,
    stop: tokio::sync::oneshot::Receiver<StopPolicy>,
    controls: DebugControls,
) -> Result<StopPolicy, String> {
    run_simulated_inspection_session_with_dwarf(
        session_id, gdb_stdin, gdb_stdout, tcl_addr, elf_bytes, None, stop, controls,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn run_simulated_inspection_session_with_dwarf(
    session_id: pinara_core::TaskId,
    gdb_stdin: impl tokio::io::AsyncWrite + Send + 'static,
    gdb_stdout: impl tokio::io::AsyncRead + Send + 'static,
    tcl_addr: Option<std::net::SocketAddr>,
    elf_bytes: std::sync::Arc<Vec<u8>>,
    offline_dwarf_gdb_and_elf: Option<(std::path::PathBuf, std::path::PathBuf)>,
    mut stop: tokio::sync::oneshot::Receiver<StopPolicy>,
    mut controls: DebugControls,
) -> Result<StopPolicy, String> {
    let mut gdb = transport::Gdb::from_pipes(gdb_stdin, gdb_stdout, session_id);
    let mut live = live::LiveRttController::new(tcl_addr, elf_bytes);
    if let Some((gdb_exe, elf_path)) = offline_dwarf_gdb_and_elf {
        live = live.with_offline_dwarf_resolver(gdb_exe, elf_path);
    }
    gdb.live_events = Some(controls.events.clone());
    let res = session::run_command_and_live_loop(
        &mut gdb,
        &mut live,
        &mut stop,
        &mut controls.commands,
        &controls.events,
    )
    .await;
    live.shutdown().await;
    res
}
