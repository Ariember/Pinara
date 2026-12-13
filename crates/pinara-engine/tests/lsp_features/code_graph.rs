use super::*;
use pinara_core::code_graph::CallDirection::{Incoming, Outgoing};
use pinara_core::{FilePathKey, JsonRpcError, LspError};
use pinara_engine::lsp::{GraphAnchor, LspServiceHandle};
use std::path::Path;

fn open(service: &LspServiceHandle, path: PathBuf, id: u64, text: &str) {
    service.open_document(LspOpenDocument {
        document_id: DocumentId(id),
        path,
        encoding: TextEncoding::Utf8 { bom: false },
        document_version: 1,
        text: text.into(),
        language_id_override: None,
    });
}

async fn start(
    root: &Path,
    config: LspProcessConfig,
    encoding: LspPositionEncoding,
) -> (
    LspServiceHandle,
    tokio::sync::mpsc::Receiver<LspServiceEvent>,
) {
    let (service, mut events) = LspService::spawn(&tokio::runtime::Handle::current());
    service.start_session(LspStartSessionRequest {
        session_id: LspSessionId(1),
        workspace_id: WorkspaceId(1),
        workspace_epoch: WorkspaceEpoch(1),
        workspace_root: root.into(),
        config,
        target_key: Some("Debug".to_owned()),
        preferred_encodings: vec![encoding],
    });
    recv_matching(&mut events, Duration::from_secs(20), |event| match event {
        LspServiceEvent::Initialized { .. } => Some(()),
        LspServiceEvent::LifecycleChanged {
            status: LspLifecycleStatus::Failed { reason },
            ..
        } => panic!("{reason}"),
        _ => None,
    })
    .await;
    (service, events)
}

#[tokio::test]
async fn code_graph_missing_capability_and_one_sided_server() {
    let dir = unique_temp_dir("graph-method");
    let path = dir.join("root.c");
    let config = mock_server_config(&dir, None, 0, 0, false);
    let (service, _events) = start(&dir, config.clone(), LspPositionEncoding::Utf16).await;
    let token = CancelToken::new();
    let id = DocumentId(1);
    open(&service, path.clone(), 1, "void root(){}");
    assert!(matches!(
        service
            .code_graph(LspSessionId(1))
            .prepare(id, LspPosition::new(0, 5), &token)
            .await,
        Err(LspError::InvalidConfig { .. })
    ));
    service.stop_session().await;

    let mut config = config;
    config
        .args
        .extend(["-Graph".into(), "-InspectDocuments".into()]);
    let (service, mut events) = start(&dir, config.clone(), LspPositionEncoding::Utf16).await;
    open(&service, path.clone(), 1, "void root(){}");
    let query = service.code_graph(LspSessionId(1));
    let item = query
        .prepare(id, LspPosition::new(0, 5), &token)
        .await
        .unwrap()
        .remove(0);
    let anchor = GraphAnchor::Editor(id);
    let (incoming, outgoing) = tokio::join!(
        query.neighbors(&anchor, item.clone(), Incoming, &token),
        query.neighbors(&anchor, item.clone(), Outgoing, &token),
    );
    assert_eq!(incoming.unwrap()[0].item.name, "caller");
    assert!(matches!(
        outgoing,
        Err(LspError::RpcError {
            code: JsonRpcError::METHOD_NOT_FOUND,
            ..
        })
    ));
    let features = service.snapshot().features;
    assert!(!features.outgoing_calls_supported && features.incoming_calls_supported);
    assert!(
        query
            .neighbors(&anchor, item.clone(), Incoming, &token)
            .await
            .is_ok()
    );
    let temporary = dir.join("unopened.c");
    std::fs::write(&temporary, "void root(){}").unwrap();
    let graph = query
        .project(&dir, None, None, &token, |_| {})
        .await
        .unwrap();
    assert_eq!(graph.layout.edges.len(), 1);
    let hover = service
        .request_hover(id, LspPosition::default(), None, None)
        .await
        .unwrap();
    let LspFeatureOutcome::Fresh {
        value: Some(hover), ..
    } = hover
    else {
        panic!("missing wire log")
    };
    let log: serde_json::Value = serde_json::from_str(&hover.contents_markdown).unwrap();
    let documents = log["documents"].as_object().unwrap();
    assert_eq!(documents.len(), 1, "{log}");
    assert!(documents.contains_key(&path_to_file_uri(&path)));
    assert!(
        log["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["method"] == "textDocument/didClose"
                && v["params"]["textDocument"]["uri"] == path_to_file_uri(&temporary))
    );
    token.cancel();
    assert!(matches!(
        query.neighbors(&anchor, item, Incoming, &token).await,
        Err(LspError::Cancelled { .. })
    ));
    // A late task from the previous build must not reuse the new process,
    // even if it requests the same document ID and the same position.
    service.start_session(LspStartSessionRequest {
        session_id: LspSessionId(2),
        workspace_id: WorkspaceId(1),
        workspace_epoch: WorkspaceEpoch(1),
        workspace_root: dir.clone(),
        config,
        target_key: Some("Release".to_owned()),
        preferred_encodings: vec![LspPositionEncoding::Utf16],
    });
    recv_matching(&mut events, Duration::from_secs(20), |event| match event {
        LspServiceEvent::Initialized {
            session_id: LspSessionId(2),
            ..
        } => Some(()),
        _ => None,
    })
    .await;
    let fresh = CancelToken::new();
    assert!(
        query
            .prepare(id, LspPosition::new(0, 5), &fresh)
            .await
            .is_err()
    );
    assert!(
        query
            .project(&dir, None, None, &fresh, |_| {})
            .await
            .is_err()
    );
    assert!(service.snapshot().features.outgoing_calls_supported);
    assert_eq!(
        service
            .code_graph(LspSessionId(2))
            .prepare(id, LspPosition::new(0, 5), &fresh)
            .await
            .unwrap()
            .len(),
        1
    );
    service.stop_session().await;
    let _ = std::fs::remove_dir_all(dir);
}

fn real_config(dir: &Path) -> LspProcessConfig {
    let clangd = std::env::var_os("PINARA_CLANGD").expect("set PINARA_CLANGD");
    LspProcessConfig::new(clangd, dir).args([
        "--sync",
        "--background-index=0",
        "--enable-config=0",
        "--pch-storage=memory",
        "--log=error",
    ])
}

#[tokio::test]
#[ignore = "requires PINARA_CLANGD with outgoingCalls support"]
async fn code_graph_real_repetition_address_and_cross_file_locations() {
    let dir = unique_temp_dir("图谱 space");
    let (service, _events) = start(&dir, real_config(&dir), LspPositionEncoding::Utf16).await;
    let query = service.code_graph(LspSessionId(1));
    let token = CancelToken::new();
    let anchor = GraphAnchor::Editor(DocumentId(1));
    open(
        &service,
        dir.join("报告 A.c"),
        1,
        "void report(void) {}\nvoid loop(void) { report(); report(); }\nvoid bind(void) { void (*cb)(void) = &report; cb(); }\nint main(void) { loop(); bind(); return 0; }",
    );
    let item = query
        .prepare(DocumentId(1), LspPosition::new(0, 5), &token)
        .await
        .unwrap()
        .remove(0);
    let incoming = query
        .neighbors(&anchor, item, Incoming, &token)
        .await
        .unwrap();
    assert_eq!(incoming.len(), 2);
    let from_loop = incoming.iter().find(|n| n.item.name == "loop").unwrap();
    assert_eq!(
        from_loop
            .sites
            .iter()
            .map(|site| site.start.character)
            .collect::<Vec<_>>(),
        [18, 28]
    );
    let bind = incoming.iter().find(|n| n.item.name == "bind").unwrap();
    assert_eq!(bind.sites[0].start, LspPosition::new(2, 38));
    let outgoing = query
        .neighbors(&anchor, bind.item.clone(), Outgoing, &token)
        .await
        .unwrap();
    assert_eq!(outgoing[0].sites, bind.sites);
    service.stop_session().await;

    let (service, _events) = start(&dir, real_config(&dir), LspPositionEncoding::Utf16).await;
    let query = service.code_graph(LspSessionId(1));
    let report = dir.join("report.c");
    let graph = dir.join("graph.c");
    open(&service, report.clone(), 1, "void report(void) {}");
    open(
        &service,
        graph.clone(),
        2,
        "void report(void);\nvoid run(void) { report(); report(); }",
    );
    let prepare = |line| query.prepare(DocumentId(2), LspPosition::new(line, 5), &token);
    let run = prepare(1).await.unwrap().remove(0);
    let calls = query
        .neighbors(&GraphAnchor::Editor(DocumentId(2)), run, Outgoing, &token)
        .await
        .unwrap();
    assert_eq!(
        FilePathKey::from_path(&calls[0].item.path),
        FilePathKey::from_path(&report)
    );
    assert_eq!(
        calls[0].sites.iter().map(|s| s.start).collect::<Vec<_>>(),
        [LspPosition::new(1, 17), LspPosition::new(1, 27)]
    );
    assert_eq!(
        FilePathKey::from_path(&prepare(0).await.unwrap()[0].path),
        FilePathKey::from_path(&graph)
    );
    service.stop_session().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
#[ignore = "requires PINARA_CLANGD with outgoingCalls support"]
async fn code_graph_project_closed_files_live_text_and_target_macros() {
    let root = unique_temp_dir("图谱 project");
    let main = root.join("main.c");
    let api = root.join("driver.c");
    let cpp = root.join("api.cpp");
    std::fs::write(&main, "int discarded_disk_version() { return 0; }").unwrap();
    std::fs::write(
        &api,
        "static void same(void) {}\nvoid Display_Update(void) { same(); }",
    )
    .unwrap();
    std::fs::write(
        &cpp,
        "void log(int){}\nvoid log(double){}\nvoid use(){ log(1); log(1.5); }",
    )
    .unwrap();
    std::fs::write(root.join("unused.c"), "void unrelated(){}").unwrap();
    let text = "void Display_Update(void);\nstatic void same(void) {}\n#define REFRESH() Display_Update()\n#ifdef DEBUG_GRAPH\nvoid debug_only() {}\n#else\nvoid release_only() {}\n#endif\nvoid run(void) { /*😀*/ Display_Update(); REFRESH(); same(); run(); }";
    for (debug, encoding) in [
        (true, LspPositionEncoding::Utf16),
        (false, LspPositionEncoding::Utf8),
    ] {
        let dir = root.join(if debug { "Debug" } else { "Release" });
        std::fs::create_dir(&dir).unwrap();
        let entries = [&main, &api, &cpp].map(|file| {
            serde_json::json!({
                "directory": root, "file": file,
                "arguments": ["clang", if debug {"-DDEBUG_GRAPH"} else {"-DNDEBUG"}, "-c", file]
            })
        });
        std::fs::write(
            dir.join("compile_commands.json"),
            serde_json::to_string(&entries).unwrap(),
        )
        .unwrap();
        let mut cfg = real_config(&root);
        cfg.args
            .push(format!("--compile-commands-dir={}", dir.display()).into());
        let (service, _events) = start(&root, cfg, encoding).await;
        open(&service, main.clone(), 1, text);
        let token = CancelToken::new();
        let query = service.code_graph(LspSessionId(1));
        let project = query
            .project(&root, Some(&dir), None, &token, |_| {})
            .await
            .unwrap();
        assert!(project.failures.is_empty(), "{:?}", project.failures);
        let nodes = project.graph.nodes();
        let index = |name: &str| nodes.iter().position(|n| n.item.name == name);
        assert_eq!(index("debug_only").is_some(), debug);
        assert_eq!(index("release_only").is_some(), !debug);
        assert!(index("discarded_disk_version").is_none() && index("unrelated").is_none());
        assert_eq!(nodes.iter().filter(|n| n.item.name == "same").count(), 2);
        assert_eq!(nodes.iter().filter(|n| n.item.name == "log").count(), 2);
        let run = index("run").unwrap();
        let display = index("Display_Update").unwrap();
        assert!(!project.graph.sites((run, run)).is_empty());
        let sites = project.graph.sites((run, display));
        let prefix = "void run(void) { /*😀*/ ";
        let column = if encoding == LspPositionEncoding::Utf16 {
            prefix.encode_utf16().count()
        } else {
            prefix.len()
        };
        assert_eq!(service.snapshot().position_encoding, encoding);
        assert_eq!(
            sites.first().map(|s| s.start),
            Some(LspPosition::new(8, column as u32)),
            "{sites:?}"
        );
        let callers = query
            .neighbors(
                &project.anchor,
                nodes[display].item.clone(),
                Incoming,
                &token,
            )
            .await
            .unwrap();
        assert!(callers.iter().any(|c| c.item.name == "run"));
        let subset = [FilePathKey::from_path(&cpp)].into_iter().collect();
        let selected = query
            .project(&root, Some(&dir), Some(&subset), &token, |_| {})
            .await
            .unwrap();
        assert_eq!(selected.graph.nodes().len(), 3);
        assert!(
            selected
                .graph
                .nodes()
                .iter()
                .all(|node| node.item.path == cpp)
        );
        service.stop_session().await;
    }
    let _ = std::fs::remove_dir_all(root);
}

// Use the selected build's compiler flags and the same clangd session as the editor.
// Only the derived database for the optional Cube sample lives in the test directory.
async fn firmware_graph(
    root: &Path,
    db: &Path,
    driver: Option<PathBuf>,
) -> pinara_engine::lsp::ProjectGraph {
    let mut cfg = real_config(root);
    cfg.args
        .push(format!("--compile-commands-dir={}", db.display()).into());
    if let Some(driver) = driver {
        cfg.args
            .push(format!("--query-driver={}", driver.display()).into());
    }
    let start_time = std::time::Instant::now();
    let (service, _events) = start(root, cfg, LspPositionEncoding::Utf16).await;
    let started = start_time.elapsed();
    let query = service.code_graph(LspSessionId(1));
    let token = CancelToken::new();
    let mut times = Vec::new();
    let mut result = None;
    for _ in 0..=3 {
        let timer = std::time::Instant::now();
        let graph = query
            .project(root, Some(db), None, &token, |_| {})
            .await
            .unwrap();
        times.push(timer.elapsed());
        assert!(
            !graph.limited && graph.failures.is_empty(),
            "{:?}",
            graph.failures
        );
        result = Some(graph);
    }
    let graph = result.unwrap();
    let timer = std::time::Instant::now();
    let layout = graph.graph.layout(&Default::default(), || false).unwrap();
    eprintln!(
        "{} · startup {started:?} · scans {times:?} · layout {:?} · {} nodes, {} edges, {} sites",
        root.display(),
        timer.elapsed(),
        layout.nodes.len(),
        layout.edges.len(),
        layout
            .edges
            .iter()
            .map(|edge| graph.graph.sites(edge.id).len())
            .sum::<usize>()
    );
    service.stop_session().await;
    graph
}

#[tokio::test]
#[ignore = "requires PINARA_CLANGD, PINARA_ARM_GCC and the STM32F103 LED Debug preset"]
async fn code_graph_stm32f103_cmake() {
    let root = pinara_core::strip_windows_verbatim_prefix(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/projects/stm32f103_led")
            .canonicalize()
            .unwrap(),
    );
    let driver = std::env::var_os("PINARA_ARM_GCC").expect("set PINARA_ARM_GCC");
    let project = firmware_graph(&root, &root.join("build/Debug"), Some(driver.into())).await;
    let graph = &project.graph;
    let id = |name: &str| {
        graph
            .nodes()
            .iter()
            .position(|n| n.item.name == name)
            .unwrap()
    };
    let main = id("main");
    let reset = id("Reset_Handler");
    assert!(
        graph.nodes()[reset]
            .item
            .path
            .ends_with("startup_stm32f103.c")
    );
    assert!(graph.nodes()[main].item.path.ends_with("main.c"));
    assert_eq!(graph.sites((reset, main)).len(), 1);
    assert_eq!(graph.sites((main, id("delay_200ms"))).len(), 2);
}

#[tokio::test]
#[ignore = "requires PINARA_CLANGD and PINARA_STM32CUBE_F1 pointing to STM32Cube_FW_F1_V1.8.7"]
async fn code_graph_stm32cube_keil_hal() {
    use pinara_core::{
        BuildTargetIdentity, KeilClangdDbInput, build_keil_clangd_database, parse_uvprojx_bytes,
    };
    let root =
        PathBuf::from(std::env::var_os("PINARA_STM32CUBE_F1").expect("set PINARA_STM32CUBE_F1"));
    let file = Path::new(
        "Projects/STM32F103RB-Nucleo/Examples/GPIO/GPIO_IOToggle/MDK-ARM/Project.uvprojx",
    );
    let path = root.join(file);
    let project = parse_uvprojx_bytes(&std::fs::read(&path).unwrap(), file).unwrap();
    let target = project.default_target().unwrap();
    let db = unique_temp_dir("graph-keil");
    let plan = build_keil_clangd_database(KeilClangdDbInput {
        project: &project,
        target,
        uvprojx_dir: path.parent().unwrap(),
        derived_dir: &db,
        compiler_system_includes: &[],
        pack_include_dirs: &[root.join("Drivers/CMSIS/Include")],
        device_defines: &[],
        probed_armcc_version_code: None,
        enable_ac5_shim: true,
    });
    let identity = BuildTargetIdentity::for_keil(&project.project_file, &target.target_name);
    pinara_engine::lsp::materialize_derived_clangd_database_sync(identity, &plan).unwrap();
    let project = firmware_graph(&root, &db, None).await;
    let nodes = project.graph.nodes();
    assert!(nodes.len() > 50);
    let calls: Vec<_> = project
        .layout
        .edges
        .iter()
        .filter(|edge| nodes[edge.id.0].item.name == "main")
        .map(|edge| nodes[edge.id.1].item.name.as_str())
        .collect();
    eprintln!("main → {calls:?}");
    for name in [
        "HAL_Init",
        "HAL_Delay",
        "HAL_GPIO_TogglePin",
        "SystemClock_Config",
    ] {
        assert!(calls.contains(&name), "{name} missing");
    }
    let _ = std::fs::remove_dir_all(db);
}

#[tokio::test]
#[ignore = "requires PINARA_CLANGD and PINARA_ESP_SOURCE from a configured ESP-IDF project"]
async fn code_graph_esp_idf() {
    use pinara_core::{
        LspBindingPlan, WorkspaceTrustState, lsp_features::plan_editor_clangd_binding,
    };
    use pinara_engine::project_inspect::inspect_workspace_project_readonly;

    let path = PathBuf::from(std::env::var_os("PINARA_ESP_SOURCE").expect("set PINARA_ESP_SOURCE"));
    let root = path.parent().unwrap().parent().unwrap();
    let clangd = PathBuf::from(std::env::var_os("PINARA_CLANGD").expect("set PINARA_CLANGD"));
    let info = inspect_workspace_project_readonly(root.to_owned(), None, None, CancelToken::new())
        .await
        .unwrap();
    let LspBindingPlan::Ready(mut binding) = plan_editor_clangd_binding(
        root,
        Some(WorkspaceTrustState::Trusted),
        Some(&clangd),
        info.editor_compile_db.as_ref(),
    ) else {
        panic!("expected an ESP-IDF compile database")
    };
    let db = binding.config.compile_commands_dir.clone().unwrap();
    binding.config.background_index = false;
    let (service, _events) = start(
        root,
        binding.config.into_process_config().unwrap(),
        LspPositionEncoding::Utf16,
    )
    .await;
    let token = CancelToken::new();
    let timer = Instant::now();
    let result = service
        .code_graph(LspSessionId(1))
        .project(root, Some(&db), None, &token, |_| {})
        .await
        .unwrap();
    let nodes = result.graph.nodes();
    eprintln!(
        "ESP-IDF {:?} · {} nodes, {} edges · {:?} skipped",
        timer.elapsed(),
        nodes.len(),
        result.layout.edges.len(),
        result.failures
    );
    let main = nodes
        .iter()
        .position(|n| {
            n.item.name == "app_main"
                && FilePathKey::from_path(&n.item.path) == FilePathKey::from_path(&path)
        })
        .unwrap();
    assert!(!result.graph.nodes()[main].neighbors(Outgoing).is_empty());
    for &id in nodes[main].neighbors(Outgoing) {
        eprintln!(
            "app_main → {} · {} sites",
            nodes[id].item.name,
            result.graph.sites((main, id)).len()
        );
    }
    service.stop_session().await;
}
