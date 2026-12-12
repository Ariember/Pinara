use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use pinara_core::serial_log::{
    SerialDirection::{Rx, Tx},
    SerialFormat::Hex,
    SerialLog, SerialTimestamp,
};
use pinara_engine::serial_recording::{
    RECORD_CHUNK_BYTES, RecordingOptions, SerialRecorder, export_serial_log,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("pinara 串口 {}-{seq}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("{e}"),
            }
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn part(dir: &Path, n: u64, offset: usize, ext: &str) -> PathBuf {
    dir.join(format!("{n:08}-{offset:020}.{ext}"))
}

async fn wait_for(path: &Path) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("writer did not reach the segment");
}

#[tokio::test]
async fn short_idle_capture_reaches_the_file_before_finish() {
    let root = TempDir::new();
    let dir = root.0.join("idle");
    let mut rec = SerialRecorder::start(dir.clone(), RecordingOptions::default())
        .await
        .unwrap();
    rec.record(b"x").unwrap();
    let raw = part(&dir, 1, 0, "bin");
    tokio::time::timeout(Duration::from_secs(5), async {
        while fs::read(&raw).unwrap() != b"x" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(!dir.join("summary.json").exists());
    assert_eq!(rec.finish().await.unwrap().written_bytes, 1);
}

#[tokio::test]
async fn raw_bytes_and_gap_offsets_survive_a_chunk_spanning_rotations() {
    let root = TempDir::new();
    let dir = root.0.join("capture");
    let mut rec = SerialRecorder::start(
        dir.clone(),
        RecordingOptions {
            segment_bytes: 3,
            keep_segments: 3,
            queue_chunks: 4,
        },
    )
    .await
    .unwrap();
    assert_eq!(rec.record(&[0xff, 0]).unwrap(), 0);
    rec.record_gap(8);
    assert_eq!(rec.record(b"\r\nabcd").unwrap(), 0);
    rec.record_gap(2);
    let summary = rec.finish().await.unwrap();
    assert_eq!(summary.written_bytes, 8);
    assert_eq!(summary.segments_created, 3);
    assert_eq!(summary.expired_bytes, 0);
    assert_eq!(summary.dropped_bytes, 10);
    for (n, offset, bytes, gaps) in [
        (1, 0, &b"\xff\0\r"[..], "2\t2\t8\n"),
        (2, 11, b"\nab", ""),
        (3, 14, b"cd", "2\t16\t2\n"),
    ] {
        assert_eq!(fs::read(part(&dir, n, offset, "bin")).unwrap(), bytes);
        assert_eq!(
            fs::read_to_string(part(&dir, n, offset, "gaps")).unwrap(),
            gaps
        );
    }
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("summary.json")).unwrap()).unwrap();
    assert_eq!(saved["dropped_bytes"], 10);
}

#[tokio::test(flavor = "current_thread")]
async fn bounded_writer_burst_recovers_and_accounts_for_64_mib_without_yielding() {
    let root = TempDir::new();
    let dir = root.0.join("压力 recording");
    let segment = 256 * 1024;
    let mut rec = SerialRecorder::start(
        dir.clone(),
        RecordingOptions {
            segment_bytes: segment,
            keep_segments: 3,
            queue_chunks: 64,
        },
    )
    .await
    .unwrap();
    let start = Instant::now();
    let mut packet = [0; RECORD_CHUNK_BYTES];
    for index in 0..4096 {
        packet.fill(index as u8);
        assert_eq!(
            rec.record(&packet).unwrap(),
            if index < 64 { 0 } else { RECORD_CHUNK_BYTES }
        );
    }
    let lost = 63 * 1024 * 1024;
    assert_eq!(rec.dropped_bytes(), lost);
    // The fourth segment exists only after the worker has released queue capacity.
    wait_for(&part(&dir, 4, 3 * segment, "bin")).await;
    assert_eq!(rec.record(b"end\xff").unwrap(), 0);
    rec.record_gap(7);
    let result = rec.finish().await.unwrap();
    assert_eq!(result.written_bytes, (4 * segment + 4) as u64);
    assert_eq!(result.dropped_bytes, lost + 7);
    assert_eq!(result.expired_bytes, (2 * segment) as u64);
    assert_eq!(result.segments_created, 5);
    assert!(!part(&dir, 1, 0, "bin").exists());
    assert!(!part(&dir, 2, segment, "gaps").exists());
    for n in [3usize, 4] {
        let bytes = fs::read(part(&dir, n as u64, (n - 1) * segment, "bin")).unwrap();
        assert_eq!(bytes.len(), segment);
        for (i, chunk) in bytes.chunks(RECORD_CHUNK_BYTES).enumerate() {
            assert!(chunk.iter().all(|&b| b == ((n - 1) * 16 + i) as u8));
        }
    }
    assert_eq!(
        fs::read(part(&dir, 5, 4 * segment, "bin")).unwrap(),
        b"end\xff"
    );
    assert_eq!(
        fs::read_to_string(part(&dir, 5, 4 * segment, "gaps")).unwrap(),
        "0\t1048576\t66060288\n4\t67108868\t7\n"
    );
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 7);
    eprintln!(
        "synthetic queue: 4096 x 16384 bytes + 4-byte recovery, dropped {lost} burst bytes, actual {:?}",
        start.elapsed()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn partial_acceptance_and_trailing_loss_persist_when_sender_is_dropped() {
    let root = TempDir::new();
    let dir = root.0.join("close");
    let mut rec = SerialRecorder::start(
        dir.clone(),
        RecordingOptions {
            queue_chunks: 1,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(rec.record(&vec![0x55; RECORD_CHUNK_BYTES + 9]).unwrap(), 9);
    assert_eq!(rec.record(b"01234").unwrap(), 5);
    rec.record_gap(1);
    drop(rec);
    wait_for(&dir.join("summary.json")).await;
    assert_eq!(
        fs::read(part(&dir, 1, 0, "bin")).unwrap(),
        vec![0x55; RECORD_CHUNK_BYTES]
    );
    assert_eq!(
        fs::read_to_string(part(&dir, 1, 0, "gaps")).unwrap(),
        "16384\t16384\t15\n"
    );
}

#[tokio::test]
async fn start_rejects_bad_limits_and_existing_directory_and_finish_reports_io_error() {
    let root = TempDir::new();
    let dir = root.0.join("collision");
    assert!(
        SerialRecorder::start(
            dir.clone(),
            RecordingOptions {
                queue_chunks: 0,
                ..Default::default()
            }
        )
        .await
        .is_err()
    );
    assert!(!dir.exists());
    let mut rec = SerialRecorder::start(
        dir.clone(),
        RecordingOptions {
            segment_bytes: 1,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        SerialRecorder::start(dir.clone(), RecordingOptions::default())
            .await
            .is_err()
    );
    let existing = part(&dir, 2, 1, "bin");
    fs::write(&existing, b"keep").unwrap();
    rec.record(b"abc").unwrap();
    assert_eq!(
        rec.finish().await.unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(existing).unwrap(), b"keep");
    assert!(!dir.join("summary.json").exists());
}

#[tokio::test]
#[ignore = "two minutes of wall-clock-paced synthetic RX and real local file writes"]
async fn paced_two_minutes_of_display_and_recording() {
    const BATCH_BYTES: usize = 4608;
    const BATCHES: usize = 2400;
    const SEGMENT: usize = 1024 * 1024;
    let root = TempDir::new();
    let dir = root.0.join("paced");
    let mut rec = SerialRecorder::start(
        dir.clone(),
        RecordingOptions {
            segment_bytes: SEGMENT,
            keep_segments: 4,
            queue_chunks: 64,
        },
    )
    .await
    .unwrap();
    let mut log = SerialLog::default();
    let mut packet = [0u8; BATCH_BYTES];
    let period = Duration::from_millis(50);
    let start = Instant::now();
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    for n in 0..BATCHES {
        tick.tick().await;
        packet.fill(b'A' + (n % 26) as u8);
        for line in packet.chunks_mut(64) {
            line[63] = b'\n';
        }
        log.push(Rx, SerialTimestamp::now(), &packet);
        assert_eq!(rec.record(&packet).unwrap(), 0);
    }
    let summary = rec.finish().await.unwrap();
    assert_eq!(summary.written_bytes, (BATCHES * BATCH_BYTES) as u64);
    assert_eq!(summary.dropped_bytes, 0);
    assert_eq!(summary.segments_created, 11);
    assert_eq!(summary.expired_bytes, 7 * SEGMENT as u64);
    assert_eq!(log.evicted_lines, 122_800);
    assert_eq!(log.retained_bytes(), 3_200_000);
    let mut offset = summary.expired_bytes as usize;
    for n in 8..=11 {
        let raw = fs::read(part(&dir, n, offset, "bin")).unwrap();
        assert!(fs::read(part(&dir, n, offset, "gaps")).unwrap().is_empty());
        for byte in raw {
            assert_eq!(
                byte,
                if offset % 64 == 63 {
                    b'\n'
                } else {
                    b'A' + ((offset / BATCH_BYTES) % 26) as u8
                }
            );
            offset += 1;
        }
    }
    assert_eq!(offset, BATCHES * BATCH_BYTES);
    eprintln!(
        "synthetic paced recording: {BATCHES} x {BATCH_BYTES} bytes at 50 ms, actual {:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn export_filters_the_snapshot_and_preserves_existing_file() {
    let root = TempDir::new();
    let path = root.0.join("筛选 记录.txt");
    let mut log = SerialLog::default();
    let t = Instant::now();
    log.push(
        Rx,
        SerialTimestamp {
            monotonic: t,
            wall_time: UNIX_EPOCH,
        },
        b"X\n",
    );
    log.record_gap(5);
    log.push(
        Tx,
        SerialTimestamp {
            monotonic: t + Duration::from_millis(17),
            wall_time: UNIX_EPOCH - Duration::from_millis(2),
        },
        b"\xff\n",
    );
    export_serial_log(path.clone(), log.clone(), Hex, "ff".into())
        .await
        .unwrap();
    let result = fs::read_to_string(&path).unwrap();
    assert!(result.contains("missing_bytes=5"));
    assert!(result.contains("-0.002\t0.017000\tTx\tFF 0A"));
    assert!(!result.contains("\tRx\t"));
    assert_eq!(
        export_serial_log(path.clone(), log, Hex, String::new())
            .await
            .unwrap_err()
            .kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read_to_string(path).unwrap(), result);
}
