//! Exercises compression through local-store ownership, including detached recorder work.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use std::time::SystemTime;

use codex_protocol::ThreadId;
use codex_protocol::protocol::ThreadMemoryMode;
use codex_rollout::RolloutRecorder;
use codex_rollout::WriterLockCoordinator;
use pretty_assertions::assert_eq;
use serde_json::json;
use tempfile::TempDir;
use uuid::Uuid;

use super::LocalThreadStore;
use super::test_support::checkpoint;
use super::test_support::test_config;
use super::test_support::user_message_item;
use super::test_support::write_session_file;
use crate::ForkBoundary;
use crate::LoadThreadHistoryParams;
use crate::PrepareForkParams;
use crate::ResumeThreadParams;
use crate::ThreadMetadataPatch;
use crate::ThreadPersistenceMetadata;
use crate::ThreadStore;
use crate::UpdateThreadMetadataParams;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn fixture() -> TestResult<(TempDir, ThreadId, PathBuf)> {
    let home = TempDir::new()?;
    let id = Uuid::new_v4();
    let path = write_session_file(home.path(), "2025-01-03T12-00-00", id)?;
    Ok((home, ThreadId::from_string(&id.to_string())?, path))
}

fn age(path: &Path) -> TestResult<()> {
    fs::OpenOptions::new().write(true).open(path)?.set_times(
        fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(8 * 86400)),
    )?;
    Ok(())
}

fn resume(thread_id: ThreadId, path: &Path, home: &Path) -> ResumeThreadParams {
    ResumeThreadParams {
        history_revision: None,
        thread_id,
        rollout_path: Some(path.to_path_buf()),
        history: None,
        include_archived: true,
        metadata: ThreadPersistenceMetadata {
            cwd: Some(home.to_path_buf()),
            model_provider: "test-provider".into(),
            memory_mode: ThreadMemoryMode::Enabled,
        },
    }
}

async fn wait_until(ready: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("background file work completes");
}

async fn compress(home: &Path) -> TestResult<()> {
    let marker = home.join(".tmp/rollout-compression.lock");
    if marker.exists() {
        fs::remove_file(&marker)?;
    }
    codex_rollout::spawn_rollout_compression_worker(
        home.to_path_buf(),
        codex_rollout::RolloutCompressionTrigger::Startup,
    );
    // The marker proves startup; the maintenance lock proves every blocking job finished.
    wait_until(|| {
        marker.exists()
            && codex_rollout::try_acquire_rollout_maintenance_lock(home)
                .unwrap()
                .is_some()
    })
    .await;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn idle_recorder_retains_stable_thread_ownership_after_store_drop() -> TestResult<()> {
    let (home, thread_id, old_path) = fixture()?;
    let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
    // Merge-safety anchor: a replacement has a distinct branch, but every part shares the original thread lock.
    let branch_id = Uuid::new_v4();
    let branch = old_path
        .parent()
        .unwrap()
        .with_file_name(branch_id.to_string());
    fs::create_dir(&branch)?;
    let path = branch.join(format!(
        "rollout-2025-01-03T12-00-00-{thread_id}_{branch_id}.jsonl"
    ));
    fs::rename(old_path, &path)?;
    let cold = write_session_file(home.path(), "2025-01-03T12-00-01", Uuid::new_v4())?;
    age(&cold)?;
    store
        .resume_thread(resume(thread_id, &path, home.path()))
        .await?;
    let recorder = store
        .live_recorders
        .lock()
        .await
        .get(&thread_id)
        .unwrap()
        .recorder
        .clone();
    drop(store);
    recorder
        .install_compaction(&checkpoint(home.path())?)
        .await?;
    let active = codex_rollout::active_rollout_path(&path)?;
    age(&path)?;
    age(&active)?;
    let (mut expected, _, _) = RolloutRecorder::load_rollout_items(&path).await?;
    compress(home.path()).await?;
    assert!(path.exists());
    assert!(active.exists());
    assert!(!path.with_extension("jsonl.zst").exists());
    assert!(cold.with_extension("jsonl.zst").exists());

    let message = user_message_item(thread_id, "acknowledged write");
    recorder
        .record_canonical_items(std::slice::from_ref(&message))
        .await?;
    drop(recorder);
    let locks = Arc::new(WriterLockCoordinator::new(home.path()));
    // No yield since enqueueing: only the background task can own the pending write now.
    assert!(
        matches!(locks.acquire(thread_id), Err(err) if err.kind() == std::io::ErrorKind::WouldBlock)
    );
    wait_until(|| locks.acquire(thread_id).is_ok()).await;
    expected.push(message);
    compress(home.path()).await?;
    assert!(!path.exists());
    assert!(active.exists(), "the appended tail is still fresh");
    age(&active)?;
    compress(home.path()).await?;
    assert!(!active.exists());
    assert!(active.with_extension("jsonl.zst").exists());
    let offline = user_message_item(thread_id, "offline append");
    codex_rollout::append_rollout_item_to_path(&path, &offline).await?;
    assert!(!path.exists(), "append must not materialize the birth file");
    assert!(active.exists());
    expected.push(offline);
    let (actual, _, _) = RolloutRecorder::load_rollout_items(&path).await?;
    assert_eq!(json!(actual), json!(expected));
    Ok(())
}

#[tokio::test]
async fn live_reference_freezes_user_history_across_compressed_birth_and_plain_tail() -> TestResult
{
    let (home, thread_id, path) = fixture()?;
    let config = test_config(home.path());
    let db = codex_state::StateRuntime::init(
        config.sqlite.clone(),
        config.default_model_provider_id.clone(),
    )
    .await?;
    let store = LocalThreadStore::new(config, Some(db));
    let resume_source = || store.resume_thread(resume(thread_id, &path, home.path()));
    resume_source().await?;
    let recorder = store.live_recorders.lock().await[&thread_id]
        .recorder
        .clone();
    recorder
        .install_compaction(&checkpoint(home.path())?)
        .await?;
    drop(recorder);
    store.shutdown_thread(thread_id).await?;
    let birth = fs::read(&path)?;
    let anchor = path.canonicalize()?;
    let tail = codex_rollout::active_rollout_path(&path)?;
    fs::write(
        path.with_extension("jsonl.zst"),
        zstd::encode_all(birth.as_slice(), 0)?,
    )?;
    fs::remove_file(&path)?;
    assert!(tail.exists());
    resume_source().await?;
    assert!(!path.exists());
    let recorder = store.live_recorders.lock().await[&thread_id]
        .recorder
        .clone();
    assert_eq!(recorder.rollout_path(), anchor.as_path());
    let input = user_message_item(thread_id, "live user input after checkpoint");
    let append = recorder
        .record_canonical_items_and_flush(std::slice::from_ref(&input))
        .await?;
    let expected = [birth, fs::read(&tail)?].concat();
    let reference = store
        .prepare_fork(PrepareForkParams {
            thread_id,
            boundary: ForkBoundary::Latest,
        })
        .await?;
    let frozen = reference.history_base.expect("frozen reference");
    assert_eq!(frozen.thread_id, thread_id);
    assert_eq!(frozen.end_byte_offset, expected.len() as u64);
    assert_eq!(
        frozen.end_ordinal_exclusive,
        append.records[0].ordinal.unwrap() + 1
    );
    assert!(path.exists());
    recorder
        .record_canonical_items_and_flush(&[user_message_item(thread_id, "later input")])
        .await?;
    let mut retained = Vec::new();
    codex_rollout::open_rollout_seekable_reader(&path, || false)?
        .take(frozen.end_byte_offset)
        .read_to_end(&mut retained)?;
    assert_eq!(retained, expected);
    let last = retained
        .split_inclusive(|byte| *byte == b'\n')
        .next_back()
        .unwrap();
    assert_eq!(
        json!(codex_rollout::parse_rollout_line_bytes(last)?.item),
        json!(input)
    );
    drop(reference);
    store.shutdown_thread(thread_id).await?;
    Ok(())
}

#[tokio::test]
async fn metadata_updates_leave_compressed_history_unchanged_on_resume() -> TestResult<()> {
    let (home, thread_id, path) = fixture()?;
    let config = test_config(home.path());
    let db = codex_state::StateRuntime::init(
        config.sqlite.clone(),
        config.default_model_provider_id.clone(),
    )
    .await?;
    let owner = LocalThreadStore::new(config.clone(), Some(db.clone()));
    owner
        .resume_thread(resume(thread_id, &path, home.path()))
        .await?;
    let competitor = LocalThreadStore::new(config, Some(db.clone()));
    let mut patch = UpdateThreadMetadataParams {
        thread_id,
        include_archived: true,
        patch: ThreadMetadataPatch {
            memory_mode: Some(ThreadMemoryMode::Enabled),
            ..Default::default()
        },
    };
    owner.update_thread_metadata(patch.clone()).await?;
    let original = fs::read(&path)?;
    patch.patch.memory_mode = Some(ThreadMemoryMode::Disabled);
    competitor.update_thread_metadata(patch.clone()).await?;
    assert_eq!(
        db.get_thread_memory_mode(thread_id).await?.as_deref(),
        Some("disabled")
    );
    owner.shutdown_thread(thread_id).await?;
    assert_eq!(fs::read(&path)?, original);

    age(&path)?;
    compress(home.path()).await?;
    let snapshot = competitor
        .load_history(LoadThreadHistoryParams {
            thread_id,
            include_archived: true,
        })
        .await?;
    let history = Arc::new(snapshot.items);
    let resumed = competitor
        .resume_thread(ResumeThreadParams {
            history: Some(Arc::clone(&history)),
            history_revision: snapshot.revision,
            ..resume(thread_id, &path, home.path())
        })
        .await?;
    assert!(Arc::ptr_eq(&history, &resumed));
    competitor.shutdown_thread(thread_id).await?;
    age(&path)?;
    compress(home.path()).await?;
    patch.patch.memory_mode = Some(ThreadMemoryMode::Enabled);
    competitor.update_thread_metadata(patch).await?;
    assert_eq!(
        db.get_thread_memory_mode(thread_id).await?.as_deref(),
        Some("enabled")
    );
    let (items, _, _) = RolloutRecorder::load_rollout_items(&path).await?;
    assert_eq!(json!(items), json!(history.as_ref()));
    Ok(())
}
