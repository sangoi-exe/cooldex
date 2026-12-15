//! Candidate discovery in active and archived collections.

use super::*;
use pretty_assertions::assert_eq;
use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::UNIX_EPOCH;
use tempfile::TempDir;

#[test]
fn layout_admits_only_native_birth_paths_in_their_collection() {
    let sessions = Path::new("home/sessions");
    let archived = Path::new("home/archived_sessions");
    let family = Uuid::from_u128(1);
    let owner = Uuid::from_u128(2);
    let branch = Uuid::from_u128(3);
    let name = format!("rollout-2026-03-01T12-34-56-{owner}_{branch}.jsonl.zst");
    let nested = format!("2026/02/28/{family}/{owner}/{branch}/{name}");
    for root in [sessions, archived] {
        assert_eq!(
            managed_rollout_layout(root, &root.join(&nested)),
            Some(ManagedRolloutLayout::Family)
        );
    }
    let dated = format!("2026/02/28/{name}");
    assert_eq!(
        managed_rollout_layout(sessions, &sessions.join(&dated)),
        Some(ManagedRolloutLayout::Monolith)
    );
    assert_eq!(
        managed_rollout_layout(archived, &archived.join(&name)),
        Some(ManagedRolloutLayout::Monolith)
    );
    assert_eq!(
        managed_rollout_layout(archived, &archived.join(&dated)),
        None
    );
    assert_eq!(
        managed_rollout_layout(sessions, &archived.join(&name)),
        None
    );
    for invalid in [
        name.clone(),
        format!("2026/02/29/{name}"),
        format!("2026/2/28/{name}"),
        format!("2026/02/28/.pending/{name}"),
        format!("2026/02/28/{family}/{branch}/{owner}/{name}"),
        format!("2026/02/28/{family}/{owner}/{branch}/parts/1.jsonl"),
        format!("2026/02/28/{family}/{owner}/{branch}/parts/{name}"),
        format!("2026/02/28/rollout-2026-03-01T12-34-56-{owner}_{owner}.jsonl"),
        format!("{dated}.pending.jsonl"),
    ] {
        assert_eq!(
            managed_rollout_layout(sessions, &sessions.join(&invalid)),
            None,
            "{invalid}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn monolith_discovery_ignores_symlinked_files_and_directories() -> io::Result<()> {
    let home = TempDir::new()?;
    let sessions = home.path().join("sessions");
    let day = sessions.join("2025/01/01");
    std::fs::create_dir_all(&day)?;
    let id = ThreadId::new();
    let name = format!("rollout-2025-01-01T12-34-56-{id}.jsonl");
    let outside = home.path().join(&name);
    File::create(&outside)?;
    std::os::unix::fs::symlink(&outside, day.join(&name))?;
    std::os::unix::fs::symlink(home.path(), sessions.join("2025/01/02"))?;
    assert!(
        collect_candidates(&sessions, ThreadSortKey::CreatedAt, None, MAX_SCAN_FILES)
            .await?
            .0
            .is_empty()
    );
    assert_eq!(
        crate::find_rollout_path_by_rollout_id(home.path(), id).await?,
        None
    );
    Ok(())
}

#[tokio::test]
async fn conversion_scan_retains_unreadable_edits_and_conflicting_layouts() -> io::Result<()> {
    let home = TempDir::new()?;
    let root = home.path().join("sessions");
    let day = root.join("2025/01/03");
    let owner = ThreadId::new();
    let edit = ThreadId::new();
    let branch = day.join(format!("{owner}/{owner}/{owner}"));
    std::fs::create_dir_all(&branch)?;
    let birth = format!("rollout-2025-01-03T12-00-00-{owner}.jsonl");
    let original = day.join(&birth);
    let duplicate = branch.join(&birth);
    let replacement = day.join(format!(
        "rollout-2025-01-03T13-00-00-{owner}_{edit}.jsonl.zst"
    ));
    let unrelated = day.join(format!("rollout-2025-01-03T14-00-00-{edit}.jsonl"));
    for path in [&original, &duplicate, &replacement, &unrelated] {
        File::create(path)?;
    }
    File::create(compression::compressed_rollout_path(&original))?;
    let mut actual = crate::managed_thread_rollouts(&root, owner).await?;
    actual.sort();
    let mut expected = vec![original, duplicate, replacement];
    expected.sort();
    assert_eq!(actual, expected);
    Ok(())
}

#[tokio::test]
async fn sibling_rollout_candidates_prioritize_first_ancestor_at_capacity() -> anyhow::Result<()> {
    let directory = TempDir::new()?;
    let thread_id = ThreadId::new();
    let root = directory.path().join("sessions");
    let thread = root.join(format!("2025/01/03/{thread_id}/{thread_id}"));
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

    let initial =
        collect_sibling_rollout_ids(&root, &thread, thread_id, child_id, sibling_ids[0]).await?;
    let omitted = sibling_ids
        .into_iter()
        .find(|id| !initial.contains(id))
        .expect("one sibling must exceed the candidate limit");
    let prioritized =
        collect_sibling_rollout_ids(&root, &thread, thread_id, child_id, omitted).await?;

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
        let result = visit_entries(&path, scan, |_| {
            worker_visited.fetch_add(1, Ordering::SeqCst);
            if let Some(started_tx) = started_tx.take() {
                let _ = started_tx.send(());
                resume_rx.recv().expect("resume scan");
            }
            Ok(())
        });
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
async fn capped_scan_counts_edits_beyond_the_page_and_advances_by_birth() -> io::Result<()> {
    let home = TempDir::new()?;
    let root = home.path().join("sessions");
    let owner = Uuid::from_u128(1);
    let second = Uuid::from_u128(2);
    let first = Uuid::from_u128(3);
    for (day, id) in [(4, owner), (3, first), (2, second), (1, owner)] {
        let directory = root.join(format!("2025/01/0{day}"));
        std::fs::create_dir_all(&directory)?;
        let suffix = if day == 1 {
            format!("_{second}")
        } else {
            String::new()
        };
        File::create(directory.join(format!(
            "rollout-2025-01-0{day}T12-00-00-{id}{suffix}.jsonl"
        )))?;
    }
    for key in [ThreadSortKey::CreatedAt, ThreadSortKey::UpdatedAt] {
        let (page, scanned) = collect_candidates(&root, key, None, 2).await?;
        assert_eq!(scanned, 2);
        assert_eq!(page.len(), 2);
        assert!(page.iter().any(|birth| birth.id == owner && !birth.unique));
        assert!(page.iter().any(|birth| birth.id == first && birth.unique));
    }
    let anchor = AnchorState {
        ts: time::macros::datetime!(2025-01-03 12:00 UTC),
        id: Some(first),
    };
    let (page, _) = collect_candidates(&root, ThreadSortKey::CreatedAt, Some(anchor), 2).await?;
    assert!(page.iter().any(|birth| birth.id == second && birth.unique));
    assert!(page.iter().any(|birth| birth.id == owner && !birth.unique));
    Ok(())
}

#[tokio::test]
async fn candidates_use_active_mtime_and_only_discover_managed_birth_files() -> io::Result<()> {
    let root = TempDir::new()?;
    let id = Uuid::from_u128(1);
    let sessions = root.path().join(crate::SESSIONS_SUBDIR);
    let day = sessions.join("2026/09/26");
    let directory = day.join(format!("{id}/{id}/{id}"));
    let parts = directory.join("parts");
    std::fs::create_dir_all(&parts)?;
    let name = format!("rollout-2026-09-27T10-00-00-{id}.jsonl");
    let path = directory.join(&name);
    File::create(&path)?.set_modified(UNIX_EPOCH + Duration::from_secs(100))?;
    File::create(compression::compressed_rollout_path(&path))?;
    File::create(sessions.join(&name))?;
    File::create(parts.join(&name))?;
    File::create(directory.join("unrelated.jsonl"))?;
    std::fs::write(
        parts.join("head.json"),
        r#"{"number":1,"byte_start":2,"line_start":1,"ordinal_start":20,"window_id":"w"}"#,
    )?;
    File::create(parts.join("1.jsonl"))?.set_modified(UNIX_EPOCH + Duration::from_secs(200))?;
    File::create(parts.join("1.jsonl.zst"))?.set_modified(UNIX_EPOCH + Duration::from_secs(300))?;
    File::create(parts.join("2.jsonl"))?.set_modified(UNIX_EPOCH + Duration::from_secs(400))?;

    let (candidates, _) =
        collect_candidates(&sessions, ThreadSortKey::UpdatedAt, None, MAX_SCAN_FILES).await?;
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].id, id);
    assert_eq!(candidates[0].path, path);
    assert_eq!(
        candidates[0].updated_at,
        Some(OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(200))
    );
    Ok(())
}
