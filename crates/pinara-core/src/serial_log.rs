//! Bounded serial display history. Times identify host observations.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::time::{Instant, SystemTime};

pub const MAX_LOG_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_LOG_LINES: usize = 50_000;
/// Target raw bytes per display segment, plus at most one UTF-8 suffix and CRLF.
pub const SEGMENT_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SerialDirection {
    Rx,
    Tx,
    Marker,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SerialFormat {
    #[default]
    Text,
    Hex,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SerialNewline {
    #[default]
    None,
    Lf,
    Cr,
    CrLf,
}

/// Capture at the I/O boundary. Wall-clock adjustments do not affect observation order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SerialTimestamp {
    pub monotonic: Instant,
    pub wall_time: SystemTime,
}

impl SerialTimestamp {
    pub fn now() -> Self {
        Self {
            monotonic: Instant::now(),
            wall_time: SystemTime::now(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SerialLogLine {
    pub id: u64,
    /// Time of the first bytes in this display segment.
    pub timestamp: SerialTimestamp,
    pub direction: SerialDirection,
    raw: Vec<u8>,
    open: bool,
}

impl SerialLogLine {
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }

    /// HEX includes terminators and invalid bytes. Text hides a still-incomplete UTF-8 suffix.
    /// Session timeline markers always display as UTF-8 text in both modes.
    pub fn display(&self, format: SerialFormat) -> Cow<'_, str> {
        if self.direction == SerialDirection::Marker {
            let bytes = self.raw.strip_suffix(b"\n").unwrap_or(&self.raw);
            let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
            return String::from_utf8_lossy(bytes);
        }
        match format {
            SerialFormat::Text => {
                let bytes = self.raw.strip_suffix(b"\n").unwrap_or(&self.raw);
                let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
                let pending = if self.open && bytes.len() == self.raw.len() {
                    incomplete_suffix(bytes)
                } else {
                    0
                };
                String::from_utf8_lossy(&bytes[..bytes.len() - pending])
            }
            SerialFormat::Hex => {
                const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
                let mut text = String::with_capacity(self.raw.len() * 3);
                for &byte in &self.raw {
                    if !text.is_empty() {
                        text.push(' ');
                    }
                    text.push(DIGITS[usize::from(byte >> 4)] as char);
                    text.push(DIGITS[usize::from(byte & 15)] as char);
                }
                Cow::Owned(text)
            }
        }
    }
}

/// A valid but incomplete UTF-8 scalar can occupy only the last 1–3 bytes.
/// Earlier invalid bytes must not hide that suffix.
fn incomplete_suffix(bytes: &[u8]) -> usize {
    let tail = &bytes[bytes.len().saturating_sub(3)..];
    let Some(start) = tail.iter().rposition(|b| b & 0xc0 != 0x80) else {
        return 0;
    };
    let tail = &tail[start..];
    if std::str::from_utf8(tail).is_err_and(|error| error.error_len().is_none()) {
        tail.len()
    } else {
        0
    }
}

#[derive(Clone, Debug, Default)]
pub struct SerialLog {
    lines: VecDeque<SerialLogLine>,
    open: [Option<usize>; 2],
    next_id: u64,
    revision: u64,
    order_revision: u64,
    retained_bytes: usize,
    pub evicted_bytes: u64,
    pub evicted_lines: u64,
    pub missing_bytes: u64,
}

impl SerialLog {
    /// Changes whenever ingestion, a stream boundary, a gap or a clear can affect the view.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Changes when insertion or clear invalidates cached indices beyond prefix eviction.
    pub fn order_revision(&self) -> u64 {
        self.order_revision
    }

    /// RX/TX rows that can still change, including rows preceding the current tail.
    pub fn open_line_indices(&self) -> [Option<usize>; 2] {
        self.open
    }

    /// Reset history and counters while preserving the view revision and row ID sequence.
    pub fn clear(&mut self) {
        *self = Self {
            next_id: self.next_id,
            revision: self.revision.wrapping_add(1),
            order_revision: self.order_revision.wrapping_add(1),
            ..Self::default()
        };
    }

    pub fn lines(&self) -> &VecDeque<SerialLogLine> {
        &self.lines
    }

    pub fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }

    /// Feed each direction in wire order. RX/TX notifications may reach the UI out of order.
    /// A paused view can keep its row ID as an anchor while ingestion continues.
    pub fn push(
        &mut self,
        direction: SerialDirection,
        timestamp: SerialTimestamp,
        mut bytes: &[u8],
    ) {
        if direction == SerialDirection::Marker {
            self.push_marker_bytes(timestamp, bytes);
            return;
        }
        if !bytes.is_empty() {
            self.revision = self.revision.wrapping_add(1);
        }
        let stream = direction as usize;
        while !bytes.is_empty() {
            let index = self.open[stream].unwrap_or_else(|| self.start_line(direction, timestamp));
            let line = &mut self.lines[index];
            let first = bytes[0];
            let room = SEGMENT_BYTES.saturating_sub(line.raw.len());
            let count = if line.raw.ends_with(b"\r") {
                usize::from(first == b'\n')
            } else if room == 0 {
                // Finish the scalar straddling the segment boundary and keep its terminator.
                usize::from(
                    matches!(first, b'\r' | b'\n')
                        || (first & 0xc0 == 0x80 && incomplete_suffix(&line.raw) != 0),
                )
            } else {
                let span = &bytes[..room.min(bytes.len())];
                span.iter()
                    .position(|b| matches!(b, b'\r' | b'\n'))
                    .map_or(span.len(), |n| n + 1)
            };

            if count > 0 {
                line.raw.extend_from_slice(&bytes[..count]);
                self.retained_bytes += count;
                bytes = &bytes[count..];
            }
            if count == 0 || line.raw.ends_with(b"\n") {
                line.open = false;
                self.open[stream] = None;
            }
            self.trim();
        }
    }

    fn start_line(&mut self, direction: SerialDirection, timestamp: SerialTimestamp) -> usize {
        let line = SerialLogLine {
            id: self.next_id,
            timestamp,
            direction,
            raw: Vec::new(),
            open: true,
        };
        self.next_id += 1;
        let mut index = self.lines.len();
        if self
            .lines
            .back()
            .is_some_and(|last| last.timestamp.monotonic > timestamp.monotonic)
        {
            self.order_revision = self.order_revision.wrapping_add(1);
            index = self
                .lines
                .partition_point(|row| row.timestamp.monotonic <= timestamp.monotonic);
            for slot in self.open.iter_mut().flatten() {
                if *slot >= index {
                    *slot += 1;
                }
            }
        }
        self.lines.insert(index, line);
        self.open[direction as usize] = Some(index);
        index
    }

    fn trim(&mut self) {
        while self.lines.len() > MAX_LOG_LINES || self.retained_bytes > MAX_LOG_BYTES {
            let line = self
                .lines
                .pop_front()
                .expect("limit exceeded by a buffered line");
            for slot in &mut self.open {
                *slot = slot.and_then(|index| index.checked_sub(1));
            }
            self.retained_bytes -= line.raw.len();
            self.evicted_bytes += line.raw.len() as u64;
            self.evicted_lines += 1;
        }
    }

    /// Inserts a host session divider line (e.g. flash suspend / reconnect marker),
    /// sealing any partial RX/TX lines first without polluting raw wire capture counters.
    pub fn push_marker(&mut self, timestamp: SerialTimestamp, message: &str) {
        self.push_marker_bytes(timestamp, message.as_bytes());
    }

    fn push_marker_bytes(&mut self, timestamp: SerialTimestamp, bytes: &[u8]) {
        let trimmed = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
        if trimmed.is_empty() {
            return;
        }
        self.seal_partial_lines();
        let line = SerialLogLine {
            id: self.next_id,
            timestamp,
            direction: SerialDirection::Marker,
            raw: trimmed.to_vec(),
            open: false,
        };
        self.next_id += 1;
        let mut index = self.lines.len();
        if self
            .lines
            .back()
            .is_some_and(|last| last.timestamp.monotonic > timestamp.monotonic)
        {
            self.order_revision = self.order_revision.wrapping_add(1);
            index = self
                .lines
                .partition_point(|row| row.timestamp.monotonic <= timestamp.monotonic);
        }
        self.retained_bytes += line.raw.len();
        self.lines.insert(index, line);
        self.revision = self.revision.wrapping_add(1);
        self.trim();
    }

    /// End partial lines on disconnect/reconnect, even when no bytes were lost.
    pub fn finish_stream(&mut self) {
        if self.open.iter().any(Option::is_some) {
            self.seal_partial_lines();
            self.revision = self.revision.wrapping_add(1);
        }
    }

    fn seal_partial_lines(&mut self) {
        for index in self.open.iter_mut().filter_map(Option::take) {
            self.lines[index].open = false;
        }
    }

    pub fn record_gap(&mut self, missing_bytes: u64) {
        if missing_bytes != 0 {
            self.seal_partial_lines();
            self.missing_bytes = self.missing_bytes.saturating_add(missing_bytes);
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub fn filtered<'a>(
        &'a self,
        format: SerialFormat,
        keyword: &'a str,
    ) -> impl DoubleEndedIterator<Item = &'a SerialLogLine> {
        let keyword = match format {
            SerialFormat::Hex => Cow::Owned(keyword.to_ascii_uppercase()),
            SerialFormat::Text => Cow::Borrowed(keyword),
        };
        self.lines.iter().filter(move |line| {
            keyword.is_empty() || line.display(format).contains(keyword.as_ref())
        })
    }
}

/// Encode UTF-8 text or ASCII hex byte pairs. Whitespace may separate complete pairs.
/// Append exactly the selected line ending in either mode.
pub fn encode_send(
    input: &str,
    format: SerialFormat,
    newline: SerialNewline,
) -> Result<Vec<u8>, String> {
    let mut bytes = match format {
        SerialFormat::Text => input.as_bytes().to_vec(),
        SerialFormat::Hex => {
            let mut bytes = Vec::new();
            for token in input.split_ascii_whitespace() {
                if !token.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(crate::tr!("core.misc.serial_hex_invalid_char").into());
                }
                if !token.len().is_multiple_of(2) {
                    return Err(crate::tr!("core.misc.serial_hex_incomplete_pair").into());
                }
                for offset in (0..token.len()).step_by(2) {
                    bytes.push(
                        u8::from_str_radix(&token[offset..offset + 2], 16)
                            .expect("validated hex pair"),
                    );
                }
            }
            bytes
        }
    };
    bytes.extend_from_slice(match newline {
        SerialNewline::None => b"",
        SerialNewline::Lf => b"\n",
        SerialNewline::Cr => b"\r",
        SerialNewline::CrLf => b"\r\n",
    });
    Ok(bytes)
}
