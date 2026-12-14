use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};
use std::time::Duration;

use pinara_core::{
    CFSR_BFARVALID_BIT, CortexExceptionKind, ExceptionStackKind, FaultCauseId, FaultPcPrecision,
    SvdDeviceCatalog, SvdReadAction, SvdReadSafety, TaskId,
};
use pinara_engine::debug::{
    DebugCommand, DebugControls, DebugEvent, DebugState, FrameContext, MemoryViewMode,
    RttSessionConfig, RttStatus, RunAction, StopPolicy, SvdRegisterReadSpec, WatchChildSegment,
    run_simulated_inspection_session,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

fn parse_token(line: &str) -> (&str, &str) {
    let digits = line.bytes().take_while(|b| b.is_ascii_digit()).count();
    (&line[..digits], &line[digits..])
}

async fn recv_event(
    rx: &mut mpsc::UnboundedReceiver<DebugEvent>,
    mut pred: impl FnMut(&DebugEvent) -> bool,
) -> DebugEvent {
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = rx.recv().await {
            if pred(&ev) {
                return ev;
            }
        }
        panic!("event stream closed before matching DebugEvent arrived");
    })
    .await
    .expect("timed out waiting for DebugEvent")
}

#[tokio::test]
async fn d2_03_watch_pagination_memory_views_and_stop_id_invalidation() {
    let (gdb_in_client, gdb_in_server) = tokio::io::duplex(16 * 1024);
    let (mut gdb_out_server, gdb_out_client) = tokio::io::duplex(16 * 1024);

    let active_vars = Arc::new(Mutex::new(0i32));
    let active_vars_server = active_vars.clone();
    let seen_commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_server = seen_commands.clone();

    let server_task = tokio::spawn(async move {
        // Initial stop #1
        gdb_out_server
            .write_all(
                b"*stopped,reason=\"breakpoint-hit\",thread-id=\"1\",frame={addr=\"0x08000100\",func=\"main\",file=\"main.c\",fullname=\"E:/proj/main.c\",line=\"23\"}\n(gdb)\n",
            )
            .await
            .unwrap();

        let mut lines = BufReader::new(gdb_in_server).lines();
        let mut var_seq = 0u32;
        while let Ok(Some(line)) = lines.next_line().await {
            seen_server.lock().unwrap().push(line.clone());
            let (tok, rest) = parse_token(&line);
            let reply = if rest.starts_with("-gdb-set ") {
                format!("{tok}^done\n")
            } else if rest.starts_with("-var-create ") {
                var_seq += 1;
                *active_vars_server.lock().unwrap() += 1;
                let vname = format!("var{var_seq}");
                if rest.contains("g_tick") {
                    format!(
                        "{tok}^done,name=\"{vname}\",numchild=\"0\",value=\"10\",type=\"volatile uint32_t\",has_more=\"0\"\n"
                    )
                } else if rest.contains("g_opt") {
                    format!(
                        "{tok}^done,name=\"{vname}\",numchild=\"0\",value=\"<optimized out>\",type=\"int\",has_more=\"0\"\n"
                    )
                } else if rest.contains("g_pkt") {
                    format!(
                        "{tok}^done,name=\"{vname}\",numchild=\"2\",value=\"{{...}}\",type=\"struct Packet\",has_more=\"0\"\n"
                    )
                } else {
                    format!("{tok}^error,msg=\"No symbol\"\n")
                }
            } else if rest.starts_with("-var-list-children ") {
                if rest.contains("v.payload 0 16") || rest.contains("v.payload\" 0 16") {
                    let mut items = Vec::new();
                    for i in 0..16 {
                        items.push(format!(
                            "child={{name=\"v.payload.{i}\",exp=\"{i}\",numchild=\"0\",value=\"{}\",type=\"uint8_t\"}}",
                            100 + i
                        ));
                    }
                    format!(
                        "{tok}^done,numchild=\"16\",children=[{}],has_more=\"1\"\n",
                        items.join(",")
                    )
                } else if rest.contains("v.payload 16 32") || rest.contains("v.payload\" 16 32") {
                    let mut items = Vec::new();
                    for i in 16..20 {
                        items.push(format!(
                            "child={{name=\"v.payload.{i}\",exp=\"{i}\",numchild=\"0\",value=\"{}\",type=\"uint8_t\"}}",
                            100 + i
                        ));
                    }
                    format!(
                        "{tok}^done,numchild=\"4\",children=[{}],has_more=\"0\"\n",
                        items.join(",")
                    )
                } else {
                    // Walking segment 1 (`payload` of size 20)
                    format!(
                        "{tok}^done,numchild=\"1\",children=[child={{name=\"v.payload\",exp=\"payload\",numchild=\"20\",type=\"uint8_t [20]\"}}],has_more=\"0\"\n"
                    )
                }
            } else if rest.starts_with("-var-delete ") {
                *active_vars_server.lock().unwrap() -= 1;
                format!("{tok}^done,ndeleted=\"1\"\n")
            } else if rest.starts_with("-data-evaluate-expression ") && rest.contains("g_sram_buf")
            {
                format!("{tok}^done,value=\"536870912\"\n") // 0x20000000
            } else if rest.starts_with("-data-read-memory-bytes ") {
                // Return first 16 bytes readable ("PINARA_MEM_TEST!"), remaining 48 bytes unmapped gap!
                let hex = "50494e4152415f4d454d5f5445535421";
                format!(
                    "{tok}^done,memory=[{{begin=\"0x20000000\",offset=\"0x00000000\",end=\"0x20000010\",contents=\"{hex}\"}}]\n"
                )
            } else if rest.starts_with("-stack-list-frames") {
                format!(
                    "{tok}^done,stack=[frame={{level=\"0\",func=\"main\",file=\"main.c\",line=\"24\"}}]\n"
                )
            } else if rest.starts_with("-exec-next") {
                format!(
                    "{tok}^running\n*running,thread-id=\"all\"\n*stopped,reason=\"end-stepping-range\",thread-id=\"7\",frame={{addr=\"0x08000104\",func=\"main\",file=\"main.c\",fullname=\"E:/proj/main.c\",line=\"24\"}}\n"
                )
            } else {
                format!("{tok}^done\n")
            };
            gdb_out_server.write_all(reply.as_bytes()).await.unwrap();
            gdb_out_server.flush().await.unwrap();
        }
    });

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (evt_tx, mut evt_rx) = mpsc::unbounded_channel();
    let (stop_tx, stop_rx) = oneshot::channel();
    let session_task = tokio::spawn(run_simulated_inspection_session(
        TaskId(11),
        gdb_in_client,
        gdb_out_client,
        None,
        Arc::new(Vec::new()),
        stop_rx,
        DebugControls {
            initial: Vec::new(),
            commands: cmd_rx,
            events: evt_tx,
        },
    ));

    let stop1 = match recv_event(&mut evt_rx, |e| matches!(e, DebugEvent::Stopped { .. })).await {
        DebugEvent::Stopped { stop, .. } => stop,
        _ => unreachable!(),
    };
    assert_eq!(stop1.generation, 1);
    let frame1 = FrameContext {
        stop: stop1,
        level: 0,
    };

    // 1. Watch batch evaluation
    cmd_tx
        .send(DebugCommand::EvaluateWatchBatch {
            frame: frame1,
            expressions: vec![
                "g_tick".into(),
                "g_opt".into(),
                "g_pkt".into(),
                "g_tick++".into(),
            ],
        })
        .unwrap();

    if let DebugEvent::WatchBatchEvaluated { frame, results } = recv_event(&mut evt_rx, |e| {
        matches!(e, DebugEvent::WatchBatchEvaluated { .. })
    })
    .await
    {
        assert_eq!(frame, frame1);
        assert_eq!(results.len(), 4);
        assert_eq!(results[0].1.as_ref().unwrap().value.as_deref(), Some("10"));
        assert_eq!(
            results[1].1.as_ref().unwrap().value.as_deref(),
            Some("<optimized out>")
        );
        assert_eq!(results[2].1.as_ref().unwrap().num_children, 2);
        assert!(results[3].1.is_err(), "mutating expression must be blocked");
    }
    assert_eq!(
        *active_vars.lock().unwrap(),
        0,
        "all ephemeral varobjs must be deleted"
    );

    // 2. Watch nested array pagination (page 0..16 then 16..32)
    let path = vec![WatchChildSegment {
        index: 1,
        exp: "payload".into(),
    }];
    cmd_tx
        .send(DebugCommand::ExpandWatchChildren {
            frame: frame1,
            expression: "g_pkt".into(),
            path: path.clone(),
            offset: 0,
            limit: 16,
        })
        .unwrap();
    if let DebugEvent::WatchChildrenLoaded { offset, result, .. } = recv_event(&mut evt_rx, |e| {
        matches!(e, DebugEvent::WatchChildrenLoaded { .. })
    })
    .await
    {
        let page = result.unwrap();
        assert_eq!(offset, 0);
        assert_eq!(page.children.len(), 16);
        assert!(page.has_more);
        assert_eq!(page.children[0].value.as_deref(), Some("100"));
        assert_eq!(page.children[15].value.as_deref(), Some("115"));
    }

    cmd_tx
        .send(DebugCommand::ExpandWatchChildren {
            frame: frame1,
            expression: "g_pkt".into(),
            path,
            offset: 16,
            limit: 16,
        })
        .unwrap();
    if let DebugEvent::WatchChildrenLoaded { offset, result, .. } = recv_event(&mut evt_rx, |e| {
        matches!(e, DebugEvent::WatchChildrenLoaded { .. })
    })
    .await
    {
        let page = result.unwrap();
        assert_eq!(offset, 16);
        assert_eq!(page.children.len(), 4);
        assert!(!page.has_more);
        assert_eq!(page.children[3].value.as_deref(), Some("119"));
    }
    assert_eq!(*active_vars.lock().unwrap(), 0);

    // 3. Memory symbol resolution + partial unmapped range + 3-view formatting
    cmd_tx
        .send(DebugCommand::ReadMemoryPage {
            request_id: 42,
            frame: frame1,
            address_expr: "g_sram_buf".into(),
            page_offset: 0,
            length: 64,
        })
        .unwrap();
    if let DebugEvent::MemoryPageLoaded {
        request_id, result, ..
    } = recv_event(&mut evt_rx, |e| {
        matches!(e, DebugEvent::MemoryPageLoaded { .. })
    })
    .await
    {
        assert_eq!(request_id, 42);
        let page = result.unwrap();
        assert_eq!(page.resolved_base_address, 0x2000_0000);
        assert_eq!(page.unreadable_ranges, [(0x2000_0010, 0x2000_0040)]);
        assert_eq!(
            page.format_rows(MemoryViewMode::Hex16)[0].ascii_column,
            "PINARA_MEM_TEST!"
        );
        assert_eq!(
            page.format_rows(MemoryViewMode::Word32)[0].data_column,
            "414E4950 4D5F4152 545F4D45 21545345"
        );
        assert!(
            page.format_rows(MemoryViewMode::Ascii)[0]
                .data_column
                .starts_with("PINARA_MEM_TEST!????????????????")
        );
    }

    // 4. Advance target to stop #3 via Next, then verify stale stop1 requests are dropped!
    cmd_tx.send(DebugCommand::Run(RunAction::Next)).unwrap();
    let stop2 = match recv_event(
        &mut evt_rx,
        |e| matches!(e, DebugEvent::Stopped { stop, .. } if stop.generation > stop1.generation),
    )
    .await
    {
        DebugEvent::Stopped { stop, .. } => stop,
        _ => unreachable!(),
    };
    // A new stop can be on another thread. Never query the previous stack
    // or rely on whichever thread the CLI happens to have selected.
    cmd_tx.send(DebugCommand::InspectStop(stop1)).unwrap();
    cmd_tx.send(DebugCommand::InspectStop(stop2)).unwrap();
    let DebugEvent::Overview(at, overview) =
        recv_event(&mut evt_rx, |e| matches!(e, DebugEvent::Overview(..))).await
    else {
        unreachable!()
    };
    assert_eq!(at, stop2);
    assert_eq!(overview.thread_id.as_deref(), Some("7"));
    assert_eq!(
        overview.frames.unwrap()[0].source.as_ref().unwrap().line,
        24
    );
    assert_eq!(
        seen_commands
            .lock()
            .unwrap()
            .iter()
            .map(|line| parse_token(line).1)
            .filter(|cmd| cmd.starts_with("-stack-list-frames"))
            .collect::<Vec<_>>(),
        ["-stack-list-frames --thread 7 0 63"]
    );
    let count_before_stale = seen_commands.lock().unwrap().len();
    // Stale frame1 (stop1) request MUST be ignored without issuing MI traffic!
    cmd_tx
        .send(DebugCommand::ReadMemoryPage {
            request_id: 42,
            frame: frame1,
            address_expr: "0x20000000".into(),
            page_offset: 0,
            length: 64,
        })
        .unwrap();
    // Valid stop2 request succeeds immediately after
    cmd_tx
        .send(DebugCommand::Evaluate(
            FrameContext {
                stop: stop2,
                level: 0,
            },
            "1 + 2".into(),
        ))
        .unwrap();
    let _ = recv_event(&mut evt_rx, |e| matches!(e, DebugEvent::Evaluated(..))).await;
    let cmds_after = seen_commands.lock().unwrap().clone();
    assert!(
        cmds_after[count_before_stale..]
            .iter()
            .all(|c| !c.contains("-data-read-memory-bytes")),
        "expired StopId memory command must not touch GDB MI"
    );

    stop_tx.send(StopPolicy::Resume).unwrap();
    assert_eq!(session_task.await.unwrap().unwrap(), StopPolicy::Resume);
    server_task.abort();
}

#[tokio::test]
async fn d2_04_and_05_svd_side_effect_guard_and_hardfault_scb_source_decode() {
    let svd_xml = r#"
    <device>
      <name>STM32F103xx</name>
      <size>32</size>
      <access>read-write</access>
      <peripherals>
        <peripheral>
          <name>USART1</name>
          <baseAddress>0x40013800</baseAddress>
          <registers>
            <register><name>SR</name><addressOffset>0x00</addressOffset></register>
            <register><name>DR</name><addressOffset>0x04</addressOffset><readAction>clear</readAction></register>
            <register><name>BRR</name><addressOffset>0x08</addressOffset></register>
          </registers>
        </peripheral>
      </peripherals>
    </device>"#;
    let catalog = SvdDeviceCatalog::from_xml(svd_xml).unwrap();
    let usart1 = catalog.expand_peripheral("USART1").unwrap();
    let dr_reg = usart1.registers.iter().find(|r| r.name == "DR").unwrap();
    assert_eq!(
        dr_reg.read_safety(),
        SvdReadSafety::SideEffectGuarded(SvdReadAction::Clear)
    );

    let (gdb_in_client, gdb_in_server) = tokio::io::duplex(16 * 1024);
    let (mut gdb_out_server, gdb_out_client) = tokio::io::duplex(16 * 1024);
    let dr_read_attempts = Arc::new(AtomicU32::new(0));
    let dr_attempts_srv = dr_read_attempts.clone();

    let server_task = tokio::spawn(async move {
        gdb_out_server
            .write_all(
                b"*stopped,reason=\"signal-received\",thread-id=\"1\",frame={addr=\"0x080001a0\",func=\"HardFault_Handler\",file=\"stm32f1xx_it.c\",fullname=\"E:/proj/stm32f1xx_it.c\",line=\"85\"}\n",
            )
            .await
            .unwrap();

        let mut lines = BufReader::new(gdb_in_server).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let (tok, rest) = parse_token(&line);
            let reply = if rest.starts_with("-data-list-register-names") {
                format!(
                    "{tok}^done,register-names=[\"r0\",\"sp\",\"lr\",\"pc\",\"xpsr\",\"msp\",\"psp\"]\n"
                )
            } else if rest.starts_with("-data-list-register-values") {
                format!(
                    "{tok}^done,register-values=[{{number=\"0\",value=\"0x0\"}},{{number=\"1\",value=\"0x20004f80\"}},{{number=\"2\",value=\"0xfffffffd\"}},{{number=\"3\",value=\"0x080001a0\"}},{{number=\"4\",value=\"0x01000003\"}},{{number=\"5\",value=\"0x20004f80\"}},{{number=\"6\",value=\"0x20001200\"}}]\n"
                )
            } else if rest.starts_with("-stack-list-frames") {
                format!(
                    "{tok}^done,stack=[frame={{level=\"0\",addr=\"0x080001a0\",func=\"HardFault_Handler\",file=\"stm32f1xx_it.c\",line=\"85\"}}]\n"
                )
            } else if rest.starts_with("-data-read-memory-bytes ") {
                if rest.contains("0x40013800") {
                    format!(
                        "{tok}^done,memory=[{{begin=\"0x40013800\",offset=\"0x0\",end=\"0x40013804\",contents=\"c0000000\"}}]\n"
                    )
                } else if rest.contains("0x40013804") {
                    dr_attempts_srv.fetch_add(1, Ordering::SeqCst);
                    format!(
                        "{tok}^done,memory=[{{begin=\"0x40013804\",offset=\"0x0\",end=\"0x40013808\",contents=\"55000000\"}}]\n"
                    )
                } else if rest.contains("0xe000ed04") {
                    // ICSR = 3 (HardFault)
                    format!(
                        "{tok}^done,memory=[{{begin=\"0xe000ed04\",offset=\"0x0\",end=\"0xe000ed08\",contents=\"03000000\"}}]\n"
                    )
                } else if rest.contains("0xe000ed28") {
                    // CFSR = UFSR.DIVBYZERO (1<<25) | BFSR.PRECISERR (1<<9) | BFARVALID (1<<15)
                    let cfsr: u32 = (1 << 25) | (1 << 9) | CFSR_BFARVALID_BIT;
                    let hex: String = cfsr
                        .to_le_bytes()
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect();
                    format!(
                        "{tok}^done,memory=[{{begin=\"0xe000ed28\",offset=\"0x0\",end=\"0xe000ed2c\",contents=\"{hex}\"}}]\n"
                    )
                } else if rest.contains("0xe000ed2c") {
                    // HFSR = FORCED (1<<30)
                    let hfsr: u32 = 1 << 30;
                    let hex: String = hfsr
                        .to_le_bytes()
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect();
                    format!(
                        "{tok}^done,memory=[{{begin=\"0xe000ed2c\",offset=\"0x0\",end=\"0xe000ed30\",contents=\"{hex}\"}}]\n"
                    )
                } else if rest.contains("0xe000ed34") {
                    // MMFAR (invalid since MMARVALID == 0)
                    format!(
                        "{tok}^done,memory=[{{begin=\"0xe000ed34\",offset=\"0x0\",end=\"0xe000ed38\",contents=\"efbeadde\"}}]\n"
                    )
                } else if rest.contains("0xe000ed38") {
                    // BFAR = 0x5FFF0000 (valid!)
                    format!(
                        "{tok}^done,memory=[{{begin=\"0xe000ed38\",offset=\"0x0\",end=\"0xe000ed3c\",contents=\"0000ff5f\"}}]\n"
                    )
                } else if rest.contains("0x20001200") {
                    // 8-word PSP exception frame: R0..R3, R12, LR=0x08000211, PC=0x08000184, xPSR=0x61000000
                    let words: [u32; 8] = [10, 0, 2, 3, 12, 0x0800_0211, 0x0800_0184, 0x6100_0000];
                    let hex: String = words
                        .iter()
                        .flat_map(|w| w.to_le_bytes())
                        .map(|b| format!("{b:02x}"))
                        .collect();
                    format!(
                        "{tok}^done,memory=[{{begin=\"0x20001200\",offset=\"0x0\",end=\"0x20001220\",contents=\"{hex}\"}}]\n"
                    )
                } else {
                    format!(
                        "{tok}^done,memory=[{{begin=\"0x0\",offset=\"0x0\",end=\"0x4\",contents=\"00000000\"}}]\n"
                    )
                }
            } else if rest.starts_with("-data-disassemble ") && rest.contains("0x08000184") {
                format!(
                    "{tok}^done,asm_insns=[src_and_asm_line={{line=\"42\",file=\"main.c\",fullname=\"E:/proj/Core/Src/main.c\",line_asm_insn=[{{address=\"0x08000184\",func-name=\"fault_trigger\",offset=\"12\",inst=\"udiv\\tr0, r0, r1\"}}]}}]\n"
                )
            } else if rest.starts_with("-data-disassemble ") {
                format!(
                    "{tok}^done,asm_insns=[src_and_asm_line={{line=\"68\",file=\"main.c\",fullname=\"E:/proj/Core/Src/main.c\",line_asm_insn=[{{address=\"0x0800020e\",func-name=\"main\",offset=\"20\",inst=\"bl\\t0x8000178 <fault_trigger>\"}}]}}]\n"
                )
            } else {
                format!("{tok}^done\n")
            };
            gdb_out_server.write_all(reply.as_bytes()).await.unwrap();
            gdb_out_server.flush().await.unwrap();
        }
    });

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (evt_tx, mut evt_rx) = mpsc::unbounded_channel();
    let (stop_tx, stop_rx) = oneshot::channel();
    let session_task = tokio::spawn(run_simulated_inspection_session(
        TaskId(12),
        gdb_in_client,
        gdb_out_client,
        None,
        Arc::new(Vec::new()),
        stop_rx,
        DebugControls {
            initial: Vec::new(),
            commands: cmd_rx,
            events: evt_tx,
        },
    ));

    let stop = match recv_event(&mut evt_rx, |e| matches!(e, DebugEvent::Stopped { .. })).await {
        DebugEvent::Stopped { stop, .. } => stop,
        _ => unreachable!(),
    };

    // 1. SVD auto-read vs unconfirmed side-effect guard
    cmd_tx
        .send(DebugCommand::ReadSvdRegisters {
            catalog_seq: 7,
            stop,
            peripheral: "USART1".into(),
            registers: vec![
                SvdRegisterReadSpec {
                    name: "SR".into(),
                    address: 0x4001_3800,
                    size_bits: 32,
                    has_side_effect_or_write_only: false,
                    explicit_user_confirm: false,
                },
                SvdRegisterReadSpec {
                    name: "DR".into(),
                    address: 0x4001_3804,
                    size_bits: 32,
                    has_side_effect_or_write_only: true,
                    explicit_user_confirm: false,
                },
            ],
        })
        .unwrap();

    if let DebugEvent::SvdRegistersLoaded {
        catalog_seq,
        values,
        ..
    } = recv_event(&mut evt_rx, |e| {
        matches!(e, DebugEvent::SvdRegistersLoaded { .. })
    })
    .await
    {
        assert_eq!(catalog_seq, 7);
        assert_eq!(values[0], ("SR".into(), Ok(0x00C0)));
        assert!(values[1].1.is_err(), "unconfirmed DR read must be blocked");
    }
    assert_eq!(
        dr_read_attempts.load(Ordering::SeqCst),
        0,
        "engine must never issue GDB memory read for unconfirmed readAction register"
    );

    // Explicit user click on DR (`explicit_user_confirm: true`) reads it exactly once
    cmd_tx
        .send(DebugCommand::ReadSvdRegisters {
            catalog_seq: 7,
            stop,
            peripheral: "USART1".into(),
            registers: vec![SvdRegisterReadSpec {
                name: "DR".into(),
                address: 0x4001_3804,
                size_bits: 32,
                has_side_effect_or_write_only: true,
                explicit_user_confirm: true,
            }],
        })
        .unwrap();
    if let DebugEvent::SvdRegistersLoaded {
        catalog_seq,
        values,
        ..
    } = recv_event(&mut evt_rx, |e| {
        matches!(e, DebugEvent::SvdRegistersLoaded { .. })
    })
    .await
    {
        assert_eq!(catalog_seq, 7);
        assert_eq!(values[0], ("DR".into(), Ok(0x0055)));
    }
    assert_eq!(dr_read_attempts.load(Ordering::SeqCst), 1);

    // 2. HardFault full SCB + PSP exception frame + PC/LR disassembly source location
    cmd_tx.send(DebugCommand::InspectFault(stop)).unwrap();
    if let DebugEvent::FaultInspected { result, .. } = recv_event(&mut evt_rx, |e| {
        matches!(e, DebugEvent::FaultInspected { .. })
    })
    .await
    {
        let snap = result.expect("fault snapshot");
        assert_eq!(snap.report.exception, Some(CortexExceptionKind::HardFault));
        assert!(snap.report.causes.contains(&FaultCauseId::HfsrForced));
        assert!(snap.report.causes.contains(&FaultCauseId::UfsrDivByZero));
        assert!(snap.report.causes.contains(&FaultCauseId::BfsrPrecisErr));
        assert_eq!(snap.report.valid_bfar, Some(0x5FFF_0000));
        assert_eq!(snap.report.valid_mmfar, None);
        assert_eq!(
            snap.report.pc_precision,
            FaultPcPrecision::ExactFaultingInstruction
        );
        let frame = snap.report.stacked_frame.unwrap();
        assert_eq!(frame.stack_kind, ExceptionStackKind::Psp);
        assert_eq!(frame.pc, 0x0800_0184);

        let pc_loc = snap.pc_location.expect("resolved PC source");
        assert_eq!(pc_loc.function.as_deref(), Some("fault_trigger"));
        assert_eq!(pc_loc.instruction.as_deref(), Some("udiv\tr0, r0, r1"));
        assert_eq!(pc_loc.source.as_ref().unwrap().line, 42);

        let lr_loc = snap.lr_location.expect("resolved LR caller source");
        assert_eq!(lr_loc.function.as_deref(), Some("main"));
        assert_eq!(lr_loc.source.as_ref().unwrap().line, 68);
    }

    stop_tx.send(StopPolicy::KeepHalted).unwrap();
    assert_eq!(session_task.await.unwrap().unwrap(), StopPolicy::KeepHalted);
    server_task.abort();
}

fn synth_elf32_with_rtt_and_tick() -> Vec<u8> {
    let strtab = b"\0_SEGGER_RTT\0g_tick_count\0";
    let mut symtab = vec![0u8; 16];
    let push_sym = |buf: &mut Vec<u8>, name_off: u32, addr: u32, size: u32| {
        buf.extend_from_slice(&name_off.to_le_bytes());
        buf.extend_from_slice(&addr.to_le_bytes());
        buf.extend_from_slice(&size.to_le_bytes());
        buf.push(0x11); // STB_GLOBAL | STT_OBJECT
        buf.push(0);
        buf.extend_from_slice(&1u16.to_le_bytes());
    };
    push_sym(&mut symtab, 1, 0x2000_0400, 168);
    push_sym(&mut symtab, 13, 0x2000_0004, 4);

    let mut elf = vec![0u8; 0x34];
    let sym_off = elf.len() as u32;
    elf.extend_from_slice(&symtab);
    let str_off = elf.len() as u32;
    elf.extend_from_slice(strtab);
    let shoff = elf.len() as u32;

    let mut push_sh = |ty: u32, off: u32, size: u32, link: u32, entsize: u32| {
        let mut sh = [0u8; 0x28];
        sh[4..8].copy_from_slice(&ty.to_le_bytes());
        sh[0x10..0x14].copy_from_slice(&off.to_le_bytes());
        sh[0x14..0x18].copy_from_slice(&size.to_le_bytes());
        sh[0x18..0x1C].copy_from_slice(&link.to_le_bytes());
        sh[0x24..0x28].copy_from_slice(&entsize.to_le_bytes());
        elf.extend_from_slice(&sh);
    };
    push_sh(0, 0, 0, 0, 0);
    push_sh(8, 0, 0x5000, 0, 0);
    push_sh(2, sym_off, symtab.len() as u32, 3, 16);
    push_sh(3, str_off, strtab.len() as u32, 0, 0);

    elf[..4].copy_from_slice(b"\x7fELF");
    elf[4] = 1;
    elf[5] = 1;
    elf[6] = 1;
    elf[0x20..0x24].copy_from_slice(&shoff.to_le_bytes());
    elf[0x2E..0x30].copy_from_slice(&0x28u16.to_le_bytes());
    elf[0x30..0x32].copy_from_slice(&4u16.to_le_bytes());
    elf
}

#[tokio::test]
async fn d2_05_non_halting_live_watch_and_rtt_stream_over_openocd_tcl_rpc() {
    // Mock OpenOCD `tcl port` server speaking exact `\x1a` framing + dynamic `rtt server start <port> 0`
    let tcl_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let tcl_addr: SocketAddr = tcl_listener.local_addr().unwrap();
    let tick_counter = Arc::new(AtomicU32::new(41));
    let tick_srv = tick_counter.clone();
    let rtt_rx_from_ide = Arc::new(Mutex::new(Vec::<u8>::new()));
    let rtt_rx_srv = rtt_rx_from_ide.clone();
    let rtt_setup_log = Arc::new(Mutex::new(Vec::<String>::new()));
    let rtt_setup_srv = rtt_setup_log.clone();

    std::thread::spawn(move || {
        while let Ok((mut conn, _)) = tcl_listener.accept() {
            let tick_srv = tick_srv.clone();
            let rtt_rx_srv = rtt_rx_srv.clone();
            let rtt_setup_srv = rtt_setup_srv.clone();
            std::thread::spawn(move || {
                let mut pending = Vec::new();
                let mut buf = [0u8; 1024];
                while let Ok(n) = conn.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    pending.extend_from_slice(&buf[..n]);
                    while let Some(pos) = pending.iter().position(|&b| b == 0x1a) {
                        let cmd = String::from_utf8_lossy(&pending[..pos]).into_owned();
                        pending.drain(..=pos);
                        let response = if cmd.contains("read_memory 0x20000004 32 1") {
                            let val = tick_srv.fetch_add(1, Ordering::SeqCst);
                            format!("OK:0x{val:08x}\x1a")
                        } else if cmd.contains("rtt setup ") {
                            rtt_setup_srv.lock().unwrap().push(cmd);
                            "OK:\x1a".to_owned()
                        } else if cmd.contains("rtt server start ") {
                            // Extract port after `rtt server start `
                            let port: u16 = cmd
                                .split("rtt server start ")
                                .nth(1)
                                .and_then(|s| s.split_whitespace().next())
                                .and_then(|p| p.parse().ok())
                                .unwrap();
                            let rtt_listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
                            let rtt_rx_srv = rtt_rx_srv.clone();
                            std::thread::spawn(move || {
                                if let Ok((mut rtt_sock, _)) = rtt_listener.accept() {
                                    let _ = rtt_sock.write_all(b"[RTT] boot ok\n[RTT] loop=1\n");
                                    let _ = rtt_sock.flush();
                                    let mut rbuf = [0u8; 128];
                                    if let Ok(rn) = rtt_sock.read(&mut rbuf)
                                        && rn > 0
                                    {
                                        rtt_rx_srv.lock().unwrap().extend_from_slice(&rbuf[..rn]);
                                    }
                                }
                            });
                            "OK:\x1a".to_owned()
                        } else if cmd.contains("rtt channels") {
                            "OK:Up: 0 Terminal\x1a".to_owned()
                        } else {
                            "OK:\x1a".to_owned()
                        };
                        if conn.write_all(response.as_bytes()).is_err() {
                            return;
                        }
                        let _ = conn.flush();
                    }
                }
            });
        }
    });

    let (gdb_in_client, _gdb_in_server) = tokio::io::duplex(4096);
    let (mut gdb_out_server, gdb_out_client) = tokio::io::duplex(4096);
    // Target immediately enters Running! GDB RSP stays busy waiting for target execution.
    gdb_out_server
        .write_all(b"*running,thread-id=\"all\"\n")
        .await
        .unwrap();

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (evt_tx, mut evt_rx) = mpsc::unbounded_channel();
    let (stop_tx, stop_rx) = oneshot::channel();
    let session_task = tokio::spawn(run_simulated_inspection_session(
        TaskId(13),
        gdb_in_client,
        gdb_out_client,
        Some(tcl_addr),
        Arc::new(synth_elf32_with_rtt_and_tick()),
        stop_rx,
        DebugControls {
            initial: Vec::new(),
            commands: cmd_rx,
            events: evt_tx,
        },
    ));

    let _ = recv_event(&mut evt_rx, |e| {
        matches!(e, DebugEvent::State(DebugState::Running))
    })
    .await;

    // 1. Start non-halting Live Watch while target is Running (address resolved from ELF `.symtab`!)
    cmd_tx
        .send(DebugCommand::ConfigureLiveWatch {
            enabled: true,
            expressions: vec!["g_tick_count".into()],
            interval_ms: 100,
        })
        .unwrap();

    let first_sample = match recv_event(&mut evt_rx, |e| {
        matches!(e, DebugEvent::LiveWatchSampled { .. })
    })
    .await
    {
        DebugEvent::LiveWatchSampled {
            target_running,
            samples,
            ..
        } => {
            assert!(target_running);
            assert_eq!(samples[0].address, Some(0x2000_0004));
            samples[0].value.clone().unwrap()
        }
        _ => unreachable!(),
    };
    assert!(first_sample.starts_with("41 "), "got {first_sample}");

    let second_sample = match recv_event(&mut evt_rx, |e| {
        matches!(e, DebugEvent::LiveWatchSampled { .. })
    })
    .await
    {
        DebugEvent::LiveWatchSampled { samples, .. } => samples[0].value.clone().unwrap(),
        _ => unreachable!(),
    };
    assert!(second_sample.starts_with("42 "), "got {second_sample}");

    cmd_tx
        .send(DebugCommand::WriteRtt(b"before start".to_vec()))
        .unwrap();
    recv_event(&mut evt_rx, |e| {
        matches!(e, DebugEvent::RttDownlinkOutcome(Err(_)))
    })
    .await;

    // 2. Start RTT with `address = 0` -> auto-resolves `_SEGGER_RTT` @ 0x20000400 from ELF!
    cmd_tx
        .send(DebugCommand::StartRtt(RttSessionConfig {
            address: 0,
            size: 0,
            ..RttSessionConfig::default()
        }))
        .unwrap();

    if let DebugEvent::RttState(RttStatus::Running { address, .. }) = recv_event(&mut evt_rx, |e| {
        matches!(e, DebugEvent::RttState(RttStatus::Running { .. }))
    })
    .await
    {
        assert_eq!(address, 0x2000_0400);
    }

    let mut collected_rtt = Vec::new();
    while !String::from_utf8_lossy(&collected_rtt).contains("loop=1") {
        if let DebugEvent::RttData(chunk) =
            recv_event(&mut evt_rx, |e| matches!(e, DebugEvent::RttData(_))).await
        {
            collected_rtt.extend_from_slice(&chunk);
        }
    }
    assert_eq!(
        String::from_utf8_lossy(&collected_rtt),
        "[RTT] boot ok\n[RTT] loop=1\n"
    );
    assert!(
        rtt_setup_log
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.contains("0x20000400"))
    );

    // Downlink write
    cmd_tx
        .send(DebugCommand::WriteRtt(b"status?\n".to_vec()))
        .unwrap();
    recv_event(&mut evt_rx, |e| {
        matches!(e, DebugEvent::RttDownlinkOutcome(Ok(())))
    })
    .await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while rtt_rx_from_ide.lock().unwrap().as_slice() != b"status?\n" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("RTT downlink delivered");

    cmd_tx.send(DebugCommand::StopRtt).unwrap();
    let _ = recv_event(&mut evt_rx, |e| {
        matches!(e, DebugEvent::RttState(RttStatus::Stopped))
    })
    .await;

    stop_tx.send(StopPolicy::Resume).unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), session_task)
            .await
            .expect("session_task exit timeout")
            .unwrap()
            .unwrap(),
        StopPolicy::Resume
    );
}

#[tokio::test]
async fn openocd_tcl_client_survives_command_err_and_skips_empty_capture_flush_frames() {
    use pinara_engine::debug::OpenOcdTclClient;

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let accept_count = Arc::new(AtomicU32::new(0));
    let accept_srv = accept_count.clone();

    std::thread::spawn(move || {
        while let Ok((mut conn, _)) = listener.accept() {
            accept_srv.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let mut pending = Vec::new();
                let mut buf = [0u8; 1024];
                while let Ok(n) = conn.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    pending.extend_from_slice(&buf[..n]);
                    while let Some(pos) = pending.iter().position(|&b| b == 0x1a) {
                        let cmd = String::from_utf8_lossy(&pending[..pos]).into_owned();
                        pending.drain(..=pos);
                        let reply = if cmd.contains("rtt stop") {
                            // Real OpenOCD 0.12 returns ERR when `rtt stop` runs before `rtt setup`.
                            "PINARA_ERR#1:rtt: Not configured\x1a".to_owned()
                        } else if cmd.contains("capture") {
                            // Real OpenOCD 0.12 `capture` flushes an empty `\x1a` frame first!
                            "\x1aPINARA_OK#2:Channels: up=1, down=1\x1a".to_owned()
                        } else {
                            "PINARA_OK#3:0x50494e41\x1a".to_owned()
                        };
                        if conn.write_all(reply.as_bytes()).is_err() {
                            return;
                        }
                        let _ = conn.flush();
                    }
                }
            });
        }
    });

    let mut client = OpenOcdTclClient::connect(addr).await.unwrap();
    let err = client.eval("rtt stop").await.unwrap_err();
    assert!(err.contains("Not configured"), "got {err}");

    // Same TCP connection must stay alive and ignore the leading empty `\x1a` flush frame!
    let chans = client.eval("capture \"rtt channels\"").await.unwrap();
    assert_eq!(chans, "Channels: up=1, down=1");

    let bytes = client.read_memory_bytes(0x2000_0000, 4).await.unwrap();
    assert_eq!(bytes, [0x41, 0x4E, 0x49, 0x50]);
    assert_eq!(
        accept_count.load(Ordering::SeqCst),
        1,
        "Tcl command error must reuse the healthy TCP socket instead of dropping it"
    );
}
