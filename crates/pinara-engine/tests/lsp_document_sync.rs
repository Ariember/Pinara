use std::path::PathBuf;
use std::time::{Duration, Instant};

use pinara_core::{
    DocumentId, LspDocumentSyncState, LspError, LspFreshnessVerdict, LspOpenDocument, LspPosition,
    LspPositionEncoding, LspProcessConfig, LspRange, LspRequestKind, LspSessionId,
    LspSyncCoalescingPolicy, TextByteEdit, TextEncoding, WorkspaceEpoch, WorkspaceId,
    path_to_file_uri,
};
use pinara_engine::lsp::{
    LspClient, LspDocumentSynchronizer, LspServerEvent, LspValidatedResponse,
};
use serde_json::{Value, json};

/// Independent PowerShell mock LSP server (strictly under `tests/`) implementing genuine
/// server-side UTF-16 and UTF-8 incremental `didChange` replay, version history tracking,
/// `didSave` / `didClose` recording, out-of-order completion responses, `publishDiagnostics`
/// notifications, and simulated server crash.
const MOCK_SYNC_LSP_SERVER_PS: &str = r#"
param(
    [string]$Encoding = 'utf-16',
    [int]$SyncKind = 2,
    [switch]$SaveIncludeText
)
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

function Write-LspObject([System.IO.Stream]$stream, $obj) {
    $json = $obj | ConvertTo-Json -Compress -Depth 12
    $body = $utf8.GetBytes($json)
    $hdr = [System.Text.Encoding]::ASCII.GetBytes("Content-Length: $($body.Length)`r`n`r`n")
    $stream.Write($hdr, 0, $hdr.Length)
    $stream.Write($body, 0, $body.Length)
    $stream.Flush()
}

function Resolve-DotNetIndex([string]$docText, [int]$line, [int]$character, [string]$enc) {
    $lines = $docText.Split([char]10)
    if ($line -ge $lines.Length) {
        return $docText.Length
    }
    $idx = 0
    for ($i = 0; $i -lt $line; $i++) {
        $idx += $lines[$i].Length + 1
    }
    $lineStr = $lines[$line]
    if ($enc -eq 'utf-16') {
        $col = [Math]::Min($character, $lineStr.Length)
        return $idx + $col
    } elseif ($enc -eq 'utf-8') {
        $bytes = $utf8.GetBytes($lineStr)
        $clamped = [Math]::Min($character, $bytes.Length)
        $prefix = $utf8.GetString($bytes, 0, $clamped)
        return $idx + $prefix.Length
    } else {
        throw "Unsupported test encoding: $enc"
    }
}

$docs = @{}
$closedUris = New-Object 'System.Collections.Generic.List[string]'
$heldRequests = @{}

while ($true) {
    $msg = Read-LspMessage $stdin
    if ($null -eq $msg) { break }

    $hasMethod = $null -ne $msg.PSObject.Properties['method']
    if (-not $hasMethod) { continue }
    $method = [string]$msg.method

    if ($method -eq 'initialize') {
        $saveCap = if ($SaveIncludeText) { @{ includeText = $true } } else { $true }
        Write-LspObject $stdout @{
            jsonrpc = '2.0'
            id = $msg.id
            result = @{
                serverInfo = @{ name = 'mock-sync-clangd'; version = '19.0.0' }
                capabilities = @{
                    positionEncoding = $Encoding
                    textDocumentSync = @{
                        openClose = $true
                        change = $SyncKind
                        save = $saveCap
                    }
                }
            }
        }
    }
    elseif ($method -eq 'initialized') {
        # ready
    }
    elseif ($method -eq 'textDocument/didOpen') {
        $td = $msg.params.textDocument
        $uri = [string]$td.uri
        $verList = New-Object 'System.Collections.Generic.List[int]'
        $verList.Add([int]$td.version)
        $docs[$uri] = @{
            uri = $uri
            languageId = [string]$td.languageId
            version = [int]$td.version
            versions = $verList
            text = [string]$td.text
            lastRanges = @()
            changeKinds = New-Object 'System.Collections.Generic.List[string]'
            savedCount = 0
            lastSavedText = $null
        }
    }
    elseif ($method -eq 'textDocument/didChange') {
        $td = $msg.params.textDocument
        $uri = [string]$td.uri
        $doc = $docs[$uri]
        $doc.version = [int]$td.version
        $doc.versions.Add([int]$td.version)
        $recordedRanges = @()
        foreach ($chg in @($msg.params.contentChanges)) {
            $hasRange = $null -ne $chg.PSObject.Properties['range']
            if ($hasRange -and $null -ne $chg.range) {
                $doc.changeKinds.Add('incremental')
                $r = $chg.range
                $recordedRanges += @{
                    startLine = [int]$r.start.line
                    startChar = [int]$r.start.character
                    endLine = [int]$r.end.line
                    endChar = [int]$r.end.character
                }
                $sIdx = Resolve-DotNetIndex $doc.text ([int]$r.start.line) ([int]$r.start.character) $Encoding
                $eIdx = Resolve-DotNetIndex $doc.text ([int]$r.end.line) ([int]$r.end.character) $Encoding
                $doc.text = $doc.text.Substring(0, $sIdx) + [string]$chg.text + $doc.text.Substring($eIdx)
            } else {
                $doc.changeKinds.Add('full')
                $doc.text = [string]$chg.text
            }
        }
        $doc.lastRanges = $recordedRanges
    }
    elseif ($method -eq 'textDocument/didSave') {
        $uri = [string]$msg.params.textDocument.uri
        if ($docs.ContainsKey($uri)) {
            $doc = $docs[$uri]
            $doc.savedCount = [int]$doc.savedCount + 1
            if ($null -ne $msg.params.PSObject.Properties['text']) {
                $doc.lastSavedText = [string]$msg.params.text
            } else {
                $doc.lastSavedText = $null
            }
        }
    }
    elseif ($method -eq 'textDocument/didClose') {
        $uri = [string]$msg.params.textDocument.uri
        $closedUris.Add($uri)
        $docs.Remove($uri) | Out-Null
    }
    elseif ($method -eq 'test/getDocState') {
        $uri = [string]$msg.params.uri
        $docPayload = $null
        if ($docs.ContainsKey($uri)) {
            $d = $docs[$uri]
            $docPayload = @{
                uri = $d.uri
                languageId = $d.languageId
                version = $d.version
                versions = @($d.versions)
                text = $d.text
                lastRanges = @($d.lastRanges)
                changeKinds = @($d.changeKinds)
                savedCount = $d.savedCount
                lastSavedText = $d.lastSavedText
            }
        }
        Write-LspObject $stdout @{
            jsonrpc = '2.0'
            id = $msg.id
            result = @{
                openUris = @($docs.Keys)
                closedUris = @($closedUris)
                doc = $docPayload
            }
        }
    }
    elseif ($method -eq 'textDocument/completion') {
        $uri = [string]$msg.params.textDocument.uri
        $ver = if ($docs.ContainsKey($uri)) { $docs[$uri].version } else { -1 }
        $ctx = $msg.params.context
        if ($null -ne $ctx -and $null -ne $ctx.PSObject.Properties['pinaraHoldTag']) {
            $tag = [string]$ctx.pinaraHoldTag
            $heldRequests[$tag] = @{ id = $msg.id; tag = $tag; version = $ver }
        } else {
            Write-LspObject $stdout @{
                jsonrpc = '2.0'
                id = $msg.id
                result = @{
                    label = if ($null -ne $ctx -and $null -ne $ctx.PSObject.Properties['pinaraLabel']) { [string]$ctx.pinaraLabel } else { 'immediate' }
                    serverDocVersion = $ver
                }
            }
            if ($null -ne $ctx -and $null -ne $ctx.PSObject.Properties['pinaraReleaseTag']) {
                $relTag = [string]$ctx.pinaraReleaseTag
                if ($heldRequests.ContainsKey($relTag)) {
                    $held = $heldRequests[$relTag]
                    $heldRequests.Remove($relTag) | Out-Null
                    Write-LspObject $stdout @{
                        jsonrpc = '2.0'
                        id = $held.id
                        result = @{
                            label = "released:$relTag"
                            serverDocVersion = $held.version
                        }
                    }
                }
            }
        }
    }
    elseif ($method -eq 'test/releaseHeld') {
        $relTag = [string]$msg.params.tag
        $released = $false
        if ($heldRequests.ContainsKey($relTag)) {
            $held = $heldRequests[$relTag]
            $heldRequests.Remove($relTag) | Out-Null
            Write-LspObject $stdout @{
                jsonrpc = '2.0'
                id = $held.id
                result = @{
                    label = "released:$relTag"
                    serverDocVersion = $held.version
                }
            }
            $released = $true
        }
        Write-LspObject $stdout @{
            jsonrpc = '2.0'
            id = $msg.id
            result = @{ released = $released }
        }
    }
    elseif ($method -eq 'test/emitDiagnostics') {
        $notifParams = @{
            uri = [string]$msg.params.uri
            diagnostics = @(@{ message = [string]$msg.params.message })
        }
        if ($null -ne $msg.params.PSObject.Properties['version'] -and $null -ne $msg.params.version) {
            $notifParams['version'] = [int]$msg.params.version
        }
        Write-LspObject $stdout @{
            jsonrpc = '2.0'
            method = 'textDocument/publishDiagnostics'
            params = $notifParams
        }
        Write-LspObject $stdout @{
            jsonrpc = '2.0'
            id = $msg.id
            result = @{ emitted = $true }
        }
    }
    elseif ($method -eq 'test/crash') {
        [Console]::Error.WriteLine('mock-sync-clangd: fatal simulated crash')
        [Environment]::Exit(77)
    }
    elseif ($method -eq 'shutdown') {
        Write-LspObject $stdout @{
            jsonrpc = '2.0'
            id = $msg.id
            result = $null
        }
    }
    elseif ($method -eq 'exit') {
        break
    }
}
"#;

fn unique_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pinara_l02_{label}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn spawn_mock_sync_server(
    dir: &std::path::Path,
    script_name: &str,
    session_id: u64,
    workspace_epoch: u64,
    encoding: &str,
    save_include_text: bool,
) -> (LspClient, tokio::sync::mpsc::Receiver<LspServerEvent>) {
    let script_path = dir.join(script_name);
    std::fs::write(&script_path, MOCK_SYNC_LSP_SERVER_PS).expect("write mock sync server");

    let mut args = vec![
        "-NoProfile".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-File".to_string(),
        script_path.to_string_lossy().into_owned(),
        "-Encoding".to_string(),
        encoding.to_string(),
    ];
    if save_include_text {
        args.push("-SaveIncludeText".to_string());
    }

    let mut cfg = LspProcessConfig::new("powershell.exe", dir).args(args);
    cfg.startup_timeout = Duration::from_secs(20);
    cfg.request_timeout = Duration::from_secs(15);
    cfg.shutdown_timeout = Duration::from_secs(5);

    LspClient::spawn(
        LspSessionId(session_id),
        WorkspaceId(100),
        WorkspaceEpoch(workspace_epoch),
        cfg,
    )
    .expect("spawn mock sync server")
}

#[tokio::test]
async fn l02_unicode_incremental_coalesced_sync_and_position_conversion_utf16_and_utf8() {
    let dir = unique_temp_dir("unicode_sync");

    for (idx, (enc_str, expected_enc)) in [
        ("utf-16", LspPositionEncoding::Utf16),
        ("utf-8", LspPositionEncoding::Utf8),
    ]
    .into_iter()
    .enumerate()
    {
        let (client, _events) = spawn_mock_sync_server(
            &dir,
            &format!("sync_{idx}.ps1"),
            (idx + 1) as u64,
            1,
            enc_str,
            true,
        );
        let init = client
            .initialize(&dir, "Pinara", "0.1.0", &[expected_enc], None)
            .await
            .expect("initialize");
        assert_eq!(init.position_encoding, expected_enc);
        assert!(init.text_document_sync.save_include_text);

        let mut sync =
            LspDocumentSynchronizer::new(client, &init, Some("stm32f4-debug".to_string()))
                .with_coalescing_policy(LspSyncCoalescingPolicy {
                    max_incremental_edits_per_change: 3,
                });

        let file_path = dir.join("中文 目录").join("main.c");
        let uri = path_to_file_uri(&file_path);
        let initial = "/* 中文 😀 */ int x = 0;\n\tconst char *s = \"e\u{0301}👨‍👩‍👧‍👦\";\n";
        let state = sync
            .open_document(LspOpenDocument {
                document_id: DocumentId(1),
                path: file_path.clone(),
                encoding: TextEncoding::Utf8 { bom: false },
                document_version: 0,
                text: initial.to_string(),
                language_id_override: None,
            })
            .await
            .expect("didOpen");
        assert!(matches!(
            state,
            LspDocumentSyncState::Synced { lsp_version: 1, .. }
        ));

        // 1) Single incremental edit immediately after `/* 中文 😀 */ `: replace `int` -> `volatile int`.
        let mut text = initial.to_string();
        let int_byte = text.find("int").unwrap();
        let edit1 = TextByteEdit::new(int_byte, int_byte + 3, "volatile int");
        text.replace_range(edit1.start_byte..edit1.old_end_byte, &edit1.new_text);
        assert!(
            sync.apply_byte_edits(DocumentId(1), 1, &[edit1], Some(&text))
                .await
                .expect("didChange 1")
        );

        let server_after_1 = sync
            .client()
            .send_request("test/getDocState", Some(json!({ "uri": uri })), None, None)
            .await
            .expect("getDocState 1");
        let doc1 = &server_after_1["doc"];
        assert_eq!(doc1["text"].as_str(), Some(text.as_str()));
        assert_eq!(doc1["version"].as_i64(), Some(2));
        // Verify exact negotiated range column sent on the wire:
        // UTF-16 col = 12 (emoji = 2 units), UTF-8 col = 18 (CJK 6B + emoji 4B).
        let expected_col = match expected_enc {
            LspPositionEncoding::Utf16 => 12,
            LspPositionEncoding::Utf8 => 18,
            LspPositionEncoding::Utf32 => 11,
        };
        assert_eq!(doc1["lastRanges"][0]["startLine"].as_i64(), Some(0));
        assert_eq!(
            doc1["lastRanges"][0]["startChar"].as_i64(),
            Some(expected_col)
        );

        // 2) Coalesced 3-edit batch (multiline + emoji + ZWJ line) -> ONE didChange advancing 2 -> 3.
        let p_emoji = text.find("😀").unwrap();
        let e_a = TextByteEdit::new(p_emoji, p_emoji + "😀".len(), "🚀核");
        text.replace_range(e_a.start_byte..e_a.old_end_byte, &e_a.new_text);
        sync.queue_byte_edits(DocumentId(1), 2, &[e_a], Some(&text));

        let p_zero = text.find("= 0;").unwrap();
        let e_b = TextByteEdit::new(p_zero, p_zero + 4, "= 42;\nint y = 7;");
        text.replace_range(e_b.start_byte..e_b.old_end_byte, &e_b.new_text);
        sync.queue_byte_edits(DocumentId(1), 3, &[e_b], Some(&text));

        let p_semi = text.rfind(';').unwrap();
        let e_c = TextByteEdit::new(p_semi, p_semi + 1, "; // 尾部 ✅");
        text.replace_range(e_c.start_byte..e_c.old_end_byte, &e_c.new_text);
        sync.queue_byte_edits(DocumentId(1), 4, &[e_c], Some(&text));

        assert!(
            sync.flush_pending_edits(DocumentId(1))
                .await
                .expect("flush coalesced")
        );

        let server_after_2 = sync
            .client()
            .send_request("test/getDocState", Some(json!({ "uri": uri })), None, None)
            .await
            .expect("getDocState 2");
        assert_eq!(server_after_2["doc"]["text"].as_str(), Some(text.as_str()));
        assert_eq!(server_after_2["doc"]["version"].as_i64(), Some(3));

        // 3) 4 queued edits exceed coalescing threshold (3) -> controlled Full sync advancing 3 -> 4.
        for step in 1..=4u64 {
            let end = text.len();
            let piece = format!("// 行{step}\n");
            let e = TextByteEdit::new(end, end, piece);
            text.replace_range(e.start_byte..e.old_end_byte, &e.new_text);
            sync.queue_byte_edits(DocumentId(1), 4 + step, &[e], Some(&text));
        }
        assert!(
            sync.flush_pending_edits(DocumentId(1))
                .await
                .expect("flush controlled full")
        );

        // 4) IME composing blocks didSave; committed save sends didSave with exact text.
        assert!(!sync.save_document(DocumentId(1), 8, true).await.unwrap());
        assert!(sync.save_document(DocumentId(1), 8, false).await.unwrap());

        let server_after_3 = sync
            .client()
            .send_request("test/getDocState", Some(json!({ "uri": uri })), None, None)
            .await
            .expect("getDocState 3");
        let doc3 = &server_after_3["doc"];
        assert_eq!(doc3["text"].as_str(), Some(text.as_str()));
        assert_eq!(
            doc3["versions"],
            json!([1, 2, 3, 4]),
            "LSP versions must remain strictly consecutive"
        );
        assert_eq!(
            doc3["changeKinds"].as_array().unwrap().last().unwrap(),
            "full"
        );
        assert_eq!(doc3["savedCount"].as_i64(), Some(1));
        assert_eq!(doc3["lastSavedText"].as_str(), Some(text.as_str()));

        // 5) Close document -> didClose removes it on server.
        assert!(sync.close_document(DocumentId(1)).await.unwrap());
        let server_after_close = sync
            .client()
            .send_request("test/getDocState", Some(json!({ "uri": uri })), None, None)
            .await
            .expect("getDocState close");
        assert!(server_after_close["doc"].is_null());
        assert!(
            server_after_close["closedUris"]
                .as_array()
                .unwrap()
                .iter()
                .any(|u| u.as_str() == Some(uri.as_str()))
        );

        let _ = sync.client().shutdown().await;
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn l02_out_of_order_responses_version_bump_and_publish_diagnostics_staleness() {
    let dir = unique_temp_dir("out_of_order");
    let (client, mut events) =
        spawn_mock_sync_server(&dir, "ooo_server.ps1", 10, 1, "utf-16", false);
    let init = client
        .initialize(&dir, "Pinara", "0.1.0", &[LspPositionEncoding::Utf16], None)
        .await
        .expect("initialize");

    let mut sync = LspDocumentSynchronizer::new(client, &init, Some("stm32f4-debug".to_string()));
    let file_path = dir.join("sensor.c");
    let uri = path_to_file_uri(&file_path);

    sync.open_document(LspOpenDocument {
        document_id: DocumentId(2),
        path: file_path.clone(),
        encoding: TextEncoding::Utf8 { bom: false },
        document_version: 0,
        text: "int sensor_read(void) { return 0; }\n".to_string(),
        language_id_override: None,
    })
    .await
    .expect("didOpen");

    // 1) Out-of-order completions at the SAME version: req1 is held, req2 resolves first and
    //    triggers server to release req1 afterwards -> req2 is Fresh, late req1 is SupersededRequest.
    let req1 = sync
        .dispatch_document_request(
            DocumentId(2),
            LspRequestKind::Completion,
            "textDocument/completion",
            Some(json!({
                "textDocument": { "uri": uri },
                "position": { "line": 0, "character": 10 },
                "context": { "pinaraHoldTag": "c1" }
            })),
            None,
            None,
        )
        .await
        .expect("dispatch req1")
        .expect("synced doc");

    let req2 = sync
        .dispatch_document_request(
            DocumentId(2),
            LspRequestKind::Completion,
            "textDocument/completion",
            Some(json!({
                "textDocument": { "uri": uri },
                "position": { "line": 0, "character": 10 },
                "context": { "pinaraLabel": "newer-c2", "pinaraReleaseTag": "c1" }
            })),
            None,
            None,
        )
        .await
        .expect("dispatch req2")
        .expect("synced doc");

    let ((stamp2, res2), (stamp1, res1)) = tokio::join!(req2.wait(), req1.wait());
    match sync.validate_response(&stamp2, res2) {
        LspValidatedResponse::Fresh(val) => {
            assert_eq!(val["label"].as_str(), Some("newer-c2"));
        }
        other => panic!("expected Fresh for req2, got {other:?}"),
    }
    match sync.validate_response(&stamp1, res1) {
        LspValidatedResponse::Stale(LspFreshnessVerdict::SupersededRequest { .. }) => {}
        other => panic!("expected SupersededRequest for late req1, got {other:?}"),
    }

    // 2) Dispatch req3 (held), then apply didChange advancing version 1 -> 2, then release req3 ->
    //    late req3 must be rejected as StaleDocumentVersion!
    let req3 = sync
        .dispatch_document_request(
            DocumentId(2),
            LspRequestKind::Completion,
            "textDocument/completion",
            Some(json!({
                "textDocument": { "uri": uri },
                "position": { "line": 0, "character": 10 },
                "context": { "pinaraHoldTag": "c3" }
            })),
            None,
            None,
        )
        .await
        .expect("dispatch req3")
        .expect("synced doc");

    let new_text = "int sensor_read(void) { return 99; }\n";
    let edit = TextByteEdit::new(31, 32, "99");
    sync.apply_byte_edits(DocumentId(2), 1, &[edit], Some(new_text))
        .await
        .expect("didChange after req3");

    let _ = sync
        .client()
        .send_request("test/releaseHeld", Some(json!({ "tag": "c3" })), None, None)
        .await
        .expect("release c3");
    let (stamp3, res3) = req3.wait().await;
    match sync.validate_response(&stamp3, res3) {
        LspValidatedResponse::Stale(LspFreshnessVerdict::StaleDocumentVersion {
            expected: 1,
            got: 0,
        }) => {}
        other => panic!("expected StaleDocumentVersion for req3, got {other:?}"),
    }

    // 3) Server emits publishDiagnostics for stale version 1 and current version 2.
    let _ = sync
        .client()
        .send_request(
            "test/emitDiagnostics",
            Some(json!({ "uri": uri, "version": 1, "message": "stale diag" })),
            None,
            None,
        )
        .await
        .expect("emit stale diag");
    let _ = sync
        .client()
        .send_request(
            "test/emitDiagnostics",
            Some(json!({ "uri": uri, "version": 2, "message": "fresh diag" })),
            None,
            None,
        )
        .await
        .expect("emit fresh diag");

    let mut seen_stale = false;
    let mut seen_fresh = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !(seen_stale && seen_fresh) && Instant::now() < deadline {
        if let Ok(Some(LspServerEvent::Notification {
            session_id,
            workspace_id,
            workspace_epoch,
            notification,
        })) = tokio::time::timeout(Duration::from_millis(500), events.recv()).await
            && notification.method == "textDocument/publishDiagnostics"
        {
            let params = notification.params.unwrap_or(Value::Null);
            let diag_uri = params["uri"].as_str().unwrap_or_default();
            let diag_ver = params["version"].as_i64().map(|v| v as i32);
            let verdict = sync.check_publish_diagnostics_freshness(
                session_id,
                workspace_id,
                workspace_epoch,
                Some("stm32f4-debug"),
                diag_uri,
                diag_ver,
            );
            if diag_ver == Some(1) {
                assert_eq!(
                    verdict,
                    LspFreshnessVerdict::StaleLspVersion {
                        expected: 2,
                        got: 1
                    }
                );
                seen_stale = true;
            } else if diag_ver == Some(2) {
                assert_eq!(verdict, LspFreshnessVerdict::Fresh);
                // Wrong target key must also be rejected.
                assert_eq!(
                    sync.check_publish_diagnostics_freshness(
                        session_id,
                        workspace_id,
                        workspace_epoch,
                        Some("stm32f4-release"),
                        diag_uri,
                        diag_ver,
                    ),
                    LspFreshnessVerdict::StaleTarget
                );
                seen_fresh = true;
            }
        }
    }
    assert!(
        seen_stale && seen_fresh,
        "must observe both stale and fresh publishDiagnostics"
    );

    let _ = sync.client().shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn l02_non_utf8_gating_save_as_and_crash_restart_resync_preserves_unsaved_edits() {
    let dir = unique_temp_dir("restart_resync");
    let (client1, _events1) = spawn_mock_sync_server(&dir, "srv1.ps1", 1, 1, "utf-16", false);
    let init1 = client1
        .initialize(&dir, "Pinara", "0.1.0", &[LspPositionEncoding::Utf16], None)
        .await
        .expect("init1");

    let mut sync = LspDocumentSynchronizer::new(client1, &init1, Some("stm32f4-debug".to_string()));

    // 1) GBK document is tracked locally but skipped from clangd didOpen.
    let gbk_path = dir.join("legacy.c");
    let gbk_uri = path_to_file_uri(&gbk_path);
    let st_gbk = sync
        .open_document(LspOpenDocument {
            document_id: DocumentId(10),
            path: gbk_path.clone(),
            encoding: TextEncoding::Gbk,
            document_version: 0,
            text: "// GBK 文件\nint legacy = 1;\n".to_string(),
            language_id_override: None,
        })
        .await
        .expect("open gbk");
    assert!(matches!(
        st_gbk,
        LspDocumentSyncState::SkippedNonUtf8 { .. }
    ));

    let probe_gbk = sync
        .client()
        .send_request(
            "test/getDocState",
            Some(json!({ "uri": gbk_uri })),
            None,
            None,
        )
        .await
        .expect("probe gbk");
    assert!(probe_gbk["doc"].is_null(), "GBK doc must not be synced");

    // 2) Convert encoding to UTF-8 + Save As -> didOpen fires for new URI.
    let utf8_path_a = dir.join("modern_a.c");
    let utf8_uri_a = path_to_file_uri(&utf8_path_a);
    let st_a = sync
        .update_document_identity(
            DocumentId(10),
            utf8_path_a.clone(),
            TextEncoding::Utf8 { bom: false },
            1,
            "// UTF-8 🚀\nint v = 1;\n".to_string(),
            None,
        )
        .await
        .expect("convert to utf8");
    assert!(matches!(
        st_a,
        LspDocumentSyncState::Synced { lsp_version: 1, .. }
    ));

    // Save As to modern_b.c -> closes modern_a.c and opens modern_b.c!
    let utf8_path_b = dir.join("modern_b.c");
    let utf8_uri_b = path_to_file_uri(&utf8_path_b);
    let unsaved_after_save_as = "// UTF-8 🚀\nint v = 2; // 未保存修改\n";
    sync.update_document_identity(
        DocumentId(10),
        utf8_path_b.clone(),
        TextEncoding::Utf8 { bom: false },
        2,
        unsaved_after_save_as.to_string(),
        None,
    )
    .await
    .expect("save as b");

    let probe_b = sync
        .client()
        .send_request(
            "test/getDocState",
            Some(json!({ "uri": utf8_uri_b })),
            None,
            None,
        )
        .await
        .expect("probe b");
    assert_eq!(probe_b["doc"]["text"].as_str(), Some(unsaved_after_save_as));
    assert!(
        probe_b["closedUris"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u.as_str() == Some(utf8_uri_a.as_str())),
        "Save As must emit didClose for old URI"
    );

    // Queue an additional unsaved edit AND hold a request from session 1 before server crashes.
    let req_session1 = sync
        .dispatch_document_request(
            DocumentId(10),
            LspRequestKind::Hover,
            "textDocument/completion",
            Some(json!({
                "textDocument": { "uri": utf8_uri_b },
                "position": { "line": 1, "character": 4 },
                "context": { "pinaraHoldTag": "before-crash" }
            })),
            None,
            None,
        )
        .await
        .expect("dispatch before crash")
        .expect("synced");
    let old_stamp = req_session1.stamp().clone();

    let final_unsaved = "// UTF-8 🚀\nint v = 999; // 崩溃前未保存编辑 ✅\n";
    let v_pos = unsaved_after_save_as.find("2;").unwrap();
    sync.queue_byte_edits(
        DocumentId(10),
        3,
        &[TextByteEdit::new(
            v_pos,
            unsaved_after_save_as.len(),
            "999; // 崩溃前未保存编辑 ✅\n",
        )],
        Some(final_unsaved),
    );

    // 3) Crash server #1!
    let _ = sync.client().send_notification("test/crash", None).await;
    let (_, crash_res) = req_session1.wait().await;
    assert!(matches!(crash_res, Err(LspError::ServerExited { .. })));

    // 4) Spawn fresh server #2 (negotiating UTF-8!) and reattach -> must resync unsaved edits!
    let (client2, _events2) = spawn_mock_sync_server(&dir, "srv2.ps1", 2, 1, "utf-8", false);
    let init2 = client2
        .initialize(&dir, "Pinara", "0.1.0", &[LspPositionEncoding::Utf8], None)
        .await
        .expect("init2");
    assert_eq!(init2.position_encoding, LspPositionEncoding::Utf8);

    let resynced = sync
        .reattach_restarted_client(client2, &init2, Some("stm32f4-debug".to_string()))
        .await
        .expect("reattach");
    assert_eq!(resynced, 1);

    // Session 1 stamp must now be rejected as StaleSession.
    assert_eq!(
        sync.validate_response(&old_stamp, Ok(json!({ "ok": true }))),
        LspValidatedResponse::Stale(LspFreshnessVerdict::StaleSession)
    );

    // New server #2 must hold the exact unsaved buffer content at fresh version 1!
    let probe_after_restart = sync
        .client()
        .send_request(
            "test/getDocState",
            Some(json!({ "uri": utf8_uri_b })),
            None,
            None,
        )
        .await
        .expect("probe after restart");
    assert_eq!(
        probe_after_restart["doc"]["text"].as_str(),
        Some(final_unsaved),
        "restarted LSP server must receive full unsaved in-memory buffer"
    );
    assert_eq!(probe_after_restart["doc"]["version"].as_i64(), Some(1));

    // Verify incremental edit still works under the newly negotiated UTF-8 encoding!
    let pos_999 = final_unsaved.find("999").unwrap();
    let after_restart_edit = "// UTF-8 🚀\nint v = 1000; // 崩溃前未保存编辑 ✅\n";
    let range_check = LspRange::new(LspPosition::new(1, 8), LspPosition::new(1, 11));
    assert_eq!(
        pinara_core::LineIndex::new(final_unsaved).byte_range_to_lsp_range(
            final_unsaved,
            pos_999..pos_999 + 3,
            LspPositionEncoding::Utf8
        ),
        range_check
    );
    sync.apply_byte_edits(
        DocumentId(10),
        4,
        &[TextByteEdit::new(pos_999, pos_999 + 3, "1000")],
        Some(after_restart_edit),
    )
    .await
    .expect("edit after restart");
    let probe_after_edit = sync
        .client()
        .send_request(
            "test/getDocState",
            Some(json!({ "uri": utf8_uri_b })),
            None,
            None,
        )
        .await
        .expect("probe after edit");
    assert_eq!(
        probe_after_edit["doc"]["text"].as_str(),
        Some(after_restart_edit)
    );
    assert_eq!(probe_after_edit["doc"]["version"].as_i64(), Some(2));

    let _ = sync.client().shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
