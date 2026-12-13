use std::path::PathBuf;
use std::time::{Duration, Instant};

use pinara_core::{
    ColumnUnit, DiagnosticSeverity, DiagnosticSource, DocumentId, LspCompletionTextEdit,
    LspCompletionTriggerKind, LspFreshnessVerdict, LspLifecycleStatus, LspOpenDocument,
    LspPosition, LspPositionEncoding, LspProcessConfig, LspSessionId, TextByteEdit, TextEncoding,
    WorkspaceEpoch, WorkspaceId, lsp_diagnostics_to_build_diagnostics, path_to_file_uri,
};
use pinara_engine::lsp::{LspFeatureOutcome, LspService, LspServiceEvent, LspStartSessionRequest};
use pinara_engine::process::CancelToken;

#[path = "lsp_features/code_graph.rs"]
mod code_graph;

/// Real Windows subprocess mock LSP server (strictly isolated in `tests/`) implementing:
/// - `initialize` / `initialized` with completion, hover, definition capabilities;
/// - `window/workDoneProgress/create` + `$/progress` (`begin` -> `report` -> `end`);
/// - Incremental UTF-16 `didChange` replay;
/// - Live `textDocument/publishDiagnostics` (reports `bad_sym` error at exact UTF-16 column,
///   and clears diagnostics automatically once `bad_sym` is removed);
/// - `textDocument/completion` (snippet stripping + exact UTF-16 `textEdit` + optional delayed reply
///   for out-of-order staleness verification);
/// - `textDocument/hover` (reflecting live unsaved document buffer contents);
/// - `textDocument/definition` (returning cross-file `LocationLink` to a header file);
/// - Simulated unexpected server crash when a file contains `TRIGGER_LSP_CRASH`.
const MOCK_L03_LSP_SERVER_PS: &str = r#"
param(
    [string]$DefTargetUri = '',
    [int]$DefTargetLine = 2,
    [int]$DefTargetChar = 8,
    [switch]$EmitProgress,
    [switch]$InspectDocuments,
    [switch]$Graph
)
$ErrorActionPreference = 'Stop'
$stdin = [Console]::OpenStandardInput()
$stdout = [Console]::OpenStandardOutput()
$stderr = [Console]::Error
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
    $json = $obj | ConvertTo-Json -Compress -Depth 16
    $body = $utf8.GetBytes($json)
    $hdr = [System.Text.Encoding]::ASCII.GetBytes("Content-Length: $($body.Length)`r`n`r`n")
    $stream.Write($hdr, 0, $hdr.Length)
    $stream.Write($body, 0, $body.Length)
    $stream.Flush()
}

function Resolve-Utf16Index([string]$docText, [int]$line, [int]$character) {
    $lines = $docText.Split([char]10)
    if ($line -ge $lines.Length) { return $docText.Length }
    $idx = 0
    for ($i = 0; $i -lt $line; $i++) { $idx += $lines[$i].Length + 1 }
    $col = [Math]::Min($character, $lines[$line].Length)
    return $idx + $col
}

function Publish-DiagnosticsForDoc($doc) {
    $diags = @()
    $lines = $doc.text.Split([char]10)
    for ($ln = 0; $ln -lt $lines.Length; $ln++) {
        $lineStr = $lines[$ln]
        $pos = $lineStr.IndexOf('bad_sym')
        if ($pos -ge 0) {
            $diags += @{
                range = @{
                    start = @{ line = $ln; character = $pos }
                    end   = @{ line = $ln; character = ($pos + 7) }
                }
                severity = 1
                code = 'undeclared_var_use'
                source = 'clang'
                message = "use of undeclared identifier 'bad_sym'"
            }
        }
    }
    Write-LspObject $stdout @{
        jsonrpc = '2.0'
        method = 'textDocument/publishDiagnostics'
        params = @{
            uri = $doc.uri
            version = $doc.version
            diagnostics = $diags
        }
    }
}

$docs = @{}
$documentMessages = New-Object 'System.Collections.Generic.List[object]'
$heldCompletion = $null
$nextServerReqId = 900

while ($true) {
    $msg = Read-LspMessage $stdin
    if ($null -eq $msg) { break }

    $hasMethod = $null -ne $msg.PSObject.Properties['method']
    if (-not $hasMethod) {
        # Response to server-initiated request (e.g. window/workDoneProgress/create)
        if ($EmitProgress -and $msg.id -eq 900) {
            Write-LspObject $stdout @{
                jsonrpc = '2.0'
                method = '$/progress'
                params = @{
                    token = 'bg-index'
                    value = @{ kind = 'begin'; title = 'indexing'; message = 'main.c'; percentage = 10 }
                }
            }
            Start-Sleep -Milliseconds 40
            Write-LspObject $stdout @{
                jsonrpc = '2.0'
                method = '$/progress'
                params = @{
                    token = 'bg-index'
                    value = @{ kind = 'report'; message = 'board.h'; percentage = 80 }
                }
            }
            Start-Sleep -Milliseconds 40
            Write-LspObject $stdout @{
                jsonrpc = '2.0'
                method = '$/progress'
                params = @{
                    token = 'bg-index'
                    value = @{ kind = 'end'; message = 'done' }
                }
            }
        }
        continue
    }

    $method = [string]$msg.method
    if ($InspectDocuments -and $method.StartsWith('textDocument/')) {
        $documentMessages.Add($msg)
    }

    if ($method -eq 'initialize') {
        $stderr.WriteLine('mock-clangd: initialized for L-03 test')
        $stderr.Flush()
        Write-LspObject $stdout @{
            jsonrpc = '2.0'
            id = $msg.id
            result = @{
                serverInfo = @{ name = 'mock-clangd'; version = '19.1.0' }
                capabilities = @{
                    positionEncoding = 'utf-16'
                    textDocumentSync = @{
                        openClose = $true
                        change = 2
                        save = $true
                    }
                    completionProvider = @{
                        triggerCharacters = @('.', '>', ':')
                    }
                    hoverProvider = $true
                    definitionProvider = $true
                    callHierarchyProvider = $Graph.IsPresent
                    documentSymbolProvider = $Graph.IsPresent
                }
            }
        }
    }
    elseif ($method -eq 'initialized') {
        if ($EmitProgress) {
            Write-LspObject $stdout @{
                jsonrpc = '2.0'
                id = $nextServerReqId
                method = 'window/workDoneProgress/create'
                params = @{ token = 'bg-index' }
            }
        }
    }
    elseif ($method -eq 'textDocument/didOpen') {
        $td = $msg.params.textDocument
        $uri = [string]$td.uri
        $docs[$uri] = @{
            uri = $uri
            version = [int]$td.version
            text = [string]$td.text
        }
        Publish-DiagnosticsForDoc $docs[$uri]
    }
    elseif ($method -eq 'textDocument/didChange') {
        $td = $msg.params.textDocument
        $uri = [string]$td.uri
        if ($docs.ContainsKey($uri)) {
            $doc = $docs[$uri]
            $doc.version = [int]$td.version
            foreach ($chg in @($msg.params.contentChanges)) {
                $hasRange = $null -ne $chg.PSObject.Properties['range']
                if ($hasRange -and $null -ne $chg.range) {
                    $r = $chg.range
                    $sIdx = Resolve-Utf16Index $doc.text ([int]$r.start.line) ([int]$r.start.character)
                    $eIdx = Resolve-Utf16Index $doc.text ([int]$r.end.line) ([int]$r.end.character)
                    $doc.text = $doc.text.Substring(0, $sIdx) + [string]$chg.text + $doc.text.Substring($eIdx)
                } else {
                    $doc.text = [string]$chg.text
                }
            }
            if ($doc.text.Contains('TRIGGER_LSP_CRASH')) {
                $stderr.WriteLine('mock-clangd: fatal simulated crash')
                $stderr.Flush()
                exit 42
            }
            Publish-DiagnosticsForDoc $doc
        }
    }
    elseif ($method -eq 'textDocument/didClose') {
        $uri = [string]$msg.params.textDocument.uri
        $docs.Remove($uri) | Out-Null
    }
    elseif ($method -eq 'textDocument/completion') {
        $uri = [string]$msg.params.textDocument.uri
        $pos = $msg.params.position
        $line = [int]$pos.line
        $ch = [int]$pos.character
        $doc = $docs[$uri]

        if ($null -ne $doc -and $doc.text.Contains('HOLD_FIRST_COMPLETION') -and $null -eq $heldCompletion) {
            $heldCompletion = @{ id = $msg.id; line = $line; character = $ch }
            continue
        }

        $items = @(
            @{
                label = 'HAL_GPIO_TogglePin'
                kind = 3
                detail = 'void (GPIO_TypeDef *, uint16_t)'
                documentation = @{ kind = 'markdown'; value = 'Toggle STM32 GPIO pin' }
                insertTextFormat = 2
                textEdit = @{
                    range = @{
                        start = @{ line = $line; character = [Math]::Max(0, $ch - 4) }
                        end   = @{ line = $line; character = $ch }
                    }
                    newText = 'HAL_GPIO_TogglePin(${1:GPIOA}, ${2:LED_PIN})$0'
                }
            },
            @{
                label = 'g_led_ticks'
                kind = 6
                detail = 'volatile uint32_t'
            }
        )
        Write-LspObject $stdout @{
            jsonrpc = '2.0'
            id = $msg.id
            result = @{ isIncomplete = $false; items = $items }
        }

        if ($null -ne $heldCompletion) {
            $hc = $heldCompletion
            $heldCompletion = $null
            Write-LspObject $stdout @{
                jsonrpc = '2.0'
                id = $hc.id
                result = @{
                    isIncomplete = $false
                    items = @(@{ label = 'STALE_OLDER_COMPLETION'; kind = 6 })
                }
            }
        }
    }
    elseif ($method -eq 'textDocument/hover') {
        $uri = [string]$msg.params.textDocument.uri
        $pos = $msg.params.position
        $line = [int]$pos.line
        $ch = [int]$pos.character
        $doc = $docs[$uri]
        $markdown = if ($null -ne $doc -and $doc.text.Contains('UNSAVED_RESTART_TOKEN')) {
            '```c' + "`n" + 'uint32_t UNSAVED_RESTART_TOKEN' + "`n" + '```'
        } else {
            '```c' + "`n" + 'volatile uint32_t g_led_ticks' + "`n" + '```' + "`n`nSTM32 tick counter"
        }
        if ($InspectDocuments) {
            $markdown = @{
                documents = $docs
                messages = $documentMessages.ToArray()
            } | ConvertTo-Json -Compress -Depth 16
        }
        Write-LspObject $stdout @{
            jsonrpc = '2.0'
            id = $msg.id
            result = @{
                contents = @{ kind = 'markdown'; value = $markdown }
                range = @{
                    start = @{ line = $line; character = $ch }
                    end   = @{ line = $line; character = ($ch + 5) }
                }
            }
        }
    }
    elseif ($method -eq 'textDocument/definition') {
        $pos = $msg.params.position
        $line = [int]$pos.line
        $ch = [int]$pos.character
        $targetUri = if ([string]::IsNullOrEmpty($DefTargetUri)) { [string]$msg.params.textDocument.uri } else { $DefTargetUri }
        Write-LspObject $stdout @{
            jsonrpc = '2.0'
            id = $msg.id
            result = @(
                @{
                    originSelectionRange = @{
                        start = @{ line = $line; character = $ch }
                        end   = @{ line = $line; character = ($ch + 8) }
                    }
                    targetUri = $targetUri
                    targetRange = @{
                        start = @{ line = $DefTargetLine; character = 0 }
                        end   = @{ line = $DefTargetLine; character = 32 }
                    }
                    targetSelectionRange = @{
                        start = @{ line = $DefTargetLine; character = $DefTargetChar }
                        end   = @{ line = $DefTargetLine; character = ($DefTargetChar + 8) }
                    }
                }
            )
        }
    }
    elseif ($method -eq 'textDocument/prepareCallHierarchy' -or $method -eq 'textDocument/documentSymbol') {
        $range = @{ start = @{line = 0; character = 5}; end = @{line = 0; character = 9} }
        $item = @{
            uri = $msg.params.textDocument.uri; kind = 12; name = 'root'
            range = $range; selectionRange = $range; data = @{ opaque = @(9, 7) }
        }
        Write-LspObject $stdout @{ jsonrpc = '2.0'; id = $msg.id; result = @($item) }
    }
    elseif ($method -eq 'callHierarchy/incomingCalls') {
        $item = $msg.params.item
        if ($item.data.opaque[1] -ne 7) { throw 'Call hierarchy data lost' }
        $item.name = 'caller'
        Write-LspObject $stdout @{ jsonrpc = '2.0'; id = $msg.id; result = @(
            @{ from = $item; fromRanges = @($item.selectionRange) }
        ) }
    }
    elseif ($method -eq 'callHierarchy/outgoingCalls') {
        Write-LspObject $stdout @{ jsonrpc = '2.0'; id = $msg.id; error = @{code = -32601; message = 'unsupported direction'} }
    }
    elseif ($method -eq 'shutdown') {
        Write-LspObject $stdout @{ jsonrpc = '2.0'; id = $msg.id; result = $null }
    }
    elseif ($method -eq 'exit') {
        exit 0
    }
}
"#;

fn unique_temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "pinara-l03-engine-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn mock_server_config(
    work_dir: &PathBuf,
    def_target_uri: Option<&str>,
    def_target_line: u32,
    def_target_char: u32,
    emit_progress: bool,
) -> LspProcessConfig {
    let script_path = work_dir.join("mock_l03_lsp_server.ps1");
    std::fs::write(&script_path, MOCK_L03_LSP_SERVER_PS).expect("write mock server script");
    let mut args = vec![
        "-NoLogo".to_string(),
        "-NoProfile".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-File".to_string(),
        script_path.to_string_lossy().into_owned(),
        "-DefTargetLine".to_string(),
        def_target_line.to_string(),
        "-DefTargetChar".to_string(),
        def_target_char.to_string(),
    ];
    if let Some(uri) = def_target_uri {
        args.push("-DefTargetUri".to_string());
        args.push(uri.to_string());
    }
    if emit_progress {
        args.push("-EmitProgress".to_string());
    }
    LspProcessConfig::new("powershell.exe", work_dir).args(args)
}

async fn recv_matching<F, R>(
    rx: &mut tokio::sync::mpsc::Receiver<LspServiceEvent>,
    timeout: Duration,
    mut pred: F,
) -> R
where
    F: FnMut(LspServiceEvent) -> Option<R>,
{
    let deadline = Instant::now() + timeout;
    loop {
        let rem = deadline
            .checked_duration_since(Instant::now())
            .expect("timed out waiting for expected LspServiceEvent");
        let evt = tokio::time::timeout(rem, rx.recv())
            .await
            .expect("timeout receiving LspServiceEvent")
            .expect("LspServiceEvent channel closed unexpectedly");
        if let Some(matched) = pred(evt) {
            return matched;
        }
    }
}

#[tokio::test]
async fn service_congestion_preserves_document_lifetimes_latest_text_and_wire_order() {
    let dir = unique_temp_dir("congestion");
    let main_c = dir.join("main.c");
    let renamed_c = dir.join("renamed.c");
    let other_c = dir.join("other.c");
    let mut cfg = mock_server_config(&dir, None, 0, 0, false);
    cfg.args.push("-InspectDocuments".into());
    let (service, mut events) = LspService::spawn(&tokio::runtime::Handle::current());
    service.start_session(LspStartSessionRequest {
        session_id: LspSessionId(1),
        workspace_id: WorkspaceId(1),
        workspace_epoch: WorkspaceEpoch(1),
        workspace_root: dir.clone(),
        config: cfg,
        target_key: None,
        preferred_encodings: vec![LspPositionEncoding::Utf16],
    });
    recv_matching(&mut events, Duration::from_secs(15), |evt| match evt {
        LspServiceEvent::Initialized { .. } => Some(()),
        _ => None,
    })
    .await;

    // The current-thread runtime cannot drain the actor until the first await below.
    for id in 10..1034 {
        service.open_document(LspOpenDocument {
            document_id: DocumentId(id),
            path: dir.join(format!("temporary-{id}.c")),
            encoding: TextEncoding::Utf8 { bom: false },
            document_version: 0,
            text: String::new(),
            language_id_override: None,
        });
        service.close_document(DocumentId(id));
    }
    for (id, path) in [(1, main_c.clone()), (2, other_c.clone())] {
        service.open_document(LspOpenDocument {
            document_id: DocumentId(id),
            path,
            encoding: TextEncoding::Utf8 { bom: false },
            document_version: 0,
            text: String::new(),
            language_id_override: None,
        });
    }
    for version in 1..=2048 {
        service.apply_byte_edits(
            DocumentId(1),
            version,
            Vec::new(),
            Some(format!("// 中文🚀 revision {version}\n")),
        );
        service.apply_full_text_change(DocumentId(2), version, format!("other {version}"));
    }
    service.save_document(DocumentId(1), 2048, false);
    service.update_document_identity(
        DocumentId(1),
        renamed_c.clone(),
        TextEncoding::Utf8 { bom: false },
        2048,
        "// 中文🚀 revision 2048\n".into(),
        None,
    );
    for version in 2049..=4096 {
        service.apply_full_text_change(DocumentId(1), version, format!("renamed {version}"));
    }
    service.close_document(DocumentId(1));
    service.open_document(LspOpenDocument {
        document_id: DocumentId(1),
        path: renamed_c.clone(),
        encoding: TextEncoding::Utf8 { bom: false },
        document_version: 0,
        text: "reopened ".into(),
        language_id_override: None,
    });
    for (version, start_byte, new_text) in [(1, 9, "中"), (2, 12, "🚀")] {
        service.apply_byte_edits(
            DocumentId(1),
            version,
            vec![TextByteEdit {
                start_byte,
                old_end_byte: start_byte,
                new_text: new_text.into(),
            }],
            None,
        );
    }

    let outcome = tokio::time::timeout(
        Duration::from_secs(30),
        service.request_hover(
            DocumentId(1),
            LspPosition::new(0, 0),
            Some(Duration::from_secs(15)),
            None,
        ),
    )
    .await
    .expect("congested service makes progress")
    .expect("hover request");
    let LspFeatureOutcome::Fresh {
        value: Some(hover), ..
    } = outcome
    else {
        panic!("expected fresh server inspection, got {outcome:?}");
    };
    let report: serde_json::Value =
        serde_json::from_str(&hover.contents_markdown).expect("server document report");
    let main_uri = path_to_file_uri(&main_c);
    let renamed_uri = path_to_file_uri(&renamed_c);
    let other_uri = path_to_file_uri(&other_c);
    let documents = report["documents"].as_object().unwrap();
    assert_eq!(documents.len(), 2, "every temporary document was closed");
    assert!(!documents.contains_key(&main_uri));
    assert_eq!(documents[&renamed_uri]["text"], "reopened 中🚀");
    assert_eq!(documents[&renamed_uri]["version"], 2);
    assert_eq!(documents[&other_uri]["text"], "other 2048");
    assert_eq!(documents[&other_uri]["version"], 2);

    let messages = report["messages"].as_array().unwrap();
    for id in 10..1034 {
        let uri = path_to_file_uri(&dir.join(format!("temporary-{id}.c")));
        let methods: Vec<_> = messages
            .iter()
            .filter(|message| message["params"]["textDocument"]["uri"] == uri)
            .map(|message| message["method"].as_str().unwrap())
            .collect();
        assert_eq!(methods, ["textDocument/didOpen", "textDocument/didClose"]);
    }
    let main_messages: Vec<_> = messages
        .iter()
        .filter(|message| {
            let uri = &message["params"]["textDocument"]["uri"];
            uri == &main_uri || uri == &renamed_uri
        })
        .collect();
    let methods: Vec<_> = main_messages
        .iter()
        .map(|message| message["method"].as_str().unwrap())
        .collect();
    assert_eq!(
        methods,
        [
            "textDocument/didOpen",
            "textDocument/didChange",
            "textDocument/didSave",
            "textDocument/didClose",
            "textDocument/didOpen",
            "textDocument/didChange",
            "textDocument/didClose",
            "textDocument/didOpen",
            "textDocument/didChange",
            "textDocument/hover",
        ]
    );
    assert_eq!(
        main_messages[1]["params"]["contentChanges"][0]["text"],
        "// 中文🚀 revision 2048\n"
    );
    assert_eq!(
        main_messages[5]["params"]["contentChanges"][0]["text"],
        "renamed 4096"
    );

    service.stop_session().await;
    service.shutdown_nowait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
#[ignore = "requires PINARA_CLANGD and PINARA_ESP_SOURCE under an ESP-IDF project's main directory"]
async fn real_clangd_uses_existing_idf_database_without_file_api() {
    use pinara_core::{
        LspBindingPlan, WorkspaceTrustState, lsp_features::plan_editor_clangd_binding,
    };
    use pinara_engine::project_inspect::inspect_workspace_project_readonly;

    let path = PathBuf::from(std::env::var_os("PINARA_ESP_SOURCE").unwrap());
    let root = path.parent().unwrap().parent().unwrap().to_path_buf();
    let clangd = PathBuf::from(std::env::var_os("PINARA_CLANGD").unwrap());
    let info = inspect_workspace_project_readonly(root.clone(), None, None, CancelToken::new())
        .await
        .unwrap();
    assert!(info.project_config.build.is_esp_idf());
    assert!(info.cmake.cached_file_api.is_none());
    let LspBindingPlan::Ready(mut ready) = plan_editor_clangd_binding(
        &root,
        Some(WorkspaceTrustState::Trusted),
        Some(&clangd),
        info.editor_compile_db.as_ref(),
    ) else {
        panic!("expected to bind the existing ESP-IDF database")
    };
    assert_eq!(ready.config.compile_commands_dir, Some(root.join("build")));
    assert!(!ready.config.query_drivers.is_empty());
    ready.config.background_index = false;
    let source = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\r\n", "\n");
    let (line, col) = source
        .lines()
        .enumerate()
        .find_map(|(line, text)| text.find("FreeRTOS.h").map(|col| (line, col)))
        .expect("include FreeRTOS.h");
    let (service, mut events) = LspService::spawn(&tokio::runtime::Handle::current());
    let id = DocumentId(1);
    service.open_document(LspOpenDocument {
        document_id: id,
        path,
        encoding: TextEncoding::Utf8 { bom: false },
        document_version: 1,
        text: format!(
            "{source}\ntypedef char pinara_target_check[sizeof(void*) == 4 ? 1 : -1];\nint pinara_probe = pinara_undeclared;\n"
        ),
        language_id_override: None,
    });
    service.start_session(LspStartSessionRequest {
        session_id: LspSessionId(1),
        workspace_id: WorkspaceId(1),
        workspace_epoch: WorkspaceEpoch(1),
        workspace_root: root,
        config: ready.config.into_process_config().unwrap(),
        target_key: Some(ready.target_key),
        preferred_encodings: vec![LspPositionEncoding::Utf16],
    });
    let timeout = Duration::from_secs(20);
    let diagnostics = recv_matching(&mut events, timeout, |event| match event {
        LspServiceEvent::DiagnosticsPublished { params, .. } if params.version == Some(1) => {
            Some(params.diagnostics)
        }
        _ => None,
    })
    .await;
    let errors: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.severity == pinara_core::LspDiagnosticSeverity::Error)
        .collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].message.contains("pinara_undeclared"),
        "{errors:?}"
    );
    let definitions = service
        .request_definition(
            id,
            LspPosition::new(line as u32, col as u32),
            Some(timeout),
            None,
        )
        .await
        .unwrap();
    service.stop_session().await;
    let LspFeatureOutcome::Fresh { value, .. } = definitions else {
        panic!("stale response")
    };
    assert!(value.iter().any(|loc| {
        pinara_core::file_uri_to_path(&loc.target_uri)
            .is_some_and(|p| p.ends_with("FreeRTOS.h") && p.is_file())
    }));
}

#[tokio::test]
#[ignore = "requires real clangd, Arm GCC and the configured STM32F103 Debug fixture"]
async fn real_clangd_uses_stm32_compile_commands() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/projects/stm32f103_minimal_c")
        .canonicalize()
        .expect("STM32F103 fixture");
    let build_dir = root.join("build/Debug");
    assert!(
        build_dir.join("compile_commands.json").is_file(),
        "run cmake --preset Debug in the fixture first"
    );
    let clangd = std::env::var_os("PINARA_CLANGD").expect("set PINARA_CLANGD to clangd");
    let driver = std::env::var_os("PINARA_ARM_GCC")
        .expect("set PINARA_ARM_GCC to the compiler used by CMake");
    let mut config = pinara_core::ClangdLaunchConfig::new(clangd, &root);
    config.compile_commands_dir = Some(build_dir);
    config.query_drivers.push(driver.into());
    config.background_index = false;
    let path = root.join("main.c");
    let source = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\r\n", "\n");
    let target_check = "\n#if !defined(__ARM_ARCH_7M__)\n#error wrong_target\n#endif\n";
    let clean = format!("{source}{target_check}");
    let invalid_line = "int pinara_clangd_check = pinara_undeclared;\n";
    let id = DocumentId(1);
    let (service, mut events) = LspService::spawn(&tokio::runtime::Handle::current());
    service.open_document(LspOpenDocument {
        document_id: id,
        path: path.clone(),
        encoding: TextEncoding::Utf8 { bom: false },
        document_version: 1,
        text: format!("{clean}{invalid_line}"),
        language_id_override: None,
    });
    service.start_session(LspStartSessionRequest {
        session_id: LspSessionId(1),
        workspace_id: WorkspaceId(1),
        workspace_epoch: WorkspaceEpoch(1),
        workspace_root: root,
        config: config.into_process_config().unwrap(),
        target_key: None,
        preferred_encodings: vec![LspPositionEncoding::Utf16],
    });

    let timeout = Duration::from_secs(20);
    let diagnostics = recv_matching(&mut events, timeout, |event| match event {
        LspServiceEvent::DiagnosticsPublished { params, .. } if params.version == Some(1) => {
            Some(params.diagnostics)
        }
        _ => None,
    })
    .await;
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert!(
        diagnostics[0].message.contains("pinara_undeclared"),
        "{diagnostics:?}"
    );

    service.apply_byte_edits(
        id,
        2,
        vec![TextByteEdit::new(
            clean.len(),
            clean.len() + invalid_line.len(),
            "",
        )],
        Some(clean),
    );
    let fixed = recv_matching(&mut events, timeout, |event| match event {
        LspServiceEvent::DiagnosticsPublished { params, .. } if params.version == Some(2) => {
            Some(params.diagnostics)
        }
        _ => None,
    })
    .await;
    assert!(fixed.is_empty(), "{fixed:?}");

    let (line, include) = source
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("#include <stdint.h>"))
        .unwrap();
    let position = LspPosition::new(line as u32, include.find("stdint").unwrap() as u32);
    let definitions = service
        .request_definition(id, position, Some(timeout), None)
        .await
        .unwrap();
    let LspFeatureOutcome::Fresh { value, .. } = definitions else {
        panic!("expected a current definition response")
    };
    assert!(
        value
            .iter()
            .any(|loc| pinara_core::file_uri_to_path(&loc.target_uri)
                .is_some_and(|p| p.ends_with("stdint.h") && p.is_file())),
        "{value:?}"
    );
    service.stop_session().await;
}

#[tokio::test]
async fn l03_service_progress_diagnostics_completion_hover_definition_and_utf16_unicode() {
    let dir = unique_temp_dir("features");
    let main_c = dir.join("main.c");
    let board_h = dir.join("board.h");
    std::fs::write(
        &board_h,
        "// 头文件🚀\n#define LED_PIN 5\nvoid board_led_init(void);\n",
    )
    .expect("write board.h");
    // Line 0: "// 中文🚀 bad_sym();\n"
    // Chars: '/', '/', ' ', '中', '文', '🚀', ' ' (7 chars), UTF-16 code units = 8
    let initial_text = "// 中文🚀 bad_sym();\nHAL_\n".to_string();
    std::fs::write(&main_c, &initial_text).expect("write main.c");

    let board_uri = path_to_file_uri(&board_h);
    let cfg = mock_server_config(&dir, Some(&board_uri), 2, 5, true);

    let (service, mut events) = LspService::spawn(&tokio::runtime::Handle::current());
    let doc_id = DocumentId(1);
    // Open document BEFORE starting session to prove queued open docs sync on startup!
    service.open_document(LspOpenDocument {
        document_id: doc_id,
        path: main_c.clone(),
        encoding: TextEncoding::Utf8 { bom: false },
        document_version: 1,
        text: initial_text.clone(),
        language_id_override: None,
    });

    service.start_session(LspStartSessionRequest {
        session_id: LspSessionId(1),
        workspace_id: WorkspaceId(1),
        workspace_epoch: WorkspaceEpoch(1),
        workspace_root: dir.clone(),
        config: cfg,
        target_key: Some("debug:app.elf".to_string()),
        preferred_encodings: vec![LspPositionEncoding::Utf16],
    });

    // 1) Wait for Initialized + Indexing progress -> Ready cycle
    let mut saw_indexing = false;
    let mut saw_initial_diag = false;
    let mut initial_diag_params = None;
    let mut saw_initialized = false;

    let deadline = Instant::now() + Duration::from_secs(15);
    while !(saw_initialized
        && saw_indexing
        && saw_initial_diag
        && service.snapshot().status == LspLifecycleStatus::Ready)
    {
        let rem = deadline
            .checked_duration_since(Instant::now())
            .expect("timed out waiting for startup, indexing, and initial diagnostics");
        let evt = tokio::time::timeout(rem, events.recv())
            .await
            .expect("event timeout")
            .expect("event channel open");
        match evt {
            LspServiceEvent::Initialized {
                resynced_documents,
                summary,
                ..
            } => {
                assert_eq!(resynced_documents, 1);
                assert_eq!(summary.position_encoding, LspPositionEncoding::Utf16);
                assert!(summary.features.completion_supported);
                assert!(summary.features.hover_supported);
                assert!(summary.features.definition_supported);
                saw_initialized = true;
            }
            LspServiceEvent::LifecycleChanged {
                status: LspLifecycleStatus::Indexing,
                ..
            } => {
                saw_indexing = true;
            }
            LspServiceEvent::DiagnosticsPublished { params, .. }
                if !params.diagnostics.is_empty() =>
            {
                saw_initial_diag = true;
                initial_diag_params = Some(params);
            }
            _ => {}
        }
    }

    // 2) Verify UTF-16 diagnostic after CJK + emoji converts to exact 1-based char column 8..15
    let diag_params = initial_diag_params.expect("initial diagnostics");
    let mut next_id = 1;
    let converted = lsp_diagnostics_to_build_diagnostics(
        &diag_params,
        Some(&initial_text),
        LspPositionEncoding::Utf16,
        &mut next_id,
    );
    assert_eq!(converted.len(), 1);
    assert_eq!(converted[0].source, DiagnosticSource::Clangd);
    assert_eq!(converted[0].severity, DiagnosticSeverity::Error);
    assert_eq!(converted[0].column_unit, ColumnUnit::Char);
    assert_eq!(converted[0].line, Some(1));
    assert_eq!(converted[0].column, Some(8));
    assert_eq!(converted[0].end_column, Some(15));

    // 3) Fix `bad_sym` -> `good_fn` via incremental byte edit and confirm diagnostics clear!
    let bad_start = initial_text.find("bad_sym").expect("bad_sym byte offset");
    let fixed_text = initial_text.replacen("bad_sym", "good_fn", 1);
    service.apply_byte_edits(
        doc_id,
        2,
        vec![TextByteEdit::new(bad_start, bad_start + 7, "good_fn")],
        Some(fixed_text.clone()),
    );
    let cleared = recv_matching(&mut events, Duration::from_secs(10), |evt| match evt {
        LspServiceEvent::DiagnosticsPublished { params, .. } if params.diagnostics.is_empty() => {
            Some(params)
        }
        _ => None,
    })
    .await;
    assert!(cleared.diagnostics.is_empty());

    // 4) Request completion at line 1 col 4 ("HAL_") -> verify snippet stripped cleanly
    let comp = service
        .request_completion(
            doc_id,
            LspPosition::new(1, 4),
            LspCompletionTriggerKind::Invoked,
            None,
            Some(Duration::from_secs(10)),
            None,
        )
        .await
        .expect("completion rpc");
    match comp {
        LspFeatureOutcome::Fresh { value, .. } => {
            assert_eq!(value.items.len(), 2);
            assert_eq!(value.items[0].label, "HAL_GPIO_TogglePin");
            match value.items[0].text_edit.as_ref().expect("textEdit") {
                LspCompletionTextEdit::Edit(edit) => {
                    assert_eq!(edit.new_text, "HAL_GPIO_TogglePin(GPIOA, LED_PIN)");
                }
                other => panic!("unexpected completion edit: {other:?}"),
            }
        }
        other => panic!("expected Fresh completion, got {other:?}"),
    }

    // 5) Request hover -> verify Markdown + range
    let hover = service
        .request_hover(
            doc_id,
            LspPosition::new(0, 8),
            Some(Duration::from_secs(10)),
            None,
        )
        .await
        .expect("hover rpc");
    match hover {
        LspFeatureOutcome::Fresh { value: Some(h), .. } => {
            assert!(h.contents_markdown.contains("g_led_ticks"));
            assert!(h.range.is_some());
        }
        other => panic!("expected Fresh hover, got {other:?}"),
    }

    // 6) Request cross-file definition -> verify target path points to board.h:2:5
    let defs = service
        .request_definition(
            doc_id,
            LspPosition::new(0, 8),
            Some(Duration::from_secs(10)),
            None,
        )
        .await
        .expect("definition rpc");
    match defs {
        LspFeatureOutcome::Fresh { value, .. } => {
            assert_eq!(value.len(), 1);
            assert_eq!(value[0].target_uri, board_uri);
            assert_eq!(
                value[0].target_selection_range.start,
                LspPosition::new(2, 5)
            );
        }
        other => panic!("expected Fresh definition, got {other:?}"),
    }

    service.stop_session().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn l03_service_stale_out_of_order_cancellation_and_crash_restart_preserves_unsaved_edits() {
    let dir = unique_temp_dir("stale-crash");
    let main_c = dir.join("main.c");
    let initial_text = "// HOLD_FIRST_COMPLETION\nint main(void) { return 0; }\n".to_string();
    std::fs::write(&main_c, &initial_text).expect("write main.c");

    let cfg = mock_server_config(&dir, None, 0, 0, false);
    let (service, mut events) = LspService::spawn(&tokio::runtime::Handle::current());
    let doc_id = DocumentId(1);
    service.open_document(LspOpenDocument {
        document_id: doc_id,
        path: main_c.clone(),
        encoding: TextEncoding::Utf8 { bom: false },
        document_version: 1,
        text: initial_text.clone(),
        language_id_override: None,
    });
    service.start_session(LspStartSessionRequest {
        session_id: LspSessionId(1),
        workspace_id: WorkspaceId(1),
        workspace_epoch: WorkspaceEpoch(1),
        workspace_root: dir.clone(),
        config: cfg.clone(),
        target_key: Some("debug:app.elf".to_string()),
        preferred_encodings: vec![LspPositionEncoding::Utf16],
    });

    recv_matching(&mut events, Duration::from_secs(12), |evt| match evt {
        LspServiceEvent::Initialized { .. } => Some(()),
        _ => None,
    })
    .await;

    // 1) Out-of-order concurrent completion: first is held by server and returns AFTER second!
    let s1 = service.clone();
    let older_task = tokio::spawn(async move {
        s1.request_completion(
            doc_id,
            LspPosition::new(1, 4),
            LspCompletionTriggerKind::Invoked,
            None,
            Some(Duration::from_secs(10)),
            None,
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    let newer = service
        .request_completion(
            doc_id,
            LspPosition::new(1, 5),
            LspCompletionTriggerKind::Invoked,
            None,
            Some(Duration::from_secs(10)),
            None,
        )
        .await
        .expect("newer completion");
    assert!(matches!(newer, LspFeatureOutcome::Fresh { .. }));

    let older = older_task.await.expect("join older").expect("older rpc ok");
    assert!(
        matches!(
            older,
            LspFeatureOutcome::Stale(LspFreshnessVerdict::SupersededRequest { .. })
        ),
        "expected SupersededRequest, got {older:?}"
    );

    // 2) Make an unsaved edit containing both `UNSAVED_RESTART_TOKEN` and `TRIGGER_LSP_CRASH`
    //    to crash the server, then edit out the crash marker while crashed (still unsaved!),
    //    restart session #2, and prove the restarted server received the unsaved edited buffer!
    let crash_text = format!("{initial_text}// UNSAVED_RESTART_TOKEN TRIGGER_LSP_CRASH\n");
    service.apply_full_text_change(doc_id, 2, crash_text);

    recv_matching(&mut events, Duration::from_secs(10), |evt| match evt {
        LspServiceEvent::ServerCrashed {
            session_id: LspSessionId(1),
            ..
        } => Some(()),
        _ => None,
    })
    .await;
    assert!(matches!(
        service.snapshot().status,
        LspLifecycleStatus::Failed { .. }
    ));

    // Edit while crashed (unsaved in-memory buffer): remove crash trigger, keep UNSAVED_RESTART_TOKEN
    let unsaved_text = format!("{initial_text}// UNSAVED_RESTART_TOKEN\n");
    service.apply_full_text_change(doc_id, 3, unsaved_text);

    // Restart session #2: must automatically resync open unsaved buffer!
    service.start_session(LspStartSessionRequest {
        session_id: LspSessionId(2),
        workspace_id: WorkspaceId(1),
        workspace_epoch: WorkspaceEpoch(1),
        workspace_root: dir.clone(),
        config: cfg,
        target_key: Some("debug:app.elf".to_string()),
        preferred_encodings: vec![LspPositionEncoding::Utf16],
    });

    let resynced = recv_matching(&mut events, Duration::from_secs(12), |evt| match evt {
        LspServiceEvent::Initialized {
            session_id: LspSessionId(2),
            resynced_documents,
            ..
        } => Some(resynced_documents),
        _ => None,
    })
    .await;
    assert_eq!(resynced, 1);

    // Hover on session #2 returns UNSAVED_RESTART_TOKEN ONLY if server received the unsaved edit!
    let hover = service
        .request_hover(
            doc_id,
            LspPosition::new(1, 0),
            Some(Duration::from_secs(10)),
            None,
        )
        .await
        .expect("hover after restart");
    match hover {
        LspFeatureOutcome::Fresh {
            value: Some(h),
            session_id,
            ..
        } => {
            assert_eq!(session_id, LspSessionId(2));
            assert!(
                h.contents_markdown.contains("UNSAVED_RESTART_TOKEN"),
                "restarted server must have unsaved buffer, got: {}",
                h.contents_markdown
            );
        }
        other => panic!("expected Fresh hover after restart, got {other:?}"),
    }

    // Disk file was NEVER touched (remained original text)
    assert_eq!(
        std::fs::read_to_string(&main_c).expect("disk unchanged"),
        initial_text
    );

    service.stop_session().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
fn blocked_service_config(dir: &PathBuf) -> LspProcessConfig {
    let mut config = mock_server_config(dir, None, 0, 0, false);
    let script = MOCK_L03_LSP_SERVER_PS.replace(
        "elseif ($method -eq 'initialized') {",
        r#"elseif ($method -eq 'initialized') {
        $child = Start-Process -FilePath powershell.exe -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 60' -PassThru -WindowStyle Hidden
        $stderr.WriteLine("BLOCKED_PIDS $PID $($child.Id)")
        $stderr.Flush()
        Start-Sleep -Seconds 60
"#,
    );
    std::fs::write(dir.join("mock_l03_lsp_server.ps1"), script).unwrap();
    config.request_timeout = Duration::from_secs(30);
    config.shutdown_timeout = Duration::from_millis(150);
    config.kill_grace_period = Duration::from_millis(400);
    config
}

#[cfg(windows)]
fn queue_blocked_documents(service: &pinara_engine::lsp::LspServiceHandle, dir: &std::path::Path) {
    for id in 1..=300 {
        service.open_document(LspOpenDocument {
            document_id: DocumentId(id),
            path: dir.join(format!("blocked-{id}.c")),
            encoding: TextEncoding::Utf8 { bom: false },
            document_version: 1,
            text: if id == 1 {
                "x".repeat(1024 * 1024)
            } else {
                format!("unsaved {id}")
            },
            language_id_override: None,
        });
    }
}

#[cfg(windows)]
#[tokio::test]
async fn saturated_service_bounds_feature_waits_stop_and_shutdown() {
    use pinara_core::LspError;
    use pinara_engine::platform::windows::is_process_alive;

    for shutdown_service in [false, true] {
        let dir = unique_temp_dir("blocked-service");
        let config = blocked_service_config(&dir);
        let (service, mut events) = LspService::spawn(&tokio::runtime::Handle::current());
        service.start_session(LspStartSessionRequest {
            session_id: LspSessionId(20),
            workspace_id: WorkspaceId(1),
            workspace_epoch: WorkspaceEpoch(1),
            workspace_root: dir.clone(),
            config,
            target_key: None,
            preferred_encodings: vec![LspPositionEncoding::Utf16],
        });
        let mut stderr = String::new();
        let pids = recv_matching(&mut events, Duration::from_secs(15), |event| {
            if let LspServiceEvent::StderrChunk { text, .. } = event {
                stderr.push_str(&text);
                let line = stderr
                    .split_inclusive('\n')
                    .find(|line| line.starts_with("BLOCKED_PIDS ") && line.ends_with('\n'))?;
                Some(
                    line.split_whitespace()
                        .skip(1)
                        .map(|pid| pid.parse::<u32>().unwrap())
                        .collect::<Vec<_>>(),
                )
            } else {
                None
            }
        })
        .await;
        assert_eq!(pids.len(), 2);
        assert!(pids.iter().all(|pid| is_process_alive(*pid)));
        queue_blocked_documents(&service, &dir);
        tokio::time::sleep(Duration::from_millis(100)).await;

        let error = tokio::time::timeout(
            Duration::from_secs(1),
            service.request_hover(
                DocumentId(1),
                LspPosition::new(0, 0),
                Some(Duration::from_millis(60)),
                None,
            ),
        )
        .await
        .expect("feature deadline includes actor queue")
        .unwrap_err();
        assert!(matches!(error, LspError::Timeout { timeout_ms: 60, .. }));

        let cancel = CancelToken::new();
        let trigger = async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            cancel.cancel();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(
                service.request_hover(
                    DocumentId(1),
                    LspPosition::new(0, 0),
                    None,
                    Some(cancel.clone()),
                ),
                trigger
            )
        })
        .await
        .expect("cancel interrupts actor queue wait");
        assert!(matches!(result, Err(LspError::Cancelled { .. })));

        let waiting_service = service.clone();
        let waiting = tokio::spawn(async move {
            waiting_service
                .request_hover(DocumentId(1), LspPosition::new(0, 0), None, None)
                .await
        });
        tokio::task::yield_now().await;
        if shutdown_service {
            service.shutdown_nowait();
        } else {
            tokio::time::timeout(Duration::from_secs(2), service.stop_session())
                .await
                .expect("stop interrupts blocked document notification");
        }
        let result = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .expect("queued waiter released on stop")
            .unwrap();
        assert!(!matches!(result, Ok(LspFeatureOutcome::Fresh { .. })));
        tokio::time::timeout(Duration::from_secs(2), async {
            while pids.iter().any(|pid| is_process_alive(*pid)) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("stop reaps server and grandchild");

        service.shutdown_nowait();
        tokio::time::timeout(Duration::from_secs(2), async {
            while events.recv().await.is_some() {}
        })
        .await
        .expect("service closes events while handles remain alive");
        assert_eq!(
            service.snapshot().status,
            LspLifecycleStatus::SyntaxHighlightOnly
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(windows)]
#[tokio::test]
async fn failed_startup_document_sync_never_reports_initialized() {
    let dir = unique_temp_dir("blocked-startup-sync");
    let mut config = blocked_service_config(&dir);
    config.request_timeout = Duration::from_millis(200);
    let (service, mut events) = LspService::spawn(&tokio::runtime::Handle::current());
    queue_blocked_documents(&service, &dir);
    service.start_session(LspStartSessionRequest {
        session_id: LspSessionId(21),
        workspace_id: WorkspaceId(1),
        workspace_epoch: WorkspaceEpoch(1),
        workspace_root: dir.clone(),
        config,
        target_key: None,
        preferred_encodings: vec![LspPositionEncoding::Utf16],
    });
    recv_matching(&mut events, Duration::from_secs(15), |event| {
        assert!(
            !matches!(event, LspServiceEvent::Initialized { .. }),
            "sync failure reported initialized"
        );
        match event {
            LspServiceEvent::LifecycleChanged {
                status: LspLifecycleStatus::Failed { .. },
                ..
            } => Some(()),
            _ => None,
        }
    })
    .await;
    assert!(matches!(
        service.snapshot().status,
        LspLifecycleStatus::Failed { .. }
    ));
    service.shutdown_nowait();
    let _ = std::fs::remove_dir_all(&dir);
}
