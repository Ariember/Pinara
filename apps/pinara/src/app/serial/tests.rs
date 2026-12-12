use super::*;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

fn port(name: &str, id: &str) -> SerialPortInfo {
    SerialPortInfo {
        port_name: name.into(),
        device_id: id.into(),
        friendly_name: None,
    }
}

#[test]
fn reconnect_follows_one_present_instance_even_after_com_reassignment() {
    let old = port("COM3", "USB\\A");
    let unrelated = port("COM3", "USB\\B");
    let moved = port("COM10", "usb\\a");
    assert!(
        find_device(std::slice::from_ref(&unrelated), &old)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        find_device(&[unrelated, moved.clone()], &old).unwrap(),
        Some(&moved)
    );
    assert!(find_device(&[moved.clone(), port("COM4", "USB\\A")], &old).is_err());
    assert!(find_device(&[moved], &port("COM10", "")).is_err());
}

#[test]
fn late_data_and_recording_results_cannot_update_the_next_session() {
    let mut panel = SerialPanel::default();
    panel.generation = 2;
    panel.state = SerialState::Connected;
    let data = |bytes: &[u8]| Update::Received {
        gap: 0,
        at: SerialTimestamp::now(),
        bytes: bytes.to_vec(),
        recording_dropped: None,
    };
    assert!(panel.apply(1, data(b"old")).is_none());
    panel.apply(
        1,
        Update::Written(Ok((SerialTimestamp::now(), b"old TX".to_vec()))),
    );
    panel.apply(1, Update::Gap(100));
    assert!(
        panel
            .apply(
                1,
                Update::Capture {
                    active: true,
                    message: Err("old".into())
                }
            )
            .is_none()
    );
    assert!(panel.apply(2, data(b"new")).is_none());
    assert_eq!(panel.log.lines()[0].raw(), b"new");
    assert_eq!(panel.log.missing_bytes, 0);
    assert!(!panel.recording);
    assert!(panel.file_status.is_empty());
    assert_eq!(
        panel.apply(
            2,
            Update::Capture {
                active: false,
                message: Err("disk full".into())
            }
        ),
        Some(Err("disk full".into()))
    );
}

#[test]
fn closing_cancels_both_operations_and_invalidates_the_scan() {
    let scan = CancelToken::new();
    let session = CancelToken::new();
    let mut panel = SerialPanel::default();
    panel.scan_cancel = Some(scan.clone());
    panel.session_cancel = Some(session.clone());
    panel.scanning = true;
    panel.state = SerialState::Reconnecting;
    let previous = panel.scan_generation;
    panel.shutdown();
    assert_ne!(panel.scan_generation, previous);
    assert!(scan.is_cancelled() && session.is_cancelled());
    assert!(!panel.scanning);
    assert_eq!(panel.state, SerialState::Closing);
}

fn received(bytes: &[u8]) -> SerialEvent {
    SerialEvent::Received {
        bytes: bytes.to_vec(),
        received_at: SystemTime::now(),
        monotonic: Instant::now(),
    }
}

#[tokio::test]
async fn saturated_display_does_not_drop_raw_bytes_and_upstream_gap_reaches_both() {
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("pinara-serial-actions-{}-{id}", std::process::id()));
    let mut capture = Capture {
        recorder: Some(
            SerialRecorder::start(directory.clone(), Default::default())
                .await
                .unwrap(),
        ),
        ..Default::default()
    };
    let (input, events) = mpsc::channel(4);
    let (_commands, commands) = mpsc::channel(1);
    let (display, mut view) = mpsc::channel(1);
    input.try_send(received(b"a")).unwrap();
    input
        .try_send(SerialEvent::Gap { dropped_bytes: 7 })
        .unwrap();
    input.try_send(received(b"xyz")).unwrap();
    drop(input);
    let mut gap = 0;
    observe_stream(events, commands, &display, &mut capture, &mut gap)
        .await
        .unwrap();
    assert!(
        matches!(view.recv().await, Some(Update::Received { bytes, gap: 0, .. }) if bytes == b"a")
    );
    assert_eq!(gap, 10);
    let summary = capture.recorder.take().unwrap().finish().await.unwrap();
    assert_eq!(summary.written_bytes, 4);
    assert_eq!(summary.dropped_bytes, 7);
    let raw = std::fs::read_dir(&directory)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|x| x == "bin"))
        .unwrap();
    assert_eq!(std::fs::read(raw).unwrap(), b"axyz");
    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn disconnect_preserves_the_backend_error_and_trailing_loss() {
    let (tx, rx) = mpsc::channel(2);
    let (_commands, commands) = mpsc::channel(1);
    let (display, mut view) = mpsc::channel(1);
    tx.try_send(SerialEvent::Gap { dropped_bytes: 11 }).unwrap();
    tx.try_send(SerialEvent::Disconnected(SerialError {
        kind: SerialErrorKind::Disconnected,
        message: "port removed".into(),
    }))
    .unwrap();
    let mut gap = 0;
    let result = observe_stream(rx, commands, &display, &mut Capture::default(), &mut gap).await;
    assert_eq!(result.unwrap_err().kind, SerialErrorKind::Disconnected);
    let reported = match view.try_recv() {
        Ok(Update::Gap(bytes)) => bytes,
        Err(mpsc::error::TryRecvError::Empty) => 0,
        _ => panic!("unexpected display update"),
    };
    assert_eq!(reported + gap, 11);
}

#[test]
fn switching_workspaces_invalidates_prompts_and_keeps_pending_flushes_until_exit() {
    let mut panel = SerialPanel::default();
    let (finished, wait) = watch::channel(false);
    let cancel = CancelToken::new();
    panel.session_done = Some(wait);
    panel.session_cancel = Some(cancel.clone());
    let export_cancel = CancelToken::new();
    panel.export_cancel = Some(export_cancel.clone());
    panel.selected = Some(port("COM3", "A"));
    let generation = panel.generation();
    panel.reset_for_workspace();
    assert_ne!(panel.generation(), generation);
    assert!(cancel.is_cancelled() && export_cancel.is_cancelled());
    assert_eq!(panel.state, SerialState::Disconnected);
    assert!(panel.selected.is_none());
    assert_eq!(panel.unfinished().count(), 1);
    finished.send_replace(true);
    assert_eq!(panel.unfinished().count(), 0);
}

#[test]
fn project_settings_apply_once_and_respect_edits_during_discovery() {
    let mut panel = SerialPanel::default();
    let config = ProjectSerialConfig {
        baud_rate: 9_600,
        ..Default::default()
    };
    panel.apply_project_settings(Some(&config));
    assert_eq!(panel.settings.baud_rate, 9_600);
    panel.settings_mut().baud_rate = 57_600;
    panel.apply_project_settings(Some(&config));
    assert_eq!(panel.settings.baud_rate, 57_600);
    panel.reset_for_workspace();
    panel.apply_project_settings(None);
    panel.settings_mut().stop_bits = 2;
    panel.apply_project_settings(Some(&config));
    assert_eq!(panel.settings.stop_bits, 2);
    assert_eq!(
        panel.settings.baud_rate,
        ProjectSerialConfig::default().baud_rate
    );
}

#[gpui_kit::test]
fn workbench_exports_the_requested_filter_and_preserves_an_existing_file(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::app::tests::{pump_until, unique_test_dir};
    let dir = unique_test_dir("serial-export");
    let path = dir.join("串口 输出.txt");
    cx.background_executor.allow_parking();
    let (wb, vcx) = cx.add_window_view(|window, cx| {
        gpui_kit::init(cx);
        PinaraWorkbench::new_with_config(
            pinara_engine::EngineRuntime::new().unwrap(),
            None,
            None,
            crate::workbench::WorkbenchConfig {
                config_dir: Some(dir.join("config")),
                auto_probe_tools_on_startup: false,
                ..Default::default()
            },
            window,
            cx,
        )
    });
    vcx.update(|_, cx| {
        wb.update(cx, |w, cx| {
            w.serial_connect(cx);
            assert_eq!(w.serial_panel.state, SerialState::Disconnected);
            w.serial_panel.log.push(
                SerialDirection::Rx,
                SerialTimestamp::now(),
                b"hide\nkeep 1\n",
            );
            w.serial_export(path.clone(), SerialFormat::Text, "keep".into(), cx);
            assert!(w.serial_panel.file_busy);
        })
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| !w.serial_panel.file_busy)
    });
    let exported = std::fs::read_to_string(&path).unwrap();
    assert!(exported.contains("keep 1"));
    assert!(!exported.contains("hide"));
    vcx.update(|_, cx| {
        wb.update(cx, |w, cx| {
            w.serial_export(path.clone(), SerialFormat::Hex, String::new(), cx)
        })
    });
    pump_until(vcx, 600, |cx| {
        wb.read_with(cx, |w, _| !w.serial_panel.file_busy)
    });
    wb.read_with(vcx, |w, _| {
        let prefix = tr!("devices.serial.export_failed", error = "");
        assert!(w.serial_panel.file_status.starts_with(&prefix))
    });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), exported);
}
