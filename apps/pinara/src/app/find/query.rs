use std::ops::Range;
use std::sync::LazyLock;

use pinara_engine::process::CancelToken;
use pinara_engine::workspace::search::{MAX_REPLACEMENT_BYTES, expand_replacement_bounded};

use regex::{Regex, RegexBuilder};

pub(super) const MAX_MATCHES: usize = 20_000;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct TooManyMatches;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct FindOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

#[derive(Default)]
pub(super) struct FindQuery {
    query: String,
    options: FindOptions,
    regex: Option<Regex>,
    pub error: Option<String>,
}

impl FindQuery {
    pub fn configure(&mut self, query: String, options: FindOptions) -> bool {
        if self.query == query && self.options == options {
            return false;
        }
        let pattern = if options.regex {
            query.clone()
        } else {
            regex::escape(&query)
        };
        let pattern = if options.whole_word {
            format!(r"\b{{start-half}}(?:{pattern})\b{{end-half}}")
        } else {
            pattern
        };
        self.query = query;
        self.options = options;
        self.error = None;
        self.regex = if self.query.is_empty() {
            None
        } else {
            match RegexBuilder::new(&pattern)
                .case_insensitive(!options.case_sensitive)
                .multi_line(true)
                .crlf(true)
                .build()
            {
                Ok(regex) => Some(regex),
                Err(error) => {
                    self.error = Some(error.to_string());
                    None
                }
            }
        };
        true
    }

    pub fn matches(
        &self,
        text: &str,
        scope: Option<&Range<usize>>,
    ) -> Result<Vec<Range<usize>>, TooManyMatches> {
        let Some(regex) = &self.regex else {
            return Ok(Vec::new());
        };
        let Some((haystack, base)) = search_text(text, scope) else {
            return Ok(Vec::new());
        };
        let mut ranges = Vec::new();
        for range in regex
            .find_iter(haystack)
            .map(|matched| base + matched.start()..base + matched.end())
            .filter(|range| {
                !self.options.whole_word
                    || scope.is_none_or(|scope| {
                        (range.start != scope.start
                            || !text[..range.start]
                                .chars()
                                .next_back()
                                .is_some_and(is_word_character))
                            && (range.end != scope.end
                                || !text[range.end..]
                                    .chars()
                                    .next()
                                    .is_some_and(is_word_character))
                    })
            })
        {
            if ranges.len() == MAX_MATCHES {
                return Err(TooManyMatches);
            }
            ranges.push(range);
        }
        Ok(ranges)
    }

    /// A single native replacement keeps a multi-match operation in one undo step.
    pub fn replacement(
        &self,
        text: &str,
        ranges: &[Range<usize>],
        replacement: &str,
        scope: Option<&Range<usize>>,
    ) -> Result<(Range<usize>, String), String> {
        let stale = || pinara_core::tr!("workbench.search_options.stale_preview").to_string();
        let too_large = || {
            pinara_core::tr!(
                "workbench.search_options.replacement_too_large",
                limit = MAX_REPLACEMENT_BYTES
            )
        };
        let cancel = CancelToken::new();
        let regex = self.regex.as_ref().ok_or_else(stale)?;
        let (haystack, base) = search_text(text, scope).ok_or_else(stale)?;
        let span = ranges.first().ok_or_else(stale)?.start..ranges.last().ok_or_else(stale)?.end;
        let mut result = String::new();
        let mut cursor = span.start;
        for range in ranges {
            if range.start < cursor || range.start > range.end {
                return Err(stale());
            }
            let gap = text.get(cursor..range.start).ok_or_else(stale)?;
            if gap.len() > MAX_REPLACEMENT_BYTES - result.len() {
                return Err(too_large());
            }
            result.push_str(gap);
            let relative = range.start.checked_sub(base).ok_or_else(stale)?
                ..range.end.checked_sub(base).ok_or_else(stale)?;
            haystack.get(relative.clone()).ok_or_else(stale)?;
            let captures = regex
                .captures_at(haystack, relative.start)
                .ok_or_else(stale)?;
            if captures.get(0).ok_or_else(stale)?.range() != relative {
                return Err(stale());
            }
            if self.options.regex {
                expand_replacement_bounded(
                    &captures,
                    replacement,
                    &mut result,
                    MAX_REPLACEMENT_BYTES,
                    &cancel,
                )
                .map_err(|error| error.to_string())?;
            } else {
                if replacement.len() > MAX_REPLACEMENT_BYTES - result.len() {
                    return Err(too_large());
                }
                result.push_str(replacement);
            }
            cursor = range.end;
        }
        Ok((span, result))
    }
}

// Selection searches use a bounded input so greedy matches cannot consume text outside it.
fn search_text<'a>(text: &'a str, scope: Option<&Range<usize>>) -> Option<(&'a str, usize)> {
    match scope {
        Some(scope) => Some((text.get(scope.clone())?, scope.start)),
        None => Some((text, 0)),
    }
}

fn is_word_character(character: char) -> bool {
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\w$").expect("word character regex"));
    WORD.is_match(character.encode_utf8(&mut [0; 4]))
}

pub(super) fn match_at_or_after(
    ranges: &[Range<usize>],
    offset: usize,
    strictly_after: bool,
) -> Option<usize> {
    if ranges.is_empty() {
        return None;
    }
    Some(
        ranges
            .iter()
            .position(|range| range.start > offset || (!strictly_after && range.start == offset))
            .unwrap_or(0),
    )
}

pub(super) fn navigation_index(
    ranges: &[Range<usize>],
    current: Option<usize>,
    selection: &Range<usize>,
    backwards: bool,
) -> Option<usize> {
    if ranges.is_empty() {
        return None;
    }
    if let Some(index) = current.filter(|index| ranges.get(*index) == Some(selection)) {
        return Some(if backwards {
            (index + ranges.len() - 1) % ranges.len()
        } else {
            (index + 1) % ranges.len()
        });
    }
    if backwards {
        Some(
            ranges
                .iter()
                .rposition(|range| range.end <= selection.start)
                .unwrap_or(ranges.len() - 1),
        )
    } else {
        match_at_or_after(ranges, selection.end, false)
    }
}

/// Keep the original selection anchored through edits, including deletion followed by undo.
pub(super) fn track_selection(
    selection: &mut Range<usize>,
    start: usize,
    old_end: usize,
    new_end: usize,
) {
    selection.start = if selection.start <= start {
        selection.start
    } else if selection.start >= old_end {
        selection.start - old_end + new_end
    } else {
        start
    };
    selection.end = if selection.end < start {
        selection.end
    } else if selection.end >= old_end {
        selection.end - old_end + new_end
    } else {
        new_end
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile_query(pattern: &str, options: FindOptions) -> FindQuery {
        let mut query = FindQuery::default();
        query.configure(pattern.into(), options);
        query
    }

    #[test]
    fn match_limit_rejects_dense_input_and_recovers_for_query_content_and_scope() {
        let mut query = compile_query("a", FindOptions::default());
        let text = "a".repeat(2 * 1024 * 1024);
        assert_eq!(query.matches(&text, None), Err(TooManyMatches));
        assert!(query.error.is_none());
        let ranges = query.matches(&text, Some(&(0..MAX_MATCHES))).unwrap();
        assert_eq!(ranges.len(), MAX_MATCHES);
        assert_eq!(ranges.last(), Some(&(MAX_MATCHES - 1..MAX_MATCHES)));
        assert_eq!(
            query.matches(&text, Some(&(0..MAX_MATCHES + 1))),
            Err(TooManyMatches)
        );
        assert_eq!(query.matches("aba", None).unwrap(), vec![0..1, 2..3]);
        query.configure("a".repeat(128), FindOptions::default());
        assert_eq!(query.matches(&text, None).unwrap().len(), 16_384);
    }

    #[test]
    fn match_limit_counts_unicode_and_zero_width_matches_at_the_exact_boundary() {
        let text = "灯".repeat(MAX_MATCHES + 1);
        let query = compile_query("灯", FindOptions::default());
        assert_eq!(query.matches(&text, None), Err(TooManyMatches));
        let ranges = query.matches(&text, Some(&(3..text.len()))).unwrap();
        assert_eq!(ranges.len(), MAX_MATCHES);
        assert_eq!(ranges.first(), Some(&(3..6)));
        assert_eq!(ranges.last(), Some(&(text.len() - 3..text.len())));

        let query = compile_query(
            "(?:)",
            FindOptions {
                regex: true,
                ..Default::default()
            },
        );
        assert_eq!(query.matches(&text, None), Err(TooManyMatches));
        let scope = 3..MAX_MATCHES * 3;
        let ranges = query.matches(&text, Some(&scope)).unwrap();
        assert_eq!(ranges.len(), MAX_MATCHES);
        assert!(
            ranges
                .iter()
                .all(|range| range.is_empty() && text.is_char_boundary(range.start))
        );
        assert_eq!(ranges.first(), Some(&(scope.start..scope.start)));
        assert_eq!(ranges.last(), Some(&(scope.end..scope.end)));
        assert_eq!(query.matches("灯🚀", None).unwrap(), vec![0..0, 3..3, 7..7]);
    }

    #[test]
    fn literal_search_escapes_regex_and_folds_unicode_case() {
        let query = compile_query("é.灯", FindOptions::default());
        assert_eq!(
            query.matches("É.灯 éX灯 é.灯", None).unwrap(),
            vec![0..6, 14..20]
        );
        let query = compile_query(
            "é.灯",
            FindOptions {
                case_sensitive: true,
                ..FindOptions::default()
            },
        );
        assert_eq!(query.matches("É.灯 é.灯", None).unwrap(), vec![7..13]);
    }

    #[test]
    fn whole_word_respects_unicode_identifiers_and_punctuation() {
        let query = compile_query(
            "pin",
            FindOptions {
                whole_word: true,
                ..FindOptions::default()
            },
        );
        let text = "pin pin_name spin pin2 pin\u{301} 灯pin pin();";
        let matched: Vec<_> = query
            .matches(text, None)
            .unwrap()
            .into_iter()
            .map(|range| &text[range])
            .collect();
        assert_eq!(matched, vec!["pin", "pin"]);
        let punctuation = compile_query(
            "pin()",
            FindOptions {
                whole_word: true,
                ..FindOptions::default()
            },
        );
        assert_eq!(
            punctuation.matches("pin() pin()x", None).unwrap(),
            vec![0..5]
        );
    }

    #[test]
    fn whole_word_regex_can_choose_a_longer_alternative_without_changing_captures() {
        let query = compile_query(
            "(?P<symbol>pin|pin_name)",
            FindOptions {
                whole_word: true,
                regex: true,
                ..FindOptions::default()
            },
        );
        let text = "pin_name pin";
        let ranges = query.matches(text, None).unwrap();
        assert_eq!(ranges, vec![0..8, 9..12]);
        assert_eq!(
            query
                .replacement(text, &ranges, "$1=$symbol", None)
                .unwrap()
                .1,
            "pin_name=pin_name pin=pin"
        );
    }

    #[test]
    fn selection_scope_bounds_anchors_and_preserves_utf8_boundaries() {
        let query = compile_query(
            "^灯|灯$",
            FindOptions {
                regex: true,
                ..FindOptions::default()
            },
        );
        let text = "x灯x\r\n灯\r\n灯x";
        assert_eq!(query.matches(text, None).unwrap(), vec![7..10, 12..15]);
        assert_eq!(query.matches(text, Some(&(1..4))).unwrap(), vec![1..4]);
        assert_eq!(query.matches(text, Some(&(7..10))).unwrap(), vec![7..10]);
        assert!(query.matches(text, Some(&(8..10))).unwrap().is_empty());
        assert!(query.matches(text, Some(&(7..100))).unwrap().is_empty());
    }

    #[test]
    fn scoped_search_starts_at_the_selection_and_bounds_greedy_capture_replacement() {
        let literal = compile_query("aa", FindOptions::default());
        assert_eq!(literal.matches("aaaa", Some(&(1..4))).unwrap(), vec![1..3]);
        let query = compile_query(
            "^(.+)$",
            FindOptions {
                regex: true,
                ..FindOptions::default()
            },
        );
        let text = "left 灯🚀 right";
        let scope = 5..12;
        let ranges = query.matches(text, Some(&scope)).unwrap();
        assert_eq!(ranges, vec![5..12]);
        assert_eq!(
            query.replacement(text, &ranges, "[$1]", Some(&scope)),
            Ok((5..12, "[灯🚀]".into()))
        );
        assert!(
            query
                .replacement(text, std::slice::from_ref(&(0..4)), "x", Some(&scope))
                .is_err()
        );
    }

    #[test]
    fn selection_edges_do_not_turn_identifier_fragments_into_whole_words() {
        let query = compile_query(
            "pin",
            FindOptions {
                whole_word: true,
                ..FindOptions::default()
            },
        );
        assert!(query.matches("spin", Some(&(1..4))).unwrap().is_empty());
        assert!(query.matches("pin_name", Some(&(0..3))).unwrap().is_empty());
        assert_eq!(query.matches(" pin ", Some(&(1..4))).unwrap(), vec![1..4]);
    }

    #[test]
    fn capture_replacement_is_atomic_and_preserves_unmatched_text() {
        let query = compile_query(
            r"(?P<key>灯)(\d+)",
            FindOptions {
                regex: true,
                ..FindOptions::default()
            },
        );
        let text = "🚀灯12 / 灯7\r\n";
        let ranges = query.matches(text, None).unwrap();
        let (range, replacement) = query
            .replacement(text, &ranges, "${key}=$2$$", None)
            .unwrap();
        let mut result = text.to_string();
        result.replace_range(range, &replacement);
        assert_eq!(result, "🚀灯=12$ / 灯=7$\r\n");
        let literal = compile_query("灯", FindOptions::default());
        assert_eq!(
            literal
                .replacement("灯", std::slice::from_ref(&(0..3)), "$1", None)
                .unwrap()
                .1,
            "$1"
        );
    }

    #[test]
    fn invalid_and_empty_patterns_never_return_replacements() {
        let mut query = compile_query(
            "[",
            FindOptions {
                regex: true,
                ..FindOptions::default()
            },
        );
        assert!(query.error.is_some());
        assert!(query.matches("[]", None).unwrap().is_empty());
        assert!(
            query
                .replacement("[]", std::slice::from_ref(&(0..1)), "", None)
                .is_err()
        );
        query.configure(String::new(), FindOptions::default());
        assert!(query.error.is_none());
        assert!(query.matches("some text", None).unwrap().is_empty());
        assert!(query.replacement("some text", &[], "new", None).is_err());
    }

    #[test]
    fn zero_width_matches_advance_on_unicode_boundaries_and_replace_once() {
        let query = compile_query(
            r"^|$",
            FindOptions {
                regex: true,
                ..FindOptions::default()
            },
        );
        let text = "灯🚀\r\n台";
        let ranges = query.matches(text, None).unwrap();
        assert_eq!(ranges, vec![0..0, 7..7, 9..9, 12..12]);
        let (range, replacement) = query.replacement(text, &ranges, "|", None).unwrap();
        let mut result = text.to_string();
        result.replace_range(range, &replacement);
        assert_eq!(result, "|灯🚀|\r\n|台|");
        assert_eq!(match_at_or_after(&ranges, 7, true), Some(2));
        assert_eq!(navigation_index(&ranges, Some(0), &(0..0), true), Some(3));
    }

    #[test]
    fn navigation_starts_from_caret_and_wraps_both_directions() {
        let ranges = vec![2..5, 9..12];
        assert_eq!(navigation_index(&ranges, Some(0), &(0..0), false), Some(0));
        assert_eq!(navigation_index(&ranges, Some(0), &(2..5), false), Some(1));
        assert_eq!(navigation_index(&ranges, Some(1), &(9..12), false), Some(0));
        assert_eq!(navigation_index(&ranges, Some(0), &(2..5), true), Some(1));
        assert_eq!(navigation_index(&ranges, None, &(8..8), true), Some(0));
        assert_eq!(navigation_index(&[], None, &(0..0), false), None);
    }

    #[test]
    fn scope_tracks_replacement_and_undo_without_including_surrounding_text() {
        let mut scope = 4..12;
        track_selection(&mut scope, 6, 9, 7);
        assert_eq!(scope, 4..10);
        track_selection(&mut scope, 6, 7, 9);
        assert_eq!(scope, 4..12);
        track_selection(&mut scope, 4, 12, 4);
        assert_eq!(scope, 4..4);
        track_selection(&mut scope, 4, 4, 12);
        assert_eq!(scope, 4..12);
        track_selection(&mut scope, 0, 0, 3);
        assert_eq!(scope, 7..15);
    }

    #[test]
    fn oversized_capture_and_literal_replacements_are_rejected() {
        let text = "a".repeat(8192);
        let query = compile_query(
            "(a+)",
            FindOptions {
                regex: true,
                ..Default::default()
            },
        );
        let matches = query.matches(&text, None).unwrap();
        assert!(
            query
                .replacement(&text, &matches, &"$1".repeat(2049), None)
                .is_err()
        );
        let literal = compile_query("a", FindOptions::default());
        let matches = literal.matches(&text, None).unwrap();
        assert!(
            literal
                .replacement(&text, &matches, &"x".repeat(2049), None)
                .is_err()
        );
        assert_eq!(
            literal.replacement(&text, &matches, "b", None).unwrap().1,
            "b".repeat(8192)
        );
    }

    #[test]
    fn stale_or_unsorted_ranges_cannot_replace_other_text() {
        let query = compile_query("pin", FindOptions::default());
        assert!(
            query
                .replacement("pan", std::slice::from_ref(&(0..3)), "x", None)
                .is_err()
        );
        assert!(
            query
                .replacement("pin pin", &[4..7, 0..3], "x", None)
                .is_err()
        );
        assert!(
            query
                .replacement("pin", std::slice::from_ref(&(0..4)), "x", None)
                .is_err()
        );
    }
}
