use pinara_engine::debug::gdb_mi::*;
use std::time::{Duration, Instant};

fn field<'a>(fields: &'a [MiField], name: &str) -> &'a MiValue {
    &fields.iter().find(|f| f.name == name).unwrap().value
}

#[test]
fn download_progress_is_a_status_event_with_section_fields() {
    let line = br#"5+download,{section=".isr_vector",section-size="64",total-size="22397"}"#;
    let MiRecord::Async {
        token,
        kind: AsyncKind::Status,
        data,
    } = parse_record(line).unwrap()
    else {
        panic!("expected status event")
    };
    assert_eq!(token.as_deref(), Some("5"));
    assert_eq!(data.class, "download");
    assert_eq!(
        field(&data.fields, "section-size"),
        &MiValue::Const(b"64".to_vec())
    );
    assert!(parse_record(br#"5^done,{x="1"}"#).is_err());
}

#[tokio::test]
async fn replays_f103_breakpoint_stack_and_command_responses_in_fragments() {
    let mut decoder = MiDecoder::default();
    let capture = include_bytes!("../../../fixtures/protocol/gdb_mi/stm32f103.mi");
    let mut records = Vec::new();
    for chunk in capture.chunks(7) {
        decoder.push(chunk, |record| records.push(record.unwrap()));
    }
    decoder.finish().unwrap();
    let now = Instant::now();
    let mut table = MiCommands::default();
    let mut pending = Vec::new();
    for operation in [
        "-gdb-set",
        "-file-exec-and-symbols",
        "-target-select",
        "-data-evaluate-expression",
        "-interpreter-exec",
        "-break-insert",
        "-exec-continue",
        "-stack-list-frames",
        "-stack-list-variables",
        "-data-evaluate-expression",
        "-data-evaluate-expression",
        "-break-delete",
        "-target-detach",
        "-gdb-exit",
    ] {
        pending.push(
            table
                .issue(operation, &[], now + Duration::from_secs(5))
                .unwrap(),
        );
    }
    let mut exec = Vec::new();
    let mut encoding_warning = false;
    for record in records {
        match table.route(record, now) {
            Some(MiRecord::Async {
                kind: AsyncKind::Exec,
                data,
                ..
            }) => {
                if data.fields.iter().any(|f| f.name == "reason") {
                    assert_eq!(
                        field(&data.fields, "reason"),
                        &MiValue::Const(b"breakpoint-hit".to_vec())
                    );
                }
                exec.push(data.class);
            }
            Some(MiRecord::Stream {
                kind: StreamKind::Log,
                text,
            }) => {
                encoding_warning |= String::from_utf8_lossy(&text).contains("CP1252");
            }
            Some(MiRecord::Result { .. }) => panic!("unmatched captured result"),
            _ => {}
        }
    }
    assert!(encoding_warning);
    assert_eq!(exec, ["stopped", "running", "stopped"]);
    // Finish outstanding waits before inspecting them: a missing fixture reply must fail, not hang.
    table.process_exited();
    let mut replies = Vec::new();
    for cmd in pending {
        replies.push(cmd.response().await.unwrap());
    }
    assert_eq!(replies[2].class, "connected");
    assert_eq!(replies[6].class, "running");
    let MiValue::ResultList(stack) = field(&replies[7].fields, "stack") else {
        panic!("stack")
    };
    let functions: Vec<_> = stack
        .iter()
        .map(|f| {
            assert_eq!(f.name, "frame");
            let MiValue::Tuple(frame) = &f.value else {
                panic!("frame")
            };
            field(frame, "func")
        })
        .collect();
    assert_eq!(
        functions,
        [
            &MiValue::Const(b"pinara_accumulate".to_vec()),
            &MiValue::Const(b"main".to_vec())
        ]
    );
    let MiValue::List(vars) = field(&replies[8].fields, "variables") else {
        panic!("variables")
    };
    assert!(vars.iter().any(|v| matches!(v, MiValue::Tuple(fields) if field(fields, "name") == &MiValue::Const(b"step".to_vec())
        && field(fields, "value") == &MiValue::Const(b"3".to_vec()))));
    assert_eq!(replies[3].fields, replies[9].fields);
    assert_eq!(replies[10].class, "error");
    assert_eq!(replies[13].class, "exit");
}

fn result_fields(line: &[u8]) -> Vec<MiField> {
    let MiRecord::Result { result, .. } = parse_record(line).unwrap() else {
        panic!("expected ^ result")
    };
    result.fields
}

#[test]
fn preserves_mi_types_byte_strings_and_repeated_fields() {
    let fields = result_fields(br#"1^done,stack=[frame={arg="a\"b",arg="\\\n\t\101\xff"},frame={}],values=["",{x=[]},["z"]]"#);
    let MiValue::ResultList(stack) = &fields[0].value else {
        panic!("named list")
    };
    assert_eq!(
        stack.iter().map(|f| &*f.name).collect::<Vec<_>>(),
        ["frame", "frame"]
    );
    let MiValue::Tuple(args) = &stack[0].value else {
        panic!("frame tuple")
    };
    assert_eq!(args[0].value, MiValue::Const(b"a\"b".to_vec()));
    assert_eq!(args[1].value, MiValue::Const(b"\\\n\tA\xff".to_vec()));
    assert_eq!(args[0].name, args[1].name);
    let MiValue::List(values) = &fields[1].value else {
        panic!("value list")
    };
    assert_eq!(values.len(), 3);
    for (line, kind, expected) in [
        (&b"~raw  "[..], StreamKind::Console, &b"raw  \n"[..]),
        (br#"@"\377""#, StreamKind::Target, b"\xff"),
        (br#"&"log\n""#, StreamKind::Log, b"log\n"),
    ] {
        assert_eq!(
            parse_record(line).unwrap(),
            MiRecord::Stream {
                kind,
                text: expected.to_vec()
            }
        );
    }
    assert!(
        matches!(parse_record(b"001+download").unwrap(), MiRecord::Async {
        token: Some(t), kind: AsyncKind::Status, .. } if t == "001")
    );
}

#[test]
fn rejects_malformed_and_oversize_records_and_recovers_at_next_line() {
    for bad in [
        &b"1~\"log\""[..],
        b"1^done,",
        b"*stopped,frame={",
        br#"^done,a=["ok",b="no"]"#,
        br#"^done,a={v="1",}"#,
        br#"^done,a="\x""#,
        br#"~"no end"#,
        b"^done,ok=[]junk",
    ] {
        assert!(
            parse_record(bad).is_err(),
            "{}",
            String::from_utf8_lossy(bad)
        );
    }
    let deep = format!("^done,v={}{}{}", "[".repeat(128), r#""x""#, "]".repeat(128));
    assert!(parse_record(deep.as_bytes()).is_err());
    let mut decoder = MiDecoder::default();
    let mut events = Vec::new();
    decoder.push(&vec![b'x'; 1024 * 1024 + 128], |e| events.push(e));
    decoder.push(b"\r\n(gdb) \r^do", |e| events.push(e));
    assert!(matches!(events.as_slice(), [Err(_), Ok(MiRecord::Prompt)]));
    assert!(decoder.finish().is_err());
}

#[tokio::test]
async fn correlates_only_exact_result_tokens_and_keeps_async_state_independent() {
    let now = Instant::now();
    let until = now + Duration::from_secs(1);
    let mut requests = MiCommands::default();
    let file = requests
        .issue(
            "-file-exec-and-symbols",
            &["E:\\中文 工程\\a\"b.elf"],
            until,
        )
        .unwrap();
    assert_eq!(
        file.line,
        "1-file-exec-and-symbols \"E:\\\\中文 工程\\\\a\\\"b.elf\"\n"
    );
    let run = requests.issue("-exec-continue", &[], until).unwrap();
    for line in [
        &b"(gdb) "[..],
        b"2*running,thread-id=\"all\"",
        b"=thread-created,id=\"1\"",
        br#"&"warning\n""#,
        b"^done",
        b"02^done",
    ] {
        assert!(requests.route(parse_record(line).unwrap(), now).is_some());
    }
    assert!(
        requests
            .route(parse_record(b"2^running").unwrap(), now)
            .is_none()
    );
    assert_eq!(run.response().await.unwrap().class, "running");
    assert!(
        requests
            .route(parse_record(b"2^running").unwrap(), now)
            .is_some()
    );
    assert!(
        requests
            .route(parse_record(br#"1^error,msg="missing""#).unwrap(), now)
            .is_none()
    );
    let err = file.response().await.unwrap();
    assert_eq!(err.class, "error");
    assert_eq!(err.fields[0].value, MiValue::Const(b"missing".to_vec()));
    assert!(requests.issue("-gdb-exit\n", &[], until).is_err());
    assert!(requests.issue("-gdb-set", &["a\0b"], until).is_err());
    let quoted = requests
        .issue("-data-evaluate-expression", &["\n\t", ""], until)
        .unwrap();
    assert_eq!(quoted.line, "3-data-evaluate-expression \"\\n\\t\" \"\"\n");
}

#[tokio::test]
async fn completes_every_waiter_on_timeout_cancellation_and_transport_end() {
    for reason in [MiCommandError::Disconnected, MiCommandError::Exited] {
        let mut commands = MiCommands::default();
        let now = Instant::now();
        let later = now + Duration::from_secs(60);
        let timer = commands.issue("-list-features", &[], now).unwrap();
        let pending = commands.issue("-list-features", &[], later).unwrap();
        commands.expire(now);
        assert_eq!(timer.response().await, Err(MiCommandError::TimedOut));
        assert!(
            commands
                .route(parse_record(b"1^done").unwrap(), now)
                .is_some()
        );
        let late = commands.issue("-list-features", &[], now).unwrap();
        assert!(
            commands
                .route(parse_record(b"3^done").unwrap(), now)
                .is_some()
        );
        assert_eq!(late.response().await, Err(MiCommandError::TimedOut));
        let cancelled = commands.issue("-list-features", &[], later).unwrap();
        commands.cancel(&cancelled.token);
        assert_eq!(cancelled.response().await, Err(MiCommandError::Cancelled));
        let other = commands.issue("-list-features", &[], later).unwrap();
        match reason {
            MiCommandError::Disconnected => commands.disconnected(),
            _ => commands.process_exited(),
        }
        assert_eq!(pending.response().await, Err(reason));
        assert_eq!(other.response().await, Err(reason));
        assert_eq!(
            commands.issue("-list-features", &[], later).err(),
            Some(reason)
        );
    }
}
