use gpui_kit::{App, ClipboardEntry, ClipboardItem};

use super::state::Register;

const LINEWISE: &str = "pinara.vim.linewise";
const CHARACTERWISE: &str = "pinara.vim.characterwise";

pub(super) fn write(register: &Register, cx: &App) {
    cx.write_to_clipboard(ClipboardItem::new_string_with_metadata(
        register.text.clone(),
        if register.linewise {
            LINEWISE
        } else {
            CHARACTERWISE
        }
        .into(),
    ));
}

pub(super) fn read(cx: &App) -> Option<Register> {
    let item = cx.read_from_clipboard()?;
    // File paths and images are not Vim text registers.
    let text: String = item
        .entries()
        .iter()
        .filter_map(|entry| match entry {
            ClipboardEntry::String(value) => Some(value.text.as_str()),
            _ => None,
        })
        .collect();
    if text.is_empty() {
        return None;
    }
    // A trailing separator also identifies lines copied by other applications.
    let linewise =
        text.ends_with('\n') && item.metadata().map(String::as_str) != Some(CHARACTERWISE);
    Some(Register { text, linewise })
}
