use std::fs;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use codex_protocol::ThreadId;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_protocol::protocol::ThreadMemoryMode;
use codex_rollout::RolloutItem;
use codex_rollout::RolloutLine;
use pretty_assertions::assert_eq;
use serde_json::json;
use tempfile::TempDir;

use super::super::LocalThreadStore;
use super::super::test_support;
use super::Operation;
use crate::AppendThreadItemsParams;
use crate::ArchiveThreadsParams;
use crate::DeleteThreadParams;
use crate::DeleteThreadsParams;
use crate::ForkBoundary;
use crate::PrepareForkParams;
use crate::ResumeThreadParams;
use crate::ThreadPersistenceMetadata;
use crate::ThreadStore;
use crate::ThreadStoreError;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Fixture {
    home: TempDir,
    owner: ThreadId,
    source: PathBuf,
    directory: PathBuf,
    store: LocalThreadStore,
}

impl Fixture {
    async fn new() -> TestResult<Self> {
        let home = TempDir::new()?;
        let root = home.path().canonicalize()?;
        let owner = ThreadId::new();
        let day = root.join("sessions/2025/01/03");
        let source = write_old(&root, &day, owner)?;
        let directory = day.join(format!("{owner}/{owner}"));
        let config = test_support::test_config(&root);
        let db = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await?;
        let mut metadata = codex_state::ThreadMetadataBuilder::new(
            owner,
            source.clone(),
            chrono::Utc::now(),
            SessionSource::Cli,
        );
        metadata.history_mode = ThreadHistoryMode::Paginated;
        db.upsert_thread(&metadata.build("test-provider")).await?;
        let store = LocalThreadStore::new(config, Some(db));
        Ok(Self {
            home,
            owner,
            source,
            directory,
            store,
        })
    }

    fn resume(&self) -> ResumeThreadParams {
        ResumeThreadParams {
            history_revision: None,
            thread_id: self.owner,
            rollout_path: None,
            history: None,
            include_archived: false,
            metadata: ThreadPersistenceMetadata {
                cwd: Some(self.home.path().to_path_buf()),
                model_provider: "test-provider".into(),
                memory_mode: ThreadMemoryMode::Enabled,
            },
        }
    }

    fn destination(&self) -> PathBuf {
        self.directory
            .join(self.owner.to_string())
            .join(self.source.file_name().unwrap())
    }

    fn prepare(&self) -> TestResult<(Operation, PathBuf)> {
        let root = &self.store.config.codex_home;
        let work = root.join(".rollout-import").join(self.owner.to_string());
        let operation = Operation::prepare(
            &super::RolloutCollection::resolve(root, "sessions")?,
            self.owner,
            &work,
            &self.directory,
            &self.source,
            &self.source,
            std::slice::from_ref(&self.source),
        )?;
        Ok((operation, work))
    }
}

fn write_old(root: &Path, day: &Path, owner: ThreadId) -> TestResult<PathBuf> {
    Ok(test_support::write_session_file_with(
        root,
        day.to_path_buf(),
        "2025-01-03T12-00-00",
        owner.to_string().parse()?,
        "",
        Some("test-provider"),
    )?)
}

#[cfg(unix)]
#[tokio::test]
async fn first_resume_converts_through_a_symlinked_collection_root() -> TestResult {
    let f = Fixture::new().await?;
    let sessions = f.store.config.codex_home.join("sessions");
    let external = TempDir::new()?;
    let target = external
        .path()
        .canonicalize()?
        .join("archived_sessions/history");
    fs::create_dir(target.parent().unwrap())?;
    fs::rename(&sessions, &target)?;
    std::os::unix::fs::symlink(&target, &sessions)?;
    let original = fs::read(&f.source)?;
    let destination = target.join(f.destination().strip_prefix(&sessions)?);
    f.store.resume_thread(f.resume()).await?;
    let db = f.store.state_db.as_ref().unwrap();
    assert_eq!(
        db.get_thread(f.owner).await?.unwrap().rollout_path,
        destination
    );
    assert_eq!(f.store.live_rollout_path(f.owner).await?, destination);
    assert_eq!(fs::read(&destination)?, original);
    assert!(!f.source.exists());
    f.store.shutdown_thread(f.owner).await?;

    let year = target.join("2025");
    let redirected = external.path().join("outside");
    fs::rename(&year, &redirected)?;
    std::os::unix::fs::symlink(&redirected, &year)?;
    let outside = redirected.join(destination.strip_prefix(&year)?);
    let before = fs::read(&outside)?;
    let cold = LocalThreadStore::new(f.store.config.clone(), Some(db.clone()));
    assert!(cold.resume_thread(f.resume()).await.is_err());
    assert_eq!(fs::read(&outside)?, before);
    assert_eq!(
        db.get_thread(f.owner).await?.unwrap().rollout_path,
        destination
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn first_resume_rejects_a_nested_link_outside_the_collection() -> TestResult {
    let f = Fixture::new().await?;
    let year = f.store.config.codex_home.join("sessions/2025");
    let external = TempDir::new()?;
    let target = external.path().join("year");
    fs::rename(&year, &target)?;
    std::os::unix::fs::symlink(&target, &year)?;
    let original = fs::read(&f.source)?;
    let mut params = f.resume();
    params.rollout_path = Some(f.source.clone());
    assert!(f.store.resume_thread(params).await.is_err());
    assert_eq!(fs::read(&f.source)?, original);
    assert!(!f.directory.exists());
    Ok(())
}

#[tokio::test]
async fn first_resume_moves_owned_edits_and_appends_only_to_the_new_tail() -> TestResult {
    let f = Fixture::new().await?;
    let db = f.store.state_db.as_ref().unwrap();
    let day = f.source.parent().unwrap();
    let other = write_old(f.home.path(), day, ThreadId::new())?;
    let original = fs::read(&f.source)?;
    let shadow = f.source.with_extension("jsonl.zst");
    fs::write(&shadow, zstd::stream::encode_all(original.as_slice(), 1)?)?;
    let edit_id = ThreadId::new();
    let owner = f.owner;
    let edit = day.join(format!(
        "rollout-2025-01-04T12-00-00-{owner}_{edit_id}.jsonl"
    ));
    let mut header: serde_json::Value = serde_json::from_slice(&original)?;
    header["ordinal"] = json!(1);
    header["payload"]["history_base"] = json!({
        "thread_id": owner, "end_ordinal_exclusive": 1, "end_byte_offset": original.len()
    });
    let mut bytes = format!("{header}\n").into_bytes();
    let birth = bytes.clone();
    for (index, mut item) in test_support::checkpoint(f.home.path())?
        .into_iter()
        .enumerate()
    {
        if let RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(settings)) = &mut item {
            settings.thread_id = Some(owner);
        }
        let line = RolloutLine {
            timestamp: "2025-01-04T12:00:00Z".into(),
            ordinal: Some(index as u64 + 2),
            item,
        };
        writeln!(bytes, "{}", serde_json::to_string(&line)?)?;
    }
    fs::write(&edit, &bytes)?;
    assert!(
        db.replace_rollout_path_if_current(owner, &f.source, &edit)
            .await?
    );
    f.store.resume_thread(f.resume()).await?;
    let anchor = f
        .directory
        .join(edit_id.to_string())
        .join(edit.file_name().unwrap());
    assert_eq!(f.store.live_rollout_path(owner).await?, anchor);
    assert_eq!(db.get_thread(owner).await?.unwrap().rollout_path, anchor);
    assert_eq!(fs::read(f.destination())?, original);
    assert!(other.exists());
    assert!(!edit.exists() && !f.source.exists() && !shadow.exists());
    let tail = codex_rollout::active_rollout_path(&anchor)?;
    assert_ne!(tail, anchor);
    assert_eq!(fs::read(&anchor)?, birth);
    assert_eq!(fs::read(&tail)?, bytes[birth.len()..]);
    f.store
        .append_items(AppendThreadItemsParams {
            thread_id: owner,
            items: vec![RolloutItem::ResponseItem(
                ResponseItem::Message {
                    status: None,
                    encrypted_content: None,
                    id: None,
                    role: "user".to_string(),
                    content: vec![ContentItem::InputText {
                        text: "new tail only".to_string(),
                    }],
                    phase: None,
                    internal_chat_message_metadata_passthrough: None,
                }
                .into(),
            )],
        })
        .await?;
    f.store.shutdown_thread(owner).await?;
    assert_eq!(fs::read(&anchor)?, birth);
    assert!(fs::read_to_string(&tail)?.contains("new tail only"));
    let cold = LocalThreadStore::new(f.store.config.clone(), Some(db.clone()));
    cold.resume_thread(f.resume()).await?;
    assert_eq!(cold.live_rollout_path(owner).await?, anchor);
    cold.shutdown_thread(owner).await?;
    Ok(())
}

#[tokio::test]
async fn compressed_input_preserves_exact_catalog_comparison_and_plain_live_anchor() -> TestResult {
    let f = Fixture::new().await?;
    let original = fs::read(&f.source)?;
    let compressed = f.source.with_extension("jsonl.zst");
    fs::write(
        &compressed,
        zstd::stream::encode_all(original.as_slice(), 1)?,
    )?;
    fs::remove_file(&f.source)?;
    let db = f.store.state_db.as_ref().unwrap();
    // SQLite still names the original plain path, not the resolved compressed file.
    f.store.resume_thread(f.resume()).await?;
    assert_eq!(f.store.live_rollout_path(f.owner).await?, f.destination());
    assert_eq!(
        db.get_thread(f.owner).await?.unwrap().rollout_path,
        f.destination()
    );
    assert_eq!(fs::read(f.destination())?, original);
    assert!(!compressed.exists());
    f.store.shutdown_thread(f.owner).await?;
    Ok(())
}

#[tokio::test]
async fn interrupted_publication_recovers_before_and_after_catalog_switch() -> TestResult {
    for phase in 0..4 {
        let f = Fixture::new().await?;
        let original = fs::read(&f.source)?;
        let (operation, work) = f.prepare()?;
        if phase >= 1 {
            operation.publish(&work, false, false)?;
        }
        let db = f.store.state_db.as_ref().unwrap();
        if phase >= 2 {
            assert!(
                db.replace_rollout_path_if_current(f.owner, &f.source, &f.destination())
                    .await?
            );
        }
        if phase == 3 {
            fs::remove_file(&f.source)?;
        }
        let archive = f
            .store
            .archive_threads(ArchiveThreadsParams {
                thread_ids: vec![f.owner],
                writer_lock_thread_ids: Vec::new(),
            })
            .await;
        assert!(matches!(archive, Err(ThreadStoreError::Conflict { .. })));
        f.store.resume_thread(f.resume()).await?;
        assert_eq!(f.store.live_rollout_path(f.owner).await?, f.destination());
        assert_eq!(
            db.get_thread(f.owner).await?.unwrap().rollout_path,
            f.destination()
        );
        assert_eq!(fs::read(f.destination())?, original);
        assert!(!work.exists() && !f.source.exists());
        f.store.shutdown_thread(f.owner).await?;
    }
    Ok(())
}

#[tokio::test]
async fn cold_fork_cannot_materialize_a_reserved_compressed_import() -> TestResult {
    for switched in [false, true] {
        let mut f = Fixture::new().await?;
        let original = fs::read(&f.source)?;
        let compressed = f.source.with_extension("jsonl.zst");
        let bytes = zstd::stream::encode_all(original.as_slice(), 1)?;
        fs::write(&compressed, &bytes)?;
        fs::remove_file(&f.source)?;
        let db = f.store.state_db.as_ref().unwrap();
        assert!(
            db.replace_rollout_path_if_current(f.owner, &f.source, &compressed)
                .await?
        );
        f.source = compressed;
        let (operation, work) = f.prepare()?;
        operation.publish(&work, false, false)?;
        let destination = f.destination();
        let staged_bytes = fs::read(&destination)?;
        let anchor = codex_rollout::plain_rollout_path(&destination);
        if switched {
            assert!(
                db.replace_rollout_path_if_current(f.owner, &f.source, &anchor)
                    .await?
            );
        }
        let fork = f
            .store
            .prepare_fork(PrepareForkParams {
                thread_id: f.owner,
                boundary: ForkBoundary::Latest,
            })
            .await;
        assert!(matches!(fork, Err(ThreadStoreError::Conflict { .. })));
        assert_eq!(fs::read(&f.source)?, bytes);
        assert_eq!(fs::read(&destination)?, staged_bytes);
        f.store.resume_thread(f.resume()).await?;
        assert_eq!(fs::read(&anchor)?, original);
        assert!(!work.exists() && !f.source.exists());
        f.store.shutdown_thread(f.owner).await?;
    }
    Ok(())
}

#[tokio::test]
async fn deletion_refuses_unproven_staging_before_catalog_or_batch_cleanup() -> TestResult {
    let f = Fixture::new().await?;
    let (operation, work) = f.prepare()?;
    let stage = work.join("staging");
    fs::rename(work.join("operation.json"), stage.join("operation.tmp"))?;
    let staged = operation.branches[0].destination(&stage)?;
    let bytes = fs::read(&staged)?;
    let moved = f.home.path().join("outside.jsonl");
    fs::rename(&f.source, &moved)?;
    let other = ThreadId::new();
    let other_source = write_old(f.home.path(), f.source.parent().unwrap(), other)?;
    let db = f.store.state_db.as_ref().unwrap();
    for batch in [false, true] {
        let result = if batch {
            f.store
                .delete_threads(DeleteThreadsParams {
                    thread_ids: vec![other, f.owner],
                })
                .await
        } else {
            f.store
                .delete_thread(DeleteThreadParams { thread_id: f.owner })
                .await
        };
        assert!(matches!(
            result,
            Err(ThreadStoreError::InvalidRequest { .. })
        ));
        assert_eq!(
            db.get_thread(f.owner).await?.unwrap().rollout_path,
            f.source
        );
        assert_eq!(fs::read(&staged)?, bytes);
        assert!(moved.is_file() && other_source.is_file());
    }
    Ok(())
}

#[tokio::test]
async fn explicit_deletion_retires_only_its_own_unpublished_staging() -> TestResult {
    let f = Fixture::new().await?;
    let (_, work) = f.prepare()?;
    fs::rename(
        work.join("operation.json"),
        work.join("staging/operation.tmp"),
    )?;
    let other = work
        .parent()
        .unwrap()
        .join(ThreadId::new().to_string())
        .join("staging");
    fs::create_dir_all(&other)?;
    fs::write(other.join("keep"), "other thread")?;
    f.store
        .delete_thread(DeleteThreadParams { thread_id: f.owner })
        .await?;
    assert!(!work.exists() && !f.source.exists());
    assert_eq!(fs::read_to_string(other.join("keep"))?, "other thread");
    Ok(())
}

#[tokio::test]
async fn interrupted_publication_rejects_changed_source_before_retirement() -> TestResult {
    let f = Fixture::new().await?;
    let original = fs::read(&f.source)?;
    let (operation, work) = f.prepare()?;
    operation.publish(&work, false, false)?;
    let db = f.store.state_db.as_ref().unwrap();
    assert!(
        db.replace_rollout_path_if_current(f.owner, &f.source, &f.destination())
            .await?
    );
    let mut changed = original.clone();
    changed.extend_from_slice(b"new source bytes\n");
    fs::write(&f.source, &changed)?;
    assert!(f.store.resume_thread(f.resume()).await.is_err());
    assert_eq!(fs::read(&f.source)?, changed);
    assert_eq!(fs::read(f.destination())?, original);
    assert!(work.join("operation.json").exists());
    assert!(f.store.live_rollout_path(f.owner).await.is_err());
    Ok(())
}

#[tokio::test]
async fn conflicting_birth_files_and_busy_writers_never_switch_the_catalog() -> TestResult {
    let f = Fixture::new().await?;
    let owner = f.owner;
    let lock = f.store.acquire_writer_lock(owner)?;
    assert!(matches!(
        f.store.resume_thread(f.resume()).await,
        Err(crate::ThreadStoreError::Conflict { .. })
    ));
    drop(lock);
    let duplicate = f
        .source
        .with_file_name(format!("rollout-2025-01-03T12-00-01-{owner}.jsonl"));
    fs::copy(&f.source, &duplicate)?;
    assert!(f.store.resume_thread(f.resume()).await.is_err());
    assert!(duplicate.exists() && f.source.exists() && !f.directory.exists());
    let db = f.store.state_db.as_ref().unwrap();
    assert_eq!(db.get_thread(owner).await?.unwrap().rollout_path, f.source);
    Ok(())
}
