use pinara_core::command_words;
use pinara_engine::terminal::{detect_installed_shells, resolve_shell_executable};

#[test]
fn executable_resolution_preserves_an_existing_absolute_path() {
    let executable = std::env::current_exe().expect("test executable path");
    let path = executable.to_str().expect("UTF-8 test executable path");
    assert_eq!(resolve_shell_executable(path), path);
    assert_eq!(resolve_shell_executable(&format!(" \t{path} \t")), path);
}

#[test]
fn executable_resolution_keeps_unknown_paths_and_empty_input() {
    assert_eq!(resolve_shell_executable(" \t\n"), "");
    let missing = std::env::current_exe()
        .expect("test executable path")
        .join("pinara-missing-shell.exe");
    let missing = missing.to_str().expect("UTF-8 test executable path");
    assert!(!std::path::Path::new(missing).exists());
    assert_eq!(resolve_shell_executable(missing), missing);
}

#[test]
fn detected_shell_entries_have_names_and_nonempty_programs() {
    for shell in detect_installed_shells() {
        assert!(!shell.name.trim().is_empty(), "{shell:?}");
        let words = command_words(&shell.command);
        assert!(
            words.first().is_some_and(|program| !program.is_empty()),
            "{shell:?}"
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_system_shells_are_detected_when_present() {
    let root = std::env::var_os("SystemRoot").expect("Windows SystemRoot");
    let root = std::path::PathBuf::from(root);
    let shells = detect_installed_shells();
    for (relative, command) in [
        (r"System32\cmd.exe", "cmd.exe"),
        (
            r"System32\WindowsPowerShell\v1.0\powershell.exe",
            "powershell.exe",
        ),
    ] {
        if root.join(relative).is_file() {
            assert!(
                shells
                    .iter()
                    .any(|shell| shell.command.eq_ignore_ascii_case(command)),
                "missing {command} in {shells:?}"
            );
            assert!(std::path::Path::new(&resolve_shell_executable(command)).is_file());
        }
    }
}
