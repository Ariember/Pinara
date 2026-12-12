//! A presentation-only subset of raw HTML. Only closed, attribute-free markup
//! can produce native text runs. Everything else keeps its source representation.

use crate::parser::Inline;
use std::borrow::Cow;

fn tag_name(tag: &str) -> Option<&str> {
    Some(tag.strip_prefix('<')?.strip_suffix('>')?.trim_end())
}

pub(crate) fn is_break(tag: &str) -> bool {
    tag_name(tag).is_some_and(|name| {
        name.strip_suffix('/')
            .unwrap_or(name)
            .trim_end()
            .eq_ignore_ascii_case("br")
    })
}

pub(crate) fn styled_text(open: &str, text: &str, close: &str) -> Option<Inline> {
    let name = tag_name(open)?;
    if !tag_name(close)?
        .strip_prefix('/')?
        .eq_ignore_ascii_case(name)
    {
        return None;
    }
    let children = || vec![Inline::Text(text.to_owned())];
    Some(match name.to_ascii_lowercase().as_str() {
        "b" | "strong" => Inline::Strong(children()),
        "i" | "em" => Inline::Emphasis(children()),
        "mark" => Inline::Highlight(children()),
        "sub" => Inline::Subscript(children()),
        "sup" => Inline::Superscript(children()),
        "kbd" | "code" => Inline::InlineCode(text.to_owned()),
        _ => return None,
    })
}

// Inline Markdown events arrive decoded. In raw blocks decode text only, after tokenization.
fn block_text(text: &str) -> Cow<'_, str> {
    if text.contains('&') {
        Cow::Owned(
            text.replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&apos;", "'")
                .replace("&amp;", "&"),
        )
    } else {
        Cow::Borrowed(text)
    }
}

pub(crate) fn paragraph(raw: &str) -> Option<Vec<Inline>> {
    let raw = raw.trim();
    let (open, rest) = raw.split_once('>')?;
    let (mut body, close) = rest.rsplit_once('<')?;
    if !open.eq_ignore_ascii_case("<p") || !close.eq_ignore_ascii_case("/p>") {
        return None;
    }
    let mut inlines = Vec::new();
    while !body.is_empty() {
        let (text, tags) = body.split_at(body.find('<').unwrap_or(body.len()));
        if !text.is_empty() {
            inlines.push(Inline::Text(block_text(text).into_owned()));
        }
        if tags.is_empty() {
            break;
        }
        let (open, rest) = tags.split_at(tags.find('>')? + 1);
        if is_break(open) {
            inlines.push(Inline::HardBreak);
            body = rest;
        } else {
            let (text, rest) = rest.split_at(rest.find('<')?);
            let (close, rest) = rest.split_at(rest.find('>')? + 1);
            inlines.push(styled_text(open, &block_text(text), close)?);
            body = rest;
        }
    }
    Some(inlines)
}
