use super::{Command, display_key};
use crate::app::*;
use crate::panels::settings::ShortcutEntry;
use gpui_kit::{Global, KeyBindingContextPredicate, Keystroke};
use pinara_core::tr;
use std::collections::BTreeMap;
use std::ops::Range;

type Overrides = BTreeMap<String, String>;

struct Bindings {
    range: Range<usize>,
    requested: Overrides,
    valid: Overrides,
}
impl Global for Bindings {}

impl Command {
    fn can_record(self) -> bool {
        // Movement, clipboard and IME actions belong to GPUI's text input keymap.
        !matches!(self, Self::Edit(edit) if edit.native_action().is_some())
    }

    pub(in crate::app) fn effective_key(self, cx: &App) -> Option<&str> {
        let keys = cx.try_global::<Bindings>().map(|map| &map.valid);
        self.lookup(keys)
    }

    fn lookup(self, keys: Option<&Overrides>) -> Option<&str> {
        keys.and_then(|map| map.get(self.id()).map(String::as_str))
            .or_else(|| self.key())
            .filter(|k| !k.is_empty())
    }

    fn binding(self, key: &str, cx: &App) -> Result<KeyBinding, String> {
        let context = match self {
            _ if self.opens_settings() => "!PinaraModal || PinaraSettings",
            Self::Edit(_)
            | Self::Symbols
            | Self::PasteAsPlainText
            | Self::FormatSelection
            | Self::TriggerLspCompletion => "!PinaraModal && (PinaraEditor > Input)",
            Self::OpenFolder if key == "ctrl-shift-o" => "!PinaraModal && !PinaraEditor",
            Self::ToggleBottomPanel if key == "ctrl-shift-l" => "!PinaraModal && !PinaraEditor",
            Self::SearchFiles
            | Self::ReplaceFiles
            | Self::RecentFolders
            | Self::NextResult
            | Self::PreviousResult
            | Self::GoToLine
            | Self::FindInEditor
            | Self::ReplaceInEditor
            | Self::FormatDocument
            | Self::ZoomIn
            | Self::ZoomOut
            | Self::ZoomReset => "!PinaraModal && !TerminalSurface",
            _ if key.starts_with("ctrl-k ") => "!PinaraModal && !TerminalSurface",
            _ => "!PinaraModal",
        };
        let predicate = KeyBindingContextPredicate::parse(context).unwrap();
        KeyBinding::load(key, self.action(), Some(predicate.into()), false, None, cx)
            .map_err(|_| tr!("settings.keys.invalid").to_owned())
    }
}

const ALIASES: &[(&str, Command)] = &[
    ("f1", Command::Palette),
    ("ctrl-shift-o", Command::OpenFolder),
    ("ctrl-shift-l", Command::ToggleBottomPanel),
    ("ctrl-alt-space", Command::TriggerLspCompletion),
];

fn canonical(key: &str, cx: &App) -> Option<String> {
    let os = cx.platform_info().os;
    key.split_whitespace()
        .map(|s| {
            let stroke = Keystroke::parse_with_os(s, os).ok()?;
            Some(stroke.unparse(os))
        })
        .collect::<Option<Vec<_>>>()
        .map(|parts| parts.join(" "))
}

fn conflicts(left: &str, right: &str) -> bool {
    left == right
        || left.strip_prefix(right).is_some_and(|s| s.starts_with(' '))
        || right.strip_prefix(left).is_some_and(|s| s.starts_with(' '))
}

fn validate(command: Command, raw: &str, other: &Overrides, cx: &App) -> Result<String, String> {
    let invalid = || tr!("settings.keys.invalid").to_string();
    if !command.can_record() || raw.len() > 100 {
        return Err(invalid());
    }
    if raw.is_empty() {
        return Ok(String::new());
    }
    let key = canonical(raw, cx)
        .filter(|key| !key.is_empty())
        .ok_or_else(invalid)?;
    let os = cx.platform_info().os;
    for (index, part) in key.split_whitespace().enumerate() {
        let stroke = Keystroke::parse_with_os(part, os).map_err(|_| invalid())?;
        let function = stroke
            .key
            .strip_prefix('f')
            .and_then(|n| n.parse::<u8>().ok())
            .is_some_and(|n| (1..=24).contains(&n));
        let named = matches!(
            stroke.key.as_str(),
            "space"
                | "backspace"
                | "enter"
                | "tab"
                | "up"
                | "down"
                | "right"
                | "left"
                | "home"
                | "end"
                | "pageup"
                | "pagedown"
                | "back"
                | "forward"
                | "insert"
                | "delete"
                | "menu"
        );
        if index > 1
            || stroke.is_modifier_key()
            || (!function && !named && stroke.key.chars().count() != 1)
            || stroke.modifiers.platform
            || stroke.key.chars().any(char::is_control)
            || (index == 0 && !stroke.modifiers.control && !stroke.modifiers.alt && !function)
        {
            return Err(invalid());
        }
    }
    command.binding(&key, cx)?;
    if [
        "ctrl-space",
        "shift-space",
        "alt-f4",
        "alt-tab",
        "ctrl-alt-delete",
        "ctrl-shift-escape",
        "ctrl-insert",
        "shift-insert",
        "ctrl-left",
        "ctrl-right",
        "ctrl-backspace",
        "ctrl-delete",
        "ctrl-home",
        "ctrl-end",
    ]
    .iter()
    .any(|reserved| conflicts(&key, reserved))
    {
        return Err(tr!("settings.keys.reserved").to_owned());
    }
    for (alias, owner) in ALIASES {
        if command != *owner && conflicts(&key, alias) {
            return Err(tr!("settings.keys.conflict", name = owner.label()));
        }
    }
    for cmd in Command::all() {
        if cmd == command {
            continue;
        }
        // Keep defaults reserved so a reset cannot silently steal another shortcut.
        let default = cmd.key().and_then(|k| canonical(k, cx));
        if default.as_deref().is_some_and(|k| conflicts(&key, k))
            || other.get(cmd.id()).is_some_and(|k| conflicts(&key, k))
        {
            return Err(tr!("settings.keys.conflict", name = cmd.label()));
        }
    }
    Ok(key)
}

pub(crate) fn check_shortcut(id: &str, raw: &str, cx: &App) -> Result<String, String> {
    let cmd = Command::all()
        .into_iter()
        .find(|c| c.id() == id)
        .ok_or_else(|| tr!("settings.keys.invalid").to_owned())?;
    let empty = Overrides::new();
    let keys = cx
        .try_global::<Bindings>()
        .map(|map| &map.valid)
        .unwrap_or(&empty);
    validate(cmd, raw, keys, cx)
}

pub(in crate::app) fn install(requested: &Overrides, cx: &mut App) {
    if cx
        .try_global::<Bindings>()
        .is_some_and(|map| map.requested == *requested)
    {
        return;
    }
    let mut valid = Overrides::new();
    let mut bindings = Vec::new();
    for cmd in Command::all() {
        if let Some(raw) = requested.get(cmd.id())
            && let Ok(key) = validate(cmd, raw, &valid, cx)
        {
            valid.insert(cmd.id().into(), key);
        }
        if let Some(key) = cmd.lookup(Some(&valid)) {
            bindings.push(
                cmd.binding(key, cx)
                    .unwrap_or_else(|e| panic!("invalid shortcut {key}: {e}")),
            );
        }
    }
    for &(key, cmd) in ALIASES {
        if !valid.contains_key(cmd.id()) {
            bindings.push(cmd.binding(key, cx).unwrap());
        }
    }
    // GPUI only exposes clear + add. Replace our original slice and retain controls
    // registered both before and after the workbench.
    let mut all: Vec<_> = cx.key_bindings().borrow().bindings().cloned().collect();
    let start = if let Some(old) = cx.try_global::<Bindings>() {
        let start = old.range.start;
        all.drain(old.range.clone());
        start
    } else {
        all.len()
    };
    let range = start..start + bindings.len();
    all.splice(start..start, bindings);
    cx.clear_key_bindings();
    cx.bind_keys(all);
    cx.set_global(Bindings {
        range,
        requested: requested.clone(),
        valid,
    });
}

pub(crate) fn invalid_shortcuts(cx: &App) -> bool {
    cx.try_global::<Bindings>()
        .is_some_and(|map| map.valid.len() != map.requested.len())
}

pub(crate) fn shortcuts(cx: Option<&App>) -> Vec<ShortcutEntry> {
    let keys = cx
        .and_then(|cx| cx.try_global::<Bindings>())
        .map(|map| &map.valid);
    let mut commands = Command::all();
    commands.sort_by_key(|command| command.group());
    commands
        .into_iter()
        .map(|command| {
            let custom = keys.is_some_and(|k| k.contains_key(command.id()));
            let mut label = command.lookup(keys).map(display_key).unwrap_or_default();
            if !custom {
                match command {
                    Command::TriggerLspCompletion => label.push_str(" / Ctrl+Alt+Space"),
                    Command::Palette => label.push_str(" / F1"),
                    _ => {}
                }
            }
            ShortcutEntry {
                group: command.group().label(),
                label: command.label(),
                keys: label,
                id: command.can_record().then(|| command.id()),
            }
        })
        .collect()
}
