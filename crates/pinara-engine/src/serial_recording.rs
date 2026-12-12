//! Nonblocking ingestion, asynchronous raw recording, and display export.
//!
//! Each recording owns a new directory. A segment stem contains its sequence number
//! and logical starting offset (including missing bytes). Its .bin file contains exact
//! input bytes. Its .gaps file has one TSV row per gap: local file offset, logical
//! offset, missing length. summary.json is published only after both streams flush.
//! The sender is single-owner so queue overflow, upstream gaps and EOF share one cursor.

use std::collections::VecDeque;
use std::future::Future;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use pinara_core::serial_log::{SerialFormat, SerialLog};
use tokio::fs::{self, File};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

pub const RECORD_CHUNK_BYTES: usize = 16 * 1024;
const FILE_IO_TIMEOUT: Duration = Duration::from_secs(30);

// Apply the deadline only while doing file I/O. A healthy idle port can stay open indefinitely.
async fn with_io_timeout<T>(io: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    tokio::time::timeout(FILE_IO_TIMEOUT, io).await?
}

#[derive(Clone, Copy, Debug)]
pub struct RecordingOptions {
    pub segment_bytes: usize,
    pub keep_segments: usize,
    /// The queue owns at most this many chunks of RECORD_CHUNK_BYTES each.
    pub queue_chunks: usize,
}

impl Default for RecordingOptions {
    fn default() -> Self {
        Self {
            segment_bytes: 16 * 1024 * 1024,
            keep_segments: 4,
            queue_chunks: 64,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct RecordingSummary {
    /// Includes data subsequently expired by rotation.
    pub written_bytes: u64,
    /// Known upstream gaps plus local backpressure.
    pub dropped_bytes: u64,
    pub expired_bytes: u64,
    pub segments_created: u64,
}

struct Chunk {
    offset: u64,
    bytes: Vec<u8>,
}

pub struct SerialRecorder {
    tx: mpsc::Sender<Chunk>,
    extent: Arc<AtomicU64>,
    dropped: u64,
    worker: JoinHandle<io::Result<RecordingSummary>>,
}

impl SerialRecorder {
    /// Create an exclusive recording directory under an existing parent.
    pub async fn start(directory: PathBuf, options: RecordingOptions) -> io::Result<Self> {
        if options.segment_bytes == 0
            || options.keep_segments == 0
            || !(1..=tokio::sync::Semaphore::MAX_PERMITS).contains(&options.queue_chunks)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid serial recording limits",
            ));
        }
        let mut disk = with_io_timeout(async {
            fs::create_dir(&directory).await?;
            RecordingFiles::open(directory, options).await
        })
        .await?;
        let (tx, mut rx) = mpsc::channel::<Chunk>(options.queue_chunks);
        let extent = Arc::new(AtomicU64::new(0));
        let final_extent = extent.clone();
        let worker = tokio::spawn(async move {
            while let Some(chunk) = rx.recv().await {
                with_io_timeout(async {
                    disk.write_chunk(chunk).await?;
                    if rx.is_empty() {
                        disk.segment.flush().await?;
                    }
                    Ok(())
                })
                .await?;
            }
            with_io_timeout(async {
                disk.write_gap_to(final_extent.load(Ordering::Acquire))
                    .await?;
                disk.finish().await
            })
            .await
        });
        Ok(Self {
            tx,
            extent,
            dropped: 0,
            worker,
        })
    }

    /// Nonblocking. Returns the number of bytes dropped from this call.
    /// After a worker failure, finish returns the underlying I/O error.
    pub fn record(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
        while !bytes.is_empty() {
            match self.tx.try_reserve() {
                Ok(slot) => {
                    let n = bytes.len().min(RECORD_CHUNK_BYTES);
                    let offset = self.extent.fetch_add(n as u64, Ordering::Release);
                    slot.send(Chunk {
                        offset,
                        bytes: bytes[..n].to_vec(),
                    });
                    bytes = &bytes[n..];
                }
                Err(mpsc::error::TrySendError::Full(())) => {
                    let dropped = bytes.len();
                    self.extent.fetch_add(dropped as u64, Ordering::Release);
                    self.dropped += dropped as u64;
                    return Ok(dropped);
                }
                Err(mpsc::error::TrySendError::Closed(())) => {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "serial recording writer stopped",
                    ));
                }
            }
        }
        Ok(0)
    }

    pub fn record_gap(&mut self, missing_bytes: u64) {
        self.extent.fetch_add(missing_bytes, Ordering::Release);
        self.dropped += missing_bytes;
    }

    pub fn dropped_bytes(&self) -> u64 {
        self.dropped
    }

    /// Drop also closes the channel. Await finish to observe flush/rotation errors.
    pub async fn finish(self) -> io::Result<RecordingSummary> {
        drop(self.tx);
        self.worker.await?
    }
}

struct Segment {
    raw: BufWriter<File>,
    gaps: BufWriter<File>,
    len: usize,
}

impl Segment {
    async fn open(stem: &Path) -> io::Result<Self> {
        Ok(Self {
            raw: BufWriter::new(File::create_new(stem.with_extension("bin")).await?),
            gaps: BufWriter::new(File::create_new(stem.with_extension("gaps")).await?),
            len: 0,
        })
    }

    async fn flush(&mut self) -> io::Result<()> {
        self.raw.flush().await?;
        self.gaps.flush().await
    }
}

struct RecordingFiles {
    directory: PathBuf,
    options: RecordingOptions,
    stems: VecDeque<PathBuf>,
    segment: Segment,
    cursor: u64,
    summary: RecordingSummary,
}

impl RecordingFiles {
    async fn open(directory: PathBuf, options: RecordingOptions) -> io::Result<Self> {
        let stem = segment_stem(&directory, 1, 0);
        let segment = Segment::open(&stem).await?;
        Ok(Self {
            directory,
            options,
            stems: VecDeque::from([stem]),
            segment,
            cursor: 0,
            summary: RecordingSummary {
                segments_created: 1,
                ..Default::default()
            },
        })
    }

    async fn rotate_if_full(&mut self) -> io::Result<()> {
        if self.segment.len < self.options.segment_bytes {
            return Ok(());
        }
        self.segment.flush().await?;
        let next = self.summary.segments_created + 1;
        let stem = segment_stem(&self.directory, next, self.cursor);
        self.segment = Segment::open(&stem).await?;
        self.stems.push_back(stem);
        self.summary.segments_created = next;
        if self.stems.len() > self.options.keep_segments {
            let expired = self.stems.pop_front().expect("one expired segment");
            fs::remove_file(expired.with_extension("bin")).await?;
            fs::remove_file(expired.with_extension("gaps")).await?;
            self.summary.expired_bytes += self.options.segment_bytes as u64;
        }
        Ok(())
    }

    async fn write_gap_to(&mut self, next: u64) -> io::Result<()> {
        let missing = next - self.cursor;
        if missing > 0 {
            let row = format!("{}\t{}\t{missing}\n", self.segment.len, self.cursor);
            self.segment.gaps.write_all(row.as_bytes()).await?;
            self.cursor = next;
            self.summary.dropped_bytes += missing;
        }
        Ok(())
    }

    async fn write_chunk(&mut self, chunk: Chunk) -> io::Result<()> {
        let mut data = chunk.bytes.as_slice();
        self.rotate_if_full().await?;
        self.write_gap_to(chunk.offset).await?;
        while !data.is_empty() {
            let n = data
                .len()
                .min(self.options.segment_bytes - self.segment.len);
            self.segment.raw.write_all(&data[..n]).await?;
            self.segment.len += n;
            self.cursor += n as u64;
            self.summary.written_bytes += n as u64;
            data = &data[n..];
            if !data.is_empty() {
                self.rotate_if_full().await?;
            }
        }
        Ok(())
    }

    async fn finish(mut self) -> io::Result<RecordingSummary> {
        self.segment.flush().await?;
        let bytes = serde_json::to_vec_pretty(&self.summary)?;
        let tmp = self.directory.join("summary.tmp");
        let mut file = File::create_new(&tmp).await?;
        file.write_all(&bytes).await?;
        file.flush().await?;
        drop(file);
        fs::rename(tmp, self.directory.join("summary.json")).await?;
        Ok(self.summary)
    }
}

fn segment_stem(directory: &Path, number: u64, offset: u64) -> PathBuf {
    directory.join(format!("{number:08}-{offset:020}"))
}

/// Export a snapshot of the selected display view to a new UTF-8 file.
/// Each row carries the first byte's host wall time (Unix seconds) and elapsed host time.
/// Aggregate gap/eviction counts refer to the entire snapshot, including filtered-out rows.
pub async fn export_serial_log(
    path: PathBuf,
    log: SerialLog,
    format: SerialFormat,
    keyword: String,
) -> io::Result<()> {
    let (cancelled, lifetime) = oneshot::channel::<()>();
    let worker = tokio::task::spawn_blocking(move || {
        let file = std::fs::File::create_new(&path)?;
        let result = write_export(io::BufWriter::new(file), &log, format, &keyword, &cancelled);
        if result.is_err() {
            let _ = std::fs::remove_file(&path);
        }
        result
    });
    let result = with_io_timeout(async { worker.await? }).await;
    drop(lifetime);
    result
}

fn write_export(
    mut out: impl Write,
    log: &SerialLog,
    format: SerialFormat,
    keyword: &str,
    cancelled: &oneshot::Sender<()>,
) -> io::Result<()> {
    writeln!(
        out,
        "# evicted_lines={} evicted_bytes={} missing_bytes={}",
        log.evicted_lines, log.evicted_bytes, log.missing_bytes
    )?;
    writeln!(out, "# host_unix_s\telapsed_s\tdirection\t{format:?}")?;
    let origin = log.lines().front().map(|line| line.timestamp.monotonic);
    for line in log.filtered(format, keyword) {
        if cancelled.is_closed() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "serial export cancelled",
            ));
        }
        let (sign, wall) = match line.timestamp.wall_time.duration_since(UNIX_EPOCH) {
            Ok(delta) => ("", delta),
            Err(error) => ("-", error.duration()),
        };
        let elapsed = line
            .timestamp
            .monotonic
            .duration_since(origin.expect("non-empty history"));
        writeln!(
            out,
            "{sign}{}.{:03}\t{}.{:06}\t{:?}\t{}",
            wall.as_secs(),
            wall.subsec_millis(),
            elapsed.as_secs(),
            elapsed.subsec_micros(),
            line.direction,
            line.display(format)
        )?;
    }
    out.flush()?;
    if cancelled.is_closed() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "serial export cancelled",
        ));
    }
    Ok(())
}
