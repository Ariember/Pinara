use super::*;
use pinara_core::code_graph::SequenceKind::*;

#[tokio::test]
#[ignore = "requires PINARA_CLANGD with textDocument/ast and symbolInfo"]
async fn code_graph_sequence_tracks_live_queue_handles_entries_and_callbacks() {
    let root = unique_temp_dir("时序 graph");
    let main = root.join("main.c");
    let receiver = root.join("display.c");
    let excluded = root.join("other_target.c");
    let src = r#"typedef void *QueueHandle_t;
typedef void (*Entry)(void *);
void xTaskCreate(Entry, const char*, int, void*, int, void*);
void HAL_UART_RegisterCallback(void*, int, Entry);
int xQueueGenericSend(QueueHandle_t, void*, int, int);
#define xQueueSend(q,d,w) xQueueGenericSend((q),(d),(w),0)
int xQueueSendFromISR(QueueHandle_t, void*, void*);
QueueHandle_t displayQueue;
void DisplayTask(void*);
static void ParseFrame(void *p) { /*😀*/ xQueueSend(displayQueue,p,0); }
void RxTask(void *p) { ParseFrame(p); }
void OnRx(void *p) { xQueueSendFromISR(displayQueue,p,0); }
void start(void) {
    xTaskCreate(RxTask, "rx", 128, 0, 1, 0);
    xTaskCreate(DisplayTask, "ui", 128, 0, 1, 0);
    HAL_UART_RegisterCallback(0, 1, &OnRx);
}
#define xSemaphoreGive(q) xQueueGenericSend((QueueHandle_t)(q), (void*)0, 0, 0)
void noise(void) {
    xSemaphoreGive(displayQueue);
    Entry unused = &OnRx;
    const char *s = "xQueueSend(displayQueue,p,0)";
    // xQueueSend(displayQueue,0,0);
#if !defined(THIS_TARGET)
    xQueueSend(displayQueue,0,0);
#endif
}
"#;
    std::fs::write(&main, "void obsolete(void){}").unwrap();
    std::fs::write(
        &receiver,
        r#"typedef void *QueueHandle_t;
extern QueueHandle_t displayQueue;
int xQueueReceive(QueueHandle_t, void*, int);
void DisplayTask(void *p) {
    if (xQueueReceive(displayQueue,p,10)) {}
    QueueHandle_t alias = displayQueue;
    xQueueReceive(alias,p,10);
    xQueueReceive(*(QueueHandle_t*)p,p,10);
}
"#,
    )
    .unwrap();
    std::fs::write(&excluded, "extern void *displayQueue; int xQueueSend(void*,void*,int); void wrong(void){xQueueSend(displayQueue,0,0);}").unwrap();
    let entries = [&main, &receiver, &excluded].map(|file| {
        serde_json::json!({
            "directory":root, "file":file, "arguments":["clang","-DTHIS_TARGET","-c",file]
        })
    });
    std::fs::write(
        root.join("compile_commands.json"),
        serde_json::to_string(&entries).unwrap(),
    )
    .unwrap();
    let selected = [&main, &receiver]
        .into_iter()
        .map(|p| FilePathKey::from_path(p))
        .collect();
    for encoding in [LspPositionEncoding::Utf16, LspPositionEncoding::Utf8] {
        let (service, _events) = start(&root, real_config(&root), encoding).await;
        open(&service, main.clone(), 1, src);
        let query = service.code_graph(LspSessionId(1));
        let token = CancelToken::new();
        let result = query
            .task_sequence(&root, Some(&root), Some(&selected), &token, |_, _| {})
            .await
            .unwrap();
        assert!(result.failures.is_empty(), "{:?}", result.failures);
        let g = &result.graph;
        assert!(!g.limited);
        assert_eq!(g.events.len(), result.layout.nodes.len());
        assert_eq!(g.links.len(), result.layout.edges.len());
        let by_kind = |kind| g.events.iter().filter(move |n| n.kind == kind);
        assert_eq!(by_kind(Task).count(), 2, "{g:#?}");
        assert_eq!(by_kind(Register).count(), 1);
        assert_eq!(by_kind(Send).count(), 2);
        assert_eq!(by_kind(Receive).count(), 3);
        let send = by_kind(Send).find(|e| e.api == "xQueueSend").unwrap();
        assert_eq!(send.site.path, main);
        assert_eq!(send.site.function, "ParseFrame");
        assert_eq!(g.events[send.lane].site.function, "RxTask");
        assert_eq!(send.via[0].position.line, 10);
        let prefix = "static void ParseFrame(void *p) { /*😀*/ ";
        let col = if encoding == LspPositionEncoding::Utf8 {
            prefix.len()
        } else {
            prefix.encode_utf16().count()
        };
        assert_eq!(send.site.position, LspPosition::new(9, col as u32));
        let callback = g
            .links
            .iter()
            .find(|l| g.events[l.from].kind == Register)
            .unwrap();
        assert_eq!(
            g.events[callback.from].site.position,
            LspPosition::new(15, 4)
        );
        assert_eq!(g.events[callback.to].kind, Callback);
        assert_eq!(g.events[callback.to].site.function, "OnRx");
        for receive in by_kind(Receive) {
            assert_eq!(receive.site.path, receiver);
            let links = g
                .links
                .iter()
                .filter(|l| g.events[l.to].site == receive.site)
                .collect::<Vec<_>>();
            match receive.site.position.line {
                4 | 6 => {
                    assert_eq!(links.len(), 2, "{g:#?}");
                    assert!(links.iter().all(|l| l.symbol == "displayQueue"
                        && l.indirect == (receive.site.position.line == 6)));
                }
                7 => assert!(receive.uncertain && links.is_empty()),
                _ => panic!("unexpected receive {receive:?}"),
            }
        }
        assert_eq!(g.links.len(), 7);
        token.cancel();
        assert!(matches!(
            query
                .task_sequence(&root, None, None, &token, |_, _| {})
                .await,
            Err(LspError::Cancelled { .. })
        ));
        service.stop_session().await;
    }
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
#[ignore = "requires PINARA_CLANGD with textDocument/ast and symbolInfo"]
async fn code_graph_sequence_never_joins_same_named_static_objects() {
    let root = unique_temp_dir("queue-local");
    for (dir, op) in [("a", "xQueueSend"), ("b", "xQueueReceive")] {
        std::fs::create_dir(root.join(dir)).unwrap();
        std::fs::write(
            root.join(dir).join("io.c"),
            format!(
                "static void *q; int {op}(void*,void*,int); static void run(void){{ {op}(q,0,0); }}"
            ),
        )
        .unwrap();
    }
    let (service, _events) = start(&root, real_config(&root), LspPositionEncoding::Utf16).await;
    let result = service
        .code_graph(LspSessionId(1))
        .task_sequence(&root, None, None, &CancelToken::new(), |_, _| {})
        .await
        .unwrap();
    assert!(result.failures.is_empty());
    assert_eq!(result.graph.events.len(), 4);
    assert!(result.graph.links.is_empty(), "{:#?}", result.graph);
    service.stop_session().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
#[ignore = "requires PINARA_CLANGD with textDocument/ast and symbolInfo"]
async fn code_graph_sequence_cpp_keeps_conditional_endpoints_and_isolates_parameters() {
    let root = unique_temp_dir("sequence-cpp");
    let text = r#"using Entry = void(*)(void*);
void osThreadNew(Entry, void*, void*);
int osMessageQueuePut(void*, void*, int, int);
int osMessageQueueGet(void*, void*, void*, int);
namespace app { void *left, *right; }
void pass(void *q) {
    osMessageQueueGet(q, nullptr, nullptr, 0);
    osMessageQueuePut(q, nullptr, 0, 0);
}
void read(void *arg) {
    osMessageQueueGet(arg ? app::left : app::right, nullptr, nullptr, 0);
    auto first = app::left;
    auto second = app::right;
    osMessageQueueGet(arg ? first : second, nullptr, nullptr, 0);
    pass(app::left);
}
void write(void *arg) {
    osMessageQueuePut(app::left, arg, 0, 0);
    osMessageQueuePut(app::right, arg, 0, 0);
    pass(app::right);
}
void setup() {
    osThreadNew(read,nullptr,nullptr);
    osThreadNew(write,nullptr,nullptr);
}
"#;
    std::fs::write(root.join("queues.cpp"), text).unwrap();
    let (service, _events) = start(&root, real_config(&root), LspPositionEncoding::Utf16).await;
    let result = service
        .code_graph(LspSessionId(1))
        .task_sequence(&root, None, None, &CancelToken::new(), |_, _| {})
        .await
        .unwrap();
    assert!(result.failures.is_empty(), "{:?}", result.failures);
    let graph = result.graph;
    let shared = graph
        .events
        .iter()
        .filter(|e| e.site.function == "pass")
        .collect::<Vec<_>>();
    assert_eq!(shared.len(), 4, "{graph:#?}");
    assert!(shared.iter().all(|e| e.uncertain));
    let reads = graph
        .events
        .iter()
        .enumerate()
        .filter(|(_, e)| e.kind == Receive && e.site.function == "read")
        .collect::<Vec<_>>();
    assert_eq!(reads.len(), 2);
    assert!(reads[0].1.initializers.is_empty());
    assert_eq!(reads[1].1.initializers.len(), 2);
    for (id, _) in reads {
        let mut sources = graph
            .links
            .iter()
            .filter(|l| l.to == id)
            .map(|link| {
                assert!(link.indirect);
                link.symbol.as_str()
            })
            .collect::<Vec<_>>();
        sources.sort_unstable();
        assert_eq!(sources, ["left", "right"], "{graph:#?}");
    }
    assert_eq!(graph.links.len(), 6, "{graph:#?}");
    service.stop_session().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
#[ignore = "requires PINARA_CLANGD and PINARA_ESP_QUEUE_SOURCE from ESP-IDF basic_freertos_smp_usage"]
async fn code_graph_sequence_esp_idf_queue_example() {
    use pinara_core::{
        LspBindingPlan, WorkspaceTrustState, lsp_features::plan_editor_clangd_binding,
    };
    use pinara_engine::project_inspect::inspect_workspace_project_readonly;
    let source = PathBuf::from(
        std::env::var_os("PINARA_ESP_QUEUE_SOURCE").expect("set PINARA_ESP_QUEUE_SOURCE"),
    );
    let root = source.parent().unwrap().parent().unwrap();
    let clangd = PathBuf::from(std::env::var_os("PINARA_CLANGD").unwrap());
    let info = inspect_workspace_project_readonly(root.to_owned(), None, None, CancelToken::new())
        .await
        .unwrap();
    let LspBindingPlan::Ready(mut binding) = plan_editor_clangd_binding(
        root,
        Some(WorkspaceTrustState::Trusted),
        Some(&clangd),
        info.editor_compile_db.as_ref(),
    ) else {
        panic!("expected ESP-IDF compilation database")
    };
    let db = binding.config.compile_commands_dir.clone().unwrap();
    binding.config.background_index = false;
    let (service, _events) = start(
        root,
        binding.config.into_process_config().unwrap(),
        LspPositionEncoding::Utf16,
    )
    .await;
    let start = Instant::now();
    let files = [FilePathKey::from_path(&source)].into_iter().collect();
    let query = service.code_graph(LspSessionId(1));
    let result = query
        .task_sequence(
            root,
            Some(&db),
            Some(&files),
            &CancelToken::new(),
            |_, _| {},
        )
        .await
        .unwrap();
    eprintln!(
        "ESP-IDF queue sequence {:?} · {} nodes · {} links",
        start.elapsed(),
        result.graph.events.len(),
        result.graph.links.len()
    );
    assert!(result.failures.is_empty(), "{:?}", result.failures);
    let g = result.graph;
    assert!(
        g.links.iter().any(|l| l.symbol == "msg_queue"
            && g.events[l.from].site.function == "send_q_msg"
            && g.events[l.to].site.function == "print_q_msg"),
        "{g:#?}"
    );
    assert_eq!(
        g.links
            .iter()
            .filter(|l| g.events[l.from].kind == CreateTask && g.events[l.to].kind == Task)
            .count(),
        2
    );

    // The full SMP example also has a distinct static msg_queue in
    // batch_processing_example.c, and several mutexes backed by queues.
    let start = Instant::now();
    let result = query
        .task_sequence(root, Some(&db), None, &CancelToken::new(), |_, _| {})
        .await
        .unwrap();
    let g = result.graph;
    eprintln!(
        "ESP-IDF SMP project {:?} · {} nodes · {} links",
        start.elapsed(),
        g.events.len(),
        g.links.len()
    );
    assert!(result.failures.is_empty(), "{:?}", result.failures);
    assert!(!g.limited);
    let mut messages = g
        .links
        .iter()
        .filter(|l| g.events[l.from].kind == Send)
        .map(|link| {
            let from = &g.events[link.from].site;
            let to = &g.events[link.to].site;
            assert_eq!(link.symbol, "msg_queue");
            assert_eq!(from.path, to.path);
            (from.function.as_str(), to.function.as_str())
        })
        .collect::<Vec<_>>();
    messages.sort_unstable();
    assert_eq!(
        messages,
        [
            ("rcv_data_task", "proc_data_task"),
            ("send_q_msg", "print_q_msg")
        ]
    );
    service.stop_session().await;
}
