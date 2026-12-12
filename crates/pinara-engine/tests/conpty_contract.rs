#![cfg(windows)]

use std::collections::BTreeMap;
use std::time::Duration;

use pinara_core::{DEFAULT_TERMINAL_SCROLLBACK_LINES, TerminalScreen, TerminalSize};
use pinara_engine::terminal::{TerminalEvent, TerminalSession, TerminalSpawnRequest};

fn request(command: &str) -> TerminalSpawnRequest {
    TerminalSpawnRequest {
        command: command.to_owned(),
        environment: Default::default(),
        cwd: std::env::current_dir().ok(),
        size: TerminalSize::new(120, 24),
    }
}

#[test]
fn empty_command_is_rejected() {
    for command in ["", " \t\r\n"] {
        assert!(TerminalSession::spawn(request(command)).is_err());
    }
}

#[test]
fn missing_executable_is_rejected() {
    let missing = std::env::temp_dir()
        .join(format!("pinara-missing-conpty-{}", std::process::id()))
        .join("missing.exe");
    assert!(!missing.exists());
    assert!(TerminalSession::spawn(request(&format!("\"{}\"", missing.display()))).is_err());
}

// Win32 NUL-terminated inputs must not silently change the requested command.
#[test]
fn embedded_nul_in_command_is_rejected() {
    assert!(TerminalSession::spawn(request("cmd.exe /d /c exit 0\0ignored")).is_err());
}

#[test]
fn invalid_environment_names_and_values_are_rejected() {
    for (key, value) in [
        ("", "value"),
        ("PINARA=INVALID", "value"),
        ("PINARA\0INVALID", "value"),
        ("PINARA_CONPTY_VALUE", "before\0PINARA_INJECTED=after"),
    ] {
        let mut req = request("cmd.exe /d /c exit 0");
        req.environment = BTreeMap::from([(key.to_owned(), value.to_owned())]).into();
        assert!(
            TerminalSession::spawn(req).is_err(),
            "invalid environment input must fail before launching a process"
        );
    }
}

#[tokio::test]
async fn unicode_environment_cwd_and_final_output_reach_the_child() {
    let mut req = request(concat!(
        "powershell.exe -NoLogo -NoProfile -NonInteractive -Command \"",
        "if ($env:PINARA_CONPTY_VALUE -cne '中文路径 C:\\工程 空格\\尾部\\=值') { exit 81 }; ",
        "if ([Environment]::CurrentDirectory -ine $env:PINARA_CONPTY_CWD) { exit 82 }; ",
        "if ($env:TERM -cne 'xterm-256color') { exit 83 }; ",
        "if ($env:COLORTERM -cne 'truecolor') { exit 84 }; ",
        "if ($env:TERM_PROGRAM -cne 'Pinara') { exit 85 }; ",
        "[Console]::WriteLine('PINARA_CONPTY_FINAL_OUTPUT'); exit 37\"",
    ));
    req.environment = BTreeMap::from([
        (
            "PINARA_CONPTY_VALUE".to_owned(),
            "中文路径 C:\\工程 空格\\尾部\\=值".to_owned(),
        ),
        (
            "PINARA_CONPTY_CWD".to_owned(),
            req.cwd.as_ref().unwrap().to_string_lossy().into_owned(),
        ),
        ("TERM".to_owned(), "overridden".to_owned()),
    ])
    .into();
    let (session, mut events) = TerminalSession::spawn(req).expect("spawn real PowerShell");
    let mut screen = TerminalScreen::new(
        TerminalSize::new(120, 24),
        DEFAULT_TERMINAL_SCROLLBACK_LINES,
    );

    let code = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match events
                .recv()
                .await
                .expect("exit event before channel closes")
            {
                TerminalEvent::Output(bytes) => {
                    screen.process_bytes(&bytes);
                    for reply in screen.take_pending_replies() {
                        let _ = session.write(reply);
                    }
                }
                TerminalEvent::Exited(code) => break code,
            }
        }
    })
    .await
    .expect("terminal exit within deadline");

    assert_eq!(code, 37);
    assert!(
        screen
            .dump_plain_text()
            .contains("PINARA_CONPTY_FINAL_OUTPUT"),
        "final output must precede exit"
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("event stream closes after exit")
            .is_none()
    );
}

#[tokio::test]
async fn termination_is_repeatable_and_rejects_further_input() {
    let (session, mut events) =
        TerminalSession::spawn(request("cmd.exe /d /q")).expect("spawn real cmd");
    assert!(!session.write(Vec::new()));
    session.resize(TerminalSize::new(80, 30));
    session.terminate();
    session.terminate();
    session.resize(TerminalSize::new(100, 24));
    assert!(!session.write(b"echo should-not-run\r".to_vec()));

    tokio::time::timeout(Duration::from_secs(10), async {
        while let TerminalEvent::Output(_) =
            events.recv().await.expect("exit event after termination")
        {}
    })
    .await
    .expect("terminated session reports exit");
}
