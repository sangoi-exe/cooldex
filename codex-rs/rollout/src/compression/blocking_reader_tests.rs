//! Exercises decoded record spans, prefix bounds, metrics, and scan cancellation.

use std::io;
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;

use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::MeasuredRecords;
use super::ReadMetrics;
use super::read_rollout_lines;
use super::read_rollout_records;
use super::scan_records;

#[tokio::test]
async fn raw_record_spans_and_prefixes_match_across_representations() -> anyhow::Result<()> {
    let home = TempDir::new()?;
    let contents = "α\r\n界🙂\ntail\r";
    for compressed in [false, true] {
        let path = home.path().join(format!("records-{compressed}.jsonl"));
        if compressed {
            std::fs::write(
                super::super::compressed_rollout_path(&path),
                zstd::stream::encode_all(contents.as_bytes(), 0)?,
            )?;
        } else {
            std::fs::write(&path, contents)?;
        }

        let records = read_rollout_records(&path, None, |records| {
            records
                .map(|record| {
                    record.map(|record| (record.text, record.byte_start, record.byte_end))
                })
                .collect::<io::Result<Vec<_>>>()
        })
        .await?;
        assert_eq!(
            records,
            vec![
                ("α".to_string(), 0, 4),
                ("界🙂".to_string(), 4, 12),
                ("tail\r".to_string(), 12, 17),
            ]
        );
        let lines =
            read_rollout_lines(&path, |lines| lines.collect::<io::Result<Vec<_>>>()).await?;
        assert_eq!(lines, vec!["α", "界🙂", "tail\r"]);

        let prefix = read_rollout_records(&path, Some(12), |records| {
            records
                .map(|record| {
                    record.map(|record| (record.text, record.byte_start, record.byte_end))
                })
                .collect::<io::Result<Vec<_>>>()
        })
        .await?;
        assert_eq!(prefix, records[..2]);
        let partial = read_rollout_records(&path, Some(3), |records| {
            records
                .map(|record| {
                    record.map(|record| (record.text, record.byte_start, record.byte_end))
                })
                .collect::<io::Result<Vec<_>>>()
        })
        .await?;
        assert_eq!(partial, vec![("α\r".to_string(), 0, 3)]);
        let empty = read_rollout_records(&path, Some(0), |records| {
            records
                .collect::<io::Result<Vec<_>>>()
                .map(|records| records.len())
        })
        .await?;
        assert_eq!(empty, 0);

        let short = read_rollout_records(&path, Some(contents.len() as u64 + 1), |records| {
            records.collect::<io::Result<Vec<_>>>().map(|_| ())
        })
        .await
        .unwrap_err();
        assert_eq!(short.kind(), io::ErrorKind::UnexpectedEof);
        let split = read_rollout_records(&path, Some(1), |records| {
            records.collect::<io::Result<Vec<_>>>().map(|_| ())
        })
        .await
        .unwrap_err();
        assert_eq!(split.kind(), io::ErrorKind::InvalidData);
    }
    Ok(())
}

#[test]
fn bounded_record_exhaustion_is_not_reported_as_physical_eof() -> io::Result<()> {
    for bounded in [false, true] {
        let mut metrics = ReadMetrics::default();
        let (stop, _receiver) = tokio::sync::oneshot::channel();
        {
            let reader = Box::new(io::Cursor::new(b"first\n")) as Box<dyn Read + Send>;
            let mut records = MeasuredRecords {
                reader: io::BufReader::new(reader),
                byte_offset: 0,
                bounded,
                metrics: &mut metrics,
                stop,
                queue_duration: Duration::ZERO,
            };
            assert_eq!(records.next().expect("first record")?.text, "first");
            assert!(records.next().is_none());
        }
        assert!(metrics.read_any_line);
        assert_eq!(metrics.reached_eof, !bounded);
    }
    Ok(())
}

#[tokio::test]
async fn bounded_records_stop_before_an_incomplete_zstd_frame() -> anyhow::Result<()> {
    let home = TempDir::new()?;
    let path = home.path().join("frames.jsonl.zst");
    let contents = b"first\nsecond\n";
    let mut frames = zstd::stream::encode_all(contents.as_slice(), 0)?;
    frames.push(0x28);
    std::fs::write(&path, frames)?;

    let count = read_rollout_records(&path, Some(contents.len() as u64), |records| {
        records
            .collect::<io::Result<Vec<_>>>()
            .map(|records| records.len())
    })
    .await?;
    assert_eq!(count, 2);
    let err = read_rollout_records(&path, None, |records| {
        records.collect::<io::Result<Vec<_>>>().map(|_| ())
    })
    .await
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    Ok(())
}

struct PausedRead {
    contents: io::Cursor<&'static [u8]>,
    started: Option<tokio::sync::oneshot::Sender<()>>,
    resume: std::sync::mpsc::Receiver<()>,
    finished: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Read for PausedRead {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let Some(started) = self.started.take() {
            let _ = started.send(());
            self.resume.recv().map_err(io::Error::other)?;
        }
        self.contents.read(buffer)
    }
}

impl Drop for PausedRead {
    fn drop(&mut self) {
        if let Some(finished) = self.finished.take() {
            let _ = finished.send(());
        }
    }
}

#[tokio::test]
async fn cancellation_during_read_does_not_deliver_the_record() -> anyhow::Result<()> {
    let (started, waiting) = tokio::sync::oneshot::channel();
    let (resume, paused) = std::sync::mpsc::channel();
    let (finished, done) = tokio::sync::oneshot::channel();
    let reader = Box::new(PausedRead {
        contents: io::Cursor::new(b"first\n".as_slice()),
        started: Some(started),
        resume: paused,
        finished: Some(finished),
    }) as Box<dyn Read + Send>;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let task = tokio::spawn(scan_records(
        io::BufReader::new(reader),
        ReadMetrics::default(),
        /*bounded*/ false,
        move |lines| {
            for line in lines {
                line?;
                seen.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        },
    ));
    waiting.await?;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    resume.send(())?;
    done.await?;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn cancelling_full_scan_stops_before_the_next_record() -> anyhow::Result<()> {
    let home = TempDir::new()?;
    let path = home.path().join("rollout.jsonl");
    std::fs::write(&path, "first\nsecond\n")?;
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (continue_tx, continue_rx) = std::sync::mpsc::channel();
    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        read_rollout_lines(&path, move |lines| {
            assert_eq!(lines.next().transpose()?, Some("first".to_string()));
            let _ = started_tx.send(());
            continue_rx.recv().map_err(io::Error::other)?;
            let _ = finished_tx.send(lines.next().transpose());
            Ok(())
        })
        .await
    });
    started_rx.await?;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    continue_tx.send(())?;
    assert_eq!(finished_rx.await??, None);
    Ok(())
}
