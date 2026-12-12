use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use pinara_core::{
    BuildActionKind, BuildArtifact, BuildStatus, DeviceOperationKind, DiagnosticsSummary,
    FLASH_RECORD_SCHEMA_VERSION, FlashFailureKind, FlashOptions, FlashRecord, FlashStage,
    FlashStatus, FlashStepOutcome, PinaraError, ProbeIdentity, ProbeKind, ProbeSelector,
    SourceStateSummary, SupportTier, TaskId, ToolKind, UserToolsConfig, VerifiedProfileIds,
    WorkspaceEpoch, WorkspaceId, find_device_profile,
};
use pinara_engine::cmake::{
    BuildDirLockRegistry, CmakeBuildRequest, load_cmake_presets, run_cmake_build_pipeline,
};
use pinara_engine::flash::{
    DeviceLockRegistry, FlashEvent, FlashLogBatch, FlashRequest, ProbeCheckRequest,
    run_openocd_flash_pipeline, run_openocd_probe_check,
};
use pinara_engine::persistence::{ArtifactCaptureInput, ArtifactStore, FlashRecordStore};
use pinara_engine::process::CancelToken;
use pinara_engine::tools::{ToolDiscoveryOptions, probe_toolchains};
use tokio::sync::mpsc;

fn unique_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("pinara-flash-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

/// Minimal valid 32-bit little-endian ARM ELF header (EM_ARM = 40, ET_EXEC = 2) for offline tests.
fn minimal_arm_elf_bytes() -> Vec<u8> {
    let mut bytes = vec![0u8; 64];
    bytes[0..4].copy_from_slice(b"\x7fELF");
    bytes[4] = 1; // ELFCLASS32
    bytes[5] = 1; // ELFDATA2LSB
    bytes[6] = 1; // EV_CURRENT
    bytes[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    bytes[18..20].copy_from_slice(&40u16.to_le_bytes()); // EM_ARM
    bytes[20..24].copy_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
    bytes[24..28].copy_from_slice(&0x0800_0049u32.to_le_bytes()); // e_entry
    bytes
}

fn capture_dummy_arm_artifact(root: &Path, store: &ArtifactStore) -> BuildArtifact {
    let elf_path = root.join("dummy.elf");
    std::fs::write(&elf_path, minimal_arm_elf_bytes()).expect("write dummy arm elf");
    store
        .capture_sync(ArtifactCaptureInput {
            artifact_id: "art-f01-test".to_string(),
            workspace_root: root.to_path_buf(),
            target_identity: Some(pinara_core::BuildTargetIdentity::for_cmake(
                "Debug",
                Some("pinara_f103_minimal.elf"),
            )),
            target_id: Some("pinara_f103_minimal.elf".to_string()),
            target_name: Some("pinara_f103_minimal.elf".to_string()),
            configure_preset: "Debug".to_string(),
            build_configuration: Some("Debug".to_string()),
            toolchain_fingerprint: "arm-none-eabi-gcc-test".to_string(),
            configuration_digest: "cfg-digest".to_string(),
            build_directory: root.join("build"),
            original_elf_path: elf_path,
            build_started_at_ms: 1_000,
            build_finished_at_ms: 2_000,
            source_state: SourceStateSummary::default(),
            diagnostics: DiagnosticsSummary::default(),
            memory_layout: pinara_core::MemoryLayoutSpec::default(),
            raw_build_output: None,
            flash_image: None,
        })
        .expect("capture dummy arm artifact")
}

#[test]
fn f01_device_lock_registry_enforces_wildcard_serial_and_cross_operation_mutex() {
    let registry = DeviceLockRegistry::new();
    let any_stlink = ProbeSelector::any(ProbeKind::StLink);
    let sn_a = ProbeSelector::with_serial(ProbeKind::StLink, "37ff71064e57343680d91143");
    let sn_b = ProbeSelector::with_serial(ProbeKind::StLink, "11223344556677889900aabb");
    let any_jlink = ProbeSelector::any(ProbeKind::JLink);

    // 1. Holding a Debug lease on specific ST-LINK serial blocks Flash on same serial AND wildcard ST-LINK.
    let debug_lease = registry
        .try_acquire(
            &sn_a,
            TaskId(10),
            WorkspaceId(1),
            DeviceOperationKind::Debug,
            "GDB 源码调试",
        )
        .expect("acquire debug lease on sn_a");

    assert!(matches!(
        registry.try_acquire(
            &sn_a,
            TaskId(11),
            WorkspaceId(1),
            DeviceOperationKind::Flash,
            "烧录"
        ),
        Err(PinaraError::DeviceBusy {
            active_task_id: 10,
            ..
        })
    ));
    assert!(matches!(
        registry.try_acquire(
            &any_stlink,
            TaskId(12),
            WorkspaceId(1),
            DeviceOperationKind::ProbeCheck,
            "探针检测"
        ),
        Err(PinaraError::DeviceBusy {
            active_task_id: 10,
            ..
        })
    ));

    // 2. Distinct ST-LINK serial and distinct probe kind can run concurrently.
    let lease_b = registry
        .try_acquire(
            &sn_b,
            TaskId(13),
            WorkspaceId(2),
            DeviceOperationKind::Flash,
            "烧录板卡 B",
        )
        .expect("distinct serial sn_b must not conflict with sn_a");
    let lease_jlink = registry
        .try_acquire(
            &any_jlink,
            TaskId(14),
            WorkspaceId(3),
            DeviceOperationKind::Flash,
            "烧录 J-Link",
        )
        .expect("different probe kind must not conflict");
    assert_eq!(registry.active_leases().len(), 3);

    // 3. Releasing leases clears conflicts cleanly via RAII Drop.
    drop(debug_lease);
    drop(lease_b);
    let wildcard_lease = registry
        .try_acquire(
            &any_stlink,
            TaskId(15),
            WorkspaceId(1),
            DeviceOperationKind::Flash,
            "烧录默认 ST-LINK",
        )
        .expect("acquire wildcard ST-LINK after both ST-LINK leases dropped");

    // Wildcard lease now blocks specific serial too.
    assert!(matches!(
        registry.try_acquire(
            &sn_a,
            TaskId(16),
            WorkspaceId(1),
            DeviceOperationKind::Debug,
            "附加调试"
        ),
        Err(PinaraError::DeviceBusy {
            active_task_id: 15,
            ..
        })
    ));

    drop(wildcard_lease);
    drop(lease_jlink);
    assert!(registry.active_leases().is_empty());
}

#[tokio::test]
async fn f01_flash_pipeline_rejects_corrupted_hash_modified_source_and_busy_probe() {
    let root = unique_temp_dir("guards");
    let artifact_store = ArtifactStore::new(root.join("artifacts"));
    let record_store = FlashRecordStore::new(root.join("flash_records"));
    let locks = DeviceLockRegistry::new();
    let profile = find_device_profile(VerifiedProfileIds::STM32F103_MD_STLINK).unwrap();

    // Case 1: Modified during build must stop before touching OpenOCD.
    let mut modified_artifact = capture_dummy_arm_artifact(&root, &artifact_store);
    modified_artifact.source_state.modified_during_build = true;
    let outcome = run_openocd_flash_pipeline(
        FlashRequest {
            task_id: TaskId(101),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact: modified_artifact.clone(),
            openocd_executable: PathBuf::from("nonexistent_openocd_never_spawned.exe"),
            extra_search_dirs: Vec::new(),
            profile: profile.clone(),
            probe_selector: ProbeSelector::any(ProbeKind::StLink),
            options: FlashOptions::default(),
        },
        &locks,
        Some(&artifact_store),
        Some(&record_store),
        CancelToken::new(),
        None,
        None,
    )
    .await;
    assert_eq!(outcome.record.status, FlashStatus::Failed);
    assert_eq!(
        outcome.record.failure_kind,
        Some(FlashFailureKind::ArtifactIntegrityMismatch)
    );
    assert!(outcome.process_result.is_none());

    // Case 2: Probe held by an active Debug lease must return ProbeBusy without spawning OpenOCD.
    let mut clean_artifact = modified_artifact;
    clean_artifact.source_state.modified_during_build = false;
    let debug_lease = locks
        .try_acquire(
            &ProbeSelector::any(ProbeKind::StLink),
            TaskId(200),
            WorkspaceId(1),
            DeviceOperationKind::Debug,
            "真机调试中",
        )
        .expect("hold debug lease");
    let busy_outcome = run_openocd_flash_pipeline(
        FlashRequest {
            task_id: TaskId(102),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact: clean_artifact.clone(),
            openocd_executable: PathBuf::from("nonexistent_openocd_never_spawned.exe"),
            extra_search_dirs: Vec::new(),
            profile: profile.clone(),
            probe_selector: ProbeSelector::with_serial(ProbeKind::StLink, "37FF7106"),
            options: FlashOptions::default(),
        },
        &locks,
        Some(&artifact_store),
        Some(&record_store),
        CancelToken::new(),
        None,
        None,
    )
    .await;
    assert_eq!(busy_outcome.record.status, FlashStatus::Failed);
    assert_eq!(
        busy_outcome.record.failure_kind,
        Some(FlashFailureKind::ProbeBusy)
    );
    assert!(busy_outcome.process_result.is_none());
    drop(debug_lease);

    // Case 3: Corrupted snapshot bytes on disk must fail SHA-256 verification before spawning OpenOCD.
    let mut tampered = std::fs::read(&clean_artifact.snapshot_elf_path).unwrap();
    tampered[32] ^= 0xFF;
    std::fs::write(&clean_artifact.snapshot_elf_path, &tampered).unwrap();
    let corrupt_outcome = run_openocd_flash_pipeline(
        FlashRequest {
            task_id: TaskId(103),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact: clean_artifact,
            openocd_executable: PathBuf::from("nonexistent_openocd_never_spawned.exe"),
            extra_search_dirs: Vec::new(),
            profile,
            probe_selector: ProbeSelector::any(ProbeKind::StLink),
            options: FlashOptions::default(),
        },
        &locks,
        Some(&artifact_store),
        Some(&record_store),
        CancelToken::new(),
        None,
        None,
    )
    .await;
    assert_eq!(corrupt_outcome.record.status, FlashStatus::Failed);
    assert_eq!(
        corrupt_outcome.record.failure_kind,
        Some(FlashFailureKind::ArtifactIntegrityMismatch)
    );
    assert!(corrupt_outcome.process_result.is_none());
    assert!(locks.active_leases().is_empty());

    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[tokio::test]
async fn f01_flash_pipeline_rejects_unverified_exit_zero_and_cancels_hanging_process() {
    let root = unique_temp_dir("shim");
    let artifact_store = ArtifactStore::new(root.join("artifacts"));
    let artifact = capture_dummy_arm_artifact(&root, &artifact_store);
    let locks = DeviceLockRegistry::new();
    let profile = find_device_profile(VerifiedProfileIds::STM32F103_MD_STLINK).unwrap();

    let scripts_dir = root.join("scripts");
    std::fs::create_dir_all(scripts_dir.join("target")).unwrap();
    std::fs::create_dir_all(scripts_dir.join("interface")).unwrap();

    // Shim 1: Exits 0 after Programming Finished, but intentionally omits `** Verified OK **`.
    let fake_no_verify = root.join("fake_openocd_no_verify.cmd");
    std::fs::write(
        &fake_no_verify,
        "@echo off\r\necho ** Programming Started ** 1>&2\r\necho ** Programming Finished ** 1>&2\r\nexit /b 0\r\n",
    )
    .unwrap();

    let unverified = run_openocd_flash_pipeline(
        FlashRequest {
            task_id: TaskId(301),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact: artifact.clone(),
            openocd_executable: fake_no_verify,
            extra_search_dirs: vec![scripts_dir.clone()],
            profile: profile.clone(),
            probe_selector: ProbeSelector::any(ProbeKind::StLink),
            options: FlashOptions {
                verify: true,
                reset_and_run: true,
                allow_modified_during_build: false,
                timeout_secs: 15,
            },
        },
        &locks,
        Some(&artifact_store),
        None,
        CancelToken::new(),
        None,
        None,
    )
    .await;
    assert_eq!(unverified.record.status, FlashStatus::Failed);
    assert_eq!(
        unverified.record.failure_kind,
        Some(FlashFailureKind::VerifyFailed)
    );
    assert!(!unverified.record.is_verified_success());
    assert!(locks.active_leases().is_empty());

    // Explicit failures must stop the workflow even with all success markers and exit code zero.
    for (marker, failure_kind, failed_step) in [
        (
            "Programming Failed",
            FlashFailureKind::ProgramWriteFailed,
            0,
        ),
        ("Verify Failed", FlashFailureKind::VerifyFailed, 1),
        ("Reset Failed", FlashFailureKind::ResetFailed, 2),
    ] {
        let shim = root.join("fake_openocd_explicit_failure.cmd");
        std::fs::write(
            &shim,
            format!(
                "@echo off\r\necho ** Programming Started ** 1>&2\r\necho ** Programming Finished ** 1>&2\r\necho ** Verify Started ** 1>&2\r\necho ** Verified OK ** 1>&2\r\necho ** Resetting Target ** 1>&2\r\necho ** {marker} ** 1>&2\r\nexit /b 0\r\n"
            ),
        )
        .unwrap();
        let record_store = FlashRecordStore::new(root.join(format!("records-{failed_step}")));
        let (event_tx, mut event_rx) = mpsc::channel(64);
        let outcome = run_openocd_flash_pipeline(
            FlashRequest {
                task_id: TaskId(303 + failed_step as u64),
                workspace_id: WorkspaceId(1),
                workspace_epoch: WorkspaceEpoch(1),
                workspace_root: root.clone(),
                artifact: artifact.clone(),
                openocd_executable: shim,
                extra_search_dirs: vec![scripts_dir.clone()],
                profile: profile.clone(),
                probe_selector: ProbeSelector::any(ProbeKind::StLink),
                options: FlashOptions {
                    verify: true,
                    reset_and_run: true,
                    ..FlashOptions::default()
                },
            },
            &locks,
            Some(&artifact_store),
            Some(&record_store),
            CancelToken::new(),
            Some(event_tx),
            None,
        )
        .await;
        assert!(matches!(
            outcome.process_result.as_ref().unwrap().status,
            pinara_core::ProcessExitStatus::Exited(0)
        ));
        assert_eq!(outcome.record.status, FlashStatus::Failed, "{marker}");
        assert_eq!(outcome.record.failure_kind, Some(failure_kind));
        let mut expected = [FlashStepOutcome::Succeeded; 3];
        expected[failed_step] = FlashStepOutcome::Failed;
        assert_eq!(
            [
                outcome.record.program_outcome,
                outcome.record.verify_outcome,
                outcome.record.reset_outcome,
            ],
            expected
        );
        assert!(!outcome.record.is_verified_success());
        assert!(outcome.record.failure_message.is_some());
        let records = record_store.list_all_sync().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].status, FlashStatus::Failed);
        assert!(!records[0].is_verified_success());
        let mut finished = false;
        while let Ok(event) = event_rx.try_recv() {
            if let FlashEvent::Finished(result) = event {
                assert_eq!(result.record.status, FlashStatus::Failed);
                assert!(!result.record.is_verified_success());
                finished = true;
            }
        }
        assert!(finished);
        assert!(locks.active_leases().is_empty());
    }

    // Shim 2: Long-running process cancelled mid-flight -> must kill process tree & release device lock.
    let hanging_shim = root.join("fake_openocd_hang.cmd");
    std::fs::write(
        &hanging_shim,
        "@echo off\r\necho ** Programming Started ** 1>&2\r\nping -n 30 127.0.0.1 >nul\r\n",
    )
    .unwrap();

    let cancel = CancelToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        cancel_trigger.cancel();
    });

    let cancelled = run_openocd_flash_pipeline(
        FlashRequest {
            task_id: TaskId(302),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: root.clone(),
            artifact,
            openocd_executable: hanging_shim,
            extra_search_dirs: vec![scripts_dir],
            profile,
            probe_selector: ProbeSelector::any(ProbeKind::StLink),
            options: FlashOptions::default(),
        },
        &locks,
        Some(&artifact_store),
        None,
        cancel,
        None,
        None,
    )
    .await;
    assert_eq!(cancelled.record.status, FlashStatus::Cancelled);
    assert_eq!(
        cancelled.record.failure_kind,
        Some(FlashFailureKind::Cancelled)
    );
    assert!(locks.active_leases().is_empty());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn f01_flash_record_store_persists_scopes_and_prunes() {
    let root = unique_temp_dir("store");
    let store = FlashRecordStore::new(root.join("records")).with_max_records(2);

    let mk = |id: &str, ws: &str, finished: u64| FlashRecord {
        schema_version: FLASH_RECORD_SCHEMA_VERSION,
        record_id: id.to_string(),
        task_id: finished,
        workspace_root: PathBuf::from(ws),
        artifact_id: format!("art-{id}"),
        snapshot_elf_path: PathBuf::from("E:/cache/test.elf"),
        elf_sha256: "deadbeef".to_string(),
        elf_byte_len: 328,
        profile_id: VerifiedProfileIds::STM32F103_MD_STLINK.to_string(),
        profile_display_name: "STM32F103".to_string(),
        support_tier: SupportTier::Verified,
        probe_identity: ProbeIdentity {
            probe_kind: ProbeKind::StLink,
            requested_serial: None,
            firmware_version: Some("STLINK V2J46S7".to_string()),
            vid_pid: Some("0483:3748".to_string()),
        },
        openocd_path: PathBuf::from("openocd.exe"),
        openocd_args: vec!["-f".to_string(), "interface/stlink.cfg".to_string()],
        backend_kind: pinara_core::DeviceBackendKind::OpenOcd,
        chip_id: Some("stm32f103_md".to_string()),
        program_image_path: None,
        program_image_sha256: None,
        program_image_byte_len: None,
        program_image_format: None,
        program_image_base_address: None,
        started_at_ms: finished - 10,
        finished_at_ms: finished,
        duration_ms: 10,
        status: FlashStatus::Succeeded,
        failure_kind: None,
        failure_message: None,
        program_outcome: FlashStepOutcome::Succeeded,
        verify_outcome: FlashStepOutcome::Succeeded,
        reset_outcome: FlashStepOutcome::Succeeded,
        observed_voltage_v: Some(3.21),
        observed_device_id: Some("0x00006410".to_string()),
        observed_flash_size_kib: Some(64),
        backend_log_tail: vec!["** Verified OK **".to_string()],
        backend_log_truncated: false,
    };

    store.save_sync(&mk("r1", "E:/ws_a", 100)).unwrap();
    store.save_sync(&mk("r2", "E:/ws_b", 200)).unwrap();
    store.save_sync(&mk("r3", "E:/ws_a", 300)).unwrap();

    // Retention limit = 2 -> r1 pruned, r3 & r2 retained newest-first.
    let all = store.list_all_sync().unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].record_id, "r3");
    assert_eq!(all[1].record_id, "r2");

    let latest_a = store
        .latest_for_workspace_sync(Path::new("E:/ws_a"))
        .unwrap()
        .expect("ws_a latest");
    assert_eq!(latest_a.record_id, "r3");
    assert!(latest_a.is_verified_success());

    let _ = std::fs::remove_dir_all(&root);
}

/// Real hardware end-to-end verification on connected STM32F103 (64 KiB) + ST-LINK/V2:
/// Run with:
/// `cargo test -p pinara-engine --test flash_openocd --locked -- --ignored --nocapture`
#[tokio::test]
#[ignore = "requires connected ST-LINK/V2 + STM32F103 (64 KiB) hardware board"]
async fn f01_real_stm32f103_build_capture_probe_flash_verify_and_wrong_target_guard() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let fixture_dir = repo_root
        .join("fixtures")
        .join("projects")
        .join("stm32f103_minimal_c");
    assert!(
        fixture_dir.join("CMakeLists.txt").is_file(),
        "missing stm32f103_minimal_c fixture"
    );

    // 1. Discover real local toolchains via Pinara's own tools module.
    let probe_report = probe_toolchains(
        &UserToolsConfig::default(),
        ToolDiscoveryOptions::for_working_dir(fixture_dir.clone()),
        CancelToken::new(),
    )
    .await;
    let cmake_path = probe_report
        .entries
        .get(&ToolKind::Cmake)
        .and_then(|e| e.active.as_ref())
        .filter(|c| c.status.is_available())
        .map(|c| c.path.clone())
        .expect("real cmake must be available");
    let openocd_path = probe_report
        .entries
        .get(&ToolKind::OpenOcd)
        .and_then(|e| e.active.as_ref())
        .filter(|c| c.status.is_available())
        .map(|c| c.path.clone())
        .expect("real openocd must be available");

    // 2. Build STM32F103 fixture via Pinara's real CMake pipeline & capture verified ELF snapshot.
    let temp_state = unique_temp_dir("real-hw");
    let artifact_store = ArtifactStore::new(temp_state.join("artifacts"));
    let record_store = FlashRecordStore::new(temp_state.join("flash_records"));
    let build_locks = BuildDirLockRegistry::new();
    let device_locks = DeviceLockRegistry::new();

    let catalog = load_cmake_presets(&fixture_dir)
        .await
        .expect("load stm32f103 presets");
    let debug_preset = catalog
        .configure_presets
        .iter()
        .find(|p| p.name == "Debug")
        .cloned()
        .expect("Debug configure preset");

    let mut build_req = CmakeBuildRequest::new(
        TaskId(9001),
        WorkspaceId(1),
        WorkspaceEpoch(1),
        BuildActionKind::Build,
        cmake_path,
        fixture_dir.clone(),
        debug_preset,
    );
    build_req.artifact_store = Some(artifact_store.clone());

    let (build_evt_tx, _build_evt_rx) = mpsc::unbounded_channel();
    let (build_log_tx, _build_log_rx) = mpsc::channel(64);
    let build_outcome = run_cmake_build_pipeline(
        build_req,
        build_locks,
        CancelToken::new(),
        build_evt_tx,
        build_log_tx,
    )
    .await;
    assert_eq!(
        build_outcome.summary.status,
        BuildStatus::Succeeded,
        "STM32F103 build failed: {:?}",
        build_outcome.summary
    );
    let artifact = build_outcome
        .summary
        .artifact
        .expect("BuildArtifact snapshot must be captured");
    assert!(artifact.snapshot_elf_path.is_file());
    assert!(artifact.supports_full_source_debug());

    // 3. Read-only SWD probe check on real STM32F103 board.
    let f103_profile = find_device_profile(VerifiedProfileIds::STM32F103_MD_STLINK).unwrap();
    let probe_outcome = run_openocd_probe_check(
        ProbeCheckRequest {
            task_id: TaskId(9002),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            working_dir: fixture_dir.clone(),
            openocd_executable: openocd_path.clone(),
            extra_search_dirs: Vec::new(),
            profile: f103_profile.clone(),
            probe_selector: ProbeSelector::any(ProbeKind::StLink),
            timeout_secs: 20,
        },
        &device_locks,
        CancelToken::new(),
    )
    .await;
    assert!(
        probe_outcome.connected,
        "probe check failed: {:?} {:?}",
        probe_outcome.failure_kind, probe_outcome.failure_message
    );
    assert_eq!(
        probe_outcome.parsed_output.device_id.as_deref(),
        Some("0x00006410")
    );
    assert_eq!(probe_outcome.parsed_output.flash_size_kib, Some(64));
    assert!(probe_outcome.parsed_output.target_voltage_v.unwrap_or(0.0) > 2.5);
    assert!(device_locks.active_leases().is_empty());

    // 4. Verify live Debug/Flash mutual exclusion before flashing.
    let debug_lease = device_locks
        .try_acquire(
            &ProbeSelector::any(ProbeKind::StLink),
            TaskId(9003),
            WorkspaceId(1),
            DeviceOperationKind::Debug,
            "模拟活跃调试会话",
        )
        .expect("acquire debug lease");
    let blocked = run_openocd_flash_pipeline(
        FlashRequest {
            task_id: TaskId(9004),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: fixture_dir.clone(),
            artifact: artifact.clone(),
            openocd_executable: openocd_path.clone(),
            extra_search_dirs: Vec::new(),
            profile: f103_profile.clone(),
            probe_selector: ProbeSelector::any(ProbeKind::StLink),
            options: FlashOptions::default(),
        },
        &device_locks,
        Some(&artifact_store),
        Some(&record_store),
        CancelToken::new(),
        None,
        None,
    )
    .await;
    assert_eq!(
        blocked.record.failure_kind,
        Some(FlashFailureKind::ProbeBusy)
    );
    drop(debug_lease);

    // 5. Real OpenOCD flash + verify + reset on live STM32F103 board!
    let (evt_tx, mut evt_rx) = mpsc::channel::<FlashEvent>(32);
    let (log_tx, mut log_rx) = mpsc::channel::<FlashLogBatch>(64);
    let flash_outcome = run_openocd_flash_pipeline(
        FlashRequest {
            task_id: TaskId(9005),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: fixture_dir.clone(),
            artifact: artifact.clone(),
            openocd_executable: openocd_path.clone(),
            extra_search_dirs: Vec::new(),
            profile: f103_profile,
            probe_selector: ProbeSelector::any(ProbeKind::StLink),
            options: FlashOptions::default(),
        },
        &device_locks,
        Some(&artifact_store),
        Some(&record_store),
        CancelToken::new(),
        Some(evt_tx),
        Some(log_tx),
    )
    .await;

    assert!(
        flash_outcome.record.is_verified_success(),
        "real hardware flash failed: {:?} {:?}\nlog:\n{}",
        flash_outcome.record.failure_kind,
        flash_outcome.record.failure_message,
        flash_outcome.record.backend_log_tail.join("\n")
    );
    assert_eq!(
        flash_outcome.record.reset_outcome,
        FlashStepOutcome::Succeeded
    );
    assert_eq!(
        flash_outcome.record.observed_device_id.as_deref(),
        Some("0x00006410")
    );
    assert_eq!(flash_outcome.record.observed_flash_size_kib, Some(64));
    assert!(flash_outcome.record_persisted_path.is_some());
    assert!(device_locks.active_leases().is_empty());

    // Drain events and confirm real stage progression.
    let mut stages = Vec::new();
    let mut saw_finished = false;
    while let Ok(ev) = evt_rx.try_recv() {
        match ev {
            FlashEvent::StageChanged(st) => stages.push(st),
            FlashEvent::Finished(_) => saw_finished = true,
        }
    }
    assert!(saw_finished);
    assert!(stages.contains(&FlashStage::VerifyingArtifact));
    assert!(stages.contains(&FlashStage::AcquiringDevice));
    assert!(stages.contains(&FlashStage::ConnectingProbe));
    assert!(stages.contains(&FlashStage::Programming));
    assert!(stages.contains(&FlashStage::VerifyingFlash));
    assert!(stages.contains(&FlashStage::ResettingTarget));
    assert!(stages.contains(&FlashStage::Finished));

    let mut received_log_chunks = 0usize;
    while let Ok(batch) = log_rx.try_recv() {
        received_log_chunks += batch.chunks.len();
    }
    assert!(
        received_log_chunks > 0,
        "expected streamed OpenOCD log chunks"
    );

    // Verify FlashRecord persisted cleanly to disk.
    let persisted = record_store
        .latest_for_workspace_sync(&fixture_dir)
        .unwrap()
        .expect("persisted flash record");
    assert_eq!(persisted.artifact_id, artifact.artifact_id);
    assert_eq!(persisted.elf_sha256, artifact.elf_sha256);
    assert!(persisted.is_verified_success());

    // 6. Wrong-target profile guard (STM32F4 target script against STM32F103 board):
    // must fail cleanly and NEVER claim verified success.
    let wrong_profile =
        find_device_profile(VerifiedProfileIds::STM32F4X_STLINK_EXPERIMENTAL).unwrap();
    let wrong_target = run_openocd_flash_pipeline(
        FlashRequest {
            task_id: TaskId(9006),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: fixture_dir.clone(),
            artifact,
            openocd_executable: openocd_path,
            extra_search_dirs: Vec::new(),
            profile: wrong_profile,
            probe_selector: ProbeSelector::any(ProbeKind::StLink),
            options: FlashOptions::default(),
        },
        &device_locks,
        Some(&artifact_store),
        Some(&record_store),
        CancelToken::new(),
        None,
        None,
    )
    .await;
    assert_eq!(wrong_target.record.status, FlashStatus::Failed);
    assert!(!wrong_target.record.is_verified_success());
    assert!(matches!(
        wrong_target.record.failure_kind,
        Some(
            FlashFailureKind::FlashAlgorithmOrTargetMismatch
                | FlashFailureKind::TargetPowerOrConfigMismatch
                | FlashFailureKind::SwdConnectionFailed
        )
    ));
    assert!(device_locks.active_leases().is_empty());

    let _ = std::fs::remove_dir_all(&temp_state);
}
