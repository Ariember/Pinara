use std::time::{Duration, Instant, UNIX_EPOCH};

use pinara_core::serial_log::{
    MAX_LOG_BYTES, MAX_LOG_LINES, SEGMENT_BYTES,
    SerialDirection::{Rx, Tx},
    SerialFormat::{Hex, Text},
    SerialLog, SerialNewline, SerialTimestamp, encode_send,
};

#[test]
fn fragmented_utf8_survives_interleaved_tx_and_wall_clock_rollback() {
    let first = SerialTimestamp {
        monotonic: Instant::now(),
        wall_time: UNIX_EPOCH + Duration::from_secs(10),
    };
    let second = SerialTimestamp {
        monotonic: first.monotonic + Duration::from_secs(1),
        wall_time: UNIX_EPOCH,
    };
    for split in 1..4 {
        let mut log = SerialLog::default();
        let emoji = "😀".as_bytes();
        log.push(Rx, first, b"rx ");
        log.push(Rx, first, &emoji[..split]);
        assert_eq!(log.lines()[0].display(Text), "rx ");
        log.push(Tx, second, b"AT\r");
        log.push(Rx, second, &emoji[split..]);
        log.push(Rx, second, b"\r");
        log.push(Tx, second, b"\n");
        log.push(Rx, second, b"\n");
        assert_eq!(log.lines().len(), 2);
        assert_eq!(log.lines()[0].display(Text), "rx 😀");
        assert_eq!(log.lines()[1].raw(), b"AT\r\n");
        assert_eq!(log.lines()[0].timestamp, first);
        assert_eq!(log.lines()[1].timestamp, second);
        assert_eq!(log.filtered(Text, "😀").count(), 1);
        assert_eq!(log.filtered(Hex, "f0 9f 98 80 0d 0a").count(), 1);
        assert_eq!(log.filtered(Hex, "😀").count(), 0);
    }
}

#[test]
fn late_rx_notification_sorts_before_open_tx_and_keeps_both_anchors() {
    let t = SerialTimestamp::now();
    let later = SerialTimestamp {
        monotonic: t.monotonic + Duration::from_millis(1),
        ..t
    };
    let mut log = SerialLog::default();
    log.push(Tx, later, b"AT");
    let anchor = log.lines()[0].id;
    log.push(Rx, t, b"earlier");
    log.push(Tx, later, b"\r\n");
    log.push(Rx, later, b"\n");
    assert_eq!(log.lines()[0].raw(), b"earlier\n");
    assert_eq!(log.lines()[1].id, anchor);
    assert_eq!(log.lines()[1].raw(), b"AT\r\n");
}

#[test]
fn invalid_bytes_partial_final_scalar_and_cr_only_lines() {
    let mut log = SerialLog::default();
    let t = SerialTimestamp::now();
    log.push(Rx, t, b"\xff\xe4");
    assert_eq!(log.lines()[0].display(Text), "�");
    assert_eq!(log.lines()[0].display(Hex), "FF E4");
    log.push(Rx, t, b"\r");
    assert_eq!(log.lines()[0].display(Text), "��");
    log.push(Rx, t, b"\r\n\xe4\xb8");
    assert!(log.lines()[2].display(Text).is_empty());
    log.record_gap(13);
    assert_eq!(log.lines()[2].display(Text), "�");
    log.push(Rx, t, b"\xad!\xf0\x9f");
    log.finish_stream();
    assert_eq!(log.lines()[3].display(Text), "�!�");
    assert_eq!(log.lines()[1].raw(), b"\r\n");
    assert_eq!(log.missing_bytes, 13);
    assert_eq!(log.retained_bytes(), 11);
}

#[test]
fn segment_boundaries_preserve_multibyte_scalars_and_terminators() {
    let t = SerialTimestamp::now();
    for overlap in 0..4 {
        let mut log = SerialLog::default();
        let mut bytes = vec![b'a'; SEGMENT_BYTES - overlap];
        bytes.extend_from_slice("😀\r\n".as_bytes());
        bytes.extend_from_slice(b"tail");
        for chunk in bytes.chunks(7) {
            log.push(Rx, t, chunk);
        }
        let rows: Vec<_> = log.lines().iter().collect();
        for row in &rows {
            assert!(row.raw().len() <= SEGMENT_BYTES + 5);
            assert!(std::str::from_utf8(row.raw()).is_ok());
        }
        assert_eq!(
            rows.iter()
                .flat_map(|row| row.raw().iter().copied())
                .collect::<Vec<_>>(),
            bytes
        );
        assert_eq!(rows.last().unwrap().display(Text), "tail");
        assert_eq!(
            rows[rows.len() - 2].raw().last_chunk::<2>().unwrap(),
            b"\r\n"
        );
        assert_eq!(rows.len(), if overlap == 0 { 3 } else { 2 });
    }
}

#[test]
fn byte_limit_counts_pending_bytes_even_for_one_huge_unterminated_chunk() {
    let t = SerialTimestamp::now();
    let mut log = SerialLog::default();
    log.push(Rx, t, &vec![b'x'; MAX_LOG_BYTES]);
    assert_eq!(log.evicted_bytes, 0);
    assert_eq!(log.retained_bytes(), MAX_LOG_BYTES);
    log.push(Rx, t, b"!");
    assert_eq!(log.evicted_bytes, SEGMENT_BYTES as u64);
    assert_eq!(log.evicted_lines, 1);
    assert_eq!(log.retained_bytes(), MAX_LOG_BYTES - SEGMENT_BYTES + 1);
    assert_eq!(log.lines().back().unwrap().display(Text), "!");
}

#[test]
fn evicting_an_open_direction_releases_its_partial_scalar() {
    let mut log = SerialLog::default();
    let t = SerialTimestamp::now();
    log.push(Rx, t, b"\xe4");
    log.push(Tx, t, &vec![b'\n'; MAX_LOG_LINES]);
    assert_eq!(log.evicted_lines, 1);
    assert_eq!(log.evicted_bytes, 1);
    log.push(Rx, t, b"\xb8\xad");
    assert_eq!(log.lines().back().unwrap().display(Text), "��");
    assert_eq!(log.lines().len(), MAX_LOG_LINES);
    assert_eq!(log.evicted_bytes, 2);
}

#[test]
fn revision_invalidates_partial_middle_rows_boundaries_gaps_and_clear() {
    let mut log = SerialLog::default();
    let t = SerialTimestamp::now();
    let empty = log.revision();
    log.push(Rx, t, &[]);
    log.record_gap(0);
    log.finish_stream();
    assert_eq!(log.revision(), empty);
    log.push(Rx, t, b"a");
    log.push(Tx, t, b"last\n");
    let stamp = log.revision();
    let last = log.lines().back().unwrap().id;
    log.push(Rx, t, b"b\xe4");
    assert!(log.revision() > stamp);
    assert_eq!(log.lines()[0].display(Text), "ab");
    assert_eq!(log.lines().back().unwrap().id, last);
    let stamp = log.revision();
    log.finish_stream();
    assert!(log.revision() > stamp);
    assert_eq!(log.lines()[0].display(Text), "ab�");
    let stamp = log.revision();
    log.record_gap(9);
    assert!(log.revision() > stamp);
    let stamp = log.revision();
    log.clear();
    assert!(log.revision() > stamp);
    assert!(log.lines().is_empty());
    assert_eq!(log.missing_bytes, 0);
    log.push(Rx, t, b"next");
    assert!(log.lines()[0].id > last);
}

#[test]
fn filter_metadata_tracks_continuation_insertion_sealing_eviction_and_clear() {
    let mut log = SerialLog::default();
    let first = SerialTimestamp::now();
    let later = SerialTimestamp {
        monotonic: first.monotonic + Duration::from_millis(1),
        ..first
    };
    let order = log.order_revision();
    log.push(Tx, later, b"tx");
    assert_eq!(log.open_line_indices(), [None, Some(0)]);
    assert_eq!(log.order_revision(), order);
    log.push(Rx, first, b"rx");
    assert_ne!(log.order_revision(), order);
    assert_eq!(log.open_line_indices(), [Some(0), Some(1)]);
    let order = log.order_revision();
    log.push(Rx, later, b" continued");
    log.push(Tx, later, b"\n");
    assert_eq!(log.order_revision(), order);
    assert_eq!(log.open_line_indices(), [Some(0), None]);
    log.record_gap(7);
    assert_eq!(log.open_line_indices(), [None, None]);
    assert_eq!(log.order_revision(), order);
    log.push(Tx, later, &vec![b'\n'; MAX_LOG_LINES]);
    assert_eq!(log.evicted_lines, 2);
    assert_eq!(log.order_revision(), order);
    log.push_marker(first, "late boundary");
    assert_ne!(log.order_revision(), order);
    assert_eq!(log.evicted_lines, 3);
    let order = log.order_revision();
    log.clear();
    assert_ne!(log.order_revision(), order);
    assert!(log.lines().is_empty());
}

#[test]
fn sending_text_hex_and_line_endings_is_byte_exact() {
    for (ending, bytes) in [
        (SerialNewline::None, &b""[..]),
        (SerialNewline::Lf, b"\n"),
        (SerialNewline::Cr, b"\r"),
        (SerialNewline::CrLf, b"\r\n"),
    ] {
        assert_eq!(
            encode_send("中", Text, ending).unwrap(),
            ["中".as_bytes(), bytes].concat()
        );
        assert_eq!(
            encode_send("00fF\t7A", Hex, ending).unwrap(),
            [&[0, 255, 122], bytes].concat()
        );
        assert_eq!(encode_send("", Hex, ending).unwrap(), bytes);
    }
    for invalid in ["1", "F 0", "0x01", "00FF Q2", "中", "４２"] {
        assert!(encode_send(invalid, Hex, SerialNewline::None).is_err());
    }
}

// 8N1 at a nominal 115200 bit/s gives 11520 bytes per synthetic second.
// Advance timestamps explicitly; execution time measures this software model only.
#[test]
fn two_virtual_hours_of_64_byte_lines_in_100ms_batches() {
    let start = Instant::now();
    let mut log = SerialLog::default();
    let mut batch = [b'x'; 1152];
    for line in batch.chunks_mut(64) {
        line[63] = b'\n';
    }
    for tick in 0..72_000 {
        let delta = Duration::from_millis(tick * 100);
        log.push(
            Rx,
            SerialTimestamp {
                monotonic: start + delta,
                wall_time: UNIX_EPOCH + delta,
            },
            &batch,
        );
    }
    assert_eq!(log.lines().len(), MAX_LOG_LINES);
    assert_eq!(log.retained_bytes(), 3_200_000);
    assert_eq!(log.evicted_lines, 1_246_000);
    assert_eq!(log.evicted_bytes, 79_744_000);
    assert_eq!(log.lines().front().unwrap().id, 1_246_000);
    assert_eq!(log.lines().back().unwrap().id, 1_295_999);
    eprintln!(
        "synthetic model: 72,000 batches, 82,944,000 bytes, 1,296,000 rows, actual {:?}",
        start.elapsed()
    );
}
