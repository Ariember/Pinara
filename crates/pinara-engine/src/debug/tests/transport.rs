use super::*;
use tokio::io::AsyncBufReadExt as _;

#[tokio::test]
async fn usb_loss_ends_server_monitor_while_openocd_is_still_running() {
    let (mut writer, reader) = tokio::io::duplex(256);
    let error = "Error: libusb_bulk_transfer: LIBUSB_ERROR_NO_DEVICE";
    writer
        .write_all(format!("Info : accepting gdb connection\n{error}\n").as_bytes())
        .await
        .unwrap();
    let mut log = BufReader::new(reader).lines();
    let reason = timeout(Duration::from_secs(1), server_failure(&mut log))
        .await
        .unwrap();
    assert_eq!(reason, error);
}

#[cfg(windows)]
#[tokio::test]
async fn target_exit_interrupts_a_pending_command_without_waiting_for_eof() {
    let group = DebugProcesses::new().unwrap();
    let args = ["-NoProfile", "-NonInteractive", "-Command",
        r#"$null = [Console]::ReadLine(); [Console]::WriteLine('=thread-group-exited,id="i1"'); $null = [Console]::ReadLine()"#].map(str::to_owned);
    let mut child = group
        .spawn(Path::new("powershell.exe"), &args, Path::new("."))
        .unwrap();
    let mut gdb = Gdb::new(
        &mut child,
        pinara_core::TaskId(1),
        PathBuf::from("."),
        PathBuf::from("."),
    );
    let result = timeout(
        Duration::from_secs(5),
        gdb.request("-stack-info-frame", &[]),
    )
    .await
    .unwrap();
    assert_eq!(result.unwrap_err(), "GDB 目标已断开");
    assert!(gdb.detached && child.try_wait().unwrap().is_none());
    child.kill().await.unwrap();
}
