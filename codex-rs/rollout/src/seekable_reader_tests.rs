use std::cell::Cell;
use std::fs;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;

use pretty_assertions::assert_eq;

use super::*;
use crate::segments::SealedStart;
use crate::segments::publish_part;

fn three_parts(home: &Path) -> io::Result<std::path::PathBuf> {
    let id = "019ff1a2-b3c4-7d5e-8f60-112233445566";
    let branch = home.join(id);
    fs::create_dir(&branch)?;
    let anchor = branch.join(format!("rollout-2026-08-11T18-42-07-{id}.jsonl"));
    fs::write(&anchor, "α\r\n")?;
    let mut previous = Part::first();
    for (number, byte_start, text) in [(1, 4, "界🙂\n"), (2, 12, "tail\n")] {
        let next = Part {
            number,
            byte_start,
            line_start: number,
            ordinal_start: Some(number),
            window_id: None,
        };
        let mut staged = tempfile::NamedTempFile::new_in(&branch)?;
        staged.write_all(text.as_bytes())?;
        let sealed = SealedStart::scan_plain(&anchor, &previous)?;
        drop(publish_part(&anchor, &sealed, &next, staged)?);
        previous = next;
    }
    Ok(anchor)
}

#[tokio::test]
async fn segmented_bytes_positions_and_strict_prefixes_survive_compression() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let anchor = three_parts(home.path())?;
    let middle = Part::head(&anchor)?.at(&anchor, 1)?.path(&anchor);
    fs::write(
        middle.with_extension("jsonl.zst"),
        zstd::stream::encode_all(fs::File::open(&middle)?, 0)?,
    )?;
    fs::remove_file(&middle)?;
    let expected = "α\r\n界🙂\ntail\n".as_bytes();
    let mut reader = open_rollout_seekable_reader(&anchor, || false)?;
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    assert_eq!(bytes, expected);
    assert_eq!(reader.seek(SeekFrom::End(-7))?, 10);
    let mut chunk = [0; 5];
    reader.read_exact(&mut chunk)?;
    assert_eq!(chunk, expected[10..15]);
    assert_eq!(reader.seek(SeekFrom::Current(-13))?, 2);
    reader.read_exact(&mut chunk)?;
    assert_eq!(chunk, expected[2..7]);
    assert_eq!(
        read_rollout_prefix(&anchor, 12)?,
        Some(expected[..12].to_vec())
    );
    assert!(rollout_contains_prefix(&anchor, 12, || false)?);
    assert!(rollout_contains_prefix(&anchor, 17, || false)?);
    assert!(!rollout_contains_prefix(&anchor, 18, || false)?);

    let records = crate::compression::read_rollout_records(&anchor, None, |records| {
        records
            .map(|line| line.map(|line| (line.text, line.byte_start, line.byte_end)))
            .collect::<io::Result<Vec<_>>>()
    })
    .await?;
    assert_eq!(
        records,
        vec![
            ("α".to_owned(), 0, 4),
            ("界🙂".to_owned(), 4, 12),
            ("tail".to_owned(), 12, 17),
        ]
    );
    let mut lines = crate::open_rollout_prefix_line_reader(&anchor, 12).await?;
    assert_eq!(lines.next_line().await?.as_deref(), Some("α"));
    assert_eq!(lines.next_line().await?.as_deref(), Some("界🙂"));
    assert_eq!(lines.next_line().await?, None);
    lines.finish_prefix().await?;
    let short = crate::open_rollout_prefix_line_reader(&anchor, 18).await?;
    assert_eq!(
        short.finish_prefix().await.unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
    assert!(!middle.exists());
    Ok(())
}

#[test]
fn tail_and_birth_reads_skip_damaged_middle_but_crossing_it_fails() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let anchor = three_parts(home.path())?;
    let head = Part::head(&anchor)?;
    let middle = head.at(&anchor, 1)?.path(&anchor);
    fs::write(&middle, "x\n")?;
    let mut reader = open_rollout_seekable_reader(&anchor, || false)?;
    fs::OpenOptions::new()
        .append(true)
        .open(head.path(&anchor))?
        .write_all(b"later\n")?;
    assert_eq!(reader.seek(SeekFrom::End(-5))?, 12);
    let mut tail = String::new();
    reader.read_to_string(&mut tail)?;
    assert_eq!(tail, "tail\n");
    reader.rewind()?;
    assert_eq!(
        reader.read_to_end(&mut Vec::new()).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
    drop(reader);
    fs::remove_file(&middle)?;
    fs::write(middle.with_extension("jsonl.zst"), b"invalid frame")?;
    assert_eq!(rollout_decoded_len(&anchor, || false)?, 23);
    let active = head.path(&anchor);
    fs::write(
        active.with_extension("jsonl.zst"),
        zstd::bulk::compress(b"tail\nlater\n", 3)?,
    )?;
    fs::remove_file(active)?;
    assert_eq!(rollout_decoded_len(&anchor, || false)?, 23);
    assert_eq!(
        read_rollout_prefix(&anchor, 4)?,
        Some("α\r\n".as_bytes().to_vec())
    );
    let mut reader = open_rollout_seekable_reader(&anchor, || false)?;
    reader.seek(SeekFrom::Start(12))?;
    tail.clear();
    reader.read_to_string(&mut tail)?;
    assert_eq!(tail, "tail\nlater\n");
    reader.rewind()?;
    assert!(reader.read_to_end(&mut Vec::new()).is_err());
    Ok(())
}

#[tokio::test]
async fn streams_keep_their_open_tail_across_publication_and_compression() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let anchor = three_parts(home.path())?;
    let head = Part::head(&anchor)?;
    let mut bytes = open_rollout_seekable_reader(&anchor, || false)?;
    let mut lines = crate::open_rollout_line_reader(&anchor).await?;
    let next = Part {
        number: 3,
        byte_start: 17,
        line_start: 3,
        ordinal_start: Some(3),
        window_id: None,
    };
    let mut staged = tempfile::NamedTempFile::new_in(anchor.parent().expect("branch"))?;
    staged.write_all(b"new\n")?;
    let sealed = SealedStart::scan_plain(&anchor, &head)?;
    drop(publish_part(&anchor, &sealed, &next, staged)?);
    let old = head.path(&anchor);
    fs::write(
        old.with_extension("jsonl.zst"),
        zstd::stream::encode_all(fs::File::open(&old)?, 0)?,
    )?;
    fs::remove_file(old)?;
    let mut original = String::new();
    bytes.read_to_string(&mut original)?;
    assert_eq!(original, "α\r\n界🙂\ntail\n");
    let mut observed = Vec::new();
    while let Some(line) = lines.next_line().await? {
        observed.push(line);
    }
    assert_eq!(observed, vec!["α", "界🙂", "tail"]);
    assert_eq!(
        read_rollout_prefix(&anchor, 100)?,
        Some("α\r\n界🙂\ntail\nnew\n".as_bytes().to_vec())
    );
    Ok(())
}

#[tokio::test]
async fn dropping_the_caller_stops_compressed_materialization() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("rollout.jsonl.zst");
    let original = vec![b'x'; 1024 * 1024];
    let compressed = zstd::stream::encode_all(original.as_slice(), /*level*/ 3)?;
    fs::write(&path, &compressed)?;

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let read_path = path.clone();
    let task = tokio::spawn(async move {
        let (stop, keep_running) = tokio::sync::oneshot::channel::<()>();
        let worker = tokio::task::spawn_blocking(move || {
            let checks = Cell::new(0);
            let started = Cell::new(Some(started_tx));
            let result = open_rollout_seekable_reader(&read_path, || {
                checks.set(checks.get() + 1);
                // Check on open and around the first source read and decoded chunk.
                // Pause after that chunk so a check only before decompression cannot pass.
                if checks.get() >= 5
                    && let Some(started) = started.take()
                {
                    let _ = started.send(());
                    let _ = resume_rx.recv();
                }
                stop.is_closed()
            });
            let _ = finished_tx.send(result.err().map(|error| error.kind()));
        });
        let result = worker.await;
        drop(keep_running);
        result
    });

    started_rx.await?;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    resume_tx.send(())?;
    assert_eq!(finished_rx.await?, Some(io::ErrorKind::Other));
    assert_eq!(fs::read(&path)?, compressed);
    assert!(!path.with_extension("").exists());
    Ok(())
}

#[test]
fn cancellation_stops_compressed_input_and_output() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("rollout.jsonl.zst");
    let original = vec![b'x'; 1024 * 1024];
    let mut skippable = 0x184D2A50_u32.to_le_bytes().to_vec();
    skippable.extend((original.len() as u32).to_le_bytes());
    skippable.extend(&original);
    // Exercise many input reads with no output, and many output reads from little input.
    for bytes in [
        skippable,
        zstd::stream::encode_all(original.as_slice(), /*level*/ 3)?,
    ] {
        fs::write(&path, bytes)?;
        drop(open_rollout_seekable_reader(&path, || false)?);
        let checks = Cell::new(0);
        let cancelled = || checks.replace(checks.get() + 1) >= 10;
        assert!(open_rollout_seekable_reader(&path, cancelled).is_err());
        checks.set(0);
        assert!(rollout_contains_prefix(&path, original.len() as u64, cancelled).is_err());
        checks.set(0);
        assert!(rollout_decoded_len(&path, cancelled).is_err());
    }
    // The same output fits in one small sized frame. Its length must be available
    // within the cancellation budget that interrupted streaming the unsized frame.
    fs::write(&path, zstd::bulk::compress(&original, 3)?)?;
    let checks = Cell::new(0);
    assert_eq!(
        rollout_decoded_len(&path, || checks.replace(checks.get() + 1) >= 10)?,
        original.len() as u64
    );
    Ok(())
}

#[test]
fn read_snapshots_preserve_bytes_and_report_cancellation() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("rollout.jsonl");
    let compressed = path.with_extension("jsonl.zst");
    let original = "first\r\nsecond 🦀\nthird\n".as_bytes();
    fs::write(
        &compressed,
        zstd::stream::encode_all(original, /*level*/ 3)?,
    )?;

    let cancelled = Cell::new(false);
    let is_cancelled = || cancelled.get();
    let mut reader = open_rollout_seekable_reader(&path, is_cancelled)?;
    // The retained snapshot must remain valid after another caller materializes the logical path.
    fs::write(&path, b"replacement\n")?;
    fs::remove_file(&compressed)?;
    reader.seek(SeekFrom::Start(7))?;
    let mut suffix = Vec::new();
    reader.read_to_end(&mut suffix)?;
    assert_eq!(suffix, original[7..]);

    let mut current = Vec::new();
    open_rollout_seekable_reader(&compressed, || false)?.read_to_end(&mut current)?;
    assert_eq!(current, b"replacement\n");

    let mut plain_snapshot = open_rollout_seekable_reader(&path, is_cancelled)?;
    fs::write(
        &compressed,
        zstd::stream::encode_all(current.as_slice(), /*level*/ 3)?,
    )?;
    fs::remove_file(&path)?;
    let mut retained = Vec::new();
    plain_snapshot.read_to_end(&mut retained)?;
    assert_eq!(retained, current);
    reader.rewind()?;
    plain_snapshot.rewind()?;
    cancelled.set(true);
    for mut reader in [reader, plain_snapshot] {
        assert_eq!(
            reader.read_to_end(&mut Vec::new()).unwrap_err().kind(),
            io::ErrorKind::Other
        );
        assert_eq!(reader.rewind().unwrap_err().kind(), io::ErrorKind::Other);
    }
    Ok(())
}

#[test]
fn prefix_bounds_support_sized_unsized_and_concatenated_frames() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("rollout.jsonl.zst");
    let first = "first 🦀\n".as_bytes();
    let second = b"second\n";
    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), /*level*/ 3)?;
    encoder.set_pledged_src_size(Some(first.len() as u64))?;
    encoder.write_all(first)?;
    let sized = encoder.finish()?;
    let without_size = zstd::stream::encode_all(first, /*level*/ 3)?;
    let mut concatenated = sized.clone();
    concatenated.extend(zstd::stream::encode_all(
        second.as_slice(),
        /*level*/ 3,
    )?);

    for (compressed, expected) in [
        (sized, first.to_vec()),
        (without_size, first.to_vec()),
        (concatenated, [first, second].concat()),
    ] {
        fs::write(&path, compressed)?;
        assert_eq!(rollout_decoded_len(&path, || false)?, expected.len() as u64);
        let contains = |end| rollout_contains_prefix(&path, end, || false);
        assert!(contains(first.len() as u64)?);
        assert!(contains(expected.len() as u64)?);
        assert!(!contains(expected.len() as u64 + 1)?);
        let mut actual = Vec::new();
        open_rollout_seekable_reader(&path, || false)?.read_to_end(&mut actual)?;
        assert_eq!(actual, expected);
        assert!(!path.with_extension("").exists());
    }
    fs::OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(b"invalid")?;
    assert!(rollout_decoded_len(&path, || false).is_err());
    Ok(())
}
