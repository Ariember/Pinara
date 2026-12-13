pub mod client;
pub mod derived_db;
pub mod process;
pub mod service;
pub mod sync;
pub mod transport;

pub use client::{LspClient, LspExitOutcome, LspPendingRequest, LspServerEvent};
pub use derived_db::{
    derived_target_dir, effective_cmsis_pack_root, generate_keil_derived_clangd_db,
    generate_keil_derived_clangd_db_versioned, generate_makefile_derived_clangd_db,
    generate_makefile_derived_clangd_db_versioned, generate_makefile_derived_clangd_db_with_vars,
    materialize_derived_clangd_database_sync, materialize_derived_clangd_database_versioned_sync,
    next_derived_db_generation, probe_keil_compiler_version_code_cached,
    resolve_cmsis_pack_device_compile_info_sync, resolve_cmsis_pack_device_defines_sync,
    resolve_cmsis_pack_include_dirs_sync,
};
pub use process::{LspProcessHandle, LspProcessPipes, spawn_lsp_process};
pub use service::{
    CodeGraphQuery, FunctionFlow, GraphAnchor, GraphProgress, LspFeatureOutcome, LspService,
    LspServiceEvent, LspServiceHandle, LspSessionSnapshot, LspStartSessionRequest, ProjectGraph,
    SequenceGraph,
};
pub use sync::{LspDocumentSynchronizer, LspInFlightDocumentRequest, LspValidatedResponse};
pub use transport::{LspFrameReader, LspFrameWriter};
