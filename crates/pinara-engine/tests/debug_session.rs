use std::{path::PathBuf, process::Command, time::Duration};

use pinara_core::{
    BuildArtifact, DeviceOperationKind, DeviceProfile, ProbeSelector, TaskId, VerifiedProfileIds,
    WorkspaceId, find_device_profile,
};
use pinara_engine::{
    debug::{
        DebugControls, DebugEvent, DebugMode, DebugRequest, DebugState, StopPolicy,
        run_debug_session, run_interactive_debug_session,
    },
    flash::{DeviceLockRegistry, enumerate_probes},
    persistence::ArtifactStore,
};
use tokio::sync::{mpsc, oneshot};

async fn fixture_probe() -> (DeviceProfile, ProbeSelector) {
    let id = std::env::var("PINARA_TEST_F103_PROFILE")
        .unwrap_or_else(|_| VerifiedProfileIds::STM32F103_MD_STLINK.into());
    assert!(matches!(
        id.as_str(),
        VerifiedProfileIds::STM32F103_MD_STLINK | "stm32f103_md_cmsis_dap"
    ));
    let profile = find_device_profile(&id).unwrap();
    let devices = enumerate_probes().await.unwrap();
    let selector = devices.select(profile.probe_kind, None).unwrap().clone();
    (profile, selector)
}

async fn exercise(
    artifact: &BuildArtifact,
    mode: DebugMode,
    ready: DebugState,
    policy: StopPolicy,
) -> Vec<DebugState> {
    exercise_end(artifact, mode, ready, Some(policy)).await
}

async fn exercise_end(
    artifact: &BuildArtifact,
    mode: DebugMode,
    ready: DebugState,
    policy: Option<StopPolicy>,
) -> Vec<DebugState> {
    let locks = DeviceLockRegistry::new();
    let store = ArtifactStore::new(
        artifact
            .snapshot_elf_path
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .into(),
    );
    let (events, mut rx) = mpsc::unbounded_channel();
    let (stop, control) = oneshot::channel();
    let mut stop = Some(stop);
    let (profile, probe_selector) = fixture_probe().await;
    let request = DebugRequest {
        task_id: TaskId(2),
        workspace_id: WorkspaceId(2),
        profile_id: profile.id,
        probe_selector: probe_selector.clone(),
        artifact: artifact.clone(),
        openocd: "openocd".into(),
        openocd_scripts_dirs: Vec::new(),
        gdb: "arm-none-eabi-gdb".into(),
        mode,
    };
    let registry = locks.clone();
    let job = tokio::spawn(async move {
        run_debug_session(request, &registry, &store, control, events).await
    });
    let mut states = Vec::new();
    while let Some(state) = tokio::time::timeout(Duration::from_secs(40), rx.recv())
        .await
        .unwrap()
    {
        states.push(state);
        if state == ready {
            // Refresh while OpenOCD owns the probe; the session must still detach with
            // the requested run state. Windows may refuse to reopen the busy adapter.
            let live = enumerate_probes().await.unwrap();
            if probe_selector.probe_kind == pinara_core::ProbeKind::StLink {
                assert!(live.probes.contains(&probe_selector) || !live.warnings.is_empty());
            }
            assert!(
                locks
                    .try_acquire(
                        &probe_selector,
                        TaskId(3),
                        WorkspaceId(2),
                        DeviceOperationKind::Flash,
                        "flash"
                    )
                    .is_err()
            );
            match policy {
                Some(policy) => stop.take().unwrap().send(policy).unwrap(),
                None => terminate_owned_server(),
            }
        }
    }
    let outcome = job.await.unwrap();
    eprintln!("{states:?} -> {outcome:?}");
    if let Some(policy) = policy {
        assert_eq!(outcome.unwrap(), policy);
        assert!(stop.is_none());
    } else {
        assert!(outcome.is_err());
        assert!(states.contains(&DebugState::Disconnected));
    }
    assert!(locks.active_leases().is_empty());
    assert!(states.ends_with(&[DebugState::Stopping, DebugState::Idle]));
    states
}

fn terminate_owned_server() {
    let script = format!(
        r#"$p = @(Get-CimInstance Win32_Process -Filter "ParentProcessId = {} AND Name = 'openocd.exe'"); if ($p.Count -ne 1) {{ exit 1 }}; Stop-Process -Id $p[0].ProcessId -ErrorAction Stop"#,
        std::process::id()
    );
    assert!(
        Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", &script])
            .status()
            .unwrap()
            .success()
    );
}

// Independent SWD observer: init alone leaves the MCU in its existing run state.
async fn observe(running: bool) {
    let (profile, selector) = fixture_probe().await;
    let args =
        pinara_core::flash::build_common_openocd_prefix_args(&profile, &selector, &[]).unwrap();
    let output = Command::new("openocd").args(args).args([
        "-c", r#"init; poll; echo [stm32f1x.cpu curstate]; echo "MAGIC=[read_memory 0x20000000 32 1]"; echo "TICK=[read_memory 0x20000004 32 1]"; sleep 150; echo "TICK=[read_memory 0x20000004 32 1]"; shutdown"#,
    ]).output().unwrap();
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{log}");
    let values = |addr: &str| {
        log.lines()
            .filter_map(|line| line.trim().strip_prefix(addr))
            .map(|s| u32::from_str_radix(s.trim(), 16).unwrap())
            .collect::<Vec<_>>()
    };
    let ticks = values("TICK=0x");
    eprintln!("expected running={running}, g_tick_count={ticks:?}");
    assert_eq!(values("MAGIC=0x"), [0x50494e41], "{log}");
    assert_eq!(ticks.len(), 2, "{log}");
    assert_eq!(ticks[0] != ticks[1], running, "{log}");
    assert!(
        log.lines()
            .any(|l| l.trim() == if running { "running" } else { "halted" }),
        "{log}"
    );
}

fn fixture_artifact() -> BuildArtifact {
    let record = PathBuf::from(
        std::env::var_os("PINARA_D02_ARTIFACT")
            .expect("set PINARA_D02_ARTIFACT to the F103 fixture artifact record"),
    );
    let artifact: BuildArtifact = serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    assert_eq!(
        artifact.target_name.as_deref(),
        Some("pinara_f103_minimal.elf")
    );
    artifact
}

#[tokio::test]
#[ignore = "attaches to the F103 fixture, downloads its selected ELF and leaves it running"]
async fn d02_live_session() {
    let artifact = fixture_artifact();
    use DebugState::*;
    let attach = exercise(
        &artifact,
        DebugMode::AttachAndHalt,
        Halted,
        StopPolicy::KeepHalted,
    )
    .await;
    assert_eq!(attach, [Preparing, Connecting, Halted, Stopping, Idle]);
    observe(false).await;
    let launch = exercise(
        &artifact,
        DebugMode::Launch {
            stop_at: Some("main".into()),
        },
        Halted,
        StopPolicy::Resume,
    )
    .await;
    assert!(
        launch
            .windows(3)
            .any(|s| s == [Programming, Verifying, Verified])
    );
    observe(true).await;
    let run = exercise(
        &artifact,
        DebugMode::Launch { stop_at: None },
        Running,
        StopPolicy::KeepHalted,
    )
    .await;
    assert!(run.contains(&Verifying));
    observe(false).await;
    exercise(
        &artifact,
        DebugMode::Launch {
            stop_at: Some("pinara_absent_entry".into()),
        },
        EntryUnavailable,
        StopPolicy::Resume,
    )
    .await;
    for _ in 0..16 {
        exercise(
            &artifact,
            DebugMode::AttachAndHalt,
            Halted,
            StopPolicy::Resume,
        )
        .await;
    }
    #[cfg(windows)]
    exercise_end(&artifact, DebugMode::AttachAndHalt, Halted, None).await;
    exercise(
        &artifact,
        DebugMode::AttachAndHalt,
        Halted,
        StopPolicy::Resume,
    )
    .await;
    observe(true).await;
}

#[tokio::test]
#[ignore = "exercises real F103 hardware breakpoint limits on the running fixture"]
async fn d03_breakpoint_binding_failures() {
    use pinara_engine::debug::{
        BreakpointCommand, BreakpointEdit, DebugCommand, RunAction, SourceLine,
    };
    let artifact = fixture_artifact();
    let source = |file: &str, line| SourceLine {
        path: artifact.workspace_root.join(file),
        line,
    };
    let missing = source("CMakeLists.txt", 1);
    let blank = source("main.c", 21);
    let initial = [missing.clone(), blank.clone()]
        .into_iter()
        .chain([11, 12, 13, 18, 19, 22, 25].map(|line| source("main.c", line)))
        .collect();
    let locks = DeviceLockRegistry::new();
    let store = ArtifactStore::new(
        artifact
            .snapshot_elf_path
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .into(),
    );
    let (profile, probe_selector) = fixture_probe().await;
    let request = DebugRequest {
        task_id: TaskId(3),
        workspace_id: WorkspaceId(2),
        profile_id: profile.id,
        probe_selector: probe_selector.clone(),
        artifact,
        openocd: "openocd".into(),
        openocd_scripts_dirs: Vec::new(),
        gdb: "arm-none-eabi-gdb".into(),
        mode: DebugMode::AttachAndHalt,
    };
    let (tx, commands) = mpsc::unbounded_channel();
    let (events, mut rx) = mpsc::unbounded_channel();
    let (stop, control) = oneshot::channel();
    let job = tokio::spawn(async move {
        run_interactive_debug_session(
            request,
            &locks,
            &store,
            control,
            DebugControls {
                initial,
                commands,
                events,
            },
        )
        .await
    });
    let mut bound = vec![];
    let mut failed = vec![];
    while let Some(event) = tokio::time::timeout(Duration::from_secs(25), rx.recv())
        .await
        .unwrap()
    {
        match event {
            DebugEvent::Breakpoint(cmd, Ok(Some(binding))) => bound.push((cmd.requested, binding)),
            DebugEvent::Breakpoint(cmd, Err(reason)) => {
                eprintln!(
                    "{}:{} · {reason}",
                    cmd.requested.path.display(),
                    cmd.requested.line
                );
                failed.push(cmd.requested);
            }
            DebugEvent::State(DebugState::Halted) => break,
            _ => {}
        }
    }
    assert_eq!(bound.len(), 6, "{bound:?}");
    let (_, relocated) = bound.iter().find(|(loc, _)| loc.line == 22).unwrap();
    eprintln!("main.c:22 bound at {:?}", relocated.actual);
    assert_eq!(relocated.actual.line, 23);
    assert_eq!(failed.len(), 3, "{failed:?}");
    assert_eq!(failed[0], missing);
    assert_eq!(failed[1], blank);
    for (requested, b) in bound {
        tx.send(DebugCommand::Breakpoint(BreakpointCommand {
            requested,
            number: Some(b.number),
            edit: BreakpointEdit::Remove,
        }))
        .unwrap();
        loop {
            match tokio::time::timeout(Duration::from_secs(20), rx.recv())
                .await
                .unwrap()
                .unwrap()
            {
                DebugEvent::Breakpoint(_, Ok(None)) => break,
                DebugEvent::Breakpoint(_, other) => panic!("{other:?}"),
                _ => {}
            }
        }
    }
    tx.send(DebugCommand::Run(RunAction::Continue)).unwrap();
    loop {
        if let DebugEvent::RunResult(result) =
            tokio::time::timeout(Duration::from_secs(20), rx.recv())
                .await
                .unwrap()
                .unwrap()
        {
            result.unwrap();
            break;
        }
    }
    // A refused insert must not leave a hidden breakpoint after slots are freed.
    tokio::time::sleep(Duration::from_millis(150)).await;
    tx.send(DebugCommand::Run(RunAction::Interrupt)).unwrap();
    loop {
        match tokio::time::timeout(Duration::from_secs(20), rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            DebugEvent::Stopped { reason, .. } => assert_ne!(reason, "breakpoint-hit"),
            DebugEvent::RunResult(result) => {
                result.unwrap();
                break;
            }
            _ => {}
        }
    }
    // Retry the previously refused source line, then detach with it still active.
    let requested = failed.pop().unwrap();
    tx.send(DebugCommand::Breakpoint(BreakpointCommand {
        requested,
        number: None,
        edit: BreakpointEdit::Bind,
    }))
    .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(20), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(event, DebugEvent::Breakpoint(_, Ok(Some(_)))),
        "{event:?}"
    );
    stop.send(StopPolicy::Resume).unwrap();
    assert_eq!(job.await.unwrap().unwrap(), StopPolicy::Resume);
    observe(true).await;
}
