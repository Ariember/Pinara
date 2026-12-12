use std::{ops::Range, path::Path};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use pinara_core::{DirectoryFilter, PinaraError, tr};
use regex::{Regex, RegexBuilder};

use super::TextSearchOptions;
use super::replacement::{
    MAX_REPLACEMENT_BYTES, check_cancelled, expand_replacement_bounded, size_error,
};
use crate::process::CancelToken;

pub struct TextSearchPattern {
    regex: Option<Regex>,
    expand_captures: bool,
    include: GlobSet,
    exclude: GlobSet,
    filter: DirectoryFilter,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TextReplacement {
    pub range: Range<usize>,
    pub text: String,
}

impl TextSearchPattern {
    pub fn compile(query: &str, options: &TextSearchOptions) -> Result<Self, PinaraError> {
        let pattern = if options.regular_expression {
            query.to_owned()
        } else {
            regex::escape(query)
        };
        let pattern = if options.whole_word {
            format!(r"\b{{start-half}}(?:{pattern})\b{{end-half}}")
        } else {
            pattern
        };
        let regex = if query.is_empty() {
            None
        } else {
            Some(
                RegexBuilder::new(&pattern)
                    .case_insensitive(!options.case_sensitive)
                    .multi_line(true)
                    .crlf(true)
                    .build()
                    .map_err(|error| {
                        PinaraError::InvalidState(tr!(
                            "workbench.search_options.invalid_regex",
                            error = error
                        ))
                    })?,
            )
        };
        Ok(Self {
            regex,
            expand_captures: options.regular_expression,
            include: compile_globs(&options.include_globs)?,
            exclude: compile_globs(&options.exclude_globs)?,
            filter: options.filter.clone(),
        })
    }

    pub fn accepts_path(&self, relative_path: &Path) -> bool {
        let mut components = relative_path.components().peekable();
        while let Some(component) = components.next() {
            if self.filter.should_skip(
                &component.as_os_str().to_string_lossy(),
                components.peek().is_some(),
                false,
            ) {
                return false;
            }
        }
        (self.include.is_empty() || self.include.is_match(relative_path))
            && !self.exclude.is_match(relative_path)
    }

    pub fn matches<'a>(&'a self, text: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
        self.regex
            .iter()
            .flat_map(move |regex| regex.find_iter(text).map(|m| m.range()))
    }

    /// Literal searches keep `$` verbatim. Regex searches use Rust regex capture expansion.
    pub fn replacements(
        &self,
        text: &str,
        replacement: &str,
        limit: usize,
    ) -> Result<Vec<TextReplacement>, PinaraError> {
        let mut remaining = MAX_REPLACEMENT_BYTES;
        self.replacements_bounded(
            text,
            replacement,
            limit,
            &mut remaining,
            &CancelToken::new(),
        )
    }

    /// Share `remaining_bytes` across documents to bound the entire batch. A failed
    /// document leaves the caller's budget unchanged and returns no partial edits.
    pub fn replacements_bounded(
        &self,
        text: &str,
        replacement: &str,
        limit: usize,
        remaining_bytes: &mut usize,
        cancel: &CancelToken,
    ) -> Result<Vec<TextReplacement>, PinaraError> {
        check_cancelled(cancel)?;
        let mut remaining = *remaining_bytes;
        let mut edits = Vec::new();
        if let Some(regex) = &self.regex {
            for captures in regex.captures_iter(text) {
                check_cancelled(cancel)?;
                if edits.len() >= limit {
                    return Err(PinaraError::InvalidState(tr!(
                        "workbench.search_options.too_many_replacements",
                        limit = limit
                    )));
                }
                let mut expanded = String::new();
                if self.expand_captures {
                    expand_replacement_bounded(
                        &captures,
                        replacement,
                        &mut expanded,
                        remaining,
                        cancel,
                    )?;
                } else {
                    if replacement.len() > remaining {
                        return Err(size_error(*remaining_bytes));
                    }
                    expanded.push_str(replacement);
                }
                remaining -= expanded.len();
                edits.push(TextReplacement {
                    range: captures.get(0).expect("full match").range(),
                    text: expanded,
                });
            }
        }
        check_cancelled(cancel)?;
        *remaining_bytes = remaining;
        Ok(edits)
    }
}

fn compile_globs(patterns: &[String]) -> Result<GlobSet, PinaraError> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let glob = GlobBuilder::new(pattern)
            .literal_separator(true)
            .build()
            .map_err(|error| {
                PinaraError::InvalidState(tr!(
                    "workbench.search_options.invalid_glob",
                    pattern = pattern,
                    error = error
                ))
            })?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|error| PinaraError::InvalidState(error.to_string()))
}

#[cfg(test)]
mod tests;
