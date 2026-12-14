use super::*;

#[test]
fn code_graph_debug_location_requires_a_unique_site_on_the_same_source_line() {
    let path = PathBuf::from("src/display.c");
    let file = FilePathKey::from_path(&path);
    let site = |id, name, start, end| Site {
        id,
        name,
        range: LspRange::new(start, end),
    };
    let point = LspPosition::new;
    let files = HashMap::from([(
        file,
        vec![
            site(0, "draw", point(1, 5), point(4, 0)),
            site(1, "ready", point(5, 0), point(5, 20)),
            site(2, "poll", point(5, 21), point(5, 40)),
            site(3, "", point(8, 0), point(8, 0)),
        ],
    )]);
    let at = |line, name| {
        locate(
            &files,
            &SourceLine {
                path: path.clone(),
                line,
            },
            name,
        )
    };
    assert_eq!(at(0, None), None);
    assert_eq!(at(2, Some("Display::draw(int)")), Some(0));
    assert_eq!(at(4, Some("poll")), None);
    assert_eq!(at(4, None), Some(0));
    assert_eq!(at(5, None), None, "the end at column zero is exclusive");
    assert_eq!(at(6, None), None, "a breakpoint has no function name");
    assert_eq!(at(6, Some("??")), None);
    assert_eq!(at(6, Some("poll")), Some(2));
    assert_eq!(at(9, None), Some(3), "a statement is a point location");
    let other = SourceLine {
        path: "other/display.c".into(),
        line: 2,
    };
    assert_eq!(locate(&files, &other, Some("draw")), None);
}
