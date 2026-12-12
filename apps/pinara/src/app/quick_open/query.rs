#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Mode {
    #[default]
    Files,
    Tabs,
    Symbols,
    Commands,
    Languages,
    Line,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Location {
    pub line: u32,
    pub column: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Query {
    pub mode: Mode,
    pub text: String,
    pub location: Option<Location>,
    pub invalid_location: bool,
}

impl Query {
    pub fn parse(raw: &str) -> Self {
        let raw = raw.trim();
        let (mode, text) = match raw.chars().next() {
            Some('>') => (Mode::Commands, raw[1..].trim()),
            Some('@') => (Mode::Symbols, raw[1..].trim()),
            Some('#') => (Mode::Tabs, raw[1..].trim()),
            Some('%') => (Mode::Languages, raw[1..].trim()),
            Some(':') => (Mode::Line, raw),
            _ => (Mode::Files, raw),
        };
        if matches!(mode, Mode::Commands | Mode::Symbols | Mode::Languages) {
            return Self {
                mode,
                text: text.to_string(),
                ..Self::default()
            };
        }
        let (text, location, invalid_location) = split_location(text);
        Self {
            mode,
            text: text.to_string(),
            location,
            invalid_location: invalid_location || (mode == Mode::Line && location.is_none()),
        }
    }
}

fn split_location(text: &str) -> (&str, Option<Location>, bool) {
    let Some((head, tail)) = text.rsplit_once(':') else {
        return (text, None, false);
    };
    // A drive letter belongs to the path, including a drive-relative Windows path.
    if head.len() == 1 && head.as_bytes()[0].is_ascii_alphabetic() {
        return (text, None, false);
    }
    let number = |s: &str| s.trim().parse::<u32>().ok().filter(|value| *value > 0);
    if let Some((path, line)) = head.rsplit_once(':')
        && !(path.len() == 1 && path.as_bytes()[0].is_ascii_alphabetic())
    {
        if path.char_indices().any(|(index, ch)| {
            ch == ':' && !(index == 1 && path.as_bytes()[0].is_ascii_alphabetic())
        }) {
            return (path, None, true);
        }
        return match (number(line), number(tail)) {
            (Some(line), Some(column)) => (
                path,
                Some(Location {
                    line,
                    column: Some(column),
                }),
                false,
            ),
            _ => (path, None, true),
        };
    }
    match number(tail) {
        Some(line) => (head, Some(Location { line, column: None }), false),
        None => (head, None, true),
    }
}

fn folded(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|ch| if ch == '\\' { '/' } else { ch })
        .collect()
}

/// Scores ordered Unicode subsequences, favoring exact names and contiguous words.
pub(super) fn fuzzy_score(query: &str, name: &str, path: &str) -> Option<i64> {
    if query.trim().is_empty() {
        return Some(0);
    }
    let query = folded(query);
    let name = folded(name);
    let path = folded(path);
    let mut score = 0;
    for term in query.split_whitespace() {
        let name_score = score_term(term, &name).map(|value| value + 1_000);
        let path_score = score_term(term, &path);
        score += name_score.into_iter().chain(path_score).max()?;
    }
    Some(score)
}

fn score_term(term: &str, candidate: &str) -> Option<i64> {
    if candidate == term {
        return Some(10_000);
    }
    if candidate.starts_with(term) {
        return Some(5_000 - candidate.chars().count() as i64);
    }
    if let Some(offset) = candidate.find(term) {
        return Some(3_000 - candidate[..offset].chars().count() as i64);
    }
    let mut wanted = term.chars();
    let mut next = wanted.next()?;
    let mut score = 0;
    let mut previous_match = None;
    let mut previous = None;
    for (index, ch) in candidate.chars().enumerate() {
        if ch == next {
            score += 20;
            if previous_match == index.checked_sub(1) {
                score += 18;
            }
            if previous.is_none_or(|ch: char| !ch.is_alphanumeric()) {
                score += 12;
            }
            score -= previous_match.map_or(index, |last| index - last - 1) as i64;
            previous_match = Some(index);
            if let Some(value) = wanted.next() {
                next = value;
            } else {
                return Some(score);
            }
        }
        previous = Some(ch);
    }
    None
}
