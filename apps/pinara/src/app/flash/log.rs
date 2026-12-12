use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{AnyElement, Context, IntoElement, ParentElement as _, Styled as _, div, px};
use pinara_core::{DEFAULT_FLASH_LOG_TAIL_LINES, tr};

use super::PinaraWorkbench;
use crate::panels::build_output::render_terminal_log_row;
use crate::panels::log_highlight::{LogPalette, LogSeverity};

/// Mark individual tool messages only. The overall result comes from FlashRecord.
fn parse_line(line: &str) -> (Option<&'static str>, LogSeverity, &str) {
    use LogSeverity::*;
    let text = line.trim();
    if let Some(step) = text.strip_prefix("** ").and_then(|s| s.strip_suffix(" **")) {
        let (label, severity) = match step {
            "Programming Started" => (tr!("devices.flash.log_write"), Normal),
            "Programming Finished" => (tr!("devices.flash.log_write"), Success),
            "Programming Failed" => (tr!("devices.flash.log_write"), Error),
            "Verify Started" => (tr!("devices.flash.log_verify"), Normal),
            "Verified OK" => (tr!("devices.flash.log_verify"), Success),
            "Verify Failed" => (tr!("devices.flash.log_verify"), Error),
            "Resetting Target" => (tr!("devices.flash.log_reset"), Normal),
            "Reset Failed" => (tr!("devices.flash.log_reset"), Error),
            _ => return (None, Normal, line),
        };
        return (Some(label), severity, step);
    }
    if let Some((prefix, body)) = text.split_once(':') {
        let (label, severity) = match prefix.trim_end() {
            "Info" | "INFO" => ("Info", Normal),
            "Debug" | "DEBUG" => ("Debug", Normal),
            "Warn" | "Warning" | "WARNING" => ("Warn", Warning),
            "Error" | "ERROR" => ("Error", Error),
            "Fatal" | "FATAL" => ("Fatal", Error),
            _ => return (None, Normal, line),
        };
        return (Some(label), severity, body.trim_start());
    }
    (None, Normal, line)
}

// Keep older live output readable without creating thousands of row elements per frame.
fn split_log(text: &str) -> (&str, &str) {
    let text = text.trim_end_matches(['\n', '\r']);
    match text
        .rmatch_indices('\n')
        .nth(DEFAULT_FLASH_LOG_TAIL_LINES - 1)
    {
        Some((index, _)) => (text[..index].trim_end_matches('\r'), &text[index + 1..]),
        None => ("", text),
    }
}

#[inline(never)]
pub(super) fn render_log(text: &str, truncated: bool, cx: &Context<PinaraWorkbench>) -> AnyElement {
    if text.is_empty() {
        return div().into_any_element();
    }
    let palette = LogPalette::from_theme(cx.theme());
    let mono = &cx.theme().mono_font_family;
    let (older, recent) = split_log(text);
    v_flex()
        .w_full()
        .flex_shrink_0()
        .bg(palette.surface_bg)
        .rounded_md()
        .p_1()
        .text_size(px(11.5))
        .line_height(px(18.))
        .when(truncated, |log| {
            log.child(div().text_color(palette.muted).child(tr!(
                "devices.flash.log_tail_only",
                count = text.lines().count()
            )))
        })
        .when(!older.is_empty(), |log| {
            log.child(div().font_family(mono.clone()).child(older.to_owned()))
        })
        .children(
            recent
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| {
                    let (tag, severity, body) = parse_line(line);
                    let is_step = line.trim_start().starts_with("** ") && tag.is_some();
                    let color = match severity {
                        LogSeverity::Success => palette.success,
                        LogSeverity::Warning => palette.warning,
                        LogSeverity::Error => palette.danger,
                        LogSeverity::Normal if is_step => palette.blue,
                        LogSeverity::Normal => palette.slate,
                    };
                    render_terminal_log_row(
                        tag.map(Into::into),
                        color,
                        severity,
                        is_step,
                        if severity == LogSeverity::Normal && !is_step {
                            palette.fg
                        } else {
                            color
                        },
                        div().child(body.to_owned()).into_any_element(),
                        mono,
                        palette,
                    )
                }),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_openocd_steps_from_warnings_and_later_failures() {
        let (tag, severity, body) =
            parse_line("Warn : Adding extra erase range, 0x08000140 .. 0x080003ff");
        assert_eq!(tag, Some("Warn"));
        assert_eq!(severity, LogSeverity::Warning);
        assert_eq!(body, "Adding extra erase range, 0x08000140 .. 0x080003ff");

        let (write, _, _) = parse_line("** Programming Started **");
        let (verify, severity, body) = parse_line("** Verified OK **");
        assert_ne!(write, verify);
        assert_eq!(severity, LogSeverity::Success);
        assert_eq!(body, "Verified OK");
        assert_eq!(
            parse_line("Error: Unable to reset target").1,
            LogSeverity::Error
        );
        let (reset, severity, _) = parse_line("** Reset Failed **");
        assert_ne!(reset, verify);
        assert_eq!(severity, LogSeverity::Error);
    }

    #[test]
    fn keeps_unknown_messages_and_register_dumps_intact() {
        for raw in [
            "  xPSR: 0x01000000 pc: 0x08000048",
            "** Not Verified **",
            "校验: failed",
        ] {
            assert_eq!(parse_line(raw), (None, LogSeverity::Normal, raw));
        }
    }

    #[test]
    fn keeps_older_output_when_live_log_exceeds_the_record_limit() {
        let tail = "设备信息\r\n".repeat(DEFAULT_FLASH_LOG_TAIL_LINES);
        let text = format!("first\r\n{tail}");
        let (older, recent) = split_log(&text);
        assert_eq!(older, "first");
        assert_eq!(recent.lines().count(), DEFAULT_FLASH_LOG_TAIL_LINES);
        assert_eq!(split_log(recent), ("", recent));
    }
}
