use std::path::PathBuf;
use std::time::{Duration, Instant};

use pinara_core::{
    JsonRpcId, LogBufferLimits, LspError, LspFramingLimits, LspLifecycleStatus,
    LspPositionEncoding, LspProcessConfig, LspSessionId, ProcessExitStatus, WorkspaceEpoch,
    WorkspaceId,
};
use pinara_engine::lsp::{LspClient, LspServerEvent};
use pinara_engine::process::CancelToken;
use serde_json::{Value, json};

/// PowerShell test double (strictly under `tests/`) exercising raw Windows stdio pipes with
/// byte-exact UTF-8 LSP framing: fragmented writes, multi-message coalesced writes, out-of-order
/// responses, server-initiated requests, cancellation observation, late stale responses, and
/// concurrent stderr output.
const MOCK_LSP_SERVER_PS: &str = r#"
$ErrorActionPreference = 'Stop'
$stdin = [Console]::OpenStandardInput()
$stdout = [Console]::OpenStandardOutput()
$utf8 = New-Object System.Text.UTF8Encoding($false)

function Read-ExactBytes([System.IO.Stream]$stream, [int]$count) {
    $buf = New-Object byte[] $count
    $offset = 0
    while ($offset -lt $count) {
        $n = $stream.Read($buf, $offset, $count - $offset)
        if ($n -le 0) { return $null }
        $offset += $n
    }
    return $buf
}

function Read-LspMessage([System.IO.Stream]$stream) {
    $headerBytes = New-Object 'System.Collections.Generic.List[byte]'
    while ($true) {
        $b = $stream.ReadByte()
        if ($b -lt 0) { return $null }
        $headerBytes.Add([byte]$b)
        $c = $headerBytes.Count
        if ($c -ge 4 -and $headerBytes[$c-4] -eq 13 -and $headerBytes[$c-3] -eq 10 -and $headerBytes[$c-2] -eq 13 -and $headerBytes[$c-1] -eq 10) {
            break
        }
    }
    $headerText = [System.Text.Encoding]::ASCII.GetString($headerBytes.ToArray())
    $contentLength = -1
    foreach ($line in ($headerText -split "`r`n")) {
        if ($line -match '^(?i)Content-Length:\s*(\d+)\s*$') {
            $contentLength = [int]$Matches[1]
        }
    }
    if ($contentLength -lt 0) { throw "Missing Content-Length" }
    $bodyBytes = Read-ExactBytes $stream $contentLength
    if ($null -eq $bodyBytes) { return $null }
    $jsonText = $utf8.GetString($bodyBytes)
    return ($jsonText | ConvertFrom-Json)
}

function Build-LspFrame([string]$json) {
    $body = $utf8.GetBytes($json)
    $hdr = [System.Text.Encoding]::ASCII.GetBytes("Content-Length: $($body.Length)`r`n`r`n")
    $frame = New-Object byte[] ($hdr.Length + $body.Length)
    [System.Buffer]::BlockCopy($hdr, 0, $frame, 0, $hdr.Length)
    [System.Buffer]::BlockCopy($body, 0, $frame, $hdr.Length, $body.Length)
    return ,$frame
}

function Write-LspFrameFragmented([System.IO.Stream]$stream, [string]$json) {
    $frame = Build-LspFrame $json
    $pos = 0
    while ($pos -lt $frame.Length) {
        $chunk = [Math]::Min(5, $frame.Length - $pos)
        $stream.Write($frame, $pos, $chunk)
        $stream.Flush()
        $pos += $chunk
        Start-Sleep -Milliseconds 1
    }
}

function Write-LspFramesCoalesced([System.IO.Stream]$stream, [string[]]$jsons) {
    $ms = New-Object System.IO.MemoryStream
    foreach ($j in $jsons) {
        $f = Build-LspFrame $j
        $ms.Write($f, 0, $f.Length)
    }
    $all = $ms.ToArray()
    $stream.Write($all, 0, $all.Length)
    $stream.Flush()
}

$heldRequestId = $null
$serverReqAcked = $false

while ($true) {
    $msg = Read-LspMessage $stdin
    if ($null -eq $msg) { break }

    $hasMethod = $null -ne $msg.PSObject.Properties['method']
    $hasId = $null -ne $msg.PSObject.Properties['id']

    if ($hasMethod) {
        $method = [string]$msg.method
        if ($method -eq 'initialize') {
            for ($i = 1; $i -le 12; $i++) {
                [Console]::Error.WriteLine("mock-clangd stderr line ${i}: 初始化诊断日志")
            }
            $notif = '{"jsonrpc":"2.0","method":"$/progress","params":{"token":"index","value":{"kind":"begin","title":"索引 STM32 工程 🚀"}}}'
            $srvReq = '{"jsonrpc":"2.0","id":"srv-1","method":"window/workDoneProgress/create","params":{"token":"index"}}'
            $initResp = '{"jsonrpc":"2.0","id":' + $msg.id + ',"result":{"serverInfo":{"name":"mock-clangd","version":"19.0.0"},"capabilities":{"positionEncoding":"utf-8"}}}'
            Write-LspFramesCoalesced $stdout @($notif, $srvReq, $initResp)
        }
        elseif ($method -eq 'initialized') {
            [Console]::Error.WriteLine("mock-clangd: initialized received")
        }
        elseif ($method -eq 'test/fragmentedEcho') {
            $payload = '{"jsonrpc":"2.0","id":' + $msg.id + ',"result":{"echo":"分片响应：中文与表情 🚀✅ GPIOA->ODR","ok":true}}'
            Write-LspFrameFragmented $stdout $payload
        }
        elseif ($method -eq 'test/hold') {
            $heldRequestId = $msg.id
        }
        elseif ($method -eq 'test/release') {
            $respRelease = '{"jsonrpc":"2.0","id":' + $msg.id + ',"result":{"order":"release-first"}}'
            $respHeld = '{"jsonrpc":"2.0","id":' + $heldRequestId + ',"result":{"order":"held-second"}}'
            Write-LspFramesCoalesced $stdout @($respRelease, $respHeld)
            $heldRequestId = $null
        }
        elseif ($method -eq 'test/slowCancel') {
            # Wait for client's $/cancelRequest notification in the main loop.
        }
        elseif ($method -eq '$/cancelRequest') {
            $cancelId = $msg.params.id
            $obs = '{"jsonrpc":"2.0","method":"test/cancelObserved","params":{"id":' + $cancelId + '}}'
            Write-LspFramesCoalesced $stdout @($obs)
        }
        elseif ($method -eq 'test/timeoutThenLateReply') {
            Start-Sleep -Milliseconds 300
            $late = '{"jsonrpc":"2.0","id":' + $msg.id + ',"result":{"stale":true}}'
            Write-LspFramesCoalesced $stdout @($late)
        }
        elseif ($method -eq 'test/ping') {
            $ackStr = if ($serverReqAcked) { 'true' } else { 'false' }
            $pong = '{"jsonrpc":"2.0","id":' + $msg.id + ',"result":{"pong":true,"serverReqAcked":' + $ackStr + '}}'
            Write-LspFramesCoalesced $stdout @($pong)
        }
        elseif ($method -eq 'test/crashNow') {
            [Console]::Error.WriteLine("mock-clangd fatal: simulated crash")
            [Environment]::Exit(42)
        }
        elseif ($method -eq 'shutdown') {
            [Console]::Error.WriteLine("mock-clangd: shutdown received")
            $resp = '{"jsonrpc":"2.0","id":' + $msg.id + ',"result":null}'
            Write-LspFramesCoalesced $stdout @($resp)
        }
        elseif ($method -eq 'exit') {
            [Console]::Error.WriteLine("mock-clangd: exit received")
            break
        }
    }
    elseif ($hasId) {
        if ([string]$msg.id -eq 'srv-1') {
            $serverReqAcked = $true
        }
    }
}
"#;

fn encode_powershell_utf16le_base64(script: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn powershell_lsp_config(script: &str) -> LspProcessConfig {
    let encoded = encode_powershell_utf16le_base64(script);
    let mut cfg = LspProcessConfig::new(
        "powershell.exe",
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    )
    .args(["-NoProfile", "-EncodedCommand", &encoded]);
    cfg.startup_timeout = Duration::from_secs(10);
    cfg.request_timeout = Duration::from_secs(10);
    cfg.shutdown_timeout = Duration::from_secs(3);
    cfg.kill_grace_period = Duration::from_secs(2);
    cfg.stderr_limits = LogBufferLimits {
        max_lines: 6,
        max_bytes: 4096,
        max_chars_per_line: 256,
    };
    cfg
}

#[tokio::test]
async fn l01_real_process_fragmented_coalesced_out_of_order_cancel_timeout_stderr_and_shutdown() {
    let cfg = powershell_lsp_config(MOCK_LSP_SERVER_PS);
    let (client, mut events) =
        LspClient::spawn(LspSessionId(1), WorkspaceId(10), WorkspaceEpoch(2), cfg)
            .expect("spawn mock LSP process");

    assert!(client.pid().is_some());

    // 1) Initialize handshake: server emits 3 coalesced frames (notification + server request +
    //    initialize response) in a single write, plus 12 stderr lines.
    let summary = client
        .initialize(
            &std::env::current_dir().unwrap(),
            "Pinara",
            "0.1.0-alpha.0",
            &[LspPositionEncoding::Utf8, LspPositionEncoding::Utf16],
            None,
        )
        .await
        .expect("initialize handshake");
    assert_eq!(summary.server_name.as_deref(), Some("mock-clangd"));
    assert_eq!(summary.server_version.as_deref(), Some("19.0.0"));
    assert_eq!(summary.position_encoding, LspPositionEncoding::Utf8);
    assert_eq!(client.status(), LspLifecycleStatus::Ready);

    // Drain events and verify we received both the coalesced $/progress notification and
    // server-initiated request `window/workDoneProgress/create`, then reply to server request.
    let mut saw_progress = false;
    let mut saw_server_req = false;
    let deadline = tokio::time::sleep(Duration::from_secs(5));
    tokio::pin!(deadline);
    while !(saw_progress && saw_server_req) {
        tokio::select! {
            Some(ev) = events.recv() => {
                match ev {
                    LspServerEvent::Notification { session_id, workspace_epoch, notification, .. } => {
                        assert_eq!(session_id, LspSessionId(1));
                        assert_eq!(workspace_epoch, WorkspaceEpoch(2));
                        if notification.method == "$/progress" {
                            saw_progress = true;
                        }
                    }
                    LspServerEvent::ServerRequest { request, .. }
                        if request.method == "window/workDoneProgress/create" =>
                    {
                        assert_eq!(request.id, JsonRpcId::String("srv-1".to_string()));
                        client.respond_to_server(request.id, Ok(Value::Null)).await.expect("reply server req");
                        saw_server_req = true;
                    }
                    _ => {}
                }
            }
            () = &mut deadline => panic!("timed out waiting for coalesced notification + server request"),
        }
    }

    // 2) Fragmented UTF-8 multi-byte response delivered 5 bytes at a time across headers/emoji.
    let frag = client
        .send_request(
            "test/fragmentedEcho",
            Some(json!({"msg": "你好"})),
            None,
            None,
        )
        .await
        .expect("fragmented echo");
    assert_eq!(frag["echo"], "分片响应：中文与表情 🚀✅ GPIOA->ODR");
    assert_eq!(frag["ok"], true);

    // 3) Out-of-order responses: `test/hold` is sent first, `test/release` second, and server
    //    responds to `test/release` BEFORE `test/hold` in a single coalesced write.
    let c_hold = client.clone();
    let hold_fut = tokio::spawn(async move {
        c_hold
            .send_request("test/hold", None, Some(Duration::from_secs(5)), None)
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let release_res = client
        .send_request("test/release", None, Some(Duration::from_secs(5)), None)
        .await
        .expect("release response");
    let hold_res = hold_fut.await.expect("join hold").expect("hold response");
    assert_eq!(release_res["order"], "release-first");
    assert_eq!(hold_res["order"], "held-second");

    // 4) Cooperative request cancellation sends `$/cancelRequest` to the server.
    let cancel = CancelToken::new();
    let cancel_trigger = cancel.clone();
    let c_cancel = client.clone();
    let cancel_task = tokio::spawn(async move {
        c_cancel
            .send_request(
                "test/slowCancel",
                None,
                Some(Duration::from_secs(5)),
                Some(cancel),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    cancel_trigger.cancel();
    let cancel_err = cancel_task.await.expect("join cancel").unwrap_err();
    assert!(matches!(cancel_err, LspError::Cancelled { .. }));

    let mut saw_cancel_obs = false;
    let cancel_deadline = tokio::time::sleep(Duration::from_secs(5));
    tokio::pin!(cancel_deadline);
    while !saw_cancel_obs {
        tokio::select! {
            Some(ev) = events.recv() => {
                if let LspServerEvent::Notification { notification, .. } = ev
                    && notification.method == "test/cancelObserved"
                {
                    saw_cancel_obs = true;
                }
            }
            () = &mut cancel_deadline => panic!("server did not observe $/cancelRequest notification"),
        }
    }

    // 5) Request timeout drops late stale response without corrupting subsequent requests.
    let timeout_err = client
        .send_request(
            "test/timeoutThenLateReply",
            None,
            Some(Duration::from_millis(80)),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(timeout_err, LspError::Timeout { .. }));

    // Give server time to emit the late stale response, then issue `test/ping` and confirm
    // response correlation + earlier server-request reply acknowledgement remain intact.
    tokio::time::sleep(Duration::from_millis(350)).await;
    let pong = client
        .send_request("test/ping", None, Some(Duration::from_secs(5)), None)
        .await
        .expect("ping after stale response");
    assert_eq!(pong["pong"], true);
    assert_eq!(pong["serverReqAcked"], true);

    // 6) Verify stderr was drained concurrently into bounded buffer (max_lines=6 < 12+ emitted).
    assert!(
        client.stderr_has_gaps(),
        "expected bounded stderr buffer to record dropped lines"
    );
    let stderr_lines = client.stderr_entries();
    assert!(stderr_lines.len() <= 6);
    assert!(!stderr_lines.is_empty());

    // 7) Graceful shutdown -> exit returns exit code 0 and Stopped status.
    let exit = client.shutdown().await;
    assert_eq!(exit.shutdown_rpc_error, None);
    assert_eq!(
        exit.status,
        ProcessExitStatus::Exited(0),
        "stderr: {:?}",
        client.stderr_entries()
    );
    assert_eq!(client.status(), LspLifecycleStatus::Stopped);
}

#[tokio::test]
async fn l01_server_crash_mid_request_fails_pending_immediately_without_hanging() {
    let cfg = powershell_lsp_config(MOCK_LSP_SERVER_PS);
    let (client, _events) =
        LspClient::spawn(LspSessionId(2), WorkspaceId(10), WorkspaceEpoch(2), cfg)
            .expect("spawn mock LSP process");

    // Warm up the PowerShell server with a ping before measuring crash-detection latency so
    // Windows PowerShell cold-start time is not conflated with crash-failure latency.
    let _ = client
        .send_request("test/ping", None, Some(Duration::from_secs(10)), None)
        .await
        .expect("warmup ping");

    let started = Instant::now();
    let err = client
        .send_request("test/crashNow", None, Some(Duration::from_secs(10)), None)
        .await
        .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "pending request should fail immediately on server crash, took {:?}",
        started.elapsed()
    );
    assert!(
        matches!(err, LspError::ServerExited { .. }),
        "expected ServerExited, got {err:?}"
    );

    let (exit_status, _) = client.wait_exit().await;
    assert_eq!(
        exit_status,
        ProcessExitStatus::Exited(42),
        "stderr: {:?}",
        client.stderr_entries()
    );
    assert!(matches!(client.status(), LspLifecycleStatus::Failed { .. }));
}

#[tokio::test]
async fn l01_malformed_stdout_garbage_surfaces_protocol_framing_error() {
    let bad_server = r#"
[Console]::Out.Write("not-an-lsp-header`r`nstill-garbage`r`n`r`n")
[Console]::Out.Flush()
Start-Sleep -Seconds 10
"#;
    let mut cfg = powershell_lsp_config(bad_server);
    cfg.framing_limits = LspFramingLimits::default();
    let (client, mut events) =
        LspClient::spawn(LspSessionId(3), WorkspaceId(10), WorkspaceEpoch(2), cfg)
            .expect("spawn bad stdout server");

    let mut saw_protocol_err = false;
    let deadline = tokio::time::sleep(Duration::from_secs(5));
    tokio::pin!(deadline);
    while !saw_protocol_err {
        tokio::select! {
            Some(ev) = events.recv() => {
                if let LspServerEvent::ProtocolError { error, .. } = ev {
                    assert!(matches!(error, LspError::Framing(_)));
                    saw_protocol_err = true;
                }
            }
            () = &mut deadline => panic!("expected ProtocolError event for malformed stdout"),
        }
    }

    assert!(matches!(client.status(), LspLifecycleStatus::Failed { .. }));
    let _ = client.terminate().await;
}

#[cfg(windows)]
const HANGING_LSP_SERVER_PS: &str = r#"
$stdout = [Console]::OpenStandardOutput()
$utf8 = New-Object System.Text.UTF8Encoding($false)
$gc = Start-Process -FilePath powershell.exe -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 60' -PassThru -WindowStyle Hidden
$json = '{"jsonrpc":"2.0","method":"test/grandchild","params":{"pid":' + $gc.Id + '}}'
$body = $utf8.GetBytes($json)
$hdr = [System.Text.Encoding]::ASCII.GetBytes("Content-Length: $($body.Length)`r`n`r`n")
$stdout.Write($hdr, 0, $hdr.Length)
$stdout.Write($body, 0, $body.Length)
$stdout.Flush()
Start-Sleep -Seconds 60
"#;

#[cfg(windows)]
#[tokio::test]
async fn l01_hanging_shutdown_and_drop_reap_grandchild_processes_via_windows_job_object() {
    use pinara_engine::platform::windows::is_process_alive;

    // Part A: hanging `shutdown()` escalates to Windows Job Object termination.
    {
        let mut cfg = powershell_lsp_config(HANGING_LSP_SERVER_PS);
        cfg.shutdown_timeout = Duration::from_millis(250);
        cfg.kill_grace_period = Duration::from_millis(400);

        let (client, mut events) =
            LspClient::spawn(LspSessionId(4), WorkspaceId(10), WorkspaceEpoch(2), cfg)
                .expect("spawn hanging server A");
        let parent_pid = client.pid().expect("parent pid");

        let gc_pid = wait_for_grandchild_pid(&mut events).await;
        assert!(is_process_alive(gc_pid), "grandchild A should be alive");

        let started = Instant::now();
        let outcome = client.shutdown().await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "hanging shutdown escalation took too long: {:?}",
            started.elapsed()
        );
        assert!(outcome.shutdown_rpc_error.is_some());

        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(!is_process_alive(parent_pid), "parent A must be dead");
        assert!(
            !is_process_alive(gc_pid),
            "grandchild A ({gc_pid}) escaped Windows Job Object!"
        );
    }

    // Part B: abrupt `drop(client)` without calling `shutdown()` immediately terminates the
    // Windows Job Object and reaps both parent and grandchild.
    {
        let cfg = powershell_lsp_config(HANGING_LSP_SERVER_PS);
        let (client, mut events) =
            LspClient::spawn(LspSessionId(5), WorkspaceId(10), WorkspaceEpoch(2), cfg)
                .expect("spawn hanging server B");
        let parent_pid = client.pid().expect("parent pid");
        let gc_pid = wait_for_grandchild_pid(&mut events).await;
        assert!(is_process_alive(gc_pid), "grandchild B should be alive");

        drop(client);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !is_process_alive(parent_pid),
            "parent B must be reaped on drop"
        );
        assert!(
            !is_process_alive(gc_pid),
            "grandchild B ({gc_pid}) escaped Windows Job Object on drop!"
        );
    }
}

#[cfg(windows)]
async fn wait_for_grandchild_pid(events: &mut tokio::sync::mpsc::Receiver<LspServerEvent>) -> u32 {
    let deadline = tokio::time::sleep(Duration::from_secs(10));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            Some(ev) = events.recv() => {
                if let LspServerEvent::Notification { notification, .. } = ev
                    && notification.method == "test/grandchild"
                    && let Some(pid) = notification
                        .params
                        .as_ref()
                        .and_then(|p| p.get("pid"))
                        .and_then(Value::as_u64)
                {
                    return pid as u32;
                }
            }
            () = &mut deadline => panic!("timed out waiting for grandchild pid notification"),
        }
    }
}

#[cfg(windows)]
async fn saturate_writer(client: &LspClient) -> Vec<pinara_engine::lsp::LspPendingRequest> {
    client
        .send_notification("test/blockWriter", Some(json!("x".repeat(1024 * 1024))))
        .await
        .unwrap();
    let mut pending = Vec::new();
    for _ in 0..256 {
        pending.push(
            client
                .start_request("test/queued", None, Some(Duration::from_secs(30)), None)
                .await
                .expect("fill writer queue behind blocked pipe"),
        );
    }
    pending
}

#[cfg(windows)]
#[tokio::test]
async fn saturated_writer_bounds_requests_cancellation_and_shutdown_reaps_tree() {
    use pinara_engine::platform::windows::is_process_alive;

    let mut config = powershell_lsp_config(HANGING_LSP_SERVER_PS);
    config.request_timeout = Duration::from_secs(30);
    config.shutdown_timeout = Duration::from_millis(150);
    config.kill_grace_period = Duration::from_millis(400);
    let (client, mut events) =
        LspClient::spawn(LspSessionId(10), WorkspaceId(1), WorkspaceEpoch(1), config).unwrap();
    let parent_pid = client.pid().unwrap();
    let child_pid = wait_for_grandchild_pid(&mut events).await;
    let queued = tokio::time::timeout(Duration::from_secs(5), saturate_writer(&client))
        .await
        .expect("writer queue filled");

    let error = tokio::time::timeout(
        Duration::from_secs(1),
        client.send_request(
            "test/enqueueTimeout",
            None,
            Some(Duration::from_millis(60)),
            None,
        ),
    )
    .await
    .expect("enqueue obeys request deadline")
    .unwrap_err();
    assert!(matches!(error, LspError::Timeout { timeout_ms: 60, .. }));

    let cancel = CancelToken::new();
    let request = client.send_request("test/enqueueCancel", None, None, Some(cancel.clone()));
    let trigger = async {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cancel.cancel();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(1), async {
        tokio::join!(request, trigger)
    })
    .await
    .expect("cancellation interrupts enqueue");
    assert!(matches!(result, Err(LspError::Cancelled { .. })));

    // Dropped enqueue futures must release their queue reservations and response waiters.
    for _ in 0..8 {
        assert!(
            tokio::time::timeout(
                Duration::from_millis(10),
                client.start_request("test/abandoned", None, None, None),
            )
            .await
            .is_err()
        );
    }

    let outcome = tokio::time::timeout(Duration::from_secs(2), client.shutdown())
        .await
        .expect("shutdown bypasses saturated writer");
    assert!(outcome.shutdown_rpc_error.is_some());
    assert!(outcome.job_cleanup_error.is_none(), "{outcome:?}");
    for request in queued {
        assert!(
            tokio::time::timeout(Duration::from_millis(100), request.wait())
                .await
                .expect("all waiting requests released")
                .is_err()
        );
    }
    assert!(!is_process_alive(parent_pid));
    assert!(!is_process_alive(child_pid));
    assert!(
        client
            .send_notification("textDocument/didChange", None)
            .await
            .is_err()
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        while events.recv().await.is_some() {}
    })
    .await
    .expect("all background event senders released while client remains alive");
}

#[tokio::test]
async fn deferred_wait_uses_original_request_deadline() {
    let (client, _events) = LspClient::spawn(
        LspSessionId(11),
        WorkspaceId(1),
        WorkspaceEpoch(1),
        powershell_lsp_config(MOCK_LSP_SERVER_PS),
    )
    .unwrap();
    client
        .send_request("test/ping", None, None, None)
        .await
        .unwrap();
    let pending = client
        .start_request("test/hold", None, Some(Duration::from_millis(100)), None)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let error = tokio::time::timeout(Duration::from_millis(50), pending.wait())
        .await
        .expect("wait must not restart timeout")
        .unwrap_err();
    assert!(matches!(
        error,
        LspError::Timeout {
            timeout_ms: 100,
            ..
        }
    ));
    client.terminate().await;
}

#[cfg(windows)]
#[tokio::test]
async fn stalled_writer_fails_session_and_reaps_tree_without_a_waiting_caller() {
    use pinara_engine::platform::windows::is_process_alive;

    let mut config = powershell_lsp_config(HANGING_LSP_SERVER_PS);
    config.request_timeout = Duration::from_millis(200);
    config.kill_grace_period = Duration::from_millis(400);
    let (client, mut events) =
        LspClient::spawn(LspSessionId(12), WorkspaceId(1), WorkspaceEpoch(1), config).unwrap();
    let parent_pid = client.pid().unwrap();
    let child_pid = wait_for_grandchild_pid(&mut events).await;
    client
        .send_notification("textDocument/didOpen", Some(json!("x".repeat(1024 * 1024))))
        .await
        .unwrap();
    let (_, cleanup_error) = tokio::time::timeout(Duration::from_secs(2), client.wait_exit())
        .await
        .expect("stalled pipe must terminate without another caller");
    assert!(cleanup_error.is_none());
    assert!(matches!(client.status(), LspLifecycleStatus::Failed { .. }));
    assert!(!is_process_alive(parent_pid));
    assert!(!is_process_alive(child_pid));
}

#[cfg(windows)]
#[tokio::test]
async fn terminate_releases_tasks_with_saturated_server_event_queue() {
    use pinara_engine::platform::windows::is_process_alive;

    let script = HANGING_LSP_SERVER_PS.replace(
        "Start-Sleep -Seconds 60\n",
        r#"
for ($i = 0; $i -lt 4096; $i++) {
    $stdout.Write($hdr, 0, $hdr.Length)
    $stdout.Write($body, 0, $body.Length)
    $stdout.Flush()
}
Start-Sleep -Seconds 60
"#,
    );
    let (client, mut events) = LspClient::spawn(
        LspSessionId(13),
        WorkspaceId(1),
        WorkspaceEpoch(1),
        powershell_lsp_config(&script),
    )
    .unwrap();
    let parent_pid = client.pid().unwrap();
    let child_pid = wait_for_grandchild_pid(&mut events).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while events.len() < 1024 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("server event queue saturated");
    let result = tokio::time::timeout(Duration::from_secs(3), client.terminate())
        .await
        .expect("termination bypasses event queue");
    assert!(result.job_cleanup_error.is_none());
    assert!(!is_process_alive(parent_pid));
    assert!(!is_process_alive(child_pid));
    tokio::time::timeout(Duration::from_secs(3), async {
        while events.recv().await.is_some() {}
    })
    .await
    .expect("blocked stdout and exit event senders must finish");
}

#[cfg(windows)]
#[tokio::test]
async fn saturated_notifications_and_server_replies_fail_closed() {
    use pinara_engine::platform::windows::is_process_alive;

    for server_reply in [false, true] {
        let mut config = powershell_lsp_config(HANGING_LSP_SERVER_PS);
        config.request_timeout = Duration::from_secs(1);
        config.kill_grace_period = Duration::from_millis(400);
        let (client, mut events) =
            LspClient::spawn(LspSessionId(14), WorkspaceId(1), WorkspaceEpoch(1), config).unwrap();
        let parent_pid = client.pid().unwrap();
        let child_pid = wait_for_grandchild_pid(&mut events).await;
        let _queued = saturate_writer(&client).await;
        let result = tokio::time::timeout(Duration::from_secs(3), async {
            if server_reply {
                client
                    .respond_to_server(JsonRpcId::Number(1), Ok(Value::Null))
                    .await
            } else {
                client
                    .send_notification("textDocument/didChange", None)
                    .await
            }
        })
        .await
        .expect("notification and server reply cannot block the actor indefinitely");
        assert!(result.is_err());
        tokio::time::timeout(Duration::from_secs(2), client.wait_exit())
            .await
            .expect("failed delivery terminates session");
        assert!(matches!(client.status(), LspLifecycleStatus::Failed { .. }));
        assert!(!is_process_alive(parent_pid));
        assert!(!is_process_alive(child_pid));
    }
}
