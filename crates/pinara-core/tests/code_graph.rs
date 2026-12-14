use std::collections::BTreeSet;
use std::sync::Arc;

use pinara_core::code_graph::{
    BRANCH_PAGE,
    CallDirection::{Incoming, Outgoing},
    CallItem, CallNeighbor, CodeGraph, GraphView, MAX_PATH_HOPS, MAX_PATHS, PathLimit,
    parse_call_items, parse_call_neighbors, parse_function_positions,
};
use pinara_core::{LspPosition, LspRange, parse_server_feature_capabilities, path_to_file_uri};
use serde_json::{Value, json};

fn symbol(file: &str, name: &str, line: u32) -> Value {
    let path = std::env::temp_dir().join("中文 graph").join(file);
    let range = LspRange::new(LspPosition::new(line, 5), LspPosition::new(line, 9));
    json!({"name": name, "kind": 12, "uri": path_to_file_uri(&path),
        "selectionRange": range, "range": range, "tags": [1], "data": {"key": [2,"keep",null]}})
}

fn item(line: u32) -> Arc<CallItem> {
    parse_call_items(&json!([symbol("a.c", "func", line)]))
        .unwrap()
        .remove(0)
}

fn call(line: u32) -> CallNeighbor {
    CallNeighbor {
        item: item(line),
        sites: vec![LspRange::default()],
    }
}

#[test]
fn code_graph_capabilities_and_empty_results() {
    for supported in [json!(true), json!({"workDoneProgress": true})] {
        let features = parse_server_feature_capabilities(
            &json!({"callHierarchyProvider":supported,"documentSymbolProvider":true,"astProvider":true}),
        );
        assert!(features.call_hierarchy_supported && features.document_symbols_supported);
        assert!(features.incoming_calls_supported && features.outgoing_calls_supported);
        assert!(features.ast_supported);
    }
    for value in [
        json!({}),
        json!({"callHierarchyProvider":false}),
        json!({"callHierarchyProvider":"yes"}),
    ] {
        assert!(!parse_server_feature_capabilities(&value).call_hierarchy_supported);
        assert!(!parse_server_feature_capabilities(&value).ast_supported);
    }
    for value in [Value::Null, json!([])] {
        assert!(parse_call_items(&value).unwrap().is_empty());
        assert!(parse_call_neighbors(&value, Incoming).unwrap().is_empty());
    }
    let mut bad = symbol("a.c", "a", 1);
    bad["uri"] = json!("ssh://machine/test.c");
    assert!(parse_call_items(&json!([bad])).is_err());
    bad["uri"] = json!("file://machine/share/test.c");
    assert!(parse_call_items(&json!([bad])).is_err());
    bad = symbol("a.c", "a", 2);
    bad["selectionRange"]["end"]["line"] = json!(12);
    assert!(parse_call_items(&json!([bad])).is_err());
    let overflow = symbol("a.c", "bad", u32::MAX);
    assert!(parse_call_items(&json!([overflow])).is_err());
    assert!(parse_call_neighbors(&json!([{"from":symbol("x.c","x",0)}]), Incoming).is_err());
}

#[test]
fn code_graph_preserves_data_and_distinguishes_static_functions_and_overloads() {
    let a = symbol("a.c", "log", 5);
    let b = symbol("b.c", "log", 5);
    let mut first = symbol("b.cpp", "log", 5);
    first["detail"] = json!("log(int)");
    let mut second = first.clone();
    second["detail"] = json!("log(double)");
    let items = parse_call_items(&json!([a, b, first, second, first])).unwrap();
    assert_eq!(items[0].params(), json!({"item": a}));
    assert_eq!(items[0].path.file_name().unwrap(), "a.c");
    let mut graph = CodeGraph::default();
    let ids: Vec<_> = items.into_iter().map(|i| graph.insert(i, None)).collect();
    assert_eq!(ids, [0, 1, 2, 3, 2]);
    let symbols = json!([{"kind": 5, "children": [
        {"kind": 6, "tags":[18], "selectionRange":a["selectionRange"]},
        {"kind": 6, "tags":[18,19], "selectionRange":b["selectionRange"], "detail":"void(int)"}
    ]}]);
    let seeds = parse_function_positions(&symbols, &graph.nodes()[1].item.path).unwrap();
    assert_eq!(seeds.len(), 1);
    assert_eq!(seeds[0].signature.as_deref(), Some("void(int)"));
}

#[test]
fn code_graph_keeps_full_source_extents_separate_from_the_identifier() {
    let mut raw = symbol("main.c", "main", 2);
    let body = LspRange::new(LspPosition::new(1, 0), LspPosition::new(7, 1));
    raw["range"] = json!(body);
    let item = parse_call_items(&json!([raw])).unwrap().remove(0);
    assert_eq!(item.range, body);
    assert_ne!(item.selection, body);
    assert_eq!(item.params(), json!({"item": raw}));
    let positions = parse_function_positions(&json!([raw]), &item.path).unwrap();
    assert_eq!(positions[0].range, body);
    assert_eq!(positions[0].position, item.selection.start);
    raw["range"]["end"]["line"] = json!(1);
    assert!(parse_function_positions(&json!([raw]), &item.path).is_err());
}

#[test]
fn code_graph_merges_sites_in_the_caller_file_from_both_directions() {
    let mut graph = CodeGraph::default();
    let a = symbol("graph.c", "run", 1);
    let b = symbol("report.c", "report", 0);
    let sites = [17, 27, 17]
        .map(|col| LspRange::new(LspPosition::new(1, col), LspPosition::new(1, col + 6)));
    let root = graph.insert(parse_call_items(&json!([a])).unwrap().remove(0), None);
    graph.connect(
        (root, Outgoing),
        parse_call_neighbors(&json!([{"to": b, "fromRanges": sites}]), Outgoing).unwrap(),
    );
    graph.connect(
        (1, Incoming),
        parse_call_neighbors(&json!([{"from": a, "fromRanges":[sites[1]]}]), Incoming).unwrap(),
    );
    assert_eq!(graph.sites((0, 1)), &sites[..2]);
    assert!(graph.sites((1, 0)).is_empty());
    assert_eq!(graph.nodes()[0].neighbors(Outgoing), &[1]);
    assert_eq!(graph.nodes()[0].item.path.file_name().unwrap(), "graph.c");
    assert_eq!(graph.nodes()[1].item.path.file_name().unwrap(), "report.c");
    assert_eq!(graph.edge_count(), 1);
    assert_eq!(graph.find_paths(0, 1, || false).paths, [vec![0, 1]]);
    assert!(graph.find_paths(1, 0, || false).paths.is_empty());
}

fn graph_with_nodes(count: usize) -> CodeGraph {
    let mut graph = CodeGraph::default();
    for id in 0..count {
        graph.insert(item(id as u32), None);
    }
    graph
}

#[test]
fn code_graph_paths_keep_shared_suffixes_and_skip_cycles_in_length_order() {
    // All symbols have the same name at different source positions.
    let mut graph = graph_with_nodes(7);
    graph.connect((0, Outgoing), [call(0), call(2), call(1), call(4)]);
    graph.connect((3, Incoming), [call(1), call(2)]);
    graph.connect((2, Outgoing), [call(1), call(6)]);
    graph.connect((3, Outgoing), [call(0), call(2), call(3), call(4)]);
    graph.connect((4, Outgoing), [call(5)]);
    let result = graph.find_paths(0, 4, || false);
    assert_eq!(result.truncated, None);
    assert_eq!(
        result.paths,
        [
            vec![0, 4],
            vec![0, 2, 3, 4],
            vec![0, 1, 3, 4],
            vec![0, 2, 1, 3, 4],
        ]
    );
    assert!(graph.find_paths(0, 0, || false).paths.is_empty());
    let missing = graph.find_paths(6, 5, || false);
    assert!(missing.paths.is_empty());
    assert_eq!(missing.truncated, None);
}

#[test]
fn code_graph_paths_use_all_loaded_edges_and_report_only_omitted_results() {
    let mut graph = graph_with_nodes(MAX_PATHS + 3);
    for id in 2..MAX_PATHS + 2 {
        graph.connect((0, Outgoing), [call(id as u32)]);
        graph.connect((id, Outgoing), [call(1)]);
    }
    let page = graph.layout(&GraphView::focused(0), || false).unwrap();
    assert!(page.position(MAX_PATHS + 1).is_none());
    let full = graph.find_paths(0, 1, || false);
    assert_eq!(full.paths.len(), MAX_PATHS);
    assert_eq!(full.truncated, None);
    graph.connect((0, Outgoing), [call(MAX_PATHS as u32 + 2)]);
    graph.connect((MAX_PATHS + 2, Outgoing), [call(1)]);
    let capped = graph.find_paths(0, 1, || false);
    assert_eq!(capped.paths, full.paths);
    assert_eq!(capped.truncated, Some(PathLimit::Results));
}

#[test]
fn code_graph_paths_distinguish_depth_work_and_interruption_from_no_path() {
    let mut graph = graph_with_nodes(MAX_PATH_HOPS + 2);
    for id in 0..=MAX_PATH_HOPS {
        graph.connect((id, Outgoing), [call(id as u32 + 1)]);
    }
    let exact = graph.find_paths(0, MAX_PATH_HOPS, || false);
    assert_eq!(exact.paths[0].len(), MAX_PATH_HOPS + 1);
    assert_eq!(exact.truncated, None);
    let deeper = graph.find_paths(0, MAX_PATH_HOPS + 1, || false);
    assert!(deeper.paths.is_empty());
    assert_eq!(deeper.truncated, Some(PathLimit::Hops));

    // Every detour would have to revisit 1. Bound the work even with few results.
    let mut dense = graph_with_nodes(12);
    dense.connect((0, Outgoing), [call(1)]);
    dense.connect((1, Outgoing), [call(11)]);
    for id in 1..=10 {
        dense.connect((id, Outgoing), (1..=10).map(call));
    }
    let capped = dense.find_paths(0, 11, || false);
    assert_eq!(capped.paths, [vec![0, 1, 11]]);
    assert_eq!(capped.truncated, Some(PathLimit::EdgeChecks));
    let mut checks = 0;
    let interrupted = dense.find_paths(0, 11, || {
        checks += 1;
        checks > 200
    });
    assert_eq!(interrupted.paths, capped.paths);
    assert_eq!(interrupted.truncated, Some(PathLimit::Interrupted));
}

#[test]
fn code_graph_collapse_preserves_shared_paths_recursion_paging_and_disconnected_nodes() {
    let mut graph = CodeGraph::default();
    for i in 0..22 {
        graph.insert(item(i), None);
    }
    graph.connect((0, Incoming), vec![call(1)]);
    graph.connect((0, Outgoing), vec![call(2), call(3)]);
    graph.connect((2, Outgoing), vec![call(4)]);
    graph.connect((3, Outgoing), vec![call(4)]);
    graph.connect((4, Outgoing), (4..20).map(call));
    graph.connect((20, Outgoing), vec![call(21)]);
    graph.connect((21, Outgoing), vec![call(20)]);
    let mut view = GraphView::focused(0);
    for node in [2, 3, 4] {
        view.expanded.insert((node, Outgoing), BRANCH_PAGE);
    }
    view.expanded.remove(&(2, Outgoing));
    let layout = graph.layout(&view, || false).unwrap();
    assert!(layout.position(1).unwrap().x < layout.position(0).unwrap().x);
    assert!(layout.position(2).unwrap().x > layout.position(0).unwrap().x);
    assert!(layout.position(4).is_some());
    assert!(!layout.edges.iter().any(|e| e.id == (2, 4)));
    assert!(
        layout
            .edges
            .iter()
            .any(|e| e.id == (4, 4) && e.points.len() >= 4)
    );
    assert_eq!(layout.hidden[&(4, Outgoing)], 4);
    view.expanded.insert((4, Outgoing), 2 * BRANCH_PAGE);
    assert_eq!(graph.layout(&view, || false).unwrap().nodes.len(), 20);
    view.expanded.remove(&(3, Outgoing));
    assert_eq!(graph.layout(&view, || false).unwrap().nodes.len(), 4);
    let all = graph.layout(&GraphView::default(), || false).unwrap();
    let places: BTreeSet<_> = all
        .nodes
        .iter()
        .map(|n| (n.center.x as i32, n.center.y as i32))
        .collect();
    assert_eq!(places.len(), 22);
    assert!(graph.layout(&view, || true).is_none());
}
