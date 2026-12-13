use pinara_core::code_graph::{
    FlowError, NODE_HEIGHT, SequenceFunction, SequenceKind, TaskSequence,
};
use pinara_core::{LspPosition, LspPositionEncoding, LspRange};
use serde_json::{Value, json};
use std::path::Path;

fn span(start: usize, end: usize) -> LspRange {
    LspRange::new(
        LspPosition::new(0, start as u32),
        LspPosition::new(0, end as u32),
    )
}

// Build declaration and reference ranges from the test document, including
// distinct positions for repeated calls to the same API.
fn fixture(name: &str, operations: &[(&str, &str)]) -> (String, Value) {
    let mut text = format!("void {name}() ");
    let body_start = text.len();
    text.push('{');
    let mut nodes = Vec::new();
    for &(api, arg) in operations {
        let start = text.len();
        text.push_str(api);
        text.push('(');
        let param = text.len();
        text.push_str(arg);
        text.push(')');
        nodes.push(json!({
            "role":"expression", "kind":"Call", "range":span(start,text.len()), "children":[
                {"role":"expression","kind":"DeclRef","detail":api,"range":span(start,start+api.len())},
                {"role":"expression","kind":"DeclRef","detail":arg,"range":span(param,param+arg.len())}
            ]
        }));
        text.push(';');
    }
    text.push('}');
    let ast = json!({
        "role":"declaration","kind":"Function","detail":name,"range":span(0,text.len()),
        "children":[{"role":"statement","kind":"Compound","range":span(body_start,text.len()),"children":nodes}],
    });
    (text, ast)
}

fn function(name: &str, operations: &[(&str, &str)]) -> SequenceFunction {
    let (text, ast) = fixture(name, operations);
    let path = Path::new("example.c");
    let mut result = SequenceFunction::from_ast(
        path,
        LspPosition::new(0, 5),
        &ast,
        &text,
        LspPositionEncoding::Utf16,
        || false,
    )
    .unwrap();
    for reference in result.references_mut() {
        let token = text[reference.position.character as usize..]
            .split(['(', ')'])
            .next()
            .unwrap();
        let response = match token {
            "unknown" => json!([]),
            "ambiguous" => json!([{"name":token,"usr":"c:@one"},{"name":token,"usr":"c:@two"}]),
            _ => json!([{"name":token,"usr":format!("c:@{token}")}]),
        };
        reference.resolve(path, &response).unwrap();
    }
    result
}

#[test]
fn code_graph_sequence_keeps_unresolved_sites_and_each_possible_sender() {
    let graph = TaskSequence::build(
        &[
            function(
                "boot",
                &[("osThreadNew", "worker"), ("register_callback", "on_rx")],
            ),
            function(
                "worker",
                &[
                    ("osMessageQueuePut", "q"),
                    ("osMessageQueuePut", "q"),
                    ("osMessageQueuePut", "other"),
                ],
            ),
            function("on_rx", &[("osMessageQueuePut", "q")]),
            function(
                "reader",
                &[
                    ("osMessageQueueGet", "q"),
                    ("osMessageQueueGet", "unknown"),
                    ("osMessageQueueGet", "ambiguous"),
                ],
            ),
            function(
                "writer",
                &[
                    ("osMessageQueuePut", "unknown"),
                    ("osMessageQueuePut", "ambiguous"),
                ],
            ),
        ],
        || false,
    )
    .unwrap();
    let queue = graph
        .links
        .iter()
        .filter(|link| link.symbol == "q")
        .collect::<Vec<_>>();
    assert_eq!(queue.len(), 3);
    assert_eq!(graph.links.len(), 5);
    assert!(
        queue
            .iter()
            .all(|l| graph.events[l.to].site.function == "reader" && !l.indirect)
    );
    assert_eq!(graph.events.iter().filter(|e| e.uncertain).count(), 4);
    assert!(
        graph
            .events
            .iter()
            .any(|e| e.kind == SequenceKind::Task && e.site.function == "worker")
    );
    assert!(
        graph
            .events
            .iter()
            .any(|e| e.kind == SequenceKind::Callback && e.site.function == "on_rx")
    );
    let layout = graph.layout();
    let labels = layout.edges.iter().map(|e| e.label).collect::<Vec<_>>();
    for (i, a) in labels.iter().enumerate() {
        assert!(
            labels[..i]
                .iter()
                .all(|b| (a.y - b.y).abs() >= 23. || (a.x - b.x).abs() >= 126.),
            "overlapping targets: {labels:?}"
        );
    }
}

#[test]
fn code_graph_sequence_preserves_both_entry_roles_and_skips_only_unmapped_calls() {
    let graph = TaskSequence::build(
        &[
            function(
                "boot",
                &[("xTaskCreate", "run"), ("register_callback", "run")],
            ),
            function("run", &[]),
        ],
        || false,
    )
    .unwrap();
    assert_eq!(graph.links.len(), 2);
    assert_eq!(graph.links[0].to, graph.links[1].to);
    assert_eq!(
        graph.events[graph.links[0].to].kind,
        SequenceKind::TaskAndCallback
    );

    let (source, mut ast) = fixture("worker", &[("xQueueSend", "a"), ("xQueueReceive", "b")]);
    ast["children"][0]["children"][0]
        .as_object_mut()
        .unwrap()
        .remove("range");
    let f = SequenceFunction::from_ast(
        Path::new("test.c"),
        LspPosition::new(0, 5),
        &ast,
        &source,
        LspPositionEncoding::Utf8,
        || false,
    )
    .unwrap();
    assert_eq!(f.unmapped, 1);
    let graph = TaskSequence::build(&[f], || false).unwrap();
    assert_eq!(graph.events.len(), 2);
    assert_eq!(graph.events[1].kind, SequenceKind::Receive);
    assert_eq!(graph.events[1].argument, "b");
}

#[test]
fn code_graph_sequence_cyclic_messages_keep_source_order_in_each_lane() {
    let graph = TaskSequence::build(
        &[
            function("first", &[("xQueueReceive", "a"), ("xQueueSend", "b")]),
            function("second", &[("xQueueReceive", "b"), ("xQueueSend", "a")]),
        ],
        || false,
    )
    .unwrap();
    assert_eq!(graph.links.len(), 2);
    let layout = graph.layout();
    assert_eq!(layout.nodes.len(), 6);
    for lane in layout.nodes.chunks(3) {
        assert!(lane.windows(2).all(
            |n| n[0].center.x == n[1].center.x && n[1].center.y - n[0].center.y >= NODE_HEIGHT
        ));
    }
    assert_ne!(layout.nodes[0].center.x, layout.nodes[3].center.x);
    assert!(
        layout
            .edges
            .iter()
            .any(|e| layout.position(e.id.0).unwrap().y > layout.position(e.id.1).unwrap().y)
    );
    assert!(
        layout
            .edges
            .iter()
            .flat_map(|e| &e.points)
            .all(|p| p.x >= 0. && p.y >= 0. && p.x <= layout.size.x && p.y <= layout.size.y)
    );
}

#[test]
fn code_graph_sequence_bounds_fanout_and_cancellation_and_rejects_invalid_positions() {
    let f = function("send", &[("xQueueSend", "q"); 33]);
    let r = function("read", &[("xQueueReceive", "q"); 33]);
    let functions = [f, r];
    let graph = TaskSequence::build(&functions, || false).unwrap();
    assert_eq!(graph.links.len(), 1024);
    assert!(graph.limited);
    assert!(TaskSequence::build(&functions, || true).is_none());

    let (source, mut ast) = fixture("worker", &[("xQueueReceive", "q")]);
    ast["children"][0]["children"][0]["range"] = json!(span(0, source.len() + 1));
    let parse = |stop| {
        SequenceFunction::from_ast(
            Path::new("test.c"),
            LspPosition::new(0, 5),
            &ast,
            &source,
            LspPositionEncoding::Utf8,
            || stop,
        )
    };
    assert!(matches!(parse(false), Err(FlowError::Invalid)));
    assert!(matches!(parse(true), Err(FlowError::Interrupted)));
}
