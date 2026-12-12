use super::{Command, EditCommand, PaneCommand};
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::{Context, Window};
use pinara_core::tr;

pub(crate) fn extend(
    mut menu: PopupMenu,
    language: &str,
    readonly: bool,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    use EditCommand as Edit;
    if language == "markdown" {
        menu = menu.submenu(
            tr!("workbench.commands.menu_md"),
            window,
            cx,
            move |mut menu, _, _| {
                for &cmd in Edit::ALL {
                    if cmd.is_markdown() {
                        menu = menu.item(Command::Edit(cmd).menu_item().disabled(readonly));
                    }
                }
                menu.separator().item(Command::ToggleMarkdown.menu_item())
            },
        );
    }
    menu.submenu(
        tr!("workbench.commands.menu_lines"),
        window,
        cx,
        move |mut menu, _, _| {
            for group in [
                &[
                    Edit::ToggleLineComment,
                    Edit::ToggleBlockComment,
                    Edit::JoinLines,
                    Edit::DeleteLine,
                ][..],
                &[
                    Edit::Uppercase,
                    Edit::Lowercase,
                    Edit::Titlecase,
                    Edit::SortLinesAscending,
                    Edit::SortLinesDescending,
                    Edit::TrimTrailingWhitespace,
                ],
                &[
                    Edit::IndentationToSpaces,
                    Edit::IndentationToTabs,
                    Edit::EncodeUnicodeEscapes,
                    Edit::DecodeUnicodeEscapes,
                    Edit::PrettyJson,
                    Edit::CompactJson,
                ],
            ] {
                for &edit in group {
                    menu = menu.item(Command::Edit(edit).menu_item().disabled(readonly));
                }
                menu = menu.separator();
            }
            menu.item(Command::ToCrLf.menu_item().disabled(readonly))
                .item(Command::ToLf.menu_item().disabled(readonly))
                .item(Command::Language.menu_item())
        },
    )
    .submenu(
        tr!("workbench.commands.menu_search"),
        window,
        cx,
        |menu, _, _| {
            menu.item(Command::SearchAll.menu_item())
                .item(Command::MatchingLines.menu_item())
                .separator()
                .item(Command::HighlightKeyword.menu_item())
                .item(Command::ClearHighlights.menu_item())
        },
    )
    .submenu(
        tr!("workbench.commands.menu_fold"),
        window,
        cx,
        |mut menu, _, _| {
            for edit in [
                Edit::Fold,
                Edit::Unfold,
                Edit::FoldRecursively,
                Edit::UnfoldRecursively,
                Edit::FoldAll,
                Edit::UnfoldAll,
            ] {
                menu = menu.item(Command::Edit(edit).menu_item());
            }
            menu
        },
    )
    .submenu(
        tr!("workbench.commands.menu_pane"),
        window,
        cx,
        |menu, _, _| {
            menu.item(Command::Pane(PaneCommand::SplitRight).menu_item())
                .item(Command::Pane(PaneCommand::SplitDown).menu_item())
                .item(Command::Pane(PaneCommand::MergeAll).menu_item())
                .separator()
                .item(Command::Symbols.menu_item())
                .item(Command::Edit(Edit::JumpToBracket).menu_item())
                .item(Command::Back.menu_item())
                .item(Command::Forward.menu_item())
                .separator()
                .item(Command::CompareClipboard.menu_item())
                .item(Command::CompareSaved.menu_item())
                .item(Command::ToggleDiffMode.menu_item())
                .item(Command::CloseComparison.menu_item())
                .separator()
                .item(Command::ToggleReadOnly.menu_item())
                .item(Command::ToggleAllReadOnly.menu_item())
        },
    )
}
