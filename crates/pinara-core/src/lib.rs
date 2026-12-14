pub mod artifact;
pub mod build;
pub mod code_graph;
pub mod cubemx;
pub mod diagnostics;
pub mod document;
mod document_diff;
pub mod elf_size;
pub mod error;
pub mod fault;
pub mod flash;
pub mod format;
pub mod git;
pub mod i18n;
pub mod install;
pub mod keil;
pub mod lsp;
pub mod lsp_features;
pub mod lsp_position;
pub mod lsp_sync;
pub mod makefile;
pub mod outline;
pub mod packs;
pub mod project;
pub mod serial;
pub mod serial_log;
pub mod settings;
pub mod svd;
pub mod task;
pub mod terminal;
pub mod toolchain;
pub mod tools;
pub mod workflow;
pub mod workspace;

pub use artifact::{
    BUILD_ARTIFACT_SCHEMA_VERSION, BoundFlashImage, BuildArtifact, DebugUnavailableReason,
    DiagnosticsSummary, ElfDebugInfo, ElfLoadSegment, FlashImageFormat, ProgramImageFormat,
    ProgramImageRef, ProgramImageSnapshot, ProgramMemorySegment, SourceStateSummary,
    extract_program_image_segments_from_bytes, inspect_elf_debug_sections,
    inspect_elf_load_segments, is_valid_intel_hex, parse_intel_hex_segments,
    validate_flash_image_bytes,
};
pub use build::{
    BoundedLogBuffer, BuildActionKind, BuildFailureKind, BuildLogEntry, BuildLogStream,
    BuildProviderKind, BuildRunSummary, BuildStage, BuildStatus, BuildTargetIdentity,
    ConfigureDecision, DEFAULT_BUILD_LOG_MAX_BYTES, DEFAULT_BUILD_LOG_MAX_CHARS_PER_LINE,
    DEFAULT_BUILD_LOG_MAX_LINES, DiscoveredProjectEntry, ElfFormatSummary, ElfHeaderInfo,
    KeilBuildBackendMode, LogBufferLimits, ProviderToolchainPaths, UnsavedFilesPolicy,
    classify_build_failure, default_parallel_jobs, elf_machine_name,
    normalize_relative_project_file, parse_elf_header_bytes,
};
pub use cubemx::{
    CubeMxFileRole, CubeMxRegenerationBatch, DEFAULT_CUBEMX_DEBOUNCE_MS,
    classify_cubemx_path_for_project_roots, classify_cubemx_workspace_path,
    ioc_project_roots_from_relative_iocs, is_ioc_path,
};
pub use diagnostics::{
    BuildDiagnostic, ColumnUnit, DiagnosticCollection, DiagnosticPhase, DiagnosticSeverity,
    DiagnosticSource, DiagnosticToolchainHint, MemoryOverflowDetail, RelatedDiagnosticLocation,
    diagnostic_column_to_char_index, format_display_path, normalize_lexical_path,
    parse_build_diagnostics, parse_build_diagnostics_with_hint, resolve_diagnostic_path,
    starts_with_windows_drive,
};
pub use document::{
    DiskFileMetadata, DiskFingerprint, DocumentId, DocumentLspBinding, DocumentMeta,
    ExternalChangeKind, LineEnding, LoadedDocument, TextEncoding, check_lossless_encoding,
    decode_document_auto, decode_document_with_encoding, decode_utf8_document, detect_bom,
    detect_line_ending, encode_document_bytes, sha256_hex,
};
pub use document_diff::{TextDiffSummary, summarize_text_diff};
pub use elf_size::{
    ArmlinkProgramSize, DEFAULT_TOP_SYMBOLS_LIMIT, ElfAnalyzeOptions, ElfSectionUsage,
    ElfSymbolKind, ElfSymbolUsage, FirmwareMemoryUsage, LinkerOverflowReport,
    MEMORY_WARNING_THRESHOLD_PERCENT, MemoryAlertLevel, MemoryLayoutSpec, MemoryRegionKind,
    MemoryRegionSpec, MemoryUsageDelta, RegionMemoryUsage, SectionResidencyKind,
    SymbolSourceLocation, analyze_elf_memory_usage, compute_alert_level, compute_memory_delta,
    decode_gb18030_strict, extract_linker_overflows, find_c_symbol_definition_line,
    find_c_symbol_definition_line_with_kind, format_memory_bytes, format_memory_delta,
    inspect_elf_debug_info, parse_armlink_program_size,
};
pub use error::PinaraError;
pub use fault::{
    CFSR_BFARVALID_BIT, CFSR_MMARVALID_BIT, CortexExceptionKind, ElfSymbolInfo, ExcReturnInfo,
    ExceptionStackKind, FaultAnalysisReport, FaultCauseId, FaultFlagCategory, FaultPcPrecision,
    FaultRawInputs, SCB_BFAR_ADDR, SCB_CFSR_ADDR, SCB_HFSR_ADDR, SCB_ICSR_ADDR, SCB_MMFAR_ADDR,
    SCB_SHCSR_ADDR, StackedExceptionFrame, decode_cortex_m_fault, elf_has_static_object_covering,
    find_elf_symbol, is_fault_stop, select_exception_stack_pointer,
};
pub use flash::{
    ConnectedProbe, DEFAULT_FLASH_LOG_TAIL_LINES, DEFAULT_FLASH_TIMEOUT_SECS,
    DEFAULT_PROBE_CHECK_TIMEOUT_SECS, DebugTransport, DeviceBackendKind, DeviceBackendPreference,
    DeviceBackendRouter, DeviceOperationKind, DeviceOperationRoute, DeviceProfile,
    FLASH_RECORD_SCHEMA_VERSION, FlashFailureKind, FlashOptions, FlashRecord, FlashStage,
    FlashStatus, FlashStepOutcome, MultiSegmentValidation, ObservedStLinkTarget,
    OpenOcdCommandPlan, OpenOcdDebugFlashPlan, ParsedCubeProgrammerOutput, ParsedOpenOcdOutput,
    ParsedPyOcdOutput, ProbeIdentity, ProbeKind, ProbeMatchKey, ProbeSelector,
    ProbeUsbInterfaceKind, StLinkEraseScope, StLinkMaintenanceAction,
    StLinkMaintenanceConfirmation, Stm32FamilyKind, SupportTier, TargetChipSpec,
    VerifiedProfileIds, backend_supports_external_memory, build_cube_programmer_flash_plan,
    build_cube_programmer_maintenance_plan, build_openocd_debug_args,
    build_openocd_debug_args_for_chip, build_openocd_debug_flash_plan,
    build_openocd_debug_flash_plan_in_dir, build_openocd_flash_plan,
    build_openocd_flash_plan_for_artifact, build_openocd_flash_plan_with_image,
    build_openocd_probe_plan, build_pyocd_flash_plan, build_pyocd_gdbserver_args,
    build_pyocd_probe_list_args, build_pyocd_readback_plan, build_pyocd_reset_plan,
    builtin_device_profiles, builtin_target_chips, classify_cube_programmer_failure,
    classify_flash_failure, classify_pyocd_failure, escape_openocd_tcl_string,
    evaluate_support_tier, find_device_profile, find_target_chip, infer_chip_name_from_cube_ioc,
    merge_openocd_search_dirs, normalize_openocd_path, normalize_openocd_path_in_dir,
    normalize_pyocd_pack_target, openocd_image_offset_and_type, parse_cube_programmer_output,
    parse_openocd_output, parse_pyocd_output, parse_pyocd_probe_uids, parse_stm32_dev_id,
    resolve_target_chip_with_assets, stm32_device_ids_match, validate_artifact_for_write_backend,
    validate_flash_record, validate_load_segments_for_backend, validate_load_segments_for_chip,
    validate_observed_stlink_target_for_chip, verify_pyocd_exact_probe_uid,
};
pub use format::{
    FORMAT_SETTINGS_LANGUAGES, FORMATTER_DISABLED, FORMATTER_PRESETS, FormatOutcome,
    FormatterPreset, ResolvedFormatCommand, ResolvedSelectionFormatCommand,
    SelectionFormatInputMode, SelectionFormatRange, format_code_reference,
    normalize_plain_text_paste, presets_for_language, resolve_format_command,
    resolve_selection_format_command, split_command_template,
};
pub use git::{
    GIT_GRAPH_COLORS, GitBlameLine, GitBranchInfo, GitBranchTreeRow, GitChangeKind,
    GitCommitDetail, GitCommitFileChange, GitCommitGroup, GitCommitInfo, GitCommitRef,
    GitCommitSide, GitCommitSort, GitCommitTreeRow, GitFileEntry, GitGraph, GitGraphRow,
    GitGraphSegment, GitLineStat, GitLogBranchScope, GitLogDateFilter, GitLogQuery,
    GitOperationKind, GitRefKind, GitRemoteInfo, GitRepoSnapshot, GitSelectionHistoryEntry,
    GitStashInfo, GitSyncState, GitTagInfo, GitWorktreeInfo, ParsedGitStatus, author_avatar_index,
    build_branch_tree_rows, build_commit_graph, build_commit_rows, commit_message_hint,
    format_unix_date_ymd, parse_git_blame_porcelain, parse_git_branches, parse_git_commit_files,
    parse_git_log_records, parse_git_numstat_z, parse_git_ref_decorations, parse_git_remotes,
    parse_git_selection_history, parse_git_stash_list, parse_git_status_porcelain_v2_z,
    parse_git_tags, parse_git_worktree_list_porcelain,
};
pub use i18n::{LanguagePreference, tr};
pub use install::{
    DEFAULT_INSTALL_TIMEOUT_SECS, FormatterTool, InstallJobId, InstallOutcome, InstallRecipe,
    InstallTarget, MAX_INSTALL_RECENT_LINES, PackageManagerKind, WINGET_EXIT_ALREADY_INSTALLED,
    available_recipes_for_target, classify_install_exit_code, clean_install_output_lines,
    find_recipe_by_id, recipes_for_target, recommended_recipe_for_target,
};
pub use keil::{
    DerivedCompileCommandEntry, DerivedCompileDatabasePlan, DerivedDatabaseOrigin,
    KEIL_AC5_CLANGD_SHIM_FILENAME, KeilBuildHook, KeilClangdDbInput, KeilCompilerKind,
    KeilCoreKind, KeilCpuSummary, KeilFileCompileOptions, KeilFileType, KeilFpuKind,
    KeilMemoryRange, KeilOutputKind, KeilResolvedSourceFile, KeilRteComponent, KeilRteFile,
    Uv4CompilerBanner, UvprojxGroup, UvprojxProject, UvprojxSourceFile, UvprojxTarget,
    build_keil_clangd_database, decode_uvprojx_xml_bytes, format_keil_version_code,
    keil_ac5_clangd_shim_contents, keil_version_codes_compatible, map_keil_cpu_to_clang_flags,
    parse_keil_armcc_version_code, parse_pdsc_device_compile_info, parse_uv4_compiler_banner,
    parse_uvprojx_bytes, parse_uvprojx_str, sanitize_keil_flags_for_clangd, tokenize_command_flags,
};
pub use lsp::{
    ClangdLaunchConfig, DEFAULT_LSP_KILL_GRACE_MS, DEFAULT_LSP_MAX_HEADER_BYTES,
    DEFAULT_LSP_MAX_MESSAGE_BYTES, DEFAULT_LSP_REQUEST_TIMEOUT_SECS,
    DEFAULT_LSP_SHUTDOWN_TIMEOUT_SECS, DEFAULT_LSP_STARTUP_TIMEOUT_SECS, JsonRpcError, JsonRpcId,
    JsonRpcMessage, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, LspError,
    LspFrameDecoder, LspFramingError, LspFramingLimits, LspInitializeSummary, LspLifecycleStatus,
    LspPositionEncoding, LspProcessConfig, LspSessionId, LspStderrLine, LspStderrLogBuffer,
    LspTextDocumentSyncCapabilities, LspTextDocumentSyncKind, build_initialize_params,
    encode_lsp_frame, file_uri_to_path, parse_initialize_result,
    parse_text_document_sync_capabilities, path_to_file_uri, validate_query_driver_path,
};
pub use lsp_features::{
    DerivedCompileCommandsSnapshot, LspBindingPlan, LspBindingReady, LspBindingUnavailable,
    LspCompletionItem, LspCompletionList, LspCompletionTextEdit, LspCompletionTriggerKind,
    LspDiagnosticRelatedInfo, LspDiagnosticSeverity, LspHeaderInferenceNote, LspHover,
    LspLocationLink, LspPublishDiagnosticsParams, LspPublishedDiagnostic,
    LspServerFeatureCapabilities, LspTextEdit, LspWorkDoneProgress, build_completion_params,
    build_definition_params, build_hover_params, build_references_params,
    describe_header_inference, lsp_diagnostics_to_build_diagnostics, parse_completion_response,
    parse_definition_response, parse_hover_response, parse_publish_diagnostics_params,
    parse_references_response, parse_server_feature_capabilities, parse_work_done_progress,
    plan_clangd_binding, plan_derived_clangd_binding, strip_lsp_snippet_placeholders,
};
pub use lsp_position::{
    DisplayPosition, EditorCharPosition, LineIndex, LspPosition, LspRange, TextByteEdit,
    line_byte_offset_to_display_col, line_byte_offset_to_lsp_col, line_char_index_to_byte_offset,
    line_char_index_to_lsp_col, line_display_col_to_byte_offset, line_lsp_col_to_byte_offset,
    line_lsp_col_to_char_index, snap_to_char_boundary, strip_line_terminator,
};
pub use lsp_sync::{
    DEFAULT_MAX_INCREMENTAL_EDITS_PER_CHANGE, LspDocumentStamp, LspDocumentSyncState,
    LspDocumentSyncTracker, LspFreshnessVerdict, LspOpenDocument, LspRequestKind,
    LspSyncCoalescingPolicy, LspSyncNotification, LspTargetStamp,
    LspTextDocumentContentChangeEvent, apply_lsp_content_change, build_did_change_params,
    build_did_close_params, build_did_open_params, build_did_save_params, lsp_language_id_for_path,
};
pub use makefile::{
    MakefileEvalOptions, MakefileProject, build_makefile_clangd_database, parse_makefile_bytes,
    parse_makefile_bytes_with_options, parse_makefile_str, parse_makefile_str_with_options,
    try_build_makefile_clangd_database,
};
pub use outline::{
    OutlineSymbol, OutlineSymbolKind, active_outline_index, extract_document_outline,
};
pub use packs::{
    CMSIS_PACK_INDEX_CACHE_SCHEMA_VERSION, CmsisPackCatalogEntry, CmsisPackIndex,
    DiscoveredPackRoot, PackDeviceCapabilityMatrix, PackDeviceSpec, PackFlashAlgorithm,
    PackFpuKind, PackId, PackMemoryKind, PackMemoryRegion, PackRootSource, PackSvdAsset,
    PdscPackageSummary, ProcessorSpec, SafePackAssetResolution, compare_pack_versions,
    decode_pdsc_bytes, resolve_device_from_pdsc_bytes, resolve_safe_pack_asset_path,
    summarize_pdsc_bytes,
};
pub use project::{
    CmakeArtifactModel, CmakeBuildPreset, CmakeCacheVariable, CmakeCompileCommandsStatus,
    CmakeCompileGroupModel, CmakeConfigurePreset, CmakeFileApiSnapshot, CmakeIncludePath,
    CmakePresetCatalog, CmakePresetConditionStatus, CmakePresetIssue, CmakePresetOrigin,
    CmakeTargetModel, CmakeTargetType, CmakeToolchainEntry, CmakeToolchainVerification,
    DEFAULT_BUILD_PROVIDER, ESP_IDF_PROVIDER, KEIL_UVPROJX_PROVIDER,
    LOCAL_PROJECT_CONFIG_SCHEMA_VERSION, LocalProbePreference, LocalProjectConfig,
    MAKEFILE_PROVIDER, MinimalPresetPreview, MinimalPresetSpec, PINARA_FILE_API_CLIENT,
    PROJECT_CONFIG_SCHEMA_VERSION, PROJECT_LOCAL_CONFIG_SCHEMA_VERSION, PresetIssueSeverity,
    ProjectBuildConfig, ProjectConfig, ProjectDebugConfig, ProjectDeviceConfig, ProjectFlashConfig,
    ProjectLocalConfig, ProjectSerialConfig, ToolchainConsistencyStatus, WorkspaceTrustState,
    is_elf_artifact_candidate, parse_cmake_bool,
};
pub use settings::{
    APP_SETTINGS_SCHEMA_VERSION, AppSettings, AppThemePreference, AutoSaveMode,
    DEFAULT_EDITOR_FONT_SIZE, DEFAULT_TAB_WIDTH, DEFAULT_TERMINAL_FONT_SIZE, DEFAULT_UI_FONT_SIZE,
    DEFAULT_UI_FONT_WEIGHT, MAX_BUILD_PARALLEL_JOBS, MAX_EDITOR_FONT_SIZE, MAX_TAB_WIDTH,
    MAX_TERMINAL_FONT_SIZE, MAX_UI_FONT_SIZE, MAX_UI_FONT_WEIGHT, MIN_EDITOR_FONT_SIZE,
    MIN_TAB_WIDTH, MIN_TERMINAL_FONT_SIZE, MIN_UI_FONT_SIZE, MIN_UI_FONT_WEIGHT, TreeSortOrder,
    UI_FONT_WEIGHT_STEP, VimClipboard, WorkspaceTrustResolution, normalize_text_for_save,
};
pub use svd::{
    MAX_SVD_DIM_EXPANSION, MAX_SVD_PERIPHERAL_REGISTERS, MAX_SVD_REGISTER_FIELDS, SvdAccess,
    SvdAssetRef, SvdDeviceCatalog, SvdEnumeratedValue, SvdField, SvdParseError, SvdPeripheral,
    SvdPeripheralSummary, SvdReadAction, SvdReadSafety, SvdRegister, SvdSourceOrigin,
};
pub use task::{
    OutputLimits, OutputStream, ProcessExitStatus, ProcessOutputChunk, ProcessRequest,
    ProcessResult, TaskId, TimeoutPolicy, WorkspaceEpoch, WorkspaceId,
};
pub use terminal::{
    CellFlags, CellStyle, DEFAULT_TERMINAL_SCROLLBACK_LINES, MIN_TERMINAL_COLS, MIN_TERMINAL_ROWS,
    ShellChoice, TerminalCell, TerminalColor, TerminalCursor, TerminalCursorShape,
    TerminalDetectedLink, TerminalKey, TerminalKeyMods, TerminalLinkTarget, TerminalModes,
    TerminalPoint, TerminalRow, TerminalScreen, TerminalSearchMatch, TerminalSelection,
    TerminalSize, build_windows_shells, command_words, encode_terminal_key, encode_terminal_paste,
    ordered_shell_menu_choices, program_display_name, quote_shell_word, resolve_default_shell,
    shell_commands_equal,
};
pub use toolchain::{
    CompilerFamily, CompilerProfileSpec, CubeProgrammerInstallation, DiscoveredDirAsset,
    DiscoveredPathAsset, HostToolDetection, HostToolKind, KeilDiscoveryOrigin, KeilMdkInstallation,
    KeilMdkStatus, KeilToolsIniSummary, OpenOcdInstallation, PackRequirement,
    ProfileSelectionSource, ProjectToolchainBinding, ResolvedToolchainSelection, StEcosystemReport,
    StLinkGdbServerInstallation, ToolchainRequirementSource, looks_like_filesystem_path,
    parse_compiler_version_output, parse_host_tool_version, parse_legacy_toolchain_profile_hint,
    parse_tools_ini_bytes, parse_tools_ini_str, resolve_target_toolchain_profile,
    sanitize_profile_slug,
};
pub use tools::{
    DEFAULT_TOOL_PROBE_TIMEOUT_SECS, DeviceBackendToolCandidate, DeviceBackendToolKind,
    LEGACY_USER_TOOLS_SCHEMA_VERSION_V1, MAX_TOOL_PROBE_TIMEOUT_SECS, MIN_TOOL_PROBE_TIMEOUT_SECS,
    ToolCandidate, ToolDetectionEntry, ToolKind, ToolPathSource, ToolProbeStatus,
    ToolSummaryCounts, ToolVersionDrift, ToolVersionParseResult, ToolchainProbeReport,
    USER_TOOLS_SCHEMA_VERSION, UserToolOverride, UserToolsConfig, candidate_openocd_scripts_dirs,
    compute_version_drift, parse_device_backend_tool_version, parse_tool_version,
};
pub use workflow::{
    CubeMxRefreshPlan, EspFlasherArgsSpec, PendingTrustWorkflowRequest, SerialDeviceConflictTarget,
    WorkflowAbortReason, WorkflowIntent, WorkflowProviderKind, WorkflowRunId, WorkflowRunIdentity,
    WorkflowStage, WorkflowTargetKey, parse_esp_flasher_args_json, plan_cubemx_provider_refresh,
    serial_port_matches_conflict_target, verify_fresh_build_for_device,
};
pub use workspace::{
    BreadcrumbSegment, DEFAULT_IGNORED_DIRS, DirectoryFilter, DirectoryListing, DirectoryLoadState,
    FileEntryKind, FilePathKey, FileTreeEntry, FileTreeNode, TabRecord, TabStripModel,
    WorkspaceMarkers, WorkspaceTree, active_child_in_directory, build_breadcrumb_segments,
    clean_workspace_path, folder_display_name, relative_path_components,
    relative_path_components_with_case, strip_windows_verbatim_prefix,
};
