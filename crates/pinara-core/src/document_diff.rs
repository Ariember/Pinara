use crate::document::normalize_to_lf;

/// Bounded line-level comparison summary between a disk version and an editor buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextDiffSummary {
    pub disk_lines: usize,
    pub buffer_lines: usize,
    /// 1-based first line where disk and buffer diverge, if any.
    pub first_diff_line: Option<usize>,
    pub differing_line_slots: usize,
    pub preview_lines: Vec<String>,
    pub truncated: bool,
}

impl TextDiffSummary {
    pub fn is_identical(&self) -> bool {
        self.first_diff_line.is_none()
    }

    pub fn headline(&self) -> String {
        match self.first_diff_line {
            None => crate::tr!("core.misc.diff_identical", lines = self.buffer_lines),
            Some(first) => crate::tr!(
                "core.misc.diff_diverged",
                disk_lines = self.disk_lines,
                buffer_lines = self.buffer_lines,
                first_line = first,
                diff_slots = self.differing_line_slots
            ),
        }
    }
}

/// Produces a bounded, human-readable line diff summary between `disk_text` and `buffer_text`.
pub fn summarize_text_diff(
    disk_text: &str,
    buffer_text: &str,
    max_preview_lines: usize,
) -> TextDiffSummary {
    let disk_lf = normalize_to_lf(disk_text);
    let buf_lf = normalize_to_lf(buffer_text);
    let disk_lines: Vec<&str> = disk_lf.lines().collect();
    let buf_lines: Vec<&str> = buf_lf.lines().collect();

    let max_len = disk_lines.len().max(buf_lines.len());
    let mut first_diff_line = None;
    let mut differing_line_slots = 0usize;
    let mut preview_lines = Vec::new();
    let mut truncated = false;

    for idx in 0..max_len {
        let d = disk_lines.get(idx).copied();
        let b = buf_lines.get(idx).copied();
        if d != b {
            let line_no = idx + 1;
            if first_diff_line.is_none() {
                first_diff_line = Some(line_no);
            }
            differing_line_slots += 1;

            let needed = usize::from(d.is_some()) + usize::from(b.is_some());
            if preview_lines.len() + needed <= max_preview_lines {
                if let Some(dl) = d {
                    preview_lines.push(crate::tr!(
                        "core.misc.diff_preview_disk",
                        line = line_no,
                        text = truncate_line(dl, 120)
                    ));
                }
                if let Some(bl) = b {
                    preview_lines.push(crate::tr!(
                        "core.misc.diff_preview_current",
                        line = line_no,
                        text = truncate_line(bl, 120)
                    ));
                }
            } else {
                truncated = true;
            }
        }
    }

    // Handle trailing newline difference when all line contents matched
    if first_diff_line.is_none() && disk_lf != buf_lf {
        first_diff_line = Some(max_len.max(1));
        differing_line_slots = 1;
        if max_preview_lines > 0 {
            preview_lines.push(crate::tr!("core.misc.diff_preview_trailing_newline").to_string());
        }
    }

    TextDiffSummary {
        disk_lines: disk_lines.len(),
        buffer_lines: buf_lines.len(),
        first_diff_line,
        differing_line_slots,
        preview_lines,
        truncated,
    }
}

fn truncate_line(line: &str, max_chars: usize) -> String {
    let mut chars = line.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_diff_summary_reports_first_line_and_respects_preview_cap() {
        let identical = summarize_text_diff("a\r\nb\r\n", "a\nb\n", 10);
        assert!(identical.is_identical());
        assert!(identical.preview_lines.is_empty());

        let disk = "line1\nline2\nline3\nline4\n";
        let buf = "line1\nline2_mod\nline3\nline4_mod\nline5_new\n";
        let diff = summarize_text_diff(disk, buf, 3);
        assert!(!diff.is_identical());
        assert_eq!(diff.disk_lines, 4);
        assert_eq!(diff.buffer_lines, 5);
        assert_eq!(diff.first_diff_line, Some(2));
        assert_eq!(diff.differing_line_slots, 3);
        assert!(diff.truncated);
        assert!(diff.preview_lines.len() <= 3);
        assert!(diff.preview_lines[0].contains("L2 [磁盘]"));
        assert!(diff.preview_lines[1].contains("L2 [当前]"));
    }
}
