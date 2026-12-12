//! CJK-friendly CommonMark emphasis preprocessing for `pulldown-cmark`.
//!
//! Strict CommonMark 0.31.2 flanking delimiter rules prevent `*`/`**`/`***` and `~~` from opening
//! or closing when punctuation inside the emphasis span is directly adjacent to a CJK character
//! (or when CJK full-width punctuation is adjacent to a word character), for example:
//! - `用**预畸变双线性变换（Tustin 梯形离散）**构`
//! - `用**（Tustin）预畸变**构`
//! - `用**$H(s)$**构` / ``用**`code`**构``
//!
//! Because `pulldown-cmark` 0.13.x does not ship a native CJK-friendly emphasis flag, this module
//! performs a lightweight, syntax-aware pre-pass that inserts an unused Unicode noncharacter
//! sentinel (`U+FDD0..=U+FDEF`) on the punctuation side of qualifying delimiter runs, strips the
//! sentinel from emitted parser events, and maps all event byte offsets back to the exact original
//! UTF-8 byte offsets of the source text.

use std::borrow::Cow;

use pulldown_cmark::{CodeBlockKind, CowStr, Event, Tag};

/// Result of CJK-friendly emphasis preprocessing for a Markdown body slice.
pub(crate) struct CjkEmphasisPrepared<'a> {
    text: Cow<'a, str>,
    sentinel: char,
    /// Strictly ascending byte start offsets of each inserted sentinel inside `self.text`.
    inserted_starts: Vec<usize>,
}

impl<'a> CjkEmphasisPrepared<'a> {
    /// Prepares `body` for `pulldown-cmark` parsing.
    ///
    /// Returns a zero-allocation borrowed view whenever no CJK delimiter adjustment is needed.
    pub(crate) fn prepare(body: &'a str) -> Self {
        if body.is_ascii() || !body.as_bytes().iter().any(|&b| b == b'*' || b == b'~') {
            return Self::unchanged(body);
        }

        let Some(sentinel) = pick_unused_sentinel(body) else {
            return Self::unchanged(body);
        };

        let bytes = body.as_bytes();
        let len = bytes.len();
        let mut out: Option<String> = None;
        let mut inserted_starts: Vec<usize> = Vec::new();
        let mut copy_from = 0usize;
        let mut i = 0usize;
        let mut at_line_start = true;
        let mut open_fence: Option<(u8, usize, usize)> = None;
        let mut in_display_math_block: Option<usize> = None;

        while i < len {
            if at_line_start {
                let line_end = find_line_end(bytes, i);
                let line = &body[i..line_end];
                let (bq_depth, stripped_line) = strip_blockquote_and_spaces(line);

                if let Some((fence_ch, fence_len, fence_bq_depth)) = open_fence {
                    if bq_depth < fence_bq_depth {
                        open_fence = None;
                    } else {
                        if is_closing_code_fence(stripped_line, fence_ch, fence_len) {
                            open_fence = None;
                        }
                        i = advance_past_line(bytes, line_end);
                        at_line_start = true;
                        continue;
                    }
                }

                if let Some(math_bq_depth) = in_display_math_block {
                    if bq_depth < math_bq_depth {
                        in_display_math_block = None;
                    } else {
                        if stripped_line.trim() == "$$" {
                            in_display_math_block = None;
                        }
                        i = advance_past_line(bytes, line_end);
                        at_line_start = true;
                        continue;
                    }
                }

                if let Some((fence_ch, fence_len)) = parse_opening_code_fence(stripped_line) {
                    open_fence = Some((fence_ch, fence_len, bq_depth));
                    i = advance_past_line(bytes, line_end);
                    at_line_start = true;
                    continue;
                }

                if stripped_line.trim() == "$$" {
                    in_display_math_block = Some(bq_depth);
                    i = advance_past_line(bytes, line_end);
                    at_line_start = true;
                    continue;
                }

                at_line_start = false;
            }

            match bytes[i] {
                b'\n' => {
                    i += 1;
                    at_line_start = true;
                }
                b'\\' if i + 1 < len && bytes[i + 1].is_ascii_punctuation() => {
                    i += 2;
                }
                b'`' => {
                    let ticks = count_byte_run(bytes, i, b'`');
                    if let Some(close_end) = find_inline_code_end(bytes, i + ticks, ticks) {
                        i = close_end;
                    } else {
                        i += ticks;
                    }
                }
                b'$' => {
                    let dollars = count_byte_run(bytes, i, b'$');
                    if dollars == 2 {
                        if let Some(close_end) = find_double_dollar_end(bytes, i + 2) {
                            i = close_end;
                        } else {
                            i += 2;
                        }
                    } else if dollars == 1 {
                        if let Some(close_end) = find_inline_math_end(bytes, i + 1) {
                            i = close_end;
                        } else {
                            i += 1;
                        }
                    } else {
                        i += dollars;
                    }
                }
                b'<' => {
                    if body[i..].starts_with("<!--") {
                        if let Some(rel_end) = body[i + 4..].find("-->") {
                            i = i + 4 + rel_end + 3;
                        } else {
                            i += 4;
                        }
                    } else if let Some(tag_end) = find_html_tag_or_autolink_end(bytes, i) {
                        i = tag_end;
                    } else {
                        i += 1;
                    }
                }
                b']' if i + 1 < len && bytes[i + 1] == b'(' => {
                    if let Some(dest_end) = find_link_dest_end(bytes, i + 2) {
                        i = dest_end;
                    } else {
                        i += 2;
                    }
                }
                b'*' | b'~' => {
                    let delim = bytes[i];
                    let run_len = count_byte_run(bytes, i, delim);
                    let run_end = i + run_len;

                    if delim == b'*' || (delim == b'~' && run_len == 2) {
                        let prev_char = body[..i].chars().next_back();
                        let next_char = body[run_end..].chars().next();

                        let need_close_fix = match (prev_char, next_char) {
                            (Some(p), Some(n))
                                if !p.is_whitespace()
                                    && !n.is_whitespace()
                                    && is_unicode_punct(p)
                                    && !is_unicode_punct(n) =>
                            {
                                is_cjk_punct(p) || is_cjk_char(n)
                            }
                            _ => false,
                        };

                        let need_open_fix = delim == b'*'
                            && match (prev_char, next_char) {
                                (Some(p), Some(n))
                                    if !p.is_whitespace()
                                        && !n.is_whitespace()
                                        && !is_unicode_punct(p)
                                        && is_unicode_punct(n) =>
                                {
                                    is_cjk_char(p) || is_cjk_punct(n)
                                }
                                _ => false,
                            };

                        if need_close_fix {
                            let buf = out.get_or_insert_with(|| String::with_capacity(len + 16));
                            buf.push_str(&body[copy_from..i]);
                            inserted_starts.push(buf.len());
                            buf.push(sentinel);
                            buf.push_str(&body[i..run_end]);
                            copy_from = run_end;
                        } else if need_open_fix {
                            let buf = out.get_or_insert_with(|| String::with_capacity(len + 16));
                            buf.push_str(&body[copy_from..run_end]);
                            inserted_starts.push(buf.len());
                            buf.push(sentinel);
                            copy_from = run_end;
                        }
                    }

                    i = run_end;
                }
                _ => {
                    let step = body[i..].chars().next().map(char::len_utf8).unwrap_or(1);
                    i += step;
                }
            }
        }

        match out {
            Some(mut buf) => {
                buf.push_str(&body[copy_from..]);
                Self {
                    text: Cow::Owned(buf),
                    sentinel,
                    inserted_starts,
                }
            }
            None => Self::unchanged(body),
        }
    }

    fn unchanged(body: &'a str) -> Self {
        Self {
            text: Cow::Borrowed(body),
            sentinel: '\u{FDD0}',
            inserted_starts: Vec::new(),
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }

    pub(crate) fn has_insertions(&self) -> bool {
        !self.inserted_starts.is_empty()
    }

    /// Maps a byte offset inside `self.as_str()` back to the exact byte offset in the original `body`.
    pub(crate) fn map_offset(&self, transformed_pos: usize) -> usize {
        if self.inserted_starts.is_empty() {
            return transformed_pos;
        }
        let s_len = self.sentinel.len_utf8();
        let completed = self
            .inserted_starts
            .partition_point(|&start| start + s_len <= transformed_pos);
        if let Some(&cur_start) = self.inserted_starts.get(completed)
            && transformed_pos >= cur_start
        {
            cur_start - completed * s_len
        } else {
            transformed_pos.saturating_sub(completed * s_len)
        }
    }

    /// Strips any inserted sentinel from `event`. Returns `None` if an `Event::Text` contained only
    /// inserted sentinel characters and should be skipped.
    pub(crate) fn strip_event<'e>(&self, event: Event<'e>) -> Option<Event<'e>> {
        if !self.has_insertions() {
            return Some(event);
        }
        let s = self.sentinel;
        match event {
            Event::Text(t) => {
                let cleaned = strip_cow(t, s);
                if cleaned.is_empty() {
                    None
                } else {
                    Some(Event::Text(cleaned))
                }
            }
            Event::Code(c) => Some(Event::Code(strip_cow(c, s))),
            Event::InlineMath(m) => Some(Event::InlineMath(strip_cow(m, s))),
            Event::DisplayMath(m) => Some(Event::DisplayMath(strip_cow(m, s))),
            Event::Html(h) => Some(Event::Html(strip_cow(h, s))),
            Event::InlineHtml(h) => Some(Event::InlineHtml(strip_cow(h, s))),
            Event::FootnoteReference(r) => Some(Event::FootnoteReference(strip_cow(r, s))),
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => Some(Event::Start(Tag::Link {
                link_type,
                dest_url: strip_cow(dest_url, s),
                title: strip_cow(title, s),
                id: strip_cow(id, s),
            })),
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            }) => Some(Event::Start(Tag::Image {
                link_type,
                dest_url: strip_cow(dest_url, s),
                title: strip_cow(title, s),
                id: strip_cow(id, s),
            })),
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => Some(Event::Start(
                Tag::CodeBlock(CodeBlockKind::Fenced(strip_cow(info, s))),
            )),
            other => Some(other),
        }
    }
}

fn strip_cow(cow: CowStr<'_>, sentinel: char) -> CowStr<'_> {
    if cow.contains(sentinel) {
        CowStr::from(cow.replace(sentinel, ""))
    } else {
        cow
    }
}

fn pick_unused_sentinel(body: &str) -> Option<char> {
    ('\u{FDD0}'..='\u{FDEF}').find(|&c| !body.contains(c))
}

fn count_byte_run(bytes: &[u8], start: usize, target: u8) -> usize {
    let mut n = 0usize;
    while start + n < bytes.len() && bytes[start + n] == target {
        n += 1;
    }
    n
}

fn find_line_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

fn advance_past_line(bytes: &[u8], line_end: usize) -> usize {
    if line_end < bytes.len() && bytes[line_end] == b'\n' {
        line_end + 1
    } else {
        line_end
    }
}

fn strip_blockquote_and_spaces(mut line: &str) -> (usize, &str) {
    let line_trimmed_cr = line.strip_suffix('\r').unwrap_or(line);
    line = line_trimmed_cr;
    let mut depth = 0usize;
    loop {
        let s = line.trim_start_matches([' ', '\t']);
        if let Some(after_gt) = s.strip_prefix('>') {
            depth += 1;
            line = after_gt.strip_prefix(' ').unwrap_or(after_gt);
        } else {
            return (depth, s);
        }
    }
}

fn parse_opening_code_fence(s: &str) -> Option<(u8, usize)> {
    let bytes = s.as_bytes();
    let first = *bytes.first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = count_byte_run(bytes, 0, first);
    if count < 3 {
        return None;
    }
    let info = &s[count..];
    if first == b'`' && info.contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_closing_code_fence(s: &str, fence_ch: u8, min_len: usize) -> bool {
    let bytes = s.as_bytes();
    if bytes.first().copied() != Some(fence_ch) {
        return false;
    }
    let count = count_byte_run(bytes, 0, fence_ch);
    count >= min_len && s[count..].trim().is_empty()
}

fn is_paragraph_break(bytes: &[u8], pos: usize) -> bool {
    if pos >= bytes.len() || bytes[pos] != b'\n' {
        return false;
    }
    let mut j = pos + 1;
    while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'\r') {
        j += 1;
    }
    j < bytes.len() && bytes[j] == b'\n'
}

fn find_inline_code_end(bytes: &[u8], start: usize, ticks: usize) -> Option<usize> {
    let mut j = start;
    while j < bytes.len() {
        if is_paragraph_break(bytes, j) {
            return None;
        }
        if bytes[j] == b'`' {
            let run = count_byte_run(bytes, j, b'`');
            if run == ticks {
                return Some(j + run);
            }
            j += run;
            continue;
        }
        j += 1;
    }
    None
}

fn find_double_dollar_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut j = start;
    while j < bytes.len() {
        if is_paragraph_break(bytes, j) {
            return None;
        }
        if bytes[j] == b'\\' && j + 1 < bytes.len() {
            j += 2;
            continue;
        }
        if bytes[j] == b'$' && j + 1 < bytes.len() && bytes[j + 1] == b'$' {
            return Some(j + 2);
        }
        j += 1;
    }
    None
}

fn find_inline_math_end(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() || bytes[start].is_ascii_whitespace() || bytes[start] == b'$' {
        return None;
    }
    let mut j = start;
    while j < bytes.len() {
        if is_paragraph_break(bytes, j) {
            return None;
        }
        if bytes[j] == b'\\' && j + 1 < bytes.len() {
            j += 2;
            continue;
        }
        if bytes[j] == b'$' {
            let next_is_dollar = j + 1 < bytes.len() && bytes[j + 1] == b'$';
            if next_is_dollar {
                return None;
            }
            if !bytes[j - 1].is_ascii_whitespace() {
                return Some(j + 1);
            }
        }
        j += 1;
    }
    None
}

fn find_html_tag_or_autolink_end(bytes: &[u8], start: usize) -> Option<usize> {
    if start + 1 >= bytes.len() {
        return None;
    }
    let next = bytes[start + 1];
    if !(next.is_ascii_alphabetic() || matches!(next, b'/' | b'!' | b'?')) {
        return None;
    }
    let mut j = start + 2;
    let mut quote: Option<u8> = None;
    while j < bytes.len() {
        let b = bytes[j];
        if is_paragraph_break(bytes, j) {
            return None;
        }
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'<' {
            return None;
        } else if b == b'>' {
            return Some(j + 1);
        }
        j += 1;
    }
    None
}

fn find_link_dest_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut j = start;
    let mut depth = 1usize;
    while j < bytes.len() {
        if is_paragraph_break(bytes, j) {
            return None;
        }
        match bytes[j] {
            b'\\' if j + 1 < bytes.len() => {
                j += 2;
                continue;
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(j + 1);
                }
            }
            _ => {}
        }
        j += 1;
    }
    None
}

/// Returns `true` for CJK ideographs, kana, hangul, bopomofo, and fullwidth letters/digits.
fn is_cjk_char(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        0x1100..=0x11FF       // Hangul Jamo
            | 0x2E80..=0x2FDF // CJK Radicals Supplement & Kangxi Radicals
            | 0x3005..=0x3007 // 々 〆 〇
            | 0x3031..=0x3035 // Vertical Kana Repeat Marks
            | 0x303B..=0x303C // Vertical Ideographic Iteration / Masu Mark
            | 0x3040..=0x309F // Hiragana
            | 0x30A1..=0x30FF // Katakana (0x30A0 double hyphen and 0x30FB middle dot in punct)
            | 0x3100..=0x312F // Bopomofo
            | 0x3130..=0x318F // Hangul Compatibility Jamo
            | 0x31A0..=0x31BF // Bopomofo Extended
            | 0x31F0..=0x31FF // Katakana Phonetic Extensions
            | 0x3400..=0x4DBF // CJK Unified Ideographs Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xA960..=0xA97F // Hangul Jamo Extended-A
            | 0xAC00..=0xD7FF // Hangul Syllables & Jamo Extended-B
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0xFF10..=0xFF19 // Fullwidth digits
            | 0xFF21..=0xFF3A // Fullwidth uppercase Latin
            | 0xFF41..=0xFF5A // Fullwidth lowercase Latin
            | 0xFF66..=0xFF9F // Halfwidth Katakana
            | 0x20000..=0x323AF // CJK Unified Ideographs Extensions B-I
    ) && cp != 0x30FB
}

/// Returns `true` for CJK / East Asian fullwidth & halfwidth punctuation and symbols.
fn is_cjk_punct(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        0x3001..=0x3004       // 、 。 〃 〄
            | 0x3008..=0x3030 // 〈 〉 《 》 「 」 『 』 【 】 〒 〔 〕 〖 〗 〘 〙 〚 〛 〜 etc.
            | 0x3036..=0x303A // 〶 〷 〸 〹 〺
            | 0x303D..=0x303F // 〽 〾 〿
            | 0x30A0          // ゠ Katakana-Hiragana Double Hyphen
            | 0x30FB          // ・ Katakana Middle Dot
            | 0xFE10..=0xFE1F // Vertical Forms
            | 0xFE30..=0xFE6F // CJK Compatibility Forms & Small Form Variants
            | 0xFF01..=0xFF0F // Fullwidth ！ .. ／ (includes （ ）)
            | 0xFF1A..=0xFF20 // Fullwidth ： .. ＠
            | 0xFF3B..=0xFF40 // Fullwidth ［ .. ｀
            | 0xFF5B..=0xFF65 // Fullwidth ｛ .. ･ (includes ～ ｡ ｢ ｣ ､ ･)
            | 0xFFE0..=0xFFEE // Fullwidth currency & symbols (￠ .. ￮)
    )
}

/// Returns `true` for Unicode punctuation and symbol characters treated as punctuation by
/// CommonMark (`pulldown-cmark` categories `P*` and `S*`).
fn is_unicode_punct(c: char) -> bool {
    if c.is_ascii_punctuation() {
        return true;
    }
    if is_cjk_punct(c) {
        return true;
    }
    let cp = c as u32;
    if c.is_whitespace() {
        return false;
    }
    matches!(
        cp,
        0x00A1..=0x00BF       // Latin-1 punctuation & symbols (£ § « ° ± · » ¿ etc.)
            | 0x00D7          // ×
            | 0x00F7          // ÷
            | 0x2010..=0x2027 // General Punctuation dashes, quotes, bullets (‘ ’ “ ” — … • etc.)
            | 0x2030..=0x205E // Per mille, primes, angle quotes, etc.
            | 0x20A0..=0x2BFF // Currency, Letterlike, Arrows, Math, Tech, Geometric, Dingbats
    )
}
