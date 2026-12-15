use crate::ARCHIVED_SESSIONS_SUBDIR;
use crate::RolloutCollection;
use crate::RolloutItem;
use crate::SESSIONS_SUBDIR;
use crate::compression;
use crate::list::visit_rollout_filenames;
use crate::recorder::RolloutRecorder;
use crate::rollout_file_name::RolloutFileName;
use crate::state_db::normalize_cwd_for_state_db;
use chrono::DateTime;
use chrono::NaiveDateTime;
use chrono::Timelike;
use chrono::Utc;
use codex_protocol::RolloutId;
use codex_protocol::ThreadId;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::SandboxPolicy;
use codex_protocol::protocol::SessionMeta;
use codex_protocol::protocol::SessionMetaLine;
use codex_state::BackfillState;
use codex_state::BackfillStats;
use codex_state::BackfillStatus;
use codex_state::DB_ERROR_METRIC;
use codex_state::DB_METRIC_BACKFILL;
use codex_state::DB_METRIC_BACKFILL_DURATION_MS;
use codex_state::ExtractionOutcome;
use codex_state::ThreadMetadataBuilder;
use codex_state::apply_rollout_item;
use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::Path;
use std::path::PathBuf;
use tracing::info;
use tracing::warn;

const BACKFILL_BATCH_SIZE: usize = 200;
#[cfg(not(test))]
const BACKFILL_LEASE_SECONDS: i64 = 900;
#[cfg(test)]
const BACKFILL_LEASE_SECONDS: i64 = 1;

pub(crate) fn builder_from_session_meta(
    session_meta: &SessionMetaLine,
    rollout_path: &Path,
) -> Option<ThreadMetadataBuilder> {
    let created_at = parse_timestamp_to_utc(session_meta.meta.timestamp.as_str())?;
    let mut builder = ThreadMetadataBuilder::new(
        session_meta.meta.id,
        rollout_path.to_path_buf(),
        created_at,
        session_meta.meta.source.clone(),
    );
    builder.creator_user_id = session_meta.meta.creator_user_id.clone();
    builder.creator_account_id = session_meta.meta.creator_account_id.clone();
    builder.history_mode = session_meta.meta.history_mode;
    builder.originator =
        (!session_meta.meta.originator.is_empty()).then(|| session_meta.meta.originator.clone());
    builder.model_provider = session_meta.meta.model_provider.clone();
    builder.agent_nickname = session_meta.meta.agent_nickname.clone();
    builder.agent_role = session_meta.meta.agent_role.clone();
    builder.agent_path = session_meta.meta.agent_path.clone();
    builder.cwd = session_meta.meta.cwd.clone();
    builder.cli_version = Some(session_meta.meta.cli_version.clone());
    builder.sandbox_policy = SandboxPolicy::new_read_only_policy();
    builder.approval_mode = AskForApproval::OnRequest;
    if let Some(git) = session_meta.git.as_ref() {
        builder.git_sha = git.commit_hash.as_ref().map(|sha| sha.0.clone());
        builder.git_branch = git.branch.clone();
        builder.git_origin_url = git.repository_url.clone();
    }
    Some(builder)
}

pub fn builder_from_items(
    items: &[RolloutItem],
    rollout_path: &Path,
) -> Option<ThreadMetadataBuilder> {
    // Merge-safety anchor: a filename cannot establish the persisted history contract.
    let session_meta = items.iter().find_map(|item| match item {
        RolloutItem::SessionMeta(meta_line) => Some(meta_line),
        RolloutItem::ResponseItem(_)
        | RolloutItem::InterAgentCommunication(_)
        | RolloutItem::InterAgentCommunicationMetadata { .. }
        | RolloutItem::Compacted(_)
        // Merge-safety anchor: internal recovery proof records stay outside rollout and
        // memory-mode metadata.
        | RolloutItem::PostCompactRecoveryApplied(_)
        | RolloutItem::TurnContext(_)
        | RolloutItem::WorldState(_)
        | RolloutItem::RealtimeItem(_)
        | RolloutItem::TokenUsageRecord(_)
        | RolloutItem::RetainedContext(_)
        | RolloutItem::DynamicToolsUpdated { .. }
        | RolloutItem::SecurityRiskScore(_)
        | RolloutItem::EventMsg(_) => None,
    })?;
    builder_from_session_meta(session_meta, rollout_path)
}

/// Returns the stable thread ID from a canonical filename, including a reverted rollout's name.
pub fn thread_id_from_rollout_path(path: &Path) -> Option<ThreadId> {
    Some(RolloutFileName::parse(path.file_name()?.to_str()?)?.thread_id())
}

/// Returns the rollout ID encoded in a canonical rollout filename.
///
/// Normal rollouts use `rollout-<timestamp>-<thread-id>.jsonl`, where the thread ID and rollout ID
/// are the same. Threads that have been `reverted` use
/// `rollout-<timestamp>-<thread-id>_<rollout-id>.jsonl`, where this returns the ID after `_`.
///
/// This can differ from [`SessionMeta::id`] when `thread/revert` keeps the thread ID stable while
/// switching to a new immutable rollout file.
pub fn rollout_id_from_path(rollout_path: &Path) -> Option<RolloutId> {
    let file_name = rollout_path.file_name()?.to_str()?;
    Some(RolloutFileName::parse(file_name)?.rollout_id())
}

/// Reads the logical fork cutoff without mistaking a revert's history base for its parent.
///
/// Older rollouts lack the explicit cutoff. Their history base is safe to use only when it
/// names the logical parent directly or the current file is the thread's original rollout.
/// An ambiguous legacy revert omits the cutoff rather than reporting another thread's boundary.
pub fn forked_from_ordinal_exclusive(
    meta: &SessionMeta,
    rollout_path: Option<&Path>,
) -> Option<u64> {
    let parent_id = meta.forked_from_id?;
    meta.forked_from_ordinal_exclusive.or_else(|| {
        meta.history_base
            .filter(|base| {
                base.thread_id == parent_id
                    || rollout_path.and_then(rollout_id_from_path) == Some(meta.id)
            })
            .map(|base| base.end_ordinal_exclusive)
    })
}

pub async fn extract_metadata_from_rollout(
    rollout_path: &Path,
    default_provider: &str,
) -> anyhow::Result<ExtractionOutcome> {
    let (items, _thread_id, parse_errors) =
        RolloutRecorder::load_rollout_items(rollout_path).await?;
    if items.is_empty() {
        return Err(anyhow::anyhow!(
            "empty session file: {}",
            rollout_path.display()
        ));
    }
    let builder = builder_from_items(items.as_slice(), rollout_path).ok_or_else(|| {
        anyhow::anyhow!(
            "rollout missing metadata builder: {}",
            rollout_path.display()
        )
    })?;
    let mut metadata = builder.build(default_provider);
    for item in &items {
        apply_rollout_item(&mut metadata, item, default_provider);
    }
    if let Some(updated_at) = file_modified_time_utc(rollout_path).await {
        metadata.updated_at = updated_at;
        metadata.recency_at = updated_at;
    }
    Ok(ExtractionOutcome {
        metadata,
        memory_mode: items.iter().rev().find_map(|item| match item {
            RolloutItem::SessionMeta(meta_line) => meta_line.meta.memory_mode.clone(),
            RolloutItem::ResponseItem(_)
            | RolloutItem::InterAgentCommunication(_)
            | RolloutItem::InterAgentCommunicationMetadata { .. }
            | RolloutItem::Compacted(_)
            // Merge-safety anchor: internal recovery proof records do not supply memory-mode
            // metadata.
            | RolloutItem::PostCompactRecoveryApplied(_)
            | RolloutItem::TurnContext(_)
            | RolloutItem::WorldState(_)
            | RolloutItem::RealtimeItem(_)
            | RolloutItem::TokenUsageRecord(_)
            | RolloutItem::RetainedContext(_)
            | RolloutItem::DynamicToolsUpdated { .. }
            | RolloutItem::SecurityRiskScore(_)
            | RolloutItem::EventMsg(_) => None,
        }),
        parse_errors,
    })
}

pub(crate) async fn backfill_sessions(
    runtime: &codex_state::StateRuntime,
    codex_home: &Path,
    default_provider: &str,
) {
    backfill_sessions_with_lease(
        runtime,
        codex_home,
        default_provider,
        BACKFILL_LEASE_SECONDS,
    )
    .await;
}

pub(crate) async fn backfill_sessions_with_lease(
    runtime: &codex_state::StateRuntime,
    codex_home: &Path,
    default_provider: &str,
    backfill_lease_seconds: i64,
) {
    let metric_client = codex_otel::global();
    let timer = metric_client
        .as_ref()
        .and_then(|otel| otel.start_timer(DB_METRIC_BACKFILL_DURATION_MS, &[]).ok());
    let backfill_state = match runtime.get_backfill_state().await {
        Ok(state) => state,
        Err(err) => {
            warn!(
                "failed to read backfill state at {}: {err}",
                codex_home.display()
            );
            BackfillState::default()
        }
    };
    if backfill_state.status == BackfillStatus::Complete {
        return;
    }
    let claimed = match runtime.try_claim_backfill(backfill_lease_seconds).await {
        Ok(claimed) => claimed,
        Err(err) => {
            warn!(
                "failed to claim backfill worker at {}: {err}",
                codex_home.display()
            );
            return;
        }
    };
    if !claimed {
        info!(
            "state db backfill already running at {}; skipping duplicate worker",
            codex_home.display()
        );
        return;
    }
    let mut backfill_state = match runtime.get_backfill_state().await {
        Ok(state) => state,
        Err(err) => {
            warn!(
                "failed to read claimed backfill state at {}: {err}",
                codex_home.display()
            );
            BackfillState {
                status: BackfillStatus::Running,
                ..Default::default()
            }
        }
    };
    if backfill_state.status != BackfillStatus::Running {
        if let Err(err) = runtime.mark_backfill_running().await {
            warn!(
                "failed to mark backfill running at {}: {err}",
                codex_home.display()
            );
        } else {
            backfill_state.status = BackfillStatus::Running;
        }
    }

    // Merge-safety anchor: count all branches in both stores before applying the watermark.
    // A retry must not mistake the last unprocessed edit for the only source of this thread.
    let mut collections = Vec::new();
    for (store, archived) in [(SESSIONS_SUBDIR, false), (ARCHIVED_SESSIONS_SUBDIR, true)] {
        match RolloutCollection::resolve(codex_home, store) {
            Ok(collection) => collections.push((collection, archived)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                warn!(%store, %err, "failed to resolve backfill collection");
                return;
            }
        }
    }
    let mut rollout_paths = Vec::new();
    let mut branch_counts = HashMap::new();
    for (collection, archived) in &collections {
        if let Err(err) = visit_rollout_filenames::<()>(
            &collection.configured,
            /*excluded_path*/ None,
            |_| true,
            |name, path| {
                let thread_id = name.thread_id();
                *branch_counts.entry(thread_id).or_insert(0usize) += 1;
                rollout_paths.push(BackfillRolloutPath {
                    thread_id,
                    watermark: backfill_watermark_for_path(codex_home, &path),
                    path,
                    archived: *archived,
                    collection,
                });
                ControlFlow::Continue(())
            },
        )
        .await
        {
            warn!(
                "failed to collect rollout paths under {}: {err}",
                collection.configured.display()
            );
            return;
        }
    }
    rollout_paths.sort_by(|a, b| a.watermark.cmp(&b.watermark));
    if let Some(last_watermark) = backfill_state.last_watermark.as_deref() {
        rollout_paths.retain(|entry| entry.watermark.as_str() > last_watermark);
    }

    let mut stats = BackfillStats {
        scanned: 0,
        upserted: 0,
        failed: 0,
    };
    let mut last_watermark = backfill_state.last_watermark.clone();
    for batch in rollout_paths.chunks(BACKFILL_BATCH_SIZE) {
        for rollout in batch {
            stats.scanned = stats.scanned.saturating_add(1);
            let existing_metadata = match runtime.get_thread_for_discovery(rollout.thread_id).await
            {
                Ok(ControlFlow::Continue(existing)) => existing,
                Ok(ControlFlow::Break(())) => continue,
                Err(err) => {
                    warn!(thread_id = %rollout.thread_id, %err, "failed to check backfill selection");
                    return;
                }
            };
            if let Some(existing) = &existing_metadata {
                // Merge-safety anchor: compare configured and physical roots, but retain the catalog's exact selected path on refresh.
                if rollout.collection.rollout_key(&existing.rollout_path)
                    != rollout.collection.rollout_key(&rollout.path)
                {
                    continue;
                }
            } else if branch_counts[&rollout.thread_id] != 1 {
                stats.failed = stats.failed.saturating_add(1);
                warn!(thread_id = %rollout.thread_id, "skipping ambiguous rollout during backfill");
                continue;
            }
            match extract_metadata_from_rollout(&rollout.path, default_provider).await {
                Ok(outcome) => {
                    if outcome.parse_errors > 0
                        && let Some(ref metric_client) = metric_client
                    {
                        let _ = metric_client.counter(
                            DB_ERROR_METRIC,
                            outcome.parse_errors as i64,
                            &[("stage", "backfill_sessions")],
                        );
                    }
                    let mut metadata = outcome.metadata;
                    if metadata.id != rollout.thread_id {
                        stats.failed = stats.failed.saturating_add(1);
                        warn!(path = %rollout.path.display(), "rollout metadata does not match its thread directory");
                        continue;
                    }
                    metadata.cwd = normalize_cwd_for_state_db(&metadata.cwd);
                    let memory_mode = outcome.memory_mode.unwrap_or_else(|| "enabled".to_string());
                    if let Some(existing_metadata) = existing_metadata.as_ref() {
                        metadata
                            .rollout_path
                            .clone_from(&existing_metadata.rollout_path);
                        metadata.created_at = existing_metadata.created_at;
                        metadata.archived_at = existing_metadata.archived_at;
                        metadata.prefer_existing_git_info(existing_metadata);
                        metadata.prefer_existing_explicit_title(existing_metadata);
                    }
                    if rollout.archived && metadata.archived_at.is_none() {
                        let fallback_archived_at = metadata.updated_at;
                        metadata.archived_at = file_modified_time_utc(&rollout.path)
                            .await
                            .or(Some(fallback_archived_at));
                    }
                    if let Err(err) = runtime.upsert_thread(&metadata).await {
                        stats.failed = stats.failed.saturating_add(1);
                        warn!("failed to upsert rollout {}: {err}", rollout.path.display());
                    } else {
                        // Merge-safety anchor: the rollout seeds memory mode only until SQLite owns it.
                        if existing_metadata.is_none()
                            && let Err(err) = runtime
                                .set_thread_memory_mode(metadata.id, memory_mode.as_str())
                                .await
                        {
                            stats.failed = stats.failed.saturating_add(1);
                            warn!(
                                "failed to restore memory mode for {}: {err}",
                                rollout.path.display()
                            );
                            continue;
                        }
                        stats.upserted = stats.upserted.saturating_add(1);
                    }
                }
                Err(err) => {
                    stats.failed = stats.failed.saturating_add(1);
                    warn!(
                        "failed to extract rollout {}: {err}",
                        rollout.path.display()
                    );
                }
            }
        }

        if let Some(last_entry) = batch.last() {
            if let Err(err) = runtime
                .checkpoint_backfill(last_entry.watermark.as_str())
                .await
            {
                warn!(
                    "failed to checkpoint backfill at {}: {err}",
                    codex_home.display()
                );
            } else {
                last_watermark = Some(last_entry.watermark.clone());
            }
        }
    }
    if let Err(err) = runtime
        .mark_backfill_complete(last_watermark.as_deref())
        .await
    {
        warn!(
            "failed to mark backfill complete at {}: {err}",
            codex_home.display()
        );
    }

    info!(
        "state db backfill scanned={}, upserted={}, failed={}",
        stats.scanned, stats.upserted, stats.failed
    );
    if let Some(metric_client) = metric_client {
        let _ = metric_client.counter(
            DB_METRIC_BACKFILL,
            stats.upserted as i64,
            &[("status", "upserted")],
        );
        let _ = metric_client.counter(
            DB_METRIC_BACKFILL,
            stats.failed as i64,
            &[("status", "failed")],
        );
    }
    if let Some(timer) = timer.as_ref() {
        let status = if stats.failed == 0 {
            "success"
        } else if stats.upserted == 0 {
            "failed"
        } else {
            "partial_failure"
        };
        let _ = timer.record(&[("status", status)]);
    }
}

struct BackfillRolloutPath<'a> {
    collection: &'a RolloutCollection,
    thread_id: ThreadId,
    watermark: String,
    path: PathBuf,
    archived: bool,
}

fn backfill_watermark_for_path(codex_home: &Path, path: &Path) -> String {
    path.strip_prefix(codex_home)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

async fn file_modified_time_utc(path: &Path) -> Option<DateTime<Utc>> {
    let modified = compression::file_modified_time(path).await.ok()??;
    DateTime::<Utc>::from_timestamp(modified.unix_timestamp(), modified.nanosecond())
}

fn parse_timestamp_to_utc(ts: &str) -> Option<DateTime<Utc>> {
    const FILENAME_TS_FORMAT: &str = "%Y-%m-%dT%H-%M-%S";
    if let Ok(naive) = NaiveDateTime::parse_from_str(ts, FILENAME_TS_FORMAT) {
        let dt = DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc);
        return dt.with_nanosecond(0);
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(ts) {
        return Some(dt.with_timezone(&Utc));
    }
    None
}

#[cfg(test)]
#[path = "metadata_tests.rs"]
mod tests;
