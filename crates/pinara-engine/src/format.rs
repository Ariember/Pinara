use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pinara_core::{
    FormatOutcome, PinaraError, ResolvedFormatCommand, SelectionFormatInputMode,
    SelectionFormatRange, resolve_format_command, resolve_selection_format_command,
    strip_windows_verbatim_prefix,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;

#[cfg(windows)]
use crate::platform::windows::{CHILD_CREATION_FLAGS, WindowsJobGroup, resume_process_threads};
use crate::process::CancelToken;

pub const DEFAULT_MANUAL_FORMAT_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_SAVE_FORMAT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_FORMATTER_STDOUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_FORMATTER_STDERR_BYTES: usize = 128 * 1024;

/// Availability summary displayed in Settings -> Format for each language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatterAvailability {
    pub language_id: String,
    pub display_name: String,
    pub program: String,
    pub resolved_path: Option<PathBuf>,
    pub disabled: bool,
}

/// Resolves a formatter executable name or path against explicit paths, `PATH`, and common dirs.
pub fn find_formatter_executable(program: &str) -> Option<PathBuf> {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = PathBuf::from(trimmed);
    if candidate.is_absolute() || trimmed.contains(['/', '\\']) {
        if candidate.is_file() {
            return Some(strip_windows_verbatim_prefix(&candidate));
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                let with_ext = candidate.with_extension(ext);
                if with_ext.is_file() {
                    return Some(strip_windows_verbatim_prefix(&with_ext));
                }
            }
        }
        return None;
    }

    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            search_dirs.push(dir.clone());
            // Conda / virtualenv / Python install roots often sit on PATH without their `Scripts` dir.
            let scripts = dir.join("Scripts");
            if scripts.is_dir() {
                search_dirs.push(scripts);
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        search_dirs.push(home.join(".cargo").join("bin"));
        search_dirs.push(home.join(".local").join("bin"));
        search_dirs.push(home.join("scoop").join("shims"));
        search_dirs.push(home.join("AppData").join("Roaming").join("npm"));
    }
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
            push_python_scripts_dirs(&appdata.join("Python"), &mut search_dirs);
        }
        if let Some(lad) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            push_python_scripts_dirs(&lad.join("Programs").join("Python"), &mut search_dirs);
            search_dirs.push(lad.join("Programs").join("LLVM").join("bin"));
            search_dirs.push(lad.join("Microsoft").join("WinGet").join("Links"));
            let winget_pkgs = lad.join("Microsoft").join("WinGet").join("Packages");
            if winget_pkgs.is_dir()
                && let Ok(pkgs) = std::fs::read_dir(&winget_pkgs)
            {
                for pkg in pkgs.flatten().take(96) {
                    let name = pkg.file_name().to_string_lossy().to_ascii_lowercase();
                    if ["llvm", "ruff", "go", "cmake", "prettier"]
                        .iter()
                        .any(|kw| name.contains(kw))
                    {
                        let p = pkg.path();
                        search_dirs.push(p.clone());
                        let bin = p.join("bin");
                        if bin.is_dir() {
                            search_dirs.push(bin);
                        }
                    }
                }
            }
        }
        for pf in [
            std::env::var_os("ProgramFiles").map(PathBuf::from),
            std::env::var_os("ProgramFiles(x86)").map(PathBuf::from),
        ]
        .into_iter()
        .flatten()
        {
            search_dirs.push(pf.join("LLVM").join("bin"));
            search_dirs.push(pf.join("Go").join("bin"));
            let vs_root = pf.join("Microsoft Visual Studio");
            if vs_root.is_dir()
                && let Ok(years) = std::fs::read_dir(&vs_root)
            {
                for year in years.flatten().take(6) {
                    if let Ok(editions) = std::fs::read_dir(year.path()) {
                        for ed in editions.flatten().take(6) {
                            search_dirs.push(
                                ed.path()
                                    .join("VC")
                                    .join("Tools")
                                    .join("Llvm")
                                    .join("x64")
                                    .join("bin"),
                            );
                            search_dirs
                                .push(ed.path().join("VC").join("Tools").join("Llvm").join("bin"));
                        }
                    }
                }
            }
        }
        search_dirs.push(PathBuf::from(r"C:\ProgramData\chocolatey\bin"));
    }

    #[cfg(windows)]
    let names: Vec<String> = if trimmed.contains('.') {
        vec![trimmed.to_string()]
    } else {
        vec![
            format!("{trimmed}.exe"),
            format!("{trimmed}.cmd"),
            format!("{trimmed}.bat"),
            trimmed.to_string(),
        ]
    };
    #[cfg(not(windows))]
    let names: Vec<String> = vec![trimmed.to_string()];

    for dir in search_dirs {
        for name in &names {
            let full = dir.join(name);
            if full.is_file() {
                return Some(strip_windows_verbatim_prefix(&full));
            }
        }
    }
    None
}

#[cfg(windows)]
fn push_python_scripts_dirs(base: &Path, out: &mut Vec<PathBuf>) {
    if !base.is_dir() {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(base) {
        for entry in entries.flatten().take(16) {
            let scripts = entry.path().join("Scripts");
            if scripts.is_dir() {
                out.push(scripts);
            }
        }
    }
}

/// Probes all languages shown in Settings -> Format synchronously.
pub fn probe_all_formatters(
    custom_commands: &BTreeMap<String, String>,
) -> BTreeMap<String, FormatterAvailability> {
    let mut map = BTreeMap::new();
    for &(lang_id, _) in pinara_core::FORMAT_SETTINGS_LANGUAGES {
        map.insert(
            lang_id.to_string(),
            probe_formatter_for_language(lang_id, custom_commands),
        );
    }
    map
}

/// Probes all languages shown in Settings -> Format on a blocking worker thread
/// so the GPUI thread never performs filesystem scans during render.
pub async fn probe_all_formatters_async(
    custom_commands: BTreeMap<String, String>,
) -> BTreeMap<String, FormatterAvailability> {
    tokio::task::spawn_blocking(move || probe_all_formatters(&custom_commands))
        .await
        .unwrap_or_default()
}

/// Probes formatter availability for a language under current user settings.
pub fn probe_formatter_for_language(
    language_id: &str,
    custom_commands: &BTreeMap<String, String>,
) -> FormatterAvailability {
    if custom_commands.get(language_id).is_some_and(|c| {
        c.trim()
            .eq_ignore_ascii_case(pinara_core::FORMATTER_DISABLED)
    }) {
        return FormatterAvailability {
            language_id: language_id.to_string(),
            display_name: pinara_core::tr!("engine.tools.format_disabled").to_string(),
            program: String::new(),
            resolved_path: None,
            disabled: true,
        };
    }

    let Some(resolved) = resolve_format_command(language_id, custom_commands, None) else {
        return FormatterAvailability {
            language_id: language_id.to_string(),
            display_name: pinara_core::tr!("engine.tools.format_no_preset").to_string(),
            program: String::new(),
            resolved_path: None,
            disabled: false,
        };
    };

    let resolved_path = find_formatter_executable(&resolved.program);
    FormatterAvailability {
        language_id: language_id.to_string(),
        display_name: resolved.display_name,
        program: resolved.program,
        resolved_path,
        disabled: false,
    }
}

/// Outcome returned when formatting a selected range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionFormatOutcome {
    pub formatter_name: String,
    pub formatted_text: String,
    /// `true` when the formatter consumed and emitted the full document (e.g. `clang-format --offset/--length`);
    /// `false` when `formatted_text` replaces only the selected byte range.
    pub replaces_whole_document: bool,
    pub changed: bool,
}

/// Formats `text` (LF-normalized Rope text) asynchronously via an external formatter on stdin/stdout.
///
/// Enforces cancellation, wall-clock timeout, bounded stdout/stderr, and Windows Job Object cleanup.
pub async fn format_document_text(
    text: String,
    language_id: &str,
    file_path: Option<&Path>,
    working_dir: &Path,
    custom_commands: &BTreeMap<String, String>,
    timeout: Duration,
    cancel: CancelToken,
) -> Result<FormatOutcome, PinaraError> {
    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.tools.format_cancelled").to_string(),
        ));
    }

    let resolved =
        resolve_format_command(language_id, custom_commands, file_path).ok_or_else(|| {
            PinaraError::FormatFailed(pinara_core::tr!(
                "engine.tools.format_not_configured",
                language = language_id
            ))
        })?;

    run_formatter_process(&resolved, &text, working_dir, timeout, cancel).await
}

/// Formats only the selected byte range asynchronously via an external formatter.
#[allow(clippy::too_many_arguments)]
pub async fn format_selection_text(
    full_text: String,
    range: SelectionFormatRange,
    language_id: &str,
    file_path: Option<&Path>,
    working_dir: &Path,
    custom_commands: &BTreeMap<String, String>,
    timeout: Duration,
    cancel: CancelToken,
) -> Result<SelectionFormatOutcome, PinaraError> {
    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.tools.format_cancelled").to_string(),
        ));
    }
    if range.start_byte >= range.end_byte
        || range.end_byte > full_text.len()
        || !full_text.is_char_boundary(range.start_byte)
        || !full_text.is_char_boundary(range.end_byte)
    {
        return Err(PinaraError::FormatFailed(
            pinara_core::tr!("engine.tools.format_no_selection").to_string(),
        ));
    }

    let resolved = resolve_selection_format_command(language_id, custom_commands, file_path, range)
        .ok_or_else(|| {
            PinaraError::FormatFailed(pinara_core::tr!(
                "engine.tools.format_not_configured",
                language = language_id
            ))
        })?;

    match resolved.input_mode {
        SelectionFormatInputMode::WholeDocumentWithRangeFlags => {
            let outcome =
                run_formatter_process(&resolved.command, &full_text, working_dir, timeout, cancel)
                    .await?;
            Ok(SelectionFormatOutcome {
                formatter_name: outcome.formatter_name,
                formatted_text: outcome.formatted_text,
                replaces_whole_document: true,
                changed: outcome.changed,
            })
        }
        SelectionFormatInputMode::SelectedSliceOnly => {
            let slice = &full_text[range.start_byte..range.end_byte];
            let had_trailing_newline = slice.ends_with('\n');
            let outcome =
                run_formatter_process(&resolved.command, slice, working_dir, timeout, cancel)
                    .await?;
            let mut formatted = outcome.formatted_text;
            if !had_trailing_newline && formatted.ends_with('\n') {
                formatted.pop();
            }
            let changed = formatted != slice;
            Ok(SelectionFormatOutcome {
                formatter_name: outcome.formatter_name,
                formatted_text: formatted,
                replaces_whole_document: false,
                changed,
            })
        }
    }
}

async fn run_formatter_process(
    resolved: &ResolvedFormatCommand,
    text: &str,
    working_dir: &Path,
    timeout: Duration,
    cancel: CancelToken,
) -> Result<FormatOutcome, PinaraError> {
    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.tools.format_cancelled").to_string(),
        ));
    }

    let exe = find_formatter_executable(&resolved.program).ok_or_else(|| {
        PinaraError::FormatFailed(pinara_core::tr!(
            "engine.tools.format_tool_not_found",
            program = resolved.program
        ))
    })?;

    let mut cmd = Command::new(&exe);
    cmd.args(&resolved.args)
        .current_dir(working_dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    {
        cmd.creation_flags(CHILD_CREATION_FLAGS);
    }

    let mut child = cmd.spawn().map_err(|err| PinaraError::FileIo {
        path: exe.clone(),
        source: err,
    })?;

    #[cfg(windows)]
    let job = {
        let job = WindowsJobGroup::create().map_err(|err| PinaraError::FileIo {
            path: exe.clone(),
            source: err,
        })?;
        if let Some(raw) = child.raw_handle() {
            job.assign_process(raw).map_err(|err| PinaraError::FileIo {
                path: exe.clone(),
                source: err,
            })?;
        }
        if let Some(pid) = child.id() {
            resume_process_threads(pid).map_err(|err| PinaraError::FileIo {
                path: exe.clone(),
                source: err,
            })?;
        }
        job
    };

    let stdin = child.stdin.take().expect("piped formatter stdin");
    let stdout = child.stdout.take().expect("piped formatter stdout");
    let stderr = child.stderr.take().expect("piped formatter stderr");
    let io_error = |source| PinaraError::FileIo {
        path: exe.clone(),
        source,
    };

    // Keep pipe operations in this future so cancellation drops them too.
    // Detached reader tasks could outlive the deadline while a descendant holds a pipe.
    let result = {
        // Killing descendants before EOF could make a partial, nonblank result look complete.
        // Keep the job until the pipes close naturally or the shared deadline expires.
        let exchange = async {
            tokio::try_join!(
                child.wait(),
                write_formatter_input(stdin, text.as_bytes()),
                read_formatter_output(stdout, MAX_FORMATTER_STDOUT_BYTES),
                read_formatter_output(stderr, MAX_FORMATTER_STDERR_BYTES),
            )
            .map_err(|source| {
                if source.kind() == std::io::ErrorKind::FileTooLarge {
                    PinaraError::FormatFailed(pinara_core::tr!(
                        "engine.tools.format_output_limit",
                        name = resolved.display_name
                    ))
                } else {
                    io_error(source)
                }
            })
        };
        tokio::select! {
            result = exchange => result,
            _ = cancel.cancelled() => {
                Err(PinaraError::Cancelled(
                    pinara_core::tr!("engine.tools.format_cancelled").to_string(),
                ))
            }
            _ = tokio::time::sleep(timeout) => {
                Err(PinaraError::FormatFailed(pinara_core::tr!(
                    "engine.tools.format_timeout",
                    name = resolved.display_name,
                    secs = timeout.as_secs()
                )))
            }
        }
    };
    #[cfg(windows)]
    drop(job);
    if result.is_err() {
        // kill_on_drop also covers callers dropping the formatter future.
        // Do not extend the deadline by waiting on process or pipe cleanup.
        let _ = child.start_kill();
    }
    let (status, (), out_bytes, err_bytes) = result?;

    if !status.success() {
        let stderr_msg = String::from_utf8_lossy(&err_bytes).trim().to_string();
        let detail = if stderr_msg.is_empty() {
            pinara_core::tr!(
                "engine.tools.format_exit_code",
                code = format!("{:?}", status.code())
            )
        } else {
            stderr_msg.lines().take(4).collect::<Vec<_>>().join(" | ")
        };
        return Err(PinaraError::FormatFailed(pinara_core::tr!(
            "engine.tools.format_failed",
            name = resolved.display_name,
            detail = detail
        )));
    }

    let raw_out = String::from_utf8(out_bytes).map_err(|_| {
        PinaraError::FormatFailed(pinara_core::tr!(
            "engine.tools.format_non_utf8",
            name = resolved.display_name
        ))
    })?;
    let normalized = raw_out.replace("\r\n", "\n");
    if !text.trim().is_empty() && normalized.trim().is_empty() {
        return Err(PinaraError::FormatFailed(pinara_core::tr!(
            "engine.tools.format_blank_output",
            name = resolved.display_name
        )));
    }
    let changed = normalized != text;

    Ok(FormatOutcome {
        formatter_name: resolved.display_name.clone(),
        formatted_text: normalized,
        changed,
    })
}

async fn write_formatter_input(
    mut stdin: impl tokio::io::AsyncWrite + Unpin,
    input: &[u8],
) -> std::io::Result<()> {
    stdin.write_all(input).await?;
    stdin.shutdown().await
}

async fn read_formatter_output(
    output: impl tokio::io::AsyncRead + Unpin,
    limit: usize,
) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    output
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > limit {
        return Err(std::io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(mode: &str) -> ResolvedFormatCommand {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/format");
        #[cfg(windows)]
        let (program, args) = (
            "powershell.exe",
            vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-ExecutionPolicy".into(),
                "Bypass".into(),
                "-File".into(),
                root.join("formatter.ps1").to_string_lossy().into_owned(),
                mode.into(),
            ],
        );
        #[cfg(not(windows))]
        let (program, args) = (
            "/bin/sh",
            vec![
                root.join("formatter.sh").to_string_lossy().into_owned(),
                mode.into(),
            ],
        );
        ResolvedFormatCommand {
            display_name: "test formatter".into(),
            program: program.into(),
            args,
        }
    }

    #[tokio::test]
    async fn formatter_rejects_silent_and_blank_output() {
        for mode in ["silent", "blank"] {
            let error = run_formatter_process(
                &fixture(mode),
                "unsaved source\n",
                &std::env::temp_dir(),
                Duration::from_secs(3),
                CancelToken::new(),
            )
            .await
            .unwrap_err();
            assert!(matches!(error, PinaraError::FormatFailed(_)), "{error}");
            let expected = pinara_core::tr!(
                "engine.tools.format_blank_output",
                name = fixture(mode).display_name
            );
            assert!(error.to_string().contains(&expected), "{error}");
        }
    }

    #[tokio::test]
    async fn formatter_accepts_blank_input_and_transforms_nonblank_input() {
        let empty = run_formatter_process(
            &fixture("silent"),
            " \n",
            &std::env::temp_dir(),
            Duration::from_secs(3),
            CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(empty.formatted_text, "");
        let formatted = run_formatter_process(
            &fixture("uppercase"),
            "source\n",
            &std::env::temp_dir(),
            Duration::from_secs(3),
            CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(formatted.formatted_text, "SOURCE\n");
        assert!(formatted.changed);
    }

    #[tokio::test]
    async fn formatter_rejects_incomplete_stdin() {
        let error = run_formatter_process(
            &fixture("no-read"),
            &"x".repeat(4 * 1024 * 1024),
            &std::env::temp_dir(),
            Duration::from_secs(3),
            CancelToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, PinaraError::FileIo { .. }), "{error}");
    }

    #[tokio::test]
    async fn formatter_deadline_includes_inherited_output_pipes() {
        for mode in ["sleep", "inherited-pipe"] {
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                run_formatter_process(
                    &fixture(mode),
                    "source",
                    &std::env::temp_dir(),
                    Duration::from_secs(2),
                    CancelToken::new(),
                ),
            )
            .await
            .expect("formatter must finish even when a descendant holds its pipes");
            assert!(result.is_err(), "{mode} must not return incomplete output");
        }
    }

    #[tokio::test]
    async fn formatter_cancellation_includes_pipe_cleanup() {
        let cancel = CancelToken::new();
        let cancel_later = cancel.clone();
        let command = fixture("sleep");
        let dir = std::env::temp_dir();
        let operation = async {
            tokio::join!(
                run_formatter_process(&command, "source", &dir, Duration::from_secs(30), cancel,),
                async {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    cancel_later.cancel();
                }
            )
            .0
        };
        let error = tokio::time::timeout(Duration::from_secs(3), operation)
            .await
            .expect("cancellation must not wait for pipe EOF")
            .unwrap_err();
        assert!(matches!(error, PinaraError::Cancelled(_)));
    }

    #[tokio::test]
    async fn formatter_pipe_errors_and_output_limit_are_propagated() {
        let (writer, reader) = tokio::io::duplex(8);
        drop(reader);
        assert!(write_formatter_input(writer, b"source").await.is_err());
        assert!(read_formatter_output(&b"too long"[..], 3).await.is_err());
        assert_eq!(read_formatter_output(&b"ok"[..], 2).await.unwrap(), b"ok");

        struct FailedReader;
        impl tokio::io::AsyncRead for FailedReader {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
                _buf: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Err(std::io::Error::other("fixture read error")))
            }
        }
        let error = read_formatter_output(FailedReader, 32).await.unwrap_err();
        assert_eq!(error.to_string(), "fixture read error");
    }

    #[tokio::test]
    async fn formats_rust_source_with_local_rustfmt_when_installed() {
        if find_formatter_executable("rustfmt").is_none() {
            return;
        }
        let messy = "fn   main( ){\nlet x=1+2;\nprintln!(\"{}\",x);\n}\n".to_string();
        let dir = std::env::temp_dir();
        let outcome = format_document_text(
            messy,
            "rust",
            Some(Path::new("demo.rs")),
            &dir,
            &BTreeMap::new(),
            Duration::from_secs(10),
            CancelToken::new(),
        )
        .await
        .expect("rustfmt should format valid Rust source");
        assert!(outcome.changed);
        assert!(outcome.formatted_text.contains("fn main() {"));
        assert!(outcome.formatted_text.contains("let x = 1 + 2;"));
    }

    #[tokio::test]
    async fn respects_disabled_formatter_and_cancellation() {
        let mut custom = BTreeMap::new();
        custom.insert("rust".to_string(), "off".to_string());
        let err = format_document_text(
            "fn main() {}".to_string(),
            "rust",
            None,
            &std::env::temp_dir(),
            &custom,
            Duration::from_secs(5),
            CancelToken::new(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("已禁用") || err.to_string().contains("未配置"));

        let cancel = CancelToken::new();
        cancel.cancel();
        let cancelled = format_document_text(
            "fn main() {}".to_string(),
            "rust",
            None,
            &std::env::temp_dir(),
            &BTreeMap::new(),
            Duration::from_secs(5),
            cancel,
        )
        .await
        .unwrap_err();
        assert!(matches!(cancelled, PinaraError::Cancelled(_)));
    }
}
