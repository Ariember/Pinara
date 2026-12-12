use std::collections::{BTreeSet, HashMap};

use pinara_core::{
    GIT_GRAPH_COLORS, GitCommitInfo, GitCommitSide, GitGraph, GitGraphRow, build_commit_graph,
};

fn commit(oid: &str, parents: &[&str]) -> GitCommitInfo {
    GitCommitInfo {
        short_hash: oid.into(),
        full_hash: oid.into(),
        parents: parents.iter().map(|parent| (*parent).into()).collect(),
        author: String::new(),
        email: String::new(),
        relative_date: String::new(),
        local_date: String::new(),
        timestamp: 0,
        subject: String::new(),
        refs: String::new(),
        parsed_refs: Vec::new(),
        side: GitCommitSide::Both,
    }
}

fn history(entries: &[(&str, &[&str])]) -> Vec<GitCommitInfo> {
    entries
        .iter()
        .map(|(oid, parents)| commit(oid, parents))
        .collect()
}

fn assert_geometry(commits: &[GitCommitInfo], rows: &[GitGraphRow]) {
    assert_eq!(rows.len(), commits.len());
    let edge_count = commits.iter().map(|c| c.parents.len()).sum::<usize>();
    for (index, row) in rows.iter().enumerate() {
        assert!(row.width > 0, "zero width at row {index}");
        assert!(
            row.width <= commits.len() + edge_count + 1,
            "unbounded width"
        );
        assert!(row.lane < row.width, "node outside row {index}");
        assert!(row.color < GIT_GRAPH_COLORS);
        for segment in row.up.iter().chain(&row.down) {
            assert!(
                segment.from < row.width,
                "segment start outside row {index}"
            );
            assert!(segment.to < row.width, "segment end outside row {index}");
            assert!(segment.color < GIT_GRAPH_COLORS);
        }
    }
    if let Some(first) = rows.first() {
        assert!(first.up.is_empty(), "unexpected connection above history");
    }
    for pair in rows.windows(2) {
        let bottom: BTreeSet<_> = pair[0].down.iter().map(|s| s.to).collect();
        let top: BTreeSet<_> = pair[1].up.iter().map(|s| s.from).collect();
        assert_eq!(bottom, top, "broken connection between adjacent rows");
    }
}

// Follow rendered segment endpoints and stop at the next commit circle.
// Curve crossings between endpoints do not form a graph junction.
fn assert_topology(commits: &[GitCommitInfo], rows: &[GitGraphRow]) {
    assert_geometry(commits, rows);
    let positions: HashMap<_, _> = commits
        .iter()
        .enumerate()
        .map(|(index, c)| (c.full_hash.as_str(), index))
        .collect();
    for (source, row) in rows.iter().enumerate() {
        let expected: BTreeSet<_> = commits[source]
            .parents
            .iter()
            .map(|parent| {
                let target = positions[parent.as_str()];
                assert!(target > source, "fixture must be child-before-parent");
                target
            })
            .collect();
        let mut frontier: BTreeSet<_> = row
            .down
            .iter()
            .filter(|s| s.from == row.lane)
            .map(|s| s.to)
            .collect();
        let mut actual = BTreeSet::new();
        for (target, next) in rows.iter().enumerate().skip(source + 1) {
            if frontier.is_empty() {
                break;
            }
            let middle: BTreeSet<_> = next
                .up
                .iter()
                .filter(|s| frontier.contains(&s.from))
                .map(|s| s.to)
                .collect();
            if middle.contains(&next.lane) {
                actual.insert(target);
            }
            for lane in middle.iter().filter(|lane| **lane != next.lane) {
                assert!(
                    next.down.iter().any(|s| s.from == *lane),
                    "connection ends without reaching a commit"
                );
            }
            frontier = next
                .down
                .iter()
                .filter(|s| s.from != next.lane && middle.contains(&s.from))
                .map(|s| s.to)
                .collect();
        }
        assert!(frontier.is_empty(), "connection escapes complete history");
        assert_eq!(
            actual, expected,
            "wrong parents for {}",
            commits[source].full_hash
        );
    }
    assert!(rows.last().is_none_or(|row| row.down.is_empty()));
}

fn assert_paging(commits: &[GitCommitInfo]) {
    let complete = build_commit_graph(commits);
    for page_size in 1..=commits.len().max(1) {
        let mut incremental = GitGraph::new();
        let mut streamed = Vec::new();
        let mut loaded = Vec::new();
        for page in commits.chunks(page_size) {
            loaded.extend_from_slice(page);
            streamed.extend(
                page.iter()
                    .map(|c| incremental.push(&c.full_hash, &c.parents)),
            );
            let rebuilt = build_commit_graph(&loaded);
            assert_eq!(streamed, rebuilt, "incremental and batch results differ");
            assert_eq!(
                rebuilt,
                complete[..loaded.len()],
                "loading moves existing rows"
            );
            assert_geometry(&loaded, &rebuilt);
        }
        assert_eq!(streamed, complete);
    }
}

#[test]
fn empty_history_and_single_root_have_no_edges() {
    assert!(build_commit_graph(&[]).is_empty());
    let commits = history(&[("root", &[])]);
    let rows = build_commit_graph(&commits);
    assert_topology(&commits, &rows);
    assert!(rows[0].up.is_empty());
    assert!(rows[0].down.is_empty());
    assert_paging(&commits);
}

#[test]
fn linear_history_preserves_parent_connections_and_line_identity() {
    let commits = history(&[("tip", &["middle"]), ("middle", &["root"]), ("root", &[])]);
    let rows = build_commit_graph(&commits);
    assert_topology(&commits, &rows);
    assert!(rows.iter().all(|row| row.line == rows[0].line));
    assert!(rows.iter().all(|row| row.color == rows[0].color));
    assert_paging(&commits);
}

#[test]
fn divergent_tips_share_only_their_actual_parent() {
    let commits = history(&[
        ("left", &["base"]),
        ("right", &["base"]),
        ("base", &["root"]),
        ("root", &[]),
    ]);
    assert_topology(&commits, &build_commit_graph(&commits));
    assert_paging(&commits);
}

#[test]
fn ordinary_merge_preserves_both_parents() {
    let commits = history(&[
        ("merge", &["left", "right"]),
        ("left", &["base"]),
        ("right", &["base"]),
        ("base", &[]),
    ]);
    let rows = build_commit_graph(&commits);
    assert_topology(&commits, &rows);
    let branches: BTreeSet<_> = rows[0]
        .down
        .iter()
        .filter(|s| s.from == rows[0].lane)
        .map(|s| s.color)
        .collect();
    assert!(
        branches.len() >= 2,
        "two branches should be visually distinguishable"
    );
    assert_paging(&commits);
}

#[test]
fn nested_branches_and_merges_preserve_topology() {
    let commits = history(&[
        ("tip", &["outer", "side"]),
        ("outer", &["inner", "right"]),
        ("inner", &["left", "middle"]),
        ("side", &["right"]),
        ("left", &["base"]),
        ("middle", &["base"]),
        ("right", &["base"]),
        ("base", &["root"]),
        ("root", &[]),
    ]);
    assert_topology(&commits, &build_commit_graph(&commits));
    assert_paging(&commits);
}

#[test]
fn octopus_merge_and_independent_roots_do_not_create_false_ancestry() {
    let commits = history(&[
        ("merge", &["a", "b", "c", "d"]),
        ("unrelated-tip", &["unrelated-root"]),
        ("a", &["base"]),
        ("b", &["base"]),
        ("unrelated-root", &[]),
        ("c", &["base"]),
        ("d", &[]),
        ("base", &[]),
        ("isolated-root", &[]),
    ]);
    assert_topology(&commits, &build_commit_graph(&commits));
    assert_paging(&commits);
}

#[test]
fn missing_parents_remain_open_and_can_arrive_on_later_pages() {
    let commits = history(&[
        ("tip", &["left", "right"]),
        ("left", &["root"]),
        ("right", &["root"]),
        ("root", &[]),
    ]);
    for end in 1..commits.len() {
        let rows = build_commit_graph(&commits[..end]);
        assert_geometry(&commits[..end], &rows);
        assert!(!rows.last().unwrap().down.is_empty());
    }
    assert_paging(&commits);
    assert_topology(&commits, &build_commit_graph(&commits));
}

#[test]
fn filtered_history_keeps_external_parent_connections_bounded() {
    let commits = history(&[
        ("tip", &["omitted-a", "visible"]),
        ("visible", &["omitted-b"]),
        ("independent", &[]),
    ]);
    let rows = build_commit_graph(&commits);
    assert_geometry(&commits, &rows);
    assert!(!rows.last().unwrap().down.is_empty());
    assert_paging(&commits);
}

#[test]
fn more_branches_than_palette_colors_remain_valid() {
    let parents: Vec<_> = (0..32).map(|i| format!("parent-{i}")).collect();
    let refs: Vec<_> = parents.iter().map(String::as_str).collect();
    let mut commits = vec![commit("merge", &refs)];
    commits.extend(parents.iter().map(|oid| commit(oid, &[])));
    assert_topology(&commits, &build_commit_graph(&commits));
    assert_paging(&commits);
}

#[test]
fn metadata_and_short_hash_collisions_do_not_change_geometry() {
    let commits = history(&[
        ("0123456-full-a", &["0123456-full-root"]),
        ("0123456-full-b", &["0123456-full-root"]),
        ("0123456-full-root", &[]),
    ]);
    let expected = build_commit_graph(&commits);
    let mut edited = commits.clone();
    for c in &mut edited {
        c.short_hash = "0123456".into();
        c.author = "作者".into();
        c.subject = "修改说明".into();
        c.timestamp = i64::MIN;
        c.refs = "HEAD -> main".into();
        c.side = GitCommitSide::Outgoing;
    }
    assert_eq!(build_commit_graph(&edited), expected);
    assert_topology(&edited, &expected);
    assert_eq!(build_commit_graph(&commits), expected);
}

#[test]
fn cloned_incremental_state_can_continue_independently() {
    let mut original = GitGraph::default();
    original.push("tip", &["base"]);
    let mut cloned = original.clone();
    let first = original.push("base", &[] as &[&str]);
    assert_eq!(cloned.push("base", &[] as &[&str]), first);
    assert_eq!(
        original.push("unrelated", &[] as &[&str]),
        cloned.push("unrelated", &[] as &[&str])
    );
}

#[test]
fn long_linear_history_has_bounded_output_per_commit() {
    let count = 20_000;
    let commits: Vec<_> = (0..count)
        .map(|i| {
            let parents = if i + 1 < count {
                vec![(i + 1).to_string()]
            } else {
                vec![]
            };
            let refs: Vec<_> = parents.iter().map(String::as_str).collect();
            commit(&i.to_string(), &refs)
        })
        .collect();
    let rows = build_commit_graph(&commits);
    assert_topology(&commits, &rows);
    // A single visible ancestry chain must fit in the compact history panel.
    assert!(rows.iter().all(|row| row.width <= 4));
    assert!(rows.iter().all(|row| row.up.len() + row.down.len() <= 4));
    let mut incremental = GitGraph::new();
    for (c, expected) in commits.iter().zip(&rows) {
        assert_eq!(incremental.push(&c.full_hash, &c.parents), *expected);
    }
}

#[test]
fn repeated_merges_release_finished_branch_space() {
    let mut commits = Vec::new();
    for i in 0..256 {
        let merge = format!("merge-{i}");
        let left = format!("left-{i}");
        let right = format!("right-{i}");
        let base = format!("base-{i}");
        commits.push(commit(&merge, &[&left, &right]));
        commits.push(commit(&left, &[&base]));
        commits.push(commit(&right, &[&base]));
        let next = format!("merge-{}", i + 1);
        let parent = [next.as_str()];
        commits.push(commit(&base, if i == 255 { &[] } else { &parent }));
    }
    let rows = build_commit_graph(&commits);
    assert_topology(&commits, &rows);
    assert!(rows.iter().all(|row| row.width <= 10));
    assert!(rows.iter().all(|row| row.up.len() + row.down.len() <= 16));
}

#[test]
fn topology_check_rejects_a_false_connection_between_roots() {
    let commits = history(&[("a", &[]), ("b", &[])]);
    let mut rows = build_commit_graph(&commits);
    let segment = pinara_core::GitGraphSegment {
        from: rows[0].lane,
        to: rows[1].lane,
        color: rows[0].color,
        line: rows[0].line,
        skips: false,
    };
    rows[0].width = rows[0].width.max(segment.to + 1);
    rows[0].down.push(segment);
    rows[1].up.push(pinara_core::GitGraphSegment {
        from: segment.to,
        to: segment.to,
        ..segment
    });
    assert!(std::panic::catch_unwind(|| assert_topology(&commits, &rows)).is_err());
}

#[test]
fn filtered_view_draws_only_direct_edges_with_two_visible_endpoints() {
    let mut commits: Vec<_> = (0..20_000)
        .map(|i| commit(&i.to_string(), &[&format!("hidden-{i}")]))
        .collect();
    commits[0].parents.push("1".into());
    let graph = pinara_core::git::build_filtered_commit_graph(
        commits
            .iter()
            .map(|c| (c.full_hash.as_str(), c.parents.as_slice())),
    );
    assert_eq!(graph.len(), commits.len());
    assert_eq!(graph[0].down.len(), 1);
    assert_eq!(graph[1].up.len(), 1);
    assert_eq!(graph[0].down[0].to, graph[1].up[0].from);
    assert!(graph[1].down.is_empty());
    assert!(
        graph[2..]
            .iter()
            .all(|r| r.width == 1 && r.down.is_empty() && r.up.is_empty())
    );
}

#[test]
fn recurring_merge_parent_does_not_widen_each_page() {
    let mut commits: Vec<_> = (0..256)
        .map(|i| commit(&i.to_string(), &[&(i + 1).to_string(), "root"]))
        .collect();
    commits.push(commit("256", &["root"]));
    commits.push(commit("root", &[]));
    let rows = build_commit_graph(&commits);
    assert!(rows.iter().all(|r| r.width <= 4));
    assert_topology(&commits, &rows);
}

#[test]
fn many_tips_sharing_one_parent_keep_a_compact_graph() {
    let mut commits: Vec<_> = (0..512)
        .map(|i| commit(&format!("tip-{i}"), &["root"]))
        .collect();
    commits.push(commit("root", &[]));
    let rows = build_commit_graph(&commits);
    assert!(rows.iter().all(|r| r.width <= 4));
    assert_topology(&commits, &rows);
}

#[test]
fn repeated_disconnected_roots_do_not_accumulate_width() {
    let commits: Vec<_> = (0..4096)
        .map(|i| commit(&format!("root-{i}"), &[]))
        .collect();
    let rows = build_commit_graph(&commits);
    assert_topology(&commits, &rows);
    assert!(rows.iter().all(|row| row.width <= 4));
    assert!(
        rows.iter()
            .all(|row| row.up.is_empty() && row.down.is_empty())
    );
}
