use std::sync::LazyLock;

use pinara_core::{PinaraError, tr};
use regex::{Captures, Regex};

use crate::process::CancelToken;

/// Aggregate UTF-8 expansion limit used by replacement previews.
pub const MAX_REPLACEMENT_BYTES: usize = 16 * 1024 * 1024;

pub(super) fn check_cancelled(cancel: &CancelToken) -> Result<(), PinaraError> {
    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            tr!("engine.io.search_cancelled").into(),
        ));
    }
    Ok(())
}

pub(super) fn size_error(limit: usize) -> PinaraError {
    PinaraError::InvalidState(tr!(
        "workbench.search_options.replacement_too_large",
        limit = limit
    ))
}

/// Append regex capture expansion, limiting the total UTF-8 byte length of `output`.
/// On cancellation or overflow, `output` remains unchanged. Literal searches should
/// append their replacement verbatim after checking the same byte budget.
pub fn expand_replacement_bounded(
    captures: &Captures<'_>,
    replacement: &str,
    output: &mut String,
    max_bytes: usize,
    cancel: &CancelToken,
) -> Result<(), PinaraError> {
    // Tokenization follows regex's documented replacement grammar. Resolving each
    // reference separately lets us check its size before copying captured text.
    static REFERENCES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\$\$|\$\{[^}]*\}|\$[0-9A-Za-z_]+").expect("replacement token regex")
    });
    check_cancelled(cancel)?;
    let available = max_bytes
        .checked_sub(output.len())
        .ok_or_else(|| size_error(max_bytes))?;
    let mut expanded = String::new();
    let mut append = |part: &str| -> Result<(), PinaraError> {
        check_cancelled(cancel)?;
        if part.len() > available - expanded.len() {
            return Err(size_error(max_bytes));
        }
        expanded.push_str(part);
        Ok(())
    };
    let mut cursor = 0;
    for token in REFERENCES.find_iter(replacement) {
        append(&replacement[cursor..token.start()])?;
        let token_text = token.as_str();
        if token_text == "$$" {
            append("$")?;
        } else {
            let name = token_text
                .strip_prefix("${")
                .map(|braced| &braced[..braced.len() - 1])
                .unwrap_or(&token_text[1..]);
            let capture = match name.parse::<usize>() {
                Ok(index) => captures.get(index),
                Err(_) => captures.name(name),
            };
            if let Some(capture) = capture {
                append(capture.as_str())?;
            }
        }
        cursor = token.end();
    }
    append(&replacement[cursor..])?;
    check_cancelled(cancel)?;
    output.push_str(&expanded);
    Ok(())
}

#[cfg(test)]
mod tests;
