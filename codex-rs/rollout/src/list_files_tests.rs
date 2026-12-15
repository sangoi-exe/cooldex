//! Candidate discovery in active and archived family directories.

use super::*;
use pretty_assertions::assert_eq;
use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::UNIX_EPOCH;
use tempfile::TempDir;

#[tokio::test]
async fn sibling_rollout_candidates_prioritize_first_ancestor_at_capacity() -> anyhow::Result<()> {
    let directory = TempDir::new()?;
    let thread_id = ThreadId::new();
    let thread = directory.path().join(thread_id.to_string());
    let child_id = RolloutId::new();
    let sibling_ids: Vec<_> = (0..=MAX_SIBLING_ROLLOUT_IDS)
        .map(|_| RolloutId::new())
        .collect();
    for rollout_id in sibling_ids.iter().copied().chain([child_id]) {
        let file_name = RolloutFileName::new(OffsetDateTime::UNIX_EPOCH, thread_id, rollout_id);
        let branch = thread.join(rollout_id.to_string());
        std::fs::create_dir_all(&branch)?;
        File::create(branch.join(file_name.render()?))?;
    }

    let initial = collect_sibling_rollout_ids(&thread, thread_id, child_id, sibling_ids[0]).await?;
    let omitted = sibling_ids
        .into_iter()
        .find(|id| !initial.contains(id))
        .expect("one sibling must exceed the candidate limit");
    let prioritized = collect_sibling_rollout_ids(&thread, thread_id, child_id, omitted).await?;

    assert_eq!(prioritized.len(), MAX_SIBLING_ROLLOUT_IDS);
    assert!(prioritized.contains(&omitted));
    Ok(())
}

#[tokio::test]
async fn dropping_scan_stops_directory_enumeration() -> anyhow::Result<()> {
    let root = TempDir::new()?;
    for name in ["first", "second"] {
        File::create(root.path().join(name))?;
    }
    let path = root.path().to_path_buf();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let visited = Arc::new(AtomicUsize::new(0));
    let worker_visited = Arc::clone(&visited);
    let task = tokio::spawn(run_scan(move |scan| {
        let mut started_tx = Some(started_tx);
        let result = collect_files(
            &path,
            |name, _| {
                worker_visited.fetch_add(1, Ordering::SeqCst);
                if let Some(started_tx) = started_tx.take() {
                    let _ = started_tx.send(());
                    resume_rx.recv().expect("resume scan");
                }
                Some(name.to_string())
            },
            scan,
        );
        let _ = finished_tx.send(result.as_ref().err().map(io::Error::kind));
        result
    }));
    started_rx.await?;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    resume_tx.send(())?;
    assert_eq!(
        (finished_rx.await?, visited.load(Ordering::SeqCst)),
        (Some(io::ErrorKind::Interrupted), 1),
    );
    Ok(())
}

#[tokio::test]
async fn candidates_use_active_mtime_and_only_discover_managed_birth_files() -> io::Result<()> {
    let root = TempDir::new()?;
    let id = Uuid::from_u128(1);
    let day = root.path().join("2026/09/26");
    let directory = day.join(format!("{id}/{id}/{id}"));
    let parts = directory.join("parts");
    std::fs::create_dir_all(&parts)?;
    let name = format!("rollout-2026-09-27T10-00-00-{id}.jsonl");
    let path = directory.join(&name);
    File::create(&path)?.set_modified(UNIX_EPOCH + Duration::from_secs(100))?;
    File::create(compression::compressed_rollout_path(&path))?;
    File::create(day.join(&name))?;
    File::create(parts.join(&name))?;
    File::create(directory.join("unrelated.jsonl"))?;
    std::fs::write(
        parts.join("head.json"),
        r#"{"number":1,"byte_start":2,"line_start":1,"ordinal_start":20,"window_id":"w"}"#,
    )?;
    File::create(parts.join("1.jsonl"))?.set_modified(UNIX_EPOCH + Duration::from_secs(200))?;
    File::create(parts.join("1.jsonl.zst"))?.set_modified(UNIX_EPOCH + Duration::from_secs(300))?;
    File::create(parts.join("2.jsonl"))?.set_modified(UNIX_EPOCH + Duration::from_secs(400))?;

    let candidates = collect_candidates(root.path()).await?;
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].id, id);
    assert_eq!(candidates[0].path, path);
    assert_eq!(
        candidates[0].updated_at,
        Some(OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(200))
    );
    Ok(())
}
