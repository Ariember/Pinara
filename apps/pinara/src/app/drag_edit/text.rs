use std::ops::Range;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Replacement {
    pub range: Range<usize>,
    pub text: String,
    pub selection: Range<usize>,
}

// Keep buffer bytes, including mixed line endings. This is an internal move/copy.
pub(super) fn replacement(
    text: &str,
    source: Range<usize>,
    target: usize,
    copy: bool,
) -> Option<Replacement> {
    let boundary = |offset| {
        text.is_char_boundary(offset)
            && !(offset > 0
                && text.as_bytes().get(offset - 1) == Some(&b'\r')
                && text.as_bytes().get(offset) == Some(&b'\n'))
    };
    if source.is_empty()
        || !boundary(source.start)
        || !boundary(source.end)
        || !boundary(target)
        || (source.start..=source.end).contains(&target)
    {
        return None;
    }
    let selected = text.get(source.clone())?;
    if copy {
        return Some(Replacement {
            range: target..target,
            text: selected.into(),
            selection: target..target + selected.len(),
        });
    }
    if target < source.start {
        Some(Replacement {
            range: target..source.end,
            text: format!("{selected}{}", &text[target..source.start]),
            selection: target..target + selected.len(),
        })
    } else {
        Some(Replacement {
            range: source.start..target,
            text: format!("{}{selected}", &text[source.end..target]),
            selection: target - selected.len()..target,
        })
    }
}

#[cfg(test)]
#[path = "tests/text.rs"]
mod tests;
