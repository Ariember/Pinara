use pinara_core::{
    ShellChoice, TerminalKey, TerminalKeyMods, TerminalModes, TerminalScreen, TerminalSize,
    build_windows_shells, command_words, encode_terminal_key, encode_terminal_paste,
    ordered_shell_menu_choices, program_display_name, quote_shell_word, resolve_default_shell,
    shell_commands_equal,
};

#[test]
fn interrupt_clears_only_the_unwritten_tail_of_a_progress_line() {
    for prompt_already_visible in [false, true] {
        let mut screen = TerminalScreen::new(TerminalSize::new(80, 8), 16);
        screen.process_bytes(b"Compiling\r\n[==========================>] 644/661\r");
        let prompt = "PS E:\\工程> ";
        if prompt_already_visible {
            screen.process_bytes(prompt.as_bytes());
        }
        screen.note_input(true);
        assert!(screen.line(1).unwrap().plain_text().ends_with("644/661"));
        if !prompt_already_visible {
            screen.process_bytes(prompt.as_bytes());
        }
        for byte in b"\x1b[?25l\x1b[91m^C\x1b[m\r\n\x1b[?25h" {
            screen.process_bytes(&[*byte]);
        }
        screen.process_bytes(prompt.as_bytes());
        assert_eq!(screen.line(0).unwrap().plain_text(), "Compiling");
        assert_eq!(screen.line(1).unwrap().plain_text(), format!("{prompt}^C"));
        assert_eq!(screen.line(2).unwrap().plain_text(), prompt.trim_end());
        assert_eq!(screen.cursor().row, 2);
    }
}

#[test]
fn ordinary_overwrites_and_full_screen_output_keep_vt_semantics() {
    for (before, interrupt, after, expected) in [
        ("abcdef\r", false, "XY", "XYcdef"),
        ("abcdef\r", true, "\nXY", "abcdef"),
        ("abcdef\r", true, "\x1b[2CXY", "abXYef"),
        ("\x1b[?1049habcdef\r", true, "XY", "XYcdef"),
    ] {
        let mut screen = TerminalScreen::new(TerminalSize::new(80, 8), 16);
        screen.process_bytes(before.as_bytes());
        screen.note_input(interrupt);
        screen.process_bytes(after.as_bytes());
        assert_eq!(screen.line(0).unwrap().plain_text(), expected);
    }
}

#[test]
fn launch_command_arguments_preserve_configuration_semantics() {
    let cases: &[(&str, &[&str])] = &[
        ("", &[]),
        (" \t\r\n\u{2003}", &[]),
        ("pwsh.exe", &["pwsh.exe"]),
        (
            "pwsh.exe  -NoLogo\t-NoProfile",
            &["pwsh.exe", "-NoLogo", "-NoProfile"],
        ),
        (r#""""#, &[""]),
        (r#"cmd "" tail """#, &["cmd", "", "tail", ""]),
        (
            r#""C:\Program Files\工具\shell.exe" "中文 参数""#,
            &[r"C:\Program Files\工具\shell.exe", "中文 参数"],
        ),
        (
            r"C:\工具\shell.exe C:\work\",
            &[r"C:\工具\shell.exe", r"C:\work\"],
        ),
        ("run\u{2003}éclair\t中文", &["run", "éclair", "中文"]),
        (r#"run pre"two words"post"#, &["run", "pretwo wordspost"]),
        (r#"run "unfinished value"#, &["run", "unfinished value"]),
        (r#"run ""#, &["run", ""]),
        ("run 'two words'", &["run", "'two", "words'"]),
        (r#"run "a\"b""#, &["run", r"a\b"]),
        (
            r"run %TEMP% $HOME && echo",
            &["run", "%TEMP%", "$HOME", "&&", "echo"],
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(command_words(input), *expected, "input {input:?}");
    }
}

#[test]
fn nonempty_paths_without_quotes_round_trip_through_launch_quoting() {
    for path in [
        "pwsh.exe",
        r"C:\Program Files\Git\bin\bash.exe",
        r"C:\中文 路径\",
        "éclair\t工具",
    ] {
        assert_eq!(command_words(&quote_shell_word(path)), [path]);
    }
}

#[test]
fn shell_catalog_keeps_order_and_launch_arguments() {
    let msys = ShellChoice::new("MSYS2", "env.exe MSYSTEM=UCRT64 /usr/bin/bash --login -i");
    let shells = build_windows_shells(
        true,
        true,
        true,
        Some(r" C:\Program Files\Git\bin\bash.exe "),
        vec![msys.clone()],
        &[" Ubuntu Test ".into(), " ".into(), "Debian".into()],
    );
    assert_eq!(shells.len(), 7);
    assert_eq!(shells[0].command, "pwsh.exe");
    assert_eq!(shells[1].command, "powershell.exe");
    assert_eq!(shells[2].command, "cmd.exe");
    assert_eq!(
        command_words(&shells[3].command),
        [r"C:\Program Files\Git\bin\bash.exe", "--login", "-i"]
    );
    assert_eq!(shells[4], msys);
    assert_eq!(shells[5].name, "Ubuntu Test (WSL)");
    assert_eq!(
        command_words(&shells[5].command),
        ["wsl.exe", "-d", "Ubuntu Test"]
    );
    assert_eq!(
        command_words(&shells[6].command),
        ["wsl.exe", "-d", "Debian"]
    );
    assert!(build_windows_shells(false, false, false, Some(" \t"), vec![], &[]).is_empty());
}

#[test]
fn defaults_and_menu_preserve_custom_commands() {
    let cmd = ShellChoice::new("Command Prompt", "cmd.exe");
    let pwsh = ShellChoice::new("PowerShell 7", "pwsh.exe");
    let detected = [cmd.clone(), pwsh.clone()];
    assert_eq!(resolve_default_shell(None, &detected), pwsh);
    assert_eq!(resolve_default_shell(Some(" \t"), &detected), pwsh);
    assert_eq!(resolve_default_shell(Some(" CMD.EXE "), &detected), cmd);
    assert_eq!(resolve_default_shell(None, &[]).command, "powershell.exe");
    assert_eq!(resolve_default_shell(None, std::slice::from_ref(&cmd)), cmd);
    let custom = r#""C:\工具 路径\custom.exe" --login"#;
    let menu = ordered_shell_menu_choices(Some(custom), &detected);
    assert_eq!(menu[0].command, custom);
    assert_eq!(menu[0].name, "custom");
    assert_eq!(&menu[1..], &detected);
    assert_eq!(
        ordered_shell_menu_choices(Some("CMD.EXE"), &detected),
        [cmd, pwsh]
    );
    assert!(shell_commands_equal(" PWSH.EXE ", "pwsh.exe"));
    assert!(!shell_commands_equal("pwsh.exe -NoLogo", "pwsh.exe"));
    assert_eq!(
        program_display_name(r#""C:\工具\pwsh.EXE" -NoLogo"#),
        "PowerShell 7"
    );
}

#[test]
fn cursor_keys_respect_application_mode_and_modifiers() {
    let normal = TerminalModes::default();
    let app = TerminalModes {
        app_cursor_keys: true,
        ..normal
    };
    let plain = TerminalKeyMods::default();
    for (key, normal_bytes, app_bytes) in [
        (TerminalKey::Up, b"\x1b[A", b"\x1bOA"),
        (TerminalKey::Down, b"\x1b[B", b"\x1bOB"),
        (TerminalKey::Right, b"\x1b[C", b"\x1bOC"),
        (TerminalKey::Left, b"\x1b[D", b"\x1bOD"),
        (TerminalKey::Home, b"\x1b[H", b"\x1bOH"),
        (TerminalKey::End, b"\x1b[F", b"\x1bOF"),
    ] {
        assert_eq!(encode_terminal_key(key, plain, normal), normal_bytes);
        assert_eq!(encode_terminal_key(key, plain, app), app_bytes);
    }
    for (mods, expected) in [
        (
            TerminalKeyMods {
                shift: true,
                ..plain
            },
            "\x1b[1;2A",
        ),
        (TerminalKeyMods { alt: true, ..plain }, "\x1b[1;3A"),
        (
            TerminalKeyMods {
                ctrl: true,
                ..plain
            },
            "\x1b[1;5A",
        ),
        (
            TerminalKeyMods {
                shift: true,
                alt: true,
                ctrl: true,
            },
            "\x1b[1;8A",
        ),
    ] {
        assert_eq!(
            encode_terminal_key(TerminalKey::Up, mods, normal),
            expected.as_bytes()
        );
        assert_eq!(
            encode_terminal_key(TerminalKey::Up, mods, app),
            expected.as_bytes()
        );
    }
}

#[test]
fn text_control_and_function_keys_preserve_pty_bytes() {
    let plain = TerminalKeyMods::default();
    let modes = TerminalModes::default();
    let ctrl = TerminalKeyMods {
        ctrl: true,
        ..plain
    };
    let cases: &[(TerminalKey<'_>, TerminalKeyMods, &[u8])] = &[
        (TerminalKey::Text("中文é"), plain, "中文é".as_bytes()),
        (TerminalKey::Char('中'), plain, "中".as_bytes()),
        (TerminalKey::Char('c'), ctrl, b"\x03"),
        (TerminalKey::Char('C'), ctrl, b"\x03"),
        (TerminalKey::Char(' '), ctrl, b"\0"),
        (TerminalKey::Char('中'), ctrl, b""),
        (
            TerminalKey::Char('x'),
            TerminalKeyMods { alt: true, ..plain },
            b"\x1bx",
        ),
        (TerminalKey::Enter, plain, b"\r"),
        (TerminalKey::Tab, plain, b"\t"),
        (
            TerminalKey::Tab,
            TerminalKeyMods {
                shift: true,
                ..plain
            },
            b"\x1b[Z",
        ),
        (TerminalKey::Backspace, plain, b"\x7f"),
        (TerminalKey::Backspace, ctrl, b"\x08"),
        (TerminalKey::Escape, plain, b"\x1b"),
        (TerminalKey::Insert, plain, b"\x1b[2~"),
        (TerminalKey::Delete, plain, b"\x1b[3~"),
        (TerminalKey::PageUp, plain, b"\x1b[5~"),
        (TerminalKey::PageDown, ctrl, b"\x1b[6;5~"),
        (TerminalKey::F(1), plain, b"\x1bOP"),
        (TerminalKey::F(4), ctrl, b"\x1b[1;5S"),
        (TerminalKey::F(5), plain, b"\x1b[15~"),
        (TerminalKey::F(12), ctrl, b"\x1b[24;5~"),
        (TerminalKey::F(0), plain, b""),
        (TerminalKey::F(13), plain, b""),
    ];
    for &(key, mods, expected) in cases {
        assert_eq!(
            encode_terminal_key(key, mods, modes),
            expected,
            "{key:?} {mods:?}"
        );
    }
}

#[test]
fn paste_normalizes_lines_and_keeps_bracketed_payload_enclosed() {
    let normal = TerminalModes::default();
    let bracketed = TerminalModes {
        bracketed_paste: true,
        ..normal
    };
    assert_eq!(
        encode_terminal_paste("a\r\nb\nc\r中文", normal),
        "a\rb\rc\r中文".as_bytes()
    );
    assert_eq!(
        encode_terminal_paste("a\x1b[201~b", bracketed),
        b"\x1b[200~ab\x1b[201~"
    );
    assert_eq!(encode_terminal_paste("", bracketed), b"\x1b[200~\x1b[201~");
}
