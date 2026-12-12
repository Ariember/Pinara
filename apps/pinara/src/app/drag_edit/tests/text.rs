use super::*;

fn apply(source: &str, range: Range<usize>, target: usize, copy: bool) -> (String, Range<usize>) {
    let edit = replacement(source, range, target, copy).unwrap();
    let mut output = source.to_owned();
    output.replace_range(edit.range, &edit.text);
    (output, edit.selection)
}

#[test]
fn moves_both_directions_and_copies_without_losing_unicode_or_line_endings() {
    let source = "左🙂\r\n中\n右";
    assert_eq!(
        apply(source, 3..9, source.len(), false),
        ("左中\n右🙂\r\n".into(), 10..16)
    );
    assert_eq!(
        apply(source, 9..13, 0, false),
        ("中\n左🙂\r\n右".into(), 0..4)
    );
    assert_eq!(
        apply(source, 3..9, 0, true),
        ("🙂\r\n左🙂\r\n中\n右".into(), 0..6)
    );
    assert_eq!(apply("ab\rcd", 0..3, 5, false).0, "cdab\r");
}

#[test]
fn original_selection_and_both_edges_are_no_ops_even_when_copying() {
    for copy in [false, true] {
        for target in 1..=4 {
            assert_eq!(replacement("abcdef", 1..4, target, copy), None);
        }
    }
}

#[test]
fn refuses_invalid_bytes_reversed_ranges_and_split_crlf() {
    let source = "🙂\r\nabc";
    for range in [
        0..0,
        Range { start: 3, end: 1 },
        1..4,
        0..1,
        0..5,
        5..6,
        0..99,
    ] {
        assert!(replacement(source, range, 9, false).is_none());
    }
    for target in [1, 2, 3, 5, 99] {
        assert!(replacement(source, 6..9, target, false).is_none());
    }
}

#[test]
fn every_valid_ascii_move_matches_remove_then_insert() {
    let source = "abcdefghi";
    for start in 0..source.len() {
        for end in start + 1..=source.len() {
            for target in 0..=source.len() {
                for copy in [false, true] {
                    let Some(edit) = replacement(source, start..end, target, copy) else {
                        assert!((start..=end).contains(&target));
                        continue;
                    };
                    let mut expected = source.to_owned();
                    let insertion = if copy || target < start {
                        target
                    } else {
                        target - (end - start)
                    };
                    if !copy {
                        expected.replace_range(start..end, "");
                    }
                    expected.insert_str(insertion, &source[start..end]);
                    let mut actual = source.to_owned();
                    actual.replace_range(edit.range, &edit.text);
                    assert_eq!(actual, expected);
                    assert_eq!(&actual[edit.selection], &source[start..end]);
                }
            }
        }
    }
}
