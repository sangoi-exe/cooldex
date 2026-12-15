use chrono::DateTime;
use chrono::Utc;
use codex_protocol::models::PermissionProfile;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::SessionMeta;
use codex_protocol::protocol::SessionMetaLine;
use codex_protocol::protocol::SessionSource;
use codex_rollout::read_session_meta_line;
use codex_rollout::read_thread_item_from_rollout;
use codex_state::ThreadMetadata;
use std::num::NonZeroUsize;

use super::LocalThreadStore;
use super::helpers::git_info_from_parts;
use super::helpers::permission_profile_from_metadata_value;
use super::helpers::rollout_path_is_archived;
use super::helpers::sqlite_thread_name;
use super::helpers::stored_thread_from_rollout_item;
use super::live_writer;
use super::thread_rollout_resolver;
use crate::LoadThreadHistoryParams;
use crate::ReadThreadParams;
use crate::StoredThread;
use crate::StoredThreadHistory;
use crate::ThreadStoreError;
use crate::ThreadStoreResult;

#[derive(Clone, Copy)]
enum HistoryScope {
    Complete,
    Recall(NonZeroUsize),
}

// Merge-safety anchor: metadata reads do not replay history. Full reads and Recall resolve the selected rollout and respect its frozen lineage.
pub(super) async fn load_history(
    store: &LocalThreadStore,
    params: LoadThreadHistoryParams,
) -> ThreadStoreResult<StoredThreadHistory> {
    load_scoped_history(store, params, HistoryScope::Complete).await
}

pub(super) async fn load_recall_items(
    store: &LocalThreadStore,
    params: LoadThreadHistoryParams,
    count: NonZeroUsize,
) -> ThreadStoreResult<Vec<codex_rollout::RolloutItem>> {
    let history = load_scoped_history(store, params, HistoryScope::Recall(count)).await?;
    Ok(history.items)
}

async fn load_scoped_history(
    store: &LocalThreadStore,
    params: LoadThreadHistoryParams,
    scope: HistoryScope,
) -> ThreadStoreResult<StoredThreadHistory> {
    let thread_id = params.thread_id;
    let path = if let Ok(path) = live_writer::rollout_path(store, thread_id).await {
        let path = resolve_requested_rollout_path(store, path).await?;
        if !params.include_archived && rollout_path_is_archived(&store.config.codex_home, &path) {
            return Err(ThreadStoreError::InvalidRequest {
                message: format!("thread {thread_id} is archived"),
            });
        }
        path
    } else {
        let resolved = if params.include_archived {
            thread_rollout_resolver::resolve_current_including_archived(store, thread_id).await?
        } else {
            thread_rollout_resolver::resolve_current(store, thread_id).await?
        };
        resolved
            .map(|resolved| resolved.path)
            .ok_or_else(|| ThreadStoreError::InvalidRequest {
                message: format!("no rollout found for thread id {thread_id}"),
            })?
    };
    // A partial Recall result is never a reusable resume snapshot.
    let before = match scope {
        HistoryScope::Recall(_) => None,
        HistoryScope::Complete => super::history_revision::read(&path).await,
    };
    // Merge-safety anchor: complete paginated replay uses the selected leaf path and its frozen lineage, paired with the same source revision used for writer-owned resume validation.
    let items = store
        .resolve_rollout_lineage(thread_id, Some(path.clone()))
        .await?
        .read_with_fallback(store, |lineage| async move {
            match scope {
                HistoryScope::Recall(count) => lineage.load_recall_items(count).await,
                HistoryScope::Complete => lineage.load_history().await,
            }
        })
        .await?;
    let revision = match before {
        Some(before) if super::history_revision::read(&path).await.as_ref() == Some(&before) => {
            Some(before)
        }
        _ => None,
    };
    Ok(StoredThreadHistory {
        revision,
        thread_id,
        items,
    })
}

pub(super) async fn read_thread(
    store: &LocalThreadStore,
    params: ReadThreadParams,
) -> ThreadStoreResult<StoredThread> {
    if params.include_history {
        return Err(ThreadStoreError::Unsupported {
            operation: "paginated_threads",
        });
    }
    let thread_id = params.thread_id;
    let sqlite_metadata = read_sqlite_metadata(store, thread_id).await;
    if let Some((path, meta)) = live_writer::unpersisted_session_meta(store, thread_id).await
        && sqlite_metadata
            .as_ref()
            .is_none_or(|metadata| metadata.rollout_path == path && metadata.archived_at.is_none())
    {
        // A new writer already owns its metadata. Missing JSONL is intentional, so neither
        // filesystem discovery nor compression-race retries can find anything more authoritative.
        return match sqlite_metadata {
            Some(metadata) => Ok(stored_thread_from_metadata(store, metadata, Some(meta))),
            // Preserve the saved-thread contract used by fork/resume. A live but untouched
            // thread has no stored record yet; its absence is known without searching history.
            None => Err(ThreadStoreError::InvalidRequest {
                message: format!("no rollout found for thread id {thread_id}"),
            }),
        };
    }
    let persisted_model_settings = sqlite_metadata
        .as_ref()
        .map(|metadata| (metadata.model.clone(), metadata.reasoning_effort.clone()));
    let daybreak_enabled = sqlite_metadata
        .as_ref()
        .and_then(|metadata| metadata.daybreak_enabled);
    if let Some(metadata) = sqlite_metadata
        && (params.include_archived
            || (metadata.archived_at.is_none()
                && !rollout_path_is_archived(
                    store.config.codex_home.as_path(),
                    metadata.rollout_path.as_path(),
                )))
    {
        return stored_thread_from_sqlite_metadata(store, metadata).await;
    }

    let resolved = if params.include_archived {
        thread_rollout_resolver::resolve_current_including_archived(store, thread_id).await?
    } else {
        thread_rollout_resolver::resolve_current(store, thread_id).await?
    };
    let path =
        resolved
            .map(|resolved| resolved.path)
            .ok_or_else(|| ThreadStoreError::InvalidRequest {
                message: format!("no rollout found for thread id {thread_id}"),
            })?;

    let mut thread = read_thread_from_rollout_path(store, path).await?;
    thread.daybreak_enabled = daybreak_enabled;
    if let Some((model, reasoning_effort)) = persisted_model_settings {
        thread.model = model;
        thread.reasoning_effort = reasoning_effort;
    }
    if !params.include_archived && thread.archived_at.is_some() {
        return Err(ThreadStoreError::InvalidRequest {
            message: format!("thread {} is archived", thread.thread_id),
        });
    }
    Ok(thread)
}

pub(super) async fn read_thread_by_rollout_path(
    store: &LocalThreadStore,
    rollout_path: std::path::PathBuf,
    include_archived: bool,
    include_history: bool,
) -> ThreadStoreResult<StoredThread> {
    if include_history {
        return Err(ThreadStoreError::Unsupported {
            operation: "paginated_threads",
        });
    }
    let path = resolve_requested_rollout_path(store, rollout_path).await?;
    let mut thread = read_thread_from_rollout_path(store, path.clone()).await?;
    if !include_archived && thread.archived_at.is_some() {
        return Err(ThreadStoreError::InvalidRequest {
            message: format!("thread {} is archived", thread.thread_id),
        });
    }
    if let Some(mut metadata) = read_sqlite_metadata(store, thread.thread_id).await {
        // Paginated display metadata lives in SQLite because rollout history may be partial.
        metadata.rollout_path = path;
        metadata.archived_at = thread.archived_at;
        thread = stored_thread_from_sqlite_metadata(store, metadata).await?;
    }
    Ok(thread)
}

impl LocalThreadStore {
    /// Compare the caller's path with the selected writer source, not just its filename.
    pub async fn resume_paths_match(
        &self,
        requested: &std::path::Path,
        selected: &std::path::Path,
    ) -> bool {
        let home = &self.config.codex_home;
        let requested = home.join(requested);
        let selected = home.join(selected);
        let Ok(physical) = resolve_requested_rollout_path(self, selected.clone()).await else {
            return false;
        };
        if requested != selected
            && !resolve_requested_rollout_path(self, requested.clone())
                .await
                .is_ok_and(|path| path == physical)
        {
            return false;
        }
        // Merge-safety anchor: a linked collection is valid, but neither spelling may use a nested link to escape it.
        for name in [
            codex_rollout::SESSIONS_SUBDIR,
            codex_rollout::ARCHIVED_SESSIONS_SUBDIR,
        ] {
            let root = home.join(name);
            let configured = requested.starts_with(&root) || selected.starts_with(&root);
            let Ok(collection) = codex_rollout::RolloutCollection::resolve(home, name) else {
                if configured {
                    return false;
                }
                continue;
            };
            if !physical.starts_with(&collection.target)
                && (configured
                    || collection.layout(&requested).is_some()
                    || collection.layout(&selected).is_some())
            {
                return false;
            }
        }
        true
    }
}

pub(super) async fn resolve_requested_rollout_path(
    store: &LocalThreadStore,
    rollout_path: std::path::PathBuf,
) -> ThreadStoreResult<std::path::PathBuf> {
    let path = if rollout_path.is_relative() {
        store.config.codex_home.join(rollout_path)
    } else {
        rollout_path
    };
    match tokio::fs::metadata(path.as_path()).await {
        Ok(metadata) if metadata.is_dir() => {
            return Err(ThreadStoreError::InvalidRequest {
                message: format!(
                    "failed to resolve rollout path `{}`: path is a directory",
                    path.display()
                ),
            });
        }
        Ok(metadata) if !metadata.is_file() => {
            return Err(ThreadStoreError::InvalidRequest {
                message: format!(
                    "failed to resolve rollout path `{}`: path is not a file",
                    path.display()
                ),
            });
        }
        _ => {}
    }
    // Compression can replace the physical file after lookup, before canonicalization.
    // Resolve again from the requested path so either representation remains usable.
    let mut retries_remaining = 3;
    loop {
        let resolved_path = match codex_rollout::existing_rollout_path(path.as_path()).await {
            Some(path) => path,
            None if retries_remaining > 0 => {
                retries_remaining -= 1;
                continue;
            }
            None => {
                return Err(ThreadStoreError::InvalidRequest {
                    message: format!(
                        "failed to resolve rollout path `{}`: file does not exist",
                        path.display()
                    ),
                });
            }
        };
        match std::fs::canonicalize(&resolved_path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound && retries_remaining > 0 => {
                retries_remaining -= 1;
            }
            result => {
                return result.map_err(|err| ThreadStoreError::InvalidRequest {
                    message: format!(
                        "failed to resolve rollout path `{}`: {err}",
                        resolved_path.display()
                    ),
                });
            }
        }
    }
}

async fn read_thread_from_rollout_path(
    store: &LocalThreadStore,
    path: std::path::PathBuf,
) -> ThreadStoreResult<StoredThread> {
    let Some(item) = read_thread_item_from_rollout(path.clone()).await else {
        return stored_thread_from_session_meta(store, path).await;
    };
    let archived = rollout_path_is_archived(store.config.codex_home.as_path(), path.as_path());
    let mut thread = stored_thread_from_rollout_item(
        item,
        archived,
        store.config.default_model_provider_id.as_str(),
    )
    .ok_or_else(|| ThreadStoreError::Internal {
        message: format!("failed to read thread id from {}", path.display()),
    })?;
    thread.rollout_path = Some(codex_rollout::plain_rollout_path(path.as_path()));
    let meta_line = read_required_session_meta_line(path.as_path()).await?;
    thread.creator_user_id = meta_line.meta.creator_user_id;
    thread.creator_account_id = meta_line.meta.creator_account_id;
    thread.forked_from_id = meta_line.meta.forked_from_id;
    thread.parent_thread_id = meta_line.meta.parent_thread_id;
    if let Some(model_provider) = meta_line
        .meta
        .model_provider
        .filter(|provider| !provider.is_empty())
    {
        thread.model_provider = model_provider;
    }
    Ok(thread)
}

async fn read_sqlite_metadata(
    store: &LocalThreadStore,
    thread_id: codex_protocol::ThreadId,
) -> Option<ThreadMetadata> {
    let runtime = store.state_db().await?;
    runtime.get_thread(thread_id).await.ok().flatten()
}

pub(super) async fn stored_thread_from_sqlite_metadata(
    store: &LocalThreadStore,
    metadata: ThreadMetadata,
) -> ThreadStoreResult<StoredThread> {
    let session_meta = match read_required_session_meta_line(metadata.rollout_path.as_path()).await
    {
        Ok(meta_line) if meta_line.meta.id != metadata.id => {
            return Err(ThreadStoreError::Internal {
                message: format!(
                    "session metadata {} belongs to thread {}, expected {}",
                    metadata.rollout_path.display(),
                    meta_line.meta.id,
                    metadata.id
                ),
            });
        }
        Ok(meta_line) => Some(meta_line.meta),
        Err(_)
            if codex_rollout::existing_rollout_path(metadata.rollout_path.as_path())
                .await
                .is_none() =>
        {
            None
        }
        Err(err) => {
            return Err(ThreadStoreError::Internal {
                message: format!(
                    "failed to read session metadata {}: {err}",
                    metadata.rollout_path.display()
                ),
            });
        }
    };
    Ok(stored_thread_from_metadata(store, metadata, session_meta))
}

fn stored_thread_from_metadata(
    store: &LocalThreadStore,
    metadata: ThreadMetadata,
    session_meta: Option<SessionMeta>,
) -> StoredThread {
    let forked_from_id = session_meta.as_ref().and_then(|meta| meta.forked_from_id);
    let parent_thread_id = session_meta.as_ref().and_then(|meta| meta.parent_thread_id);
    let mut thread = stored_thread_from_state_metadata(store, metadata, parent_thread_id);
    if let Some(meta) = &session_meta {
        thread.creator_user_id = thread
            .creator_user_id
            .or_else(|| meta.creator_user_id.clone());
        thread.creator_account_id = thread
            .creator_account_id
            .or_else(|| meta.creator_account_id.clone());
    }
    thread.originator = thread.originator.or_else(|| {
        session_meta
            .map(|meta| meta.originator)
            .filter(|originator| !originator.is_empty())
    });
    thread.forked_from_id = forked_from_id;
    thread
}

pub(super) fn stored_thread_from_state_metadata(
    store: &LocalThreadStore,
    metadata: ThreadMetadata,
    parent_thread_id: Option<codex_protocol::ThreadId>,
) -> StoredThread {
    let name = sqlite_thread_name(&metadata);
    let rollout_path = codex_rollout::plain_rollout_path(metadata.rollout_path.as_path());
    let preview = metadata
        .preview
        .clone()
        .or_else(|| metadata.first_user_message.clone())
        .unwrap_or_default();
    let permission_profile =
        permission_profile_from_metadata_value(&metadata.sandbox_policy, metadata.cwd.as_path());
    StoredThread {
        creator_user_id: metadata.creator_user_id,
        creator_account_id: metadata.creator_account_id,
        thread_id: metadata.id,
        extra_config: None,
        rollout_path: Some(rollout_path),
        forked_from_id: None,
        parent_thread_id,
        preview,
        name,
        model_provider: if metadata.model_provider.is_empty() {
            store.config.default_model_provider_id.clone()
        } else {
            metadata.model_provider
        },
        model: metadata.model,
        reasoning_effort: metadata.reasoning_effort,
        created_at: metadata.created_at,
        updated_at: metadata.updated_at,
        recency_at: metadata.recency_at,
        archived_at: metadata.archived_at,
        section: metadata.section,
        section_position: metadata.section_position,
        section_entered_at: metadata.section_entered_at,
        project_id: metadata.project_id,
        daybreak_enabled: metadata.daybreak_enabled,
        cwd: metadata.cwd,
        cli_version: metadata.cli_version,
        originator: metadata.originator,
        source: parse_session_source(&metadata.source),
        thread_source: metadata.thread_source,
        agent_nickname: metadata.agent_nickname,
        agent_role: metadata.agent_role,
        agent_path: metadata.agent_path,
        git_info: git_info_from_parts(
            metadata.git_sha,
            metadata.git_branch,
            metadata.git_origin_url,
        ),
        approval_mode: parse_or_default(&metadata.approval_mode, AskForApproval::OnRequest),
        permission_profile,
        token_usage: None,
        first_user_message: metadata.first_user_message,
        history: None,
    }
}

async fn stored_thread_from_session_meta(
    store: &LocalThreadStore,
    path: std::path::PathBuf,
) -> ThreadStoreResult<StoredThread> {
    let meta_line = read_required_session_meta_line(path.as_path()).await?;
    let archived = rollout_path_is_archived(store.config.codex_home.as_path(), path.as_path());
    Ok(stored_thread_from_meta_line(
        store, meta_line, path, archived,
    ))
}

async fn read_required_session_meta_line(
    path: &std::path::Path,
) -> ThreadStoreResult<SessionMetaLine> {
    read_session_meta_line(path)
        .await
        .map_err(|err| ThreadStoreError::Internal {
            message: format!("failed to read session metadata {}: {err}", path.display()),
        })
}

fn stored_thread_from_meta_line(
    store: &LocalThreadStore,
    meta_line: SessionMetaLine,
    path: std::path::PathBuf,
    archived: bool,
) -> StoredThread {
    let created_at = parse_rfc3339_non_optional(&meta_line.meta.timestamp).unwrap_or_else(Utc::now);
    let updated_at = std::fs::metadata(path.as_path())
        .ok()
        .and_then(|meta| meta.modified().ok())
        .map(DateTime::<Utc>::from)
        .unwrap_or(created_at);
    let rollout_path = codex_rollout::plain_rollout_path(path.as_path());
    StoredThread {
        creator_user_id: meta_line.meta.creator_user_id,
        creator_account_id: meta_line.meta.creator_account_id,
        thread_id: meta_line.meta.id,
        extra_config: None,
        rollout_path: Some(rollout_path),
        forked_from_id: meta_line.meta.forked_from_id,
        parent_thread_id: meta_line.meta.parent_thread_id,
        preview: String::new(),
        name: None,
        model_provider: meta_line
            .meta
            .model_provider
            .filter(|provider| !provider.is_empty())
            .unwrap_or_else(|| store.config.default_model_provider_id.clone()),
        model: None,
        reasoning_effort: None,
        created_at,
        updated_at,
        recency_at: updated_at,
        archived_at: archived.then_some(updated_at),
        section: None,
        section_position: None,
        section_entered_at: None,
        project_id: None,
        daybreak_enabled: None,
        cwd: meta_line.meta.cwd,
        cli_version: meta_line.meta.cli_version,
        originator: (!meta_line.meta.originator.is_empty()).then_some(meta_line.meta.originator),
        source: meta_line.meta.source,
        thread_source: meta_line.meta.thread_source,
        agent_nickname: meta_line.meta.agent_nickname,
        agent_role: meta_line.meta.agent_role,
        agent_path: meta_line.meta.agent_path,
        git_info: meta_line.git,
        approval_mode: AskForApproval::OnRequest,
        permission_profile: PermissionProfile::read_only(),
        token_usage: None,
        first_user_message: None,
        history: None,
    }
}

fn parse_session_source(source: &str) -> SessionSource {
    serde_json::from_str(source)
        .or_else(|_| serde_json::from_value(serde_json::Value::String(source.to_string())))
        .unwrap_or(SessionSource::Unknown)
}

fn parse_or_default<T>(value: &str, default: T) -> T
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_str(value)
        .or_else(|_| serde_json::from_value(serde_json::Value::String(value.to_string())))
        .unwrap_or(default)
}

fn parse_rfc3339_non_optional(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::PathBuf;

    use chrono::Utc;
    use codex_protocol::ThreadId;
    use codex_protocol::openai_models::ReasoningEffort;
    use codex_protocol::protocol::SandboxPolicy;
    use codex_protocol::protocol::SessionSource;
    use codex_protocol::protocol::ThreadHistoryMode;
    use codex_state::ThreadMetadataBuilder;
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;
    use uuid::Uuid;

    use super::*;
    use crate::ThreadStore;
    use crate::local::LocalThreadStore;
    use crate::local::test_support::test_config;
    use crate::local::test_support::write_archived_session_file;
    use crate::local::test_support::write_session_file;
    use crate::local::test_support::write_session_file_with_fork;

    #[tokio::test]
    async fn read_thread_returns_active_rollout_summary() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let uuid = Uuid::from_u128(205);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let active_path =
            write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");

        let thread = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: false,
                include_history: false,
            })
            .await
            .expect("read thread");

        assert_eq!(thread.thread_id, thread_id);
        assert_eq!(thread.rollout_path, Some(active_path));
        assert_eq!(thread.archived_at, None);
        assert_eq!(thread.preview, "Hello from user");
        assert!(thread.history.is_none());
        let history = store
            .load_history(LoadThreadHistoryParams {
                thread_id,
                include_archived: false,
            })
            .await
            .expect("load selected history");
        assert_eq!(history.thread_id, thread_id);
        assert!(matches!(
            store
                .read_thread(ReadThreadParams {
                    thread_id,
                    include_archived: false,
                    include_history: true
                })
                .await,
            Err(ThreadStoreError::Unsupported {
                operation: "paginated_threads"
            })
        ));
    }

    #[tokio::test]
    async fn read_thread_returns_rollout_path_summary() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let uuid = Uuid::from_u128(211);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let active_path =
            write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");
        let relative_path = active_path
            .strip_prefix(home.path())
            .expect("path should be under codex home")
            .to_path_buf();

        assert!(matches!(
            store
                .read_thread_by_rollout_path(
                    relative_path.clone(),
                    /*include_archived*/ false,
                    /*include_history*/ true
                )
                .await,
            Err(ThreadStoreError::Unsupported {
                operation: "paginated_threads"
            })
        ));
        let thread = store
            .read_thread_by_rollout_path(
                relative_path,
                /*include_archived*/ false,
                /*include_history*/ false,
            )
            .await
            .expect("read thread by rollout path");

        assert_eq!(thread.thread_id, thread_id);
        assert_eq!(
            thread.rollout_path,
            Some(std::fs::canonicalize(active_path).expect("canonical path"))
        );
        assert_eq!(thread.preview, "Hello from user");
    }

    #[tokio::test]
    async fn read_thread_rejects_non_paginated_headers_even_with_sqlite_metadata() {
        let home = TempDir::new().expect("temp dir");
        let config = test_config(home.path());
        let runtime = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("initialize state");
        let uuid = Uuid::new_v4();
        let thread_id = ThreadId::from_u128(uuid.as_u128());
        let path =
            write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");
        let metadata =
            ThreadMetadataBuilder::new(thread_id, path.clone(), Utc::now(), SessionSource::Cli)
                .build(&config.default_model_provider_id);
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("seed metadata");
        let store = LocalThreadStore::new(config, Some(runtime));
        let contents = std::fs::read_to_string(&path).expect("read rollout");
        let (header, tail) = contents.split_once('\n').expect("header and items");
        let mut header: serde_json::Value = serde_json::from_str(header).expect("parse header");
        for mode in [Some("legacy"), None] {
            let payload = header["payload"].as_object_mut().expect("session metadata");
            if let Some(mode) = mode {
                payload.insert("history_mode".to_string(), mode.into());
            } else {
                payload.remove("history_mode");
            }
            std::fs::write(&path, format!("{header}\n{tail}")).expect("replace header");
            store
                .read_thread(ReadThreadParams {
                    thread_id,
                    include_archived: false,
                    include_history: false,
                })
                .await
                .expect_err("SQLite cannot override an invalid header");
            store
                .load_history(LoadThreadHistoryParams {
                    thread_id,
                    include_archived: false,
                })
                .await
                .expect_err("invalid header cannot be replayed");
        }
    }

    #[tokio::test]
    async fn read_thread_by_rollout_path_preserves_sqlite_name_and_git_info() {
        let home = TempDir::new().expect("temp dir");
        let config = test_config(home.path());
        let uuid = Uuid::from_u128(223);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let active_path =
            write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");
        let runtime = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("state db should initialize");
        let store = LocalThreadStore::new(config.clone(), Some(runtime.clone()));
        let mut builder = ThreadMetadataBuilder::new(
            thread_id,
            active_path.clone(),
            Utc::now(),
            SessionSource::Cli,
        );
        builder.model_provider = Some(config.default_model_provider_id.clone());
        builder.git_branch = Some("sqlite-branch".to_string());
        let recency_at = chrono::DateTime::parse_from_rfc3339("2026-01-03T12:00:00Z")
            .expect("timestamp should parse")
            .with_timezone(&Utc);
        builder.recency_at = Some(recency_at);
        let mut metadata = builder.build(config.default_model_provider_id.as_str());
        metadata.name = Some("SQLite name".to_string());
        metadata.section = Some(codex_state::ThreadSection {
            id: codex_state::PINNED_THREAD_SECTION_ID.to_string(),
            name: codex_state::PINNED_THREAD_SECTION_NAME.to_string(),
            appearance: None,
        });
        metadata.section_position = Some(2_000_000);
        metadata.section_entered_at = Some(recency_at);
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("state db upsert should succeed");
        codex_rollout::append_thread_name(home.path(), thread_id, "Latest index name")
            .await
            .expect("append thread name");

        let thread = store
            .read_thread_by_rollout_path(
                active_path,
                /*include_archived*/ false,
                /*include_history*/ false,
            )
            .await
            .expect("read thread by rollout path");

        let git_info = thread.git_info.expect("git info should be present");
        assert_eq!(thread.name.as_deref(), Some("SQLite name"));
        assert_eq!(thread.recency_at, recency_at);
        assert_eq!(
            thread.section.as_ref().map(|section| section.id.as_str()),
            Some(codex_state::PINNED_THREAD_SECTION_ID)
        );
        assert_eq!(thread.section_position, Some(2_000_000));
        assert_eq!(thread.section_entered_at, Some(recency_at));
        assert_eq!(git_info.branch.as_deref(), Some("sqlite-branch"));
        assert_eq!(git_info.commit_hash, None);
        assert_eq!(git_info.repository_url, None);
    }

    #[tokio::test]
    async fn read_thread_returns_archived_rollout_when_requested() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let uuid = Uuid::from_u128(207);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let archived_path = write_archived_session_file(home.path(), "2025-01-03T12-00-00", uuid)
            .expect("archived session file");

        let active_only_err = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: false,
                include_history: false,
            })
            .await
            .expect_err("active-only read should fail for archived rollout");
        let ThreadStoreError::InvalidRequest { message } = active_only_err else {
            panic!("expected invalid request error");
        };
        assert_eq!(
            message,
            format!("no rollout found for thread id {thread_id}")
        );

        let thread = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: true,
                include_history: false,
            })
            .await
            .expect("read archived thread");

        assert_eq!(thread.thread_id, thread_id);
        assert_eq!(thread.rollout_path, Some(archived_path));
        assert!(thread.archived_at.is_some());
        assert_eq!(thread.preview, "Archived user message");
        assert!(thread.history.is_none());
    }

    #[tokio::test]
    async fn read_thread_prefers_active_rollout_over_archived() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let uuid = Uuid::from_u128(208);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let active_path =
            write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");
        write_archived_session_file(home.path(), "2025-01-03T12-00-00", uuid)
            .expect("archived session file");

        let thread = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: true,
                include_history: false,
            })
            .await
            .expect("read thread");

        assert_eq!(thread.rollout_path, Some(active_path));
        assert_eq!(thread.archived_at, None);
        assert_eq!(thread.preview, "Hello from user");
    }

    #[tokio::test]
    async fn read_thread_returns_forked_from_id() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let uuid = Uuid::from_u128(209);
        let parent_uuid = Uuid::from_u128(210);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let parent_thread_id =
            ThreadId::from_string(&parent_uuid.to_string()).expect("valid parent thread id");
        write_session_file_with_fork(
            home.path(),
            home.path().join("sessions/2025/01/03"),
            "2025-01-03T12-00-00",
            uuid,
            "Forked user message",
            Some("test-provider"),
            Some(parent_uuid),
        )
        .expect("forked session file");

        let thread = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: false,
                include_history: false,
            })
            .await
            .expect("read thread");

        assert_eq!(thread.forked_from_id, Some(parent_thread_id));
    }

    #[tokio::test]
    async fn read_thread_applies_sqlite_thread_name() {
        let home = TempDir::new().expect("temp dir");
        let config = test_config(home.path());
        let uuid = Uuid::from_u128(212);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let rollout_path =
            write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");
        let runtime = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("state db should initialize");
        let store = LocalThreadStore::new(config.clone(), Some(runtime.clone()));
        let mut builder =
            ThreadMetadataBuilder::new(thread_id, rollout_path, Utc::now(), SessionSource::Cli);
        builder.model_provider = Some(config.default_model_provider_id.clone());
        builder.cwd = home.path().to_path_buf();
        builder.cli_version = Some("test_version".to_string());
        let mut metadata = builder.build(config.default_model_provider_id.as_str());
        metadata.name = Some("Saved title".to_string());
        metadata.first_user_message = Some("Hello from user".to_string());
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("state db upsert should succeed");

        let thread = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: false,
                include_history: false,
            })
            .await
            .expect("read thread");

        assert_eq!(thread.name, Some("Saved title".to_string()));
    }

    #[tokio::test]
    async fn read_paginated_thread_prefers_sqlite_display_metadata() {
        let home = TempDir::new().expect("temp dir");
        let config = test_config(home.path());
        let uuid = Uuid::from_u128(228);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let rollout_path =
            write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");
        let runtime = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("state db should initialize");
        let store = LocalThreadStore::new(config.clone(), Some(runtime.clone()));
        let mut builder = ThreadMetadataBuilder::new(
            thread_id,
            rollout_path.clone(),
            Utc::now(),
            SessionSource::Cli,
        );
        builder.history_mode = ThreadHistoryMode::Paginated;
        builder.model_provider = Some("Canonical SQLite provider".to_string());
        builder.cwd = home.path().to_path_buf();
        let mut metadata = builder.build(config.default_model_provider_id.as_str());
        metadata.name = Some("Canonical SQLite name".to_string());
        metadata.preview = Some("Canonical SQLite preview".to_string());
        metadata.first_user_message = Some("Canonical SQLite first user message".to_string());
        metadata.title = "Canonical SQLite derived title".to_string();
        metadata.model = Some("Canonical SQLite model".to_string());
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("state db upsert should succeed");
        codex_rollout::append_thread_name(home.path(), thread_id, "Stale index name")
            .await
            .expect("append legacy thread name");

        let thread_by_id = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: false,
                include_history: false,
            })
            .await
            .expect("read thread");
        let thread_by_path = store
            .read_thread_by_rollout_path(
                rollout_path,
                /*include_archived*/ false,
                /*include_history*/ false,
            )
            .await
            .expect("read thread by rollout path");

        for thread in [thread_by_id, thread_by_path] {
            assert_eq!(
                (
                    thread.name.as_deref(),
                    thread.preview.as_str(),
                    thread.first_user_message.as_deref(),
                    thread.model_provider.as_str(),
                    thread.model.as_deref(),
                    thread.originator.as_deref(),
                ),
                (
                    Some("Canonical SQLite name"),
                    "Canonical SQLite preview",
                    Some("Canonical SQLite first user message"),
                    "Canonical SQLite provider",
                    Some("Canonical SQLite model"),
                    Some("test_originator"),
                )
            );
        }
    }

    #[tokio::test]
    async fn read_thread_returns_permission_profile_from_sqlite_metadata() {
        let home = TempDir::new().expect("temp dir");
        let config = test_config(home.path());
        let uuid = Uuid::from_u128(225);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let rollout_path =
            write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");
        let runtime = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("state db should initialize");
        let store = LocalThreadStore::new(config.clone(), Some(runtime.clone()));
        let mut builder =
            ThreadMetadataBuilder::new(thread_id, rollout_path, Utc::now(), SessionSource::Cli);
        builder.model_provider = Some(config.default_model_provider_id.clone());
        builder.cwd = home.path().to_path_buf();
        let mut metadata = builder.build(config.default_model_provider_id.as_str());
        let permission_profile: PermissionProfile = PermissionProfile::Disabled;
        metadata.sandbox_policy =
            serde_json::to_string(&permission_profile).expect("serialize profile");
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("state db upsert should succeed");

        let thread = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: false,
                include_history: false,
            })
            .await
            .expect("read thread");

        assert_eq!(thread.preview, "");
        assert_eq!(thread.permission_profile, PermissionProfile::Disabled);
    }

    #[tokio::test]
    async fn read_thread_accepts_legacy_sandbox_policy_metadata() {
        let home = TempDir::new().expect("temp dir");
        let config = test_config(home.path());
        let uuid = Uuid::from_u128(226);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let rollout_path =
            write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");
        let runtime = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("state db should initialize");
        let store = LocalThreadStore::new(config.clone(), Some(runtime.clone()));
        let mut builder =
            ThreadMetadataBuilder::new(thread_id, rollout_path, Utc::now(), SessionSource::Cli);
        builder.model_provider = Some(config.default_model_provider_id.clone());
        builder.cwd = home.path().to_path_buf();
        let mut metadata = builder.build(config.default_model_provider_id.as_str());
        metadata.sandbox_policy = "danger-full-access".to_string();
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("state db upsert should succeed");

        let thread = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: false,
                include_history: false,
            })
            .await
            .expect("read thread");

        assert_eq!(thread.permission_profile, PermissionProfile::Disabled);
    }

    #[tokio::test]
    async fn read_thread_preserves_sqlite_cwd_when_rollout_metadata_is_stale() {
        let home = TempDir::new().expect("temp dir");
        let config = test_config(home.path());
        let runtime = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("state db should initialize");
        let store = LocalThreadStore::new(config.clone(), Some(runtime.clone()));
        let uuid = Uuid::from_u128(224);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let day_dir = home.path().join("sessions/2025/01/03");
        std::fs::create_dir_all(&day_dir).expect("sessions dir");
        let rollout_path = day_dir.join(format!("rollout-2025-01-03T12-00-00-{uuid}.jsonl"));
        let mut file = std::fs::File::create(&rollout_path).expect("session file");
        let rollout_cwd = PathBuf::from("/");
        let meta = serde_json::json!({
            "timestamp": "2025-01-03T12:00:00Z",
            "type": "session_meta",
            "ordinal": 0,
            "payload": {
                "history_mode": "paginated",
                "session_id": uuid,
                "id": uuid,
                "timestamp": "2025-01-03T12:00:00Z",
                "cwd": rollout_cwd,
                "originator": "test_originator",
                "cli_version": "test_version",
                "source": "cli",
                "model_provider": "rollout-provider"
            },
        });
        writeln!(file, "{meta}").expect("write session meta");
        let user_event = codex_rollout::RolloutLine {
            timestamp: "2025-01-03T12:00:00Z".to_string(),
            ordinal: Some(1),
            item: crate::local::test_support::user_message_item(thread_id, "Hello from rollout"),
        };
        writeln!(
            file,
            "{}",
            serde_json::to_string(&user_event).expect("serialize user event")
        )
        .expect("write user event");

        let mut builder = ThreadMetadataBuilder::new(
            thread_id,
            rollout_path.clone(),
            Utc::now(),
            SessionSource::Cli,
        );
        builder.model_provider = Some(config.default_model_provider_id.clone());
        let sqlite_cwd = home.path().join("sqlite-workspace");
        builder.cwd = sqlite_cwd.clone();
        let mut metadata = builder.build(config.default_model_provider_id.as_str());
        metadata.name = Some("Saved title".to_string());
        metadata.first_user_message = Some("Hello from sqlite".to_string());
        metadata.sandbox_policy = "workspace-write".to_string();
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("state db upsert should succeed");

        let thread = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: false,
                include_history: false,
            })
            .await
            .expect("read thread");

        assert_eq!(thread.thread_id, thread_id);
        assert_eq!(thread.rollout_path, Some(rollout_path.clone()));
        assert_eq!(thread.preview, "Hello from sqlite");
        assert_eq!(thread.name, Some("Saved title".to_string()));
        assert_eq!(thread.model_provider, config.default_model_provider_id);
        assert_eq!(thread.cwd, sqlite_cwd);
        let legacy_policy = SandboxPolicy::WorkspaceWrite {
            writable_roots: Vec::new(),
            network_access: false,
            exclude_tmpdir_env_var: false,
            exclude_slash_tmp: false,
        };
        assert_eq!(
            thread.permission_profile,
            PermissionProfile::from_legacy_sandbox_policy_for_cwd(
                &legacy_policy,
                sqlite_cwd.as_path()
            )
        );

        let thread_by_rollout_path = store
            .read_thread_by_rollout_path(
                rollout_path.clone(),
                /*include_archived*/ false,
                /*include_history*/ false,
            )
            .await
            .expect("read thread by rollout path");

        assert_eq!(thread_by_rollout_path.cwd, sqlite_cwd);
        assert_eq!(
            thread_by_rollout_path.permission_profile,
            thread.permission_profile
        );

        metadata.cwd = PathBuf::new();
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("update state db with empty cwd");

        for thread in [
            store
                .read_thread(ReadThreadParams {
                    thread_id,
                    include_archived: false,
                    include_history: false,
                })
                .await
                .expect("read thread with empty sqlite cwd"),
            store
                .read_thread_by_rollout_path(
                    rollout_path.clone(),
                    /*include_archived*/ false,
                    /*include_history*/ false,
                )
                .await
                .expect("read rollout path with empty sqlite cwd"),
        ] {
            assert_eq!(thread.cwd, PathBuf::new());
        }

        metadata.cwd = sqlite_cwd;
        metadata.rollout_path =
            write_session_file(home.path(), "2025-01-04T12-00-00", uuid).expect("newer rollout");
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("update state db with newer rollout");

        let thread_from_requested_rollout = store
            .read_thread_by_rollout_path(
                rollout_path,
                /*include_archived*/ false,
                /*include_history*/ false,
            )
            .await
            .expect("read explicitly requested rollout");

        assert_eq!(thread_from_requested_rollout.cwd, metadata.cwd);
    }

    #[tokio::test]
    async fn read_thread_ignores_index_name_without_sqlite() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let uuid = Uuid::from_u128(213);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");
        codex_rollout::append_thread_name(home.path(), thread_id, "Legacy title")
            .await
            .expect("append legacy thread name");

        let thread = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: false,
                include_history: false,
            })
            .await
            .expect("read thread");

        assert_eq!(thread.name, None);
    }

    #[tokio::test]
    async fn read_thread_uses_sqlite_metadata_for_rollout_without_user_preview() {
        let home = TempDir::new().expect("temp dir");
        let config = test_config(home.path());
        let uuid = Uuid::from_u128(217);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let day_dir = home.path().join("sessions/2025/01/03");
        std::fs::create_dir_all(&day_dir).expect("sessions dir");
        let rollout_path = day_dir.join(format!("rollout-2025-01-03T12-00-00-{uuid}.jsonl"));
        let mut file = std::fs::File::create(&rollout_path).expect("session file");
        let mut meta = serde_json::json!({
            "timestamp": "2025-01-03T12-00-00",
            "type": "session_meta",
            "ordinal": 0,
            "payload": {
                "history_mode": "paginated",
                "session_id": uuid,
                "id": uuid,
                "timestamp": "2025-01-03T12-00-00",
                "cwd": home.path(),
                "originator": "test_originator",
                "cli_version": "test_version",
                "source": "cli",
                "model_provider": "rollout-provider"
            },
        });
        writeln!(file, "{meta}").expect("write session meta");

        let runtime = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("state db should initialize");
        let store = LocalThreadStore::new(config.clone(), Some(runtime.clone()));
        let mut builder = ThreadMetadataBuilder::new(
            thread_id,
            rollout_path.clone(),
            Utc::now(),
            SessionSource::Cli,
        );
        builder.model_provider = Some("sqlite-provider".to_string());
        builder.cwd = home.path().join("workspace");
        builder.cli_version = Some("sqlite-cli".to_string());
        let mut metadata = builder.build(config.default_model_provider_id.as_str());
        metadata.name = Some("Command-only thread".to_string());
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("state db upsert should succeed");

        let thread = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: false,
                include_history: false,
            })
            .await
            .expect("read thread");

        assert_eq!(thread.thread_id, thread_id);
        assert_eq!(thread.rollout_path, Some(rollout_path));
        assert_eq!(thread.preview, "");
        assert_eq!(thread.name.as_deref(), Some("Command-only thread"));
        assert_eq!(thread.model_provider, "sqlite-provider");
        assert_eq!(thread.cwd, home.path().join("workspace"));
        assert_eq!(thread.cli_version, "sqlite-cli");
        assert_eq!(thread.originator.as_deref(), Some("test_originator"));
        let history = store
            .load_history(LoadThreadHistoryParams {
                thread_id,
                include_archived: false,
            })
            .await
            .expect("load selected history");
        assert_eq!(history.thread_id, thread_id);
        assert_eq!(history.items.len(), 1);

        for (sqlite_originator, rollout_originator, expected_originator) in [
            (
                Some("saved_client"),
                "test_originator",
                Some("saved_client"),
            ),
            (None, "", None),
        ] {
            meta["payload"]["originator"] = serde_json::json!(rollout_originator);
            std::fs::write(&metadata.rollout_path, format!("{meta}\n"))
                .expect("write session meta");
            metadata.originator = sqlite_originator.map(str::to_owned);
            let thread = stored_thread_from_sqlite_metadata(&store, metadata.clone())
                .await
                .expect("read SQLite and session metadata");
            assert_eq!(thread.originator.as_deref(), expected_originator);
        }
    }

    #[tokio::test]
    async fn missing_selected_rollout_keeps_metadata_but_rejects_replay() {
        let home = TempDir::new().expect("temp dir");
        let external = TempDir::new().expect("external temp dir");
        let config = test_config(home.path());
        let uuid = Uuid::from_u128(220);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let _unselected =
            write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");
        let stale_path = external.path().join("missing-rollout.jsonl");
        let runtime = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("state db should initialize");
        let store = LocalThreadStore::new(config.clone(), Some(runtime.clone()));
        let mut builder = ThreadMetadataBuilder::new(
            thread_id,
            stale_path.clone(),
            Utc::now(),
            SessionSource::Cli,
        );
        builder.model_provider = Some("stale-sqlite-provider".to_string());
        let mut metadata = builder.build(config.default_model_provider_id.as_str());
        metadata.first_user_message = Some("stale sqlite preview".to_string());
        metadata.model = Some("persisted-model".to_string());
        metadata.reasoning_effort = Some(ReasoningEffort::High);
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("state db upsert should succeed");

        let thread = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: true,
                include_history: false,
            })
            .await
            .expect("read thread");

        assert_eq!(thread.thread_id, thread_id);
        assert_eq!(thread.rollout_path, Some(stale_path));
        assert_eq!(thread.preview, "stale sqlite preview");
        assert_eq!(thread.model_provider, "stale-sqlite-provider");
        assert_eq!(
            (thread.model.as_deref(), thread.reasoning_effort),
            (Some("persisted-model"), Some(ReasoningEffort::High))
        );
        assert!(
            store
                .load_history(LoadThreadHistoryParams {
                    thread_id,
                    include_archived: true
                })
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn read_thread_rejects_sqlite_path_pointing_to_another_thread() {
        let home = TempDir::new().expect("temp dir");
        let external = TempDir::new().expect("external temp dir");
        let config = test_config(home.path());
        let uuid = Uuid::from_u128(221);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let _unselected =
            write_session_file(home.path(), "2025-01-03T12-00-00", uuid).expect("session file");
        let other_uuid = Uuid::from_u128(222);
        let stale_path = write_session_file(external.path(), "2025-01-04T12-00-00", other_uuid)
            .expect("other session file");
        let runtime = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("state db should initialize");
        let store = LocalThreadStore::new(config.clone(), Some(runtime.clone()));
        let mut builder =
            ThreadMetadataBuilder::new(thread_id, stale_path, Utc::now(), SessionSource::Cli);
        builder.model_provider = Some("wrong-sqlite-provider".to_string());
        let mut metadata = builder.build(config.default_model_provider_id.as_str());
        metadata.first_user_message = Some("wrong sqlite preview".to_string());
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("state db upsert should succeed");

        let error = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: true,
                include_history: false,
            })
            .await
            .expect_err("reject mismatched header");
        assert!(
            matches!(error, ThreadStoreError::Internal { message } if message.contains("belongs to thread"))
        );
        assert!(
            store
                .load_history(LoadThreadHistoryParams {
                    thread_id,
                    include_archived: true
                })
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn read_thread_uses_session_meta_for_rollout_without_user_preview_or_sqlite_metadata() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let uuid = Uuid::from_u128(218);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let day_dir = home.path().join("sessions/2025/01/03");
        std::fs::create_dir_all(&day_dir).expect("sessions dir");
        let rollout_path = day_dir.join(format!("rollout-2025-01-03T12-00-00-{uuid}.jsonl"));
        let mut file = std::fs::File::create(&rollout_path).expect("session file");
        let meta = serde_json::json!({
            "timestamp": "2025-01-03T12:00:00Z",
            "type": "session_meta",
            "ordinal": 0,
            "payload": {
                "history_mode": "paginated",
                "session_id": uuid,
                "id": uuid,
                "timestamp": "2025-01-03T12:00:00Z",
                "cwd": home.path(),
                "originator": "test_originator",
                "cli_version": "test_version",
                "source": "cli",
                "model_provider": "rollout-provider"
            },
        });
        writeln!(file, "{meta}").expect("write session meta");

        let thread = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: false,
                include_history: false,
            })
            .await
            .expect("read thread");

        assert_eq!(thread.thread_id, thread_id);
        assert_eq!(thread.rollout_path, Some(rollout_path));
        assert_eq!(thread.preview, "");
        assert_eq!(thread.name, None);
        assert_eq!(thread.model_provider, "rollout-provider");
        assert_eq!(
            thread.created_at,
            parse_rfc3339_non_optional("2025-01-03T12:00:00Z").unwrap()
        );
        assert!(thread.updated_at >= thread.created_at);
        assert_eq!(thread.archived_at, None);
        assert_eq!(thread.cwd, home.path());
        assert_eq!(thread.cli_version, "test_version");
        assert_eq!(thread.source, SessionSource::Cli);
        let history = store
            .load_history(LoadThreadHistoryParams {
                thread_id,
                include_archived: false,
            })
            .await
            .expect("load selected history");
        assert_eq!(history.thread_id, thread_id);
        assert_eq!(history.items.len(), 1);
    }

    #[tokio::test]
    async fn read_thread_falls_back_to_sqlite_summary() {
        let home = TempDir::new().expect("temp dir");
        let external = TempDir::new().expect("external temp dir");
        let config = test_config(home.path());
        let uuid = Uuid::from_u128(214);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let rollout_path = external
            .path()
            .join(format!("rollout-2025-01-03T12-00-00-{uuid}.jsonl"));
        let runtime = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("state db should initialize");
        let store = LocalThreadStore::new(config.clone(), Some(runtime.clone()));
        let mut builder = ThreadMetadataBuilder::new(
            thread_id,
            rollout_path.clone(),
            Utc::now(),
            SessionSource::Exec,
        );
        builder.model_provider = Some("sqlite-provider".to_string());
        builder.cwd = external.path().join("workspace");
        builder.cli_version = Some("sqlite-cli".to_string());
        let mut metadata = builder.build(config.default_model_provider_id.as_str());
        metadata.preview = Some("optimize the benchmark".to_string());
        metadata.first_user_message = Some("next normal prompt".to_string());
        metadata.title = "next normal prompt".to_string();
        metadata.model = Some("sqlite-model".to_string());
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("state db upsert should succeed");

        let thread = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: false,
                include_history: false,
            })
            .await
            .expect("read thread");

        assert_eq!(thread.thread_id, thread_id);
        assert_eq!(thread.rollout_path, Some(rollout_path));
        assert_eq!(thread.preview, "optimize the benchmark");
        assert_eq!(
            thread.first_user_message.as_deref(),
            Some("next normal prompt")
        );
        assert_eq!(thread.name, None);
        assert_eq!(thread.model_provider, "sqlite-provider");
        assert_eq!(thread.model.as_deref(), Some("sqlite-model"));
        assert_eq!(thread.cwd, external.path().join("workspace"));
        assert_eq!(thread.cli_version, "sqlite-cli");
        assert_eq!(thread.source, SessionSource::Exec);
        assert_eq!(thread.archived_at, None);
        assert!(thread.history.is_none());
    }

    #[tokio::test]
    async fn read_thread_sqlite_fallback_respects_include_archived() {
        let home = TempDir::new().expect("temp dir");
        let external = TempDir::new().expect("external temp dir");
        let config = test_config(home.path());
        let uuid = Uuid::from_u128(216);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let rollout_path = external
            .path()
            .join(format!("rollout-2025-01-03T12-00-00-{uuid}.jsonl"));
        let runtime = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("state db should initialize");
        let mut builder =
            ThreadMetadataBuilder::new(thread_id, rollout_path, Utc::now(), SessionSource::Cli);
        let store = LocalThreadStore::new(config.clone(), Some(runtime.clone()));
        builder.archived_at = Some(Utc::now());
        let mut metadata = builder.build(config.default_model_provider_id.as_str());
        metadata.first_user_message = Some("Archived SQLite preview".to_string());
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("state db upsert should succeed");

        let active_only_err = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: false,
                include_history: false,
            })
            .await
            .expect_err("active-only read should fail for archived metadata");
        let ThreadStoreError::InvalidRequest { message } = active_only_err else {
            panic!("expected invalid request error");
        };
        assert_eq!(
            message,
            format!("no rollout found for thread id {thread_id}")
        );

        let thread = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: true,
                include_history: false,
            })
            .await
            .expect("read archived thread");

        assert_eq!(thread.thread_id, thread_id);
        assert_eq!(thread.preview, "Archived SQLite preview");
        assert!(thread.archived_at.is_some());
    }

    #[tokio::test]
    async fn read_thread_sqlite_fallback_loads_archived_history() {
        let home = TempDir::new().expect("temp dir");
        let config = test_config(home.path());
        let uuid = Uuid::from_u128(219);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");
        let archived_path = write_archived_session_file(home.path(), "2025-01-03T12-00-00", uuid)
            .expect("archived session file");
        let runtime = codex_state::StateRuntime::init(
            config.sqlite.clone(),
            config.default_model_provider_id.clone(),
        )
        .await
        .expect("state db should initialize");
        let store = LocalThreadStore::new(config.clone(), Some(runtime.clone()));
        let mut builder = ThreadMetadataBuilder::new(
            thread_id,
            archived_path.clone(),
            Utc::now(),
            SessionSource::Cli,
        );
        builder.archived_at = Some(Utc::now());
        let mut metadata = builder.build(config.default_model_provider_id.as_str());
        metadata.first_user_message = Some("Archived SQLite preview".to_string());
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("state db upsert should succeed");

        let thread = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: true,
                include_history: false,
            })
            .await
            .expect("read archived thread");

        assert_eq!(thread.thread_id, thread_id);
        assert_eq!(thread.rollout_path, Some(archived_path));
        assert_eq!(thread.preview, "Archived SQLite preview");
        assert!(thread.archived_at.is_some());
        let history = store
            .load_history(LoadThreadHistoryParams {
                thread_id,
                include_archived: true,
            })
            .await
            .expect("load selected history");
        assert_eq!(history.thread_id, thread_id);
        assert_eq!(history.items.len(), 3);
    }

    #[tokio::test]
    async fn read_thread_fails_without_rollout() {
        let home = TempDir::new().expect("temp dir");
        let store = LocalThreadStore::new(test_config(home.path()), /*state_db*/ None);
        let uuid = Uuid::from_u128(206);
        let thread_id = ThreadId::from_string(&uuid.to_string()).expect("valid thread id");

        let err = store
            .read_thread(ReadThreadParams {
                thread_id,
                include_archived: false,
                include_history: false,
            })
            .await
            .expect_err("read should fail without rollout");

        let ThreadStoreError::InvalidRequest { message } = err else {
            panic!("expected invalid request error");
        };
        assert_eq!(
            message,
            format!("no rollout found for thread id {thread_id}")
        );
    }
}
