use pinara_core::code_graph::{
    ControlFlow, FLOW_WIDTH, FlowBranch, FlowError, FlowKind, MAX_FLOW_NODES, NODE_HEIGHT,
};
use pinara_core::{LspPosition, LspPositionEncoding, LspRange};
use serde_json::{Value, json};

const SOURCE: &str = "int f(int a) {if(a) return 1; else return 0; a++;}";

fn span(part: &str) -> LspRange {
    span_in(SOURCE, part)
}

fn span_in(source: &str, part: &str) -> LspRange {
    let start = source.find(part).unwrap();
    LspRange::new(
        LspPosition::new(0, start as u32),
        LspPosition::new(0, (start + part.len()) as u32),
    )
}

fn function() -> Value {
    json!({
        "role":"declaration", "kind":"Function", "range":span(SOURCE), "detail":"f",
        "children":[{"kind":"Compound", "role":"statement", "range":span(&SOURCE[SOURCE.find('{').unwrap()..]), "children":[
            {"kind":"If", "role":"statement", "range":span("if(a) return 1; else return 0"), "children":[
                {"kind":"ImplicitCast", "role":"expression", "range":span("a")},
                {"kind":"Return", "role":"statement", "range":span("return 1")},
                {"kind":"Return", "role":"statement", "range":span("return 0")}
            ]},
            {"kind":"UnaryOperator", "role":"expression", "range":span("a++")}
        ]}]
    })
}

fn parse(ast: &Value) -> Result<ControlFlow, FlowError> {
    ControlFlow::from_ast(ast, span("f"), SOURCE, LspPositionEncoding::Utf16, || false)
}

#[test]
fn code_graph_flow_keeps_branch_labels_and_prunes_dead_fallthrough() {
    let graph = parse(&function()).unwrap();
    assert_eq!(
        graph
            .nodes
            .iter()
            .map(|node| node.text.as_str())
            .collect::<Vec<_>>(),
        ["f", "if(a)", "return 1", "return 0", ""]
    );
    assert_eq!(graph.nodes[4].kind, FlowKind::Exit);
    assert_eq!(graph.nodes[4].position, span("}").start);
    assert_eq!(
        graph
            .edges
            .iter()
            .map(|e| (e.from, e.branch, e.to))
            .collect::<Vec<_>>(),
        [
            (0, FlowBranch::Next, 1),
            (1, FlowBranch::True, 2),
            (1, FlowBranch::False, 3),
            (2, FlowBranch::Next, 4),
            (3, FlowBranch::Next, 4)
        ]
    );
    let layout = graph.layout();
    assert!(layout.position(2).unwrap().x < layout.position(3).unwrap().x);
    for edge in &layout.edges {
        for pair in edge.points.windows(2) {
            let [a, b] = [pair[0], pair[1]];
            for node in &layout.nodes {
                let (dx, dy) = (
                    node.center.x.clamp(a.x.min(b.x), a.x.max(b.x)) - node.center.x,
                    node.center.y.clamp(a.y.min(b.y), a.y.max(b.y)) - node.center.y,
                );
                assert!(
                    dx.abs() >= FLOW_WIDTH / 2. || dy.abs() >= NODE_HEIGHT / 2.,
                    "{edge:?} cuts through {node:?}"
                );
            }
        }
    }
}

#[test]
fn code_graph_flow_rejects_invalid_locations_and_unmodelled_jumps() {
    let mut ast = function();
    ast["children"][0]["children"][0]["range"]["end"]["character"] = json!(10000);
    assert_eq!(parse(&ast).unwrap_err(), FlowError::Invalid);
    let mut ast = function();
    ast["children"][0]["children"][0]["kind"] = json!("IndirectGoto");
    assert_eq!(parse(&ast).unwrap_err(), FlowError::Unsupported);
    ast["children"] = json!([]);
    assert_eq!(parse(&ast).unwrap_err(), FlowError::NoBody);
}

#[test]
fn code_graph_flow_switch_break_stays_in_loop_but_continue_runs_for_update() {
    let cases = "{case 1: continue; case 2: break;}";
    let switch = format!("switch(i & 3) {cases}");
    let body = format!("{{{switch} --x;}}");
    let loop_text = format!("for (int i=0; i<x; ++i) {body}");
    let block = format!("{{{loop_text} return x;}}");
    let source = format!("int f(int x) {block}");
    let stmt = |kind: &str, text: &str, children: Vec<Value>| json!({"role":"statement", "kind":kind, "range":span_in(&source, text), "children":children});
    let expr = |kind: &str, text: &str| json!({"role":"expression", "kind":kind, "range":span_in(&source, text)});
    let first = stmt(
        "Case",
        "case 1: continue",
        vec![expr("Constant", "1"), stmt("Continue", "continue", vec![])],
    );
    let second = stmt(
        "Case",
        "case 2: break",
        vec![expr("Constant", "2"), stmt("Break", "break", vec![])],
    );
    let switch = stmt(
        "Switch",
        &switch,
        vec![
            expr("BinaryOperator", "i & 3"),
            stmt("Compound", cases, vec![first, second]),
        ],
    );
    let loop_node = stmt(
        "For",
        &loop_text,
        vec![
            stmt("Decl", "int i=0;", vec![]),
            expr("BinaryOperator", "i<x"),
            expr("UnaryOperator", "++i"),
            stmt(
                "Compound",
                &body,
                vec![switch, expr("UnaryOperator", "--x")],
            ),
        ],
    );
    let ast = json!({
        "role":"declaration", "kind":"Function", "range":span_in(&source, &source),
        "children":[stmt("Compound", &block, vec![loop_node, stmt("Return", "return x", vec![])])]
    });
    let graph = ControlFlow::from_ast(
        &ast,
        span_in(&source, "f"),
        &source,
        LspPositionEncoding::Utf16,
        || false,
    )
    .unwrap();
    let targets = |from: &str| {
        graph
            .edges
            .iter()
            .filter(|e| graph.nodes[e.from].text == from)
            .map(|e| (e.branch, graph.nodes[e.to].text.as_str()))
            .collect::<Vec<_>>()
    };
    assert_eq!(targets("break"), [(FlowBranch::Next, "--x")]);
    assert_eq!(targets("continue"), [(FlowBranch::Next, "++i")]);
    assert_eq!(targets("--x"), [(FlowBranch::Next, "++i")]);
    assert_eq!(targets("++i"), [(FlowBranch::Next, "i<x")]);
    assert!(targets("switch(i & 3)").contains(&(FlowBranch::NoMatch, "--x")));
    assert!(targets("i<x").contains(&(FlowBranch::False, "return x")));
}

#[test]
fn code_graph_flow_interruption_and_limits_never_publish_incomplete_graphs() {
    let mut ast = function();
    assert_eq!(
        ControlFlow::from_ast(&ast, span("f"), SOURCE, LspPositionEncoding::Utf8, || true)
            .unwrap_err(),
        FlowError::Interrupted
    );
    let statement = ast["children"][0]["children"][1].clone();
    ast["children"][0]["children"] = Value::Array(vec![statement; MAX_FLOW_NODES]);
    assert_eq!(parse(&ast).unwrap_err(), FlowError::Limit);
}
