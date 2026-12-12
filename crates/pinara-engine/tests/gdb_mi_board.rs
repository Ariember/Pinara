use pinara_engine::debug::gdb_mi::{
    AsyncKind, MiCommands, MiRecord, MiResult, MiValue, parse_record,
};
use std::{
    net::TcpListener,
    path::PathBuf,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader},
    process::{ChildStdin, ChildStdout, Command},
};

struct BoardSession {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    commands: MiCommands,
    stdout_capture: Vec<u8>,
    breakpoint_hit: bool,
}

impl BoardSession {
    async fn read(&mut self) -> bool {
        let start = self.stdout_capture.len();
        assert_ne!(
            self.stdout
                .read_until(b'\n', &mut self.stdout_capture)
                .await
                .unwrap(),
            0,
            "unexpected GDB EOF"
        );
        let line = self.stdout_capture[start..]
            .strip_suffix(b"\n")
            .unwrap_or(&self.stdout_capture[start..]);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let record =
            parse_record(line).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(line)));
        let event = self.commands.route(record, Instant::now());
        if let Some(MiRecord::Async {
            kind: AsyncKind::Exec,
            data,
            ..
        }) = &event
            && data.class == "stopped"
            && data.fields.iter().any(|f| {
                f.name == "reason" && f.value == MiValue::Const(b"breakpoint-hit".to_vec())
            })
        {
            self.breakpoint_hit = true;
        }
        event.is_none()
    }

    async fn command(&mut self, name: &str, args: &[&str], class: &str) -> MiResult {
        let cmd = self
            .commands
            .issue(name, args, Instant::now() + Duration::from_secs(10))
            .unwrap();
        self.stdin.write_all(cmd.line.as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
        while !self.read().await {}
        let result = cmd.response().await.unwrap();
        assert_eq!(result.class, class, "{name}: {result:?}");
        result
    }
}

/// PINARA_D01_ELF points to the already flashed F103 fixture's symbol snapshot.
#[tokio::test]
#[ignore = "temporarily halts a connected STM32F103 + ST-LINK with the F103 fixture running"]
async fn d01_live_stm32f103_mi3() {
    let elf = PathBuf::from(
        std::env::var_os("PINARA_D01_ELF").expect("set PINARA_D01_ELF to the flashed snapshot"),
    )
    .canonicalize()
    .unwrap();
    let port = TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut server = Command::new("openocd")
        .args([
            "-c",
            "bindto 127.0.0.1",
            "-f",
            "interface/stlink.cfg",
            "-c",
            "transport select swd",
            "-f",
            "target/stm32f1x.cfg",
            "-c",
            "stm32f1x.cpu configure -work-area-backup 1",
            "-c",
            "stm32f1x.cpu configure -event gdb-detach { resume; shutdown }",
            "-c",
            &format!("gdb port {port}"),
            "-c",
            "tcl port disabled",
            "-c",
            "telnet port disabled",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut server_log = BufReader::new(server.stderr.take().unwrap()).lines();
    let ready = format!("Listening on port {port} for gdb connections");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let line = server_log
                .next_line()
                .await
                .unwrap()
                .expect("OpenOCD exited before listening");
            eprintln!("{line}");
            if line.contains(&ready) {
                break;
            }
        }
    })
    .await
    .expect("OpenOCD startup timed out");
    // Keep OpenOCD alive through GDB teardown, including a failed assertion or stalled command.
    let run = tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(20), exercise_gdb(elf, port)).await
    })
    .await;
    let exit = tokio::time::timeout(Duration::from_secs(3), server.wait()).await;
    if exit.is_err() {
        server.kill().await.unwrap();
    }
    run.expect("GDB session failed").expect("GDB timed out");
    assert!(
        exit.expect("OpenOCD did not exit on detach")
            .unwrap()
            .success()
    );
}

async fn exercise_gdb(elf: PathBuf, port: u16) {
    let mut gdb = Command::new("arm-none-eabi-gdb")
        .args([
            "--nx",
            "--quiet",
            "--interpreter=mi3",
            "-iex",
            "set auto-load off",
        ])
        .current_dir(elf.parent().unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut session = BoardSession {
        stdin: gdb.stdin.take().unwrap(),
        stdout: BufReader::new(gdb.stdout.take().unwrap()),
        commands: MiCommands::default(),
        stdout_capture: Vec::new(),
        breakpoint_hit: false,
    };
    session
        .command("-gdb-set", &["mi-async", "on"], "done")
        .await;
    session
        .command(
            "-file-exec-and-symbols",
            &[elf.file_name().unwrap().to_str().unwrap()],
            "done",
        )
        .await;
    session
        .command(
            "-target-select",
            &["remote", &format!("127.0.0.1:{port}")],
            "connected",
        )
        .await;
    let initial_magic = session
        .command("-data-evaluate-expression", &["g_boot_magic"], "done")
        .await;
    let before = session.stdout_capture.len();
    session
        .command(
            "-interpreter-exec",
            &["console", "compare-sections .text"],
            "done",
        )
        .await;
    assert!(
        String::from_utf8_lossy(&session.stdout_capture[before..]).contains("matched."),
        "target .text must match snapshot"
    );
    session
        .command("-break-insert", &["-h", "pinara_accumulate"], "done")
        .await;
    session.command("-exec-continue", &[], "running").await;
    while !session.breakpoint_hit {
        session.read().await;
    }
    session.command("-stack-list-frames", &[], "done").await;
    session
        .command("-stack-list-variables", &["--simple-values"], "done")
        .await;
    let magic = session
        .command("-data-evaluate-expression", &["g_boot_magic"], "done")
        .await;
    session
        .command(
            "-data-evaluate-expression",
            &["pinara_missing_symbol"],
            "error",
        )
        .await;
    session.command("-break-delete", &["1"], "done").await;
    session.command("-target-detach", &[], "done").await;
    session.command("-gdb-exit", &[], "exit").await;
    assert!(gdb.wait().await.unwrap().success());
    assert_eq!(
        initial_magic.fields[0].value,
        MiValue::Const(b"1346981441".to_vec())
    );
    assert_eq!(
        initial_magic.fields, magic.fields,
        "OpenOCD checksum must preserve firmware SRAM"
    );
    if let Some(path) = std::env::var_os("PINARA_D01_CAPTURE").filter(|p| !p.is_empty()) {
        use std::io::Write as _;
        std::fs::File::create_new(path)
            .unwrap()
            .write_all(&session.stdout_capture)
            .unwrap();
    }
}
