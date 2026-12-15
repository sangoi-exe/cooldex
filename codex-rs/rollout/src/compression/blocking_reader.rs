//! Runs a rollout scan on one blocking worker, with cancellation and one reader observation.
//! Consumers may stop early; canceled reads do not contribute an EOF, failure, or duration.

use std::io;
use std::io::BufRead;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;
use std::time::Instant;

use super::BlockingReader;
use super::ReadFailureSource;
use super::ReadMetrics;
use super::RolloutLineReader;
use super::RolloutLineReaderInner;
use super::open_rollout_line_reader;
use super::open_rollout_prefix_line_reader;

pub(crate) struct RawRolloutLine {
    pub(crate) text: String,
    pub(crate) byte_start: u64,
    pub(crate) byte_end: u64,
}

/// Opens a fresh reader and processes its lines on the shared blocking worker.
pub(crate) async fn read_rollout_lines<T, F>(path: &Path, read: F) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&mut dyn Iterator<Item = io::Result<String>>) -> io::Result<T> + Send + 'static,
{
    read_rollout_records(path, None, move |records| {
        read(&mut records.map(|record| record.map(|record| record.text)))
    })
    .await
}

/// Opens the native reader and processes decoded records with their original byte ranges.
pub(crate) async fn read_rollout_records<T, F>(
    path: &Path,
    decoded_byte_limit: Option<u64>,
    read: F,
) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&mut dyn Iterator<Item = io::Result<RawRolloutLine>>) -> io::Result<T>
        + Send
        + 'static,
{
    let reader = match decoded_byte_limit {
        Some(limit) => open_rollout_prefix_line_reader(path, limit).await?,
        None => open_rollout_line_reader(path).await?,
    };
    scan_open_records(reader, read).await
}

/// Merge-safety anchor: search already selected a physical part. Even a birth-file prefix
/// must not open the logical tail; its decoded offsets are local to this file.
pub(crate) async fn read_physical_records<T, F>(
    path: &Path,
    decoded_byte_limit: Option<u64>,
    read: F,
) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&mut dyn Iterator<Item = io::Result<RawRolloutLine>>) -> io::Result<T>
        + Send
        + 'static,
{
    let reader = super::open_line_reader(path, decoded_byte_limit, /*include_parts*/ false).await?;
    scan_open_records(reader, read).await
}

async fn scan_open_records<T, F>(reader: RolloutLineReader, read: F) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&mut dyn Iterator<Item = io::Result<RawRolloutLine>>) -> io::Result<T>
        + Send
        + 'static,
{
    let bounded = matches!(
        reader.inner,
        RolloutLineReaderInner::PlainPrefix(_) | RolloutLineReaderInner::BlockingPrefix(_)
    );
    let input: BlockingReader = match reader.inner {
        RolloutLineReaderInner::Plain(lines) => {
            // The fresh reader has no buffered data to preserve when converting the file.
            let file = lines.into_inner().into_inner().into_std().await;
            io::BufReader::new(Box::new(file))
        }
        RolloutLineReaderInner::PlainPrefix(lines) => {
            // The fresh prefix has no buffered data; retain its open file and remaining limit.
            let prefix = lines.into_inner().into_inner().into_blocking().await;
            io::BufReader::new(Box::new(prefix))
        }
        // Merge-safety anchor: preserve the opened decoder and prefix buffer when transferring the scan to its blocking worker.
        RolloutLineReaderInner::Blocking(Some(reader))
        | RolloutLineReaderInner::BlockingPrefix(Some(reader)) => reader,
        RolloutLineReaderInner::Blocking(None) | RolloutLineReaderInner::BlockingPrefix(None) => {
            return Err(io::Error::other("compressed rollout reader is busy"));
        }
    };
    scan_records(input, reader.metrics, bounded, read).await
}

/// Runs a consumer over measured lines, retaining metrics if the caller drops the future.
pub(super) async fn scan_lines<T, F>(
    reader: BlockingReader,
    metrics: ReadMetrics,
    scan: F,
) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&mut dyn Iterator<Item = io::Result<String>>) -> io::Result<T> + Send + 'static,
{
    scan_records(reader, metrics, false, move |records| {
        scan(&mut records.map(|record| record.map(|record| record.text)))
    })
    .await
}

async fn scan_records<T, F>(
    reader: BlockingReader,
    metrics: ReadMetrics,
    bounded: bool,
    scan: F,
) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&mut dyn Iterator<Item = io::Result<RawRolloutLine>>) -> io::Result<T>
        + Send
        + 'static,
{
    // Include the initial queue wait, as the per-line reader does, but exclude consumer work.
    let queued_at = Instant::now();
    let metrics = Arc::new(Mutex::new(metrics));
    let worker_metrics = Arc::clone(&metrics);
    let (stop, keep_running) = tokio::sync::oneshot::channel::<()>();
    let span = tracing::Span::current();
    let task = tokio::task::spawn_blocking(move || {
        let queue_duration = queued_at.elapsed();
        span.in_scope(|| {
            let mut metrics = worker_metrics
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            scan(&mut MeasuredRecords {
                reader,
                byte_offset: 0,
                bounded,
                metrics: &mut metrics,
                stop,
                queue_duration,
            })
        })
    });
    let result = task.await.map_err(|err| {
        let err = io::Error::other(err);
        metrics
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .failed("read", ReadFailureSource::TaskJoin, &err);
        err
    });
    drop(keep_running);
    result?
}

struct MeasuredRecords<'a> {
    reader: BlockingReader,
    byte_offset: u64,
    bounded: bool,
    metrics: &'a mut ReadMetrics,
    stop: tokio::sync::oneshot::Sender<()>,
    queue_duration: Duration,
}

impl Iterator for MeasuredRecords<'_> {
    type Item = io::Result<RawRolloutLine>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.stop.is_closed() {
            return None;
        }
        let started_at = Instant::now();
        let mut text = String::new();
        let line = match self.reader.read_line(&mut text) {
            Ok(0) => None,
            Ok(bytes) => {
                let byte_start = self.byte_offset;
                let byte_end = u64::try_from(bytes)
                    .ok()
                    .and_then(|bytes| byte_start.checked_add(bytes));
                Some(match byte_end {
                    Some(byte_end) => {
                        self.byte_offset = byte_end;
                        if text.ends_with('\n') {
                            text.pop();
                            if text.ends_with('\r') {
                                text.pop();
                            }
                        }
                        Ok(RawRolloutLine {
                            text,
                            byte_start,
                            byte_end,
                        })
                    }
                    None => Err(io::Error::other("rollout byte offset overflow")),
                })
            }
            Err(err) => Some(Err(err)),
        };
        if self.stop.is_closed() {
            return None;
        }
        let metrics = &mut self.metrics;
        metrics.duration = metrics
            .duration
            .saturating_add(std::mem::take(&mut self.queue_duration))
            .saturating_add(started_at.elapsed());
        metrics.reached_eof = line.is_none() && !self.bounded;
        match &line {
            Some(Ok(_)) => metrics.read_any_line = true,
            Some(Err(err)) => metrics.failed("read", ReadFailureSource::Stream, err),
            None => {}
        }
        line
    }
}

#[cfg(test)]
#[path = "blocking_reader_tests.rs"]
mod tests;
