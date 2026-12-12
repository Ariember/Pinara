use super::*;

fn change(command: EditCommand, source: &str, selected: Selections) -> (String, Selections) {
    let plan = plan(command, source, &selected).unwrap();
    let after = plan
        .selections
        .unwrap_or_else(|| text::map_selections(&selected, &plan.edits));
    let mut result = source.to_string();
    if let Some((range, replacement)) = text::combine_edits(source, &plan.edits) {
        result.replace_range(range, &replacement);
    }
    for (range, _) in &after {
        assert!(
            range.start <= range.end && range.end <= result.len(),
            "{range:?} in {result:?}"
        );
        assert!(result.is_char_boundary(range.start) && result.is_char_boundary(range.end));
    }
    (result, after)
}

fn select(range: Range<usize>) -> Selections {
    vec![(range, false)]
}

#[test]
fn headings_replace_levels_inside_containers_and_paragraph_removes_only_heading() {
    let source = "> - ## 标题\r\n\t正文\r\n尾部";
    let end = source.find("尾部").unwrap();
    let (heading, selected) = change(EditCommand::MarkdownHeading3, source, select(0..end));
    assert_eq!(heading, "> - ### 标题\r\n\t### 正文\r\n尾部");
    let (paragraph, _) = change(EditCommand::MarkdownHeading3, &heading, selected);
    assert_eq!(paragraph, "> - 标题\r\n\t正文\r\n尾部");
    assert_eq!(
        change(
            EditCommand::MarkdownParagraph,
            "#name\n## title",
            select(0..14)
        )
        .0,
        "#name\ntitle"
    );
}

#[test]
fn emphasis_roundtrips_chinese_reversed_and_multiple_selections() {
    for command in [
        EditCommand::MarkdownBold,
        EditCommand::MarkdownItalic,
        EditCommand::MarkdownStrikethrough,
        EditCommand::MarkdownHighlight,
        EditCommand::MarkdownInlineCode,
    ] {
        let source = "中文 and emoji😀";
        let before = vec![(0..6, true), (11..20, false)];
        let (wrapped, selected) = change(command, source, before.clone());
        assert!(wrapped.contains("中文"));
        assert!(selected[0].1);
        let (restored, _) = change(command, &wrapped, selected);
        assert_eq!(restored, source, "{command:?}");
    }
}

#[test]
fn emphasis_handles_multiline_without_swallowing_blank_lines_or_indentation() {
    let source = "  第一行\r\n\r\n\t第二行  \r\n尾部";
    let end = source.find("尾部").unwrap();
    let (bold, selected) = change(EditCommand::MarkdownBold, source, select(0..end));
    assert_eq!(bold, "  **第一行**\r\n\r\n\t**第二行**  \r\n尾部");
    assert_eq!(change(EditCommand::MarkdownBold, &bold, selected).0, source);
}

#[test]
fn italic_uses_asterisks_inside_words_and_removes_existing_underscores() {
    assert_eq!(
        change(EditCommand::MarkdownItalic, "filename", select(4..8)).0,
        "file*name*"
    );
    assert_eq!(
        change(EditCommand::MarkdownItalic, "_中文_", select(0..8)).0,
        "中文"
    );
    assert_eq!(
        change(EditCommand::MarkdownItalic, "_中文_", select(1..7)).0,
        "中文"
    );
}

#[test]
fn italic_toggle_preserves_bold_markers() {
    for range in [0..10, 2..8] {
        let (both, selected) = change(EditCommand::MarkdownItalic, "**中文**", select(range));
        assert_eq!(both, "***中文***");
        assert_eq!(
            change(EditCommand::MarkdownItalic, &both, selected).0,
            "**中文**"
        );
    }
}

#[test]
fn empty_inline_markup_places_caret_between_delimiters_and_can_be_toggled() {
    let (bold, selected) = change(EditCommand::MarkdownBold, "ab", select(1..1));
    assert_eq!(bold, "a****b");
    assert_eq!(selected, select(3..3));
    assert_eq!(change(EditCommand::MarkdownBold, &bold, selected).0, "ab");
    let (code, selected) = change(EditCommand::MarkdownInlineCode, "", select(0..0));
    assert_eq!(code, "``");
    assert_eq!(selected, select(1..1));
    assert_eq!(
        change(EditCommand::MarkdownInlineCode, &code, selected).0,
        ""
    );
}

#[test]
fn inline_code_uses_longer_delimiters_for_literal_backticks() {
    let source = "x`y";
    let (code, selected) = change(
        EditCommand::MarkdownInlineCode,
        source,
        select(0..source.len()),
    );
    assert_eq!(code, "``x`y``");
    assert_eq!(
        change(EditCommand::MarkdownInlineCode, &code, selected).0,
        source
    );
    let source = "`中";
    let (code, selected) = change(
        EditCommand::MarkdownInlineCode,
        source,
        select(0..source.len()),
    );
    assert_eq!(code, "`` `中 ``");
    assert_eq!(
        change(EditCommand::MarkdownInlineCode, &code, selected).0,
        source
    );
}

#[test]
fn inline_code_preserves_unmatched_delimiters_and_multiple_spans() {
    for source in ["`甲``", "`甲` + `乙`", "``"] {
        let (wrapped, selected) = change(
            EditCommand::MarkdownInlineCode,
            source,
            select(0..source.len()),
        );
        assert!(wrapped.contains(source));
        assert!(wrapped.len() > source.len());
        assert_eq!(
            change(EditCommand::MarkdownInlineCode, &wrapped, selected).0,
            source
        );
    }
    assert_eq!(
        change(EditCommand::MarkdownInlineCode, "``中文``", select(2..8)).0,
        "中文"
    );
}

#[test]
fn list_conversion_preserves_nesting_quotes_and_crlf() {
    let source = "> - 苹果\r\n>   - 梨\r\n> - 香蕉\r\n尾部";
    let end = source.find("尾部").unwrap();
    let (numbered, selected) = change(EditCommand::MarkdownOrderedList, source, select(0..end));
    assert_eq!(numbered, "> 1. 苹果\r\n>   1. 梨\r\n> 2. 香蕉\r\n尾部");
    let (plain, _) = change(EditCommand::MarkdownOrderedList, &numbered, selected);
    assert_eq!(plain, "> 苹果\r\n>   梨\r\n> 香蕉\r\n尾部");
    assert_eq!(
        change(
            EditCommand::MarkdownUnorderedList,
            "1. first\n2. second",
            select(0..18)
        )
        .0,
        "- first\n- second"
    );
}

#[test]
fn numbered_sublist_restarts_under_each_parent_and_disjoint_selection() {
    let source = "- 主项\n  - 子项\n- 下一项\n  - 子项";
    assert_eq!(
        change(
            EditCommand::MarkdownOrderedList,
            source,
            select(0..source.len())
        )
        .0,
        "1. 主项\n  1. 子项\n2. 下一项\n  1. 子项"
    );
    let source = "甲\n未选择\n乙";
    let last = source.find('乙').unwrap();
    assert_eq!(
        change(
            EditCommand::MarkdownOrderedList,
            source,
            vec![(0..3, false), (last..source.len(), false)]
        )
        .0,
        "1. 甲\n未选择\n1. 乙"
    );
}

#[test]
fn task_command_creates_and_toggles_all_selected_tasks() {
    let source = "- 检查\n- 构建";
    let (tasks, selected) = change(
        EditCommand::MarkdownTaskList,
        source,
        select(0..source.len()),
    );
    assert_eq!(tasks, "- [ ] 检查\n- [ ] 构建");
    let (checked, selected) = change(EditCommand::MarkdownTaskList, &tasks, selected);
    assert_eq!(checked, "- [x] 检查\n- [x] 构建");
    assert_eq!(
        change(EditCommand::MarkdownTaskList, &checked, selected).0,
        tasks
    );
}

#[test]
fn quote_toggle_removes_one_level_and_preserves_blank_quoted_lines() {
    let source = "第一段\r\n\r\n第二段";
    let (quoted, selected) = change(EditCommand::MarkdownQuote, source, select(0..source.len()));
    assert_eq!(quoted, "> 第一段\r\n> \r\n> 第二段");
    assert_eq!(
        change(EditCommand::MarkdownQuote, &quoted, selected).0,
        source
    );
    assert_eq!(
        change(EditCommand::MarkdownQuote, "> > nested", select(0..10)).0,
        "> nested"
    );
}

#[test]
fn code_and_math_blocks_preserve_crlf_and_roundtrip_selected_lines() {
    let source = "引言\r\n代码中😀\r\nnext\r\n结尾";
    let start = source.find("代码").unwrap();
    let end = source.find("结尾").unwrap();
    for command in [
        EditCommand::MarkdownCodeBlock,
        EditCommand::MarkdownMathBlock,
    ] {
        let (wrapped, selected) = change(command, source, select(start..end));
        assert!(wrapped.contains("代码中😀\r\nnext"));
        assert!(wrapped.starts_with("引言\r\n"));
        assert!(wrapped.ends_with("\r\n结尾"));
        assert_eq!(change(command, &wrapped, selected).0, source);
    }
    let (empty, selected) = change(EditCommand::MarkdownCodeBlock, "", select(0..0));
    assert_eq!(empty, "```\n\n```");
    assert_eq!(selected, select(4..4));
}

#[test]
fn fenced_code_chooses_delimiter_that_cannot_be_closed_by_selected_text() {
    let source = "```\ninside\n```\ntail";
    let (wrapped, selected) = change(
        EditCommand::MarkdownCodeBlock,
        source,
        select(0..source.len()),
    );
    assert!(wrapped.starts_with("````\n"));
    assert!(wrapped.ends_with("\n````"));
    assert_eq!(
        change(EditCommand::MarkdownCodeBlock, &wrapped, selected).0,
        source
    );
    let fenced = "```rust\nlet x = 1;\n```";
    assert_eq!(
        change(
            EditCommand::MarkdownCodeBlock,
            fenced,
            select(0..fenced.len())
        )
        .0,
        "let x = 1;"
    );
}

#[test]
fn links_images_escape_brackets_and_place_caret_in_destination() {
    for command in [EditCommand::MarkdownLink, EditCommand::MarkdownImage] {
        let source = "板卡[一]";
        let (markup, selected) = change(command, source, select(0..source.len()));
        assert!(markup.contains("板卡\\[一\\]"));
        assert_eq!(selected, select(markup.len() - 1..markup.len() - 1));
        assert_eq!(change(command, &markup, select(0..markup.len())).0, source);
    }
}

#[test]
fn table_conversion_preserves_text_and_escapes_pipe_characters() {
    let source = "名称\t值\r\n引脚\tPA|1\r\n尾部";
    let end = source.find("尾部").unwrap();
    let (table, _) = change(EditCommand::MarkdownTable, source, select(0..end));
    assert_eq!(
        table,
        "| 名称 | 值 |\r\n| --- | --- |\r\n| 引脚 | PA\\|1 |\r\n尾部"
    );
    assert_eq!(
        change(EditCommand::MarkdownTable, "", select(0..0)).0,
        "|  |  |\n| --- | --- |\n|  |  |"
    );
}

#[test]
fn every_markdown_command_is_unbound_and_has_a_stable_catalog_id() {
    let commands: Vec<_> = EditCommand::ALL
        .iter()
        .copied()
        .filter(|command| is_command(*command))
        .collect();
    assert_eq!(commands.len(), 21);
    for command in commands {
        assert!(command.key().is_none());
        assert!(command.id().starts_with("editor.commands.markdown_"));
        assert!(command.changes_text());
        assert!(command.is_markdown());
    }
    assert!(!EditCommand::Uppercase.is_markdown());
}

#[test]
fn multiline_links_and_images_preserve_whitespace_and_line_endings() {
    let source = "  中文\r\n\r\n\t图片😀 \n尾部";
    for command in [EditCommand::MarkdownLink, EditCommand::MarkdownImage] {
        let (markup, selected) = change(command, source, select(0..source.len()));
        let marker = if command == EditCommand::MarkdownImage {
            "!"
        } else {
            ""
        };
        assert_eq!(
            markup,
            format!("  {marker}[中文]()\r\n\r\n\t{marker}[图片😀]() \n{marker}[尾部]()")
        );
        assert_eq!(change(command, &markup, selected).0, source);
    }
}

#[test]
fn unwrapping_a_link_never_discards_trailing_text_or_other_links() {
    for source in [
        "[甲](one) + [乙](two)",
        "[甲](one)尾部)",
        "[甲](unbalanced(",
    ] {
        let (markup, selected) = change(EditCommand::MarkdownLink, source, select(0..source.len()));
        assert_eq!(selected, select(markup.len() - 1..markup.len() - 1));
        assert_eq!(
            change(EditCommand::MarkdownLink, &markup, select(0..markup.len())).0,
            source
        );
    }
    let nested = "[甲](path(one))";
    assert_eq!(
        change(EditCommand::MarkdownLink, nested, select(0..nested.len())).0,
        "甲"
    );
}

#[test]
fn table_caret_stays_on_a_character_boundary_and_keeps_mixed_endings() {
    let source = "中文\t值\r\n另行\t😀\n尾部\t三";
    let (table, selected) = change(EditCommand::MarkdownTable, source, select(3..3));
    assert!(table.starts_with("| 中文 | 值 |\r\n"));
    assert_eq!(selected, select(2..2));
    let (table, _) = change(EditCommand::MarkdownTable, source, select(0..source.len()));
    assert_eq!(
        table,
        "| 中文 | 值 |\r\n| --- | --- |\r\n| 另行 | 😀 |\n| 尾部 | 三 |"
    );
    assert_eq!(
        change(EditCommand::MarkdownTable, "甲\r\n\r\n尾", select(0..7)).0,
        "| 甲 |\r\n| --- |\r\n|  |\r\n尾"
    );
}

#[test]
fn removing_a_block_maps_each_caret_to_the_remaining_content() {
    let source = "```\n中文\n```";
    let before = vec![(0..0, false), (4..4, false), (11..11, false)];
    let (plain, selected) = change(EditCommand::MarkdownCodeBlock, source, before);
    assert_eq!(plain, "中文");
    assert_eq!(selected, vec![(0..0, false), (0..0, false), (6..6, false)]);
}

#[test]
fn conflicting_inline_edits_fail_before_modifying_the_document() {
    let source = "**中文**";
    let selected = vec![(2..8, false), (8..8, false)];
    assert_eq!(
        plan(EditCommand::MarkdownBold, source, &selected).unwrap_err(),
        EditError::Overlap
    );
}

#[test]
fn all_markdown_commands_keep_carets_on_utf8_boundaries() {
    for source in [
        "",
        "中文😀",
        "# 标题\r\n\r\n尾部",
        "> - [x] 任务\n\t内容",
        "```\n中文\n```",
        "[甲](path(one))",
        "a\tb\n",
    ] {
        for command in EditCommand::ALL
            .iter()
            .copied()
            .filter(|command| command.is_markdown())
        {
            for offset in source
                .char_indices()
                .map(|(offset, _)| offset)
                .chain([source.len()])
            {
                if offset > 0
                    && source[..offset].ends_with('\r')
                    && source[offset..].starts_with('\n')
                {
                    continue;
                }
                change(command, source, select(offset..offset));
            }
            change(command, source, select(0..source.len()));
        }
    }
}
