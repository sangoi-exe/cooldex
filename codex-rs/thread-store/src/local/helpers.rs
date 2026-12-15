use std::collections::HashMap;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::FileTimes;
use std::fs::OpenOptions;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;

use chrono::DateTime;
use chrono::NaiveDate;
use chrono::Utc;
use codex_git_utils::GitSha;
use codex_protocol::SanitizedGitUrl;
use codex_protocol::ThreadId;
use codex_protocol::models::PermissionProfile;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::GitInfo;
use codex_protocol::protocol::NetworkAccess;
use codex_protocol::protocol::SandboxPolicy;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_rollout::ARCHIVED_SESSIONS_SUBDIR;
use codex_rollout::RolloutReferenceIndex;
use codex_rollout::SESSIONS_SUBDIR;
use codex_rollout::ThreadItem;
use codex_rollout::find_thread_names_by_ids;
use codex_state::ThreadMetadata;

use super::LocalThreadStore;
use crate::StoredThread;
use crate::ThreadStoreError;
use crate::ThreadStoreResult;

// Merge-safety anchor: the family directory, not a branch filename or UUID, owns the opening day.
pub(super) fn family_day(anchor: &Path, root_id: ThreadId) -> ThreadStoreResult<NaiveDate> {
    let invalid = || ThreadStoreError::Internal {
        message: format!("invalid session family path: {}", anchor.display()),
    };
    // <sessions>/YYYY/MM/DD/<session>/<thread>/<rollout>/<birth file>
    let family = anchor.ancestors().nth(3).ok_or_else(invalid)?;
    let day = family.parent().ok_or_else(invalid)?;
    let root = day.ancestors().nth(3).ok_or_else(invalid)?;
    if family.file_name().and_then(OsStr::to_str) != Some(root_id.to_string().as_str())
        || !matches!(
            root.file_name().and_then(OsStr::to_str),
            Some(SESSIONS_SUBDIR | ARCHIVED_SESSIONS_SUBDIR)
        )
    {
        return Err(invalid());
    }
    let date = day.strip_prefix(root).map_err(|_| invalid())?;
    NaiveDate::parse_from_str(&date.to_string_lossy().replace('\\', "/"), "%Y/%m/%d")
        .map_err(|_| invalid())
}

pub(super) fn rollout_path_is_archived(codex_home: &Path, path: &Path) -> bool {
    path.starts_with(codex_home.join(ARCHIVED_SESSIONS_SUBDIR))
        || path
            .components()
            .any(|component| component.as_os_str() == OsStr::new(ARCHIVED_SESSIONS_SUBDIR))
}

pub(super) fn owned_rollout_paths_from_index(
    index: &RolloutReferenceIndex,
    thread_id: ThreadId,
) -> Vec<PathBuf> {
    index
        .rollouts_for_thread(thread_id)
        .map(|(_, path)| path.to_path_buf())
        .collect()
}

// Merge-safety anchor: the immutable birth filename selects a branch, not a standalone file.
// Validate the whole managed suffix before moving the branch and all of its physical parts.
pub(super) fn managed_rollout_branch(
    codex_home: &Path,
    root_name: &str,
    thread_id: ThreadId,
    anchor: &Path,
) -> ThreadStoreResult<PathBuf> {
    let invalid = || ThreadStoreError::InvalidRequest {
        message: format!(
            "invalid managed rollout for thread {thread_id}: {}",
            anchor.display()
        ),
    };
    let root = codex_home
        .join(root_name)
        .canonicalize()
        .map_err(|_| invalid())?;
    let canonical = anchor.canonicalize().map_err(|_| invalid())?;
    let branch = canonical.parent().ok_or_else(invalid)?;
    let thread = branch.parent().ok_or_else(invalid)?;
    let session = thread.parent().ok_or_else(invalid)?;
    let session_id = session
        .file_name()
        .and_then(OsStr::to_str)
        .and_then(|id| ThreadId::from_string(id).ok())
        .ok_or_else(invalid)?;
    let rollout_id = codex_rollout::rollout_id_from_path(&canonical).ok_or_else(invalid)?;
    if canonical.ancestors().nth(7) != Some(root.as_path())
        || canonical.file_name() != anchor.file_name()
        || codex_rollout::thread_id_from_rollout_path(&canonical) != Some(thread_id)
        || thread.file_name() != Some(OsStr::new(&thread_id.to_string()))
        || branch.file_name() != Some(OsStr::new(&rollout_id.to_string()))
        || !canonical.is_file()
    {
        return Err(invalid());
    }
    family_day(&canonical, session_id)?;
    let birth = codex_rollout::plain_rollout_path(&canonical);
    for entry in branch.read_dir().map_err(|_| invalid())? {
        let path = entry.map_err(|_| invalid())?.path();
        if codex_rollout::rollout_id_from_path(&path).is_some()
            && codex_rollout::plain_rollout_path(&path) != birth
        {
            return Err(invalid());
        }
    }
    Ok(branch.to_path_buf())
}

pub(super) struct RolloutMoves {
    pub(super) selected: PathBuf,
    branches: Vec<(PathBuf, PathBuf)>,
}

impl RolloutMoves {
    pub(super) fn restore(&self, mut message: String) -> ThreadStoreError {
        for (source, destination) in self.branches.iter().rev() {
            if let Err(err) = rename_branch(destination, source) {
                message.push_str(&format!("; failed to restore {}: {err}", source.display()));
            }
        }
        ThreadStoreError::Internal { message }
    }
}

fn rename_branch(source: &Path, destination: &Path) -> std::io::Result<()> {
    match destination.symlink_metadata() {
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                destination.display().to_string(),
            ));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    std::fs::rename(source, destination)
}

pub(super) fn move_rollout_branches(
    home: &Path,
    thread_id: ThreadId,
    selected: &Path,
    mut paths: Vec<PathBuf>,
    source: super::thread_rollout_resolver::RolloutLocation,
) -> ThreadStoreResult<RolloutMoves> {
    use super::thread_rollout_resolver::RolloutLocation;
    let (from, to) = match source {
        RolloutLocation::Unarchived => (SESSIONS_SUBDIR, ARCHIVED_SESSIONS_SUBDIR),
        RolloutLocation::Archived => (ARCHIVED_SESSIONS_SUBDIR, SESSIONS_SUBDIR),
    };
    let io_error = |err: std::io::Error| ThreadStoreError::Internal {
        message: format!("failed to prepare rollout move for {thread_id}: {err}"),
    };
    let root = home.join(from).canonicalize().map_err(io_error)?;
    let destination_root = home.join(to);
    std::fs::create_dir_all(&destination_root).map_err(io_error)?;
    let canonical_destination = destination_root.canonicalize().map_err(io_error)?;
    let mut branches = Vec::new();
    let mut selected_destination = None;
    if !paths.iter().any(|path| path == selected) {
        paths.push(selected.to_path_buf());
    }
    for path in paths {
        let branch = managed_rollout_branch(home, from, thread_id, &path)?;
        let suffix = branch
            .strip_prefix(&root)
            .expect("validated managed branch");
        let destination = destination_root.join(suffix);
        if path == selected {
            selected_destination =
                Some(destination.join(path.file_name().expect("validated anchor name")));
        }
        if branches.iter().any(|(source, _)| source == &branch) {
            continue;
        }
        let parent = destination.parent().expect("managed thread directory");
        std::fs::create_dir_all(parent).map_err(io_error)?;
        if parent.canonicalize().map_err(io_error)?
            != canonical_destination.join(suffix.parent().expect("thread suffix"))
        {
            return Err(ThreadStoreError::InvalidRequest {
                message: format!("invalid rollout destination: {}", destination.display()),
            });
        }
        branches.push((branch, destination));
    }
    let selected = selected_destination.expect("selected branch included");
    let mut moves = RolloutMoves { selected, branches };
    for (index, (source, destination)) in moves.branches.iter().enumerate() {
        if let Err(err) = rename_branch(source, destination) {
            moves.branches.truncate(index);
            return Err(moves.restore(format!("failed to move rollout for {thread_id}: {err}")));
        }
    }
    Ok(moves)
}

pub(super) async fn touch_active_part(path: &Path) -> std::io::Result<()> {
    let active = codex_rollout::active_rollout_path(path)?;
    let path = codex_rollout::existing_rollout_path(&active)
        .await
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
    let times = FileTimes::new().set_modified(SystemTime::now());
    OpenOptions::new().append(true).open(path)?.set_times(times)
}

pub(super) fn stored_thread_from_rollout_item(
    item: ThreadItem,
    archived: bool,
    default_provider: &str,
) -> Option<StoredThread> {
    let thread_id = item
        .thread_id
        .or_else(|| thread_id_from_rollout_path(item.path.as_path()))?;
    let created_at = parse_rfc3339(item.created_at.as_deref()).unwrap_or_else(Utc::now);
    let updated_at = parse_rfc3339(item.updated_at.as_deref()).unwrap_or(created_at);
    let recency_at = parse_rfc3339(item.recency_at.as_deref()).unwrap_or(updated_at);
    let archived_at = archived.then_some(updated_at);
    let git_info = git_info_from_parts(
        item.git_sha.clone(),
        item.git_branch.clone(),
        item.git_origin_url.clone(),
    );
    let source = item.source.unwrap_or(SessionSource::Unknown);
    let preview = item
        .preview
        .clone()
        .or_else(|| item.first_user_message.clone())
        .unwrap_or_default();
    let rollout_path = codex_rollout::plain_rollout_path(item.path.as_path());

    Some(StoredThread {
        creator_user_id: None,
        creator_account_id: None,
        thread_id,
        extra_config: None,
        rollout_path: Some(rollout_path),
        forked_from_id: None,
        parent_thread_id: item.parent_thread_id,
        preview,
        name: codex_state::is_guardian_review_source(&source)
            .then(|| codex_state::GUARDIAN_THREAD_TITLE.to_string()),
        model_provider: item
            .model_provider
            .filter(|provider| !provider.is_empty())
            .unwrap_or_else(|| default_provider.to_string()),
        model: item.model,
        reasoning_effort: item.reasoning_effort,
        created_at,
        updated_at,
        recency_at,
        archived_at,
        section: item.section,
        section_position: None,
        section_entered_at: None,
        project_id: item.project_id,
        daybreak_enabled: item.daybreak_enabled,
        cwd: item.cwd.unwrap_or_default(),
        cli_version: item.cli_version.unwrap_or_default(),
        originator: item.originator,
        source,
        history_mode: item.history_mode,
        thread_source: None,
        agent_nickname: item.agent_nickname,
        agent_role: item.agent_role,
        agent_path: None,
        git_info,
        approval_mode: AskForApproval::OnRequest,
        permission_profile: PermissionProfile::read_only(),
        token_usage: None,
        first_user_message: item.first_user_message,
        history: None,
    })
}

pub(super) fn permission_profile_from_metadata_value(value: &str, cwd: &Path) -> PermissionProfile {
    serde_json::from_str::<PermissionProfile>(value)
        .or_else(|_| {
            parse_legacy_sandbox_policy(value)
                .map(|policy| PermissionProfile::from_legacy_sandbox_policy_for_cwd(&policy, cwd))
        })
        .unwrap_or_else(|_| PermissionProfile::read_only())
}

pub(super) fn permission_profile_to_metadata_value(
    permission_profile: &PermissionProfile,
) -> String {
    match serde_json::to_string(permission_profile) {
        Ok(value) => value,
        Err(err) => {
            tracing::warn!("failed to serialize permission profile metadata: {err}");
            String::new()
        }
    }
}

pub(super) fn sqlite_thread_name(metadata: &ThreadMetadata) -> Option<String> {
    metadata
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

pub(super) async fn resolve_thread_section_metadata(
    state_db: &codex_state::StateRuntime,
    thread_ids: &[ThreadId],
) -> HashMap<ThreadId, (Option<i64>, Option<DateTime<Utc>>)> {
    if thread_ids.is_empty() {
        return HashMap::new();
    }

    state_db
        .get_thread_section_ordering(thread_ids)
        .await
        .unwrap_or_default()
}

/// DB-only listings require complete names; ordinary listings retain best-effort enrichment.
pub(super) async fn resolve_thread_names(
    store: &LocalThreadStore,
    thread_history_modes: &HashMap<ThreadId, ThreadHistoryMode>,
    use_state_db_only: bool,
) -> ThreadStoreResult<HashMap<ThreadId, String>> {
    let legacy_thread_ids = thread_history_modes
        .iter()
        .filter_map(|(&thread_id, &history_mode)| {
            (history_mode == ThreadHistoryMode::Legacy).then_some(thread_id)
        })
        .collect::<HashSet<_>>();
    let mut names =
        match find_thread_names_by_ids(store.config.codex_home.as_path(), &legacy_thread_ids).await
        {
            Ok(names) => names,
            Err(err) if use_state_db_only => {
                return Err(ThreadStoreError::Internal {
                    message: format!("failed to read indexed thread names: {err}"),
                });
            }
            Err(_) => HashMap::new(),
        };
    if let Some(state_db_ctx) = store.state_db().await {
        let thread_ids = thread_history_modes.keys().copied().collect::<Vec<_>>();
        let metadata_by_id = match state_db_ctx.get_threads(&thread_ids).await {
            Ok(metadata) => metadata,
            Err(err) if use_state_db_only => {
                return Err(ThreadStoreError::Internal {
                    message: format!("failed to read thread names from state DB: {err}"),
                });
            }
            Err(_) => return Ok(names),
        };
        for (&thread_id, &history_mode) in thread_history_modes {
            let Some(metadata) = metadata_by_id.get(&thread_id) else {
                continue;
            };
            let name = match history_mode {
                ThreadHistoryMode::Legacy => distinct_thread_metadata_title(metadata),
                ThreadHistoryMode::Paginated => sqlite_thread_name(metadata),
            };
            if let Some(name) = name {
                if history_mode == ThreadHistoryMode::Legacy && has_guardian_default_title(metadata)
                {
                    names.entry(thread_id).or_insert(name);
                } else {
                    names.insert(thread_id, name);
                }
            }
        }
    }
    Ok(names)
}

/// Identifies the derived Guardian label, which must yield to legacy indexed names.
pub(super) fn has_guardian_default_title(metadata: &ThreadMetadata) -> bool {
    metadata.title.trim() == codex_state::GUARDIAN_THREAD_TITLE
        && serde_json::from_str::<SessionSource>(&metadata.source)
            .as_ref()
            .is_ok_and(codex_state::is_guardian_review_source)
}

pub(super) fn distinct_thread_metadata_title(metadata: &ThreadMetadata) -> Option<String> {
    let title = metadata.title.trim();
    if title.is_empty() || metadata.first_user_message.as_deref().map(str::trim) == Some(title) {
        None
    } else {
        Some(title.to_string())
    }
}

pub(super) fn set_thread_name(thread: &mut StoredThread, name: String) {
    if thread.history_mode == ThreadHistoryMode::Paginated || thread.preview.trim() != name.trim() {
        thread.name = Some(name);
    }
}

fn parse_rfc3339(value: Option<&str>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value?)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn parse_legacy_sandbox_policy(value: &str) -> serde_json::Result<SandboxPolicy> {
    serde_json::from_str(value)
        .or_else(|_| serde_json::from_value(serde_json::Value::String(value.to_string())))
        .or_else(|_| match value {
            "danger-full-access" => Ok(SandboxPolicy::DangerFullAccess),
            "read-only" => Ok(SandboxPolicy::new_read_only_policy()),
            "workspace-write" => Ok(SandboxPolicy::new_workspace_write_policy()),
            "external-sandbox" => Ok(SandboxPolicy::ExternalSandbox {
                network_access: NetworkAccess::Restricted,
            }),
            _ => serde_json::from_value(serde_json::Value::String(value.to_string())),
        })
}

pub(super) fn git_info_from_parts(
    sha: Option<String>,
    branch: Option<String>,
    origin_url: Option<SanitizedGitUrl>,
) -> Option<GitInfo> {
    if sha.is_none() && branch.is_none() && origin_url.is_none() {
        return None;
    }
    Some(GitInfo {
        commit_hash: sha.as_deref().map(GitSha::new),
        branch,
        repository_url: origin_url,
    })
}

fn thread_id_from_rollout_path(path: &Path) -> Option<ThreadId> {
    let file_name = path.file_name()?.to_str()?;
    let file_name = file_name.strip_suffix(".zst").unwrap_or(file_name);
    let stem = file_name.strip_suffix(".jsonl")?;
    if stem.len() < 37 {
        return None;
    }
    let uuid_start = stem.len().saturating_sub(36);
    if !stem[..uuid_start].ends_with('-') {
        return None;
    }
    ThreadId::from_string(&stem[uuid_start..]).ok()
}

#[cfg(test)]
mod tests {
    use codex_protocol::protocol::SubAgentSource;
    use codex_rollout::ThreadItem;
    use pretty_assertions::assert_eq;
    use uuid::Uuid;

    use super::*;

    #[test]
    fn guardian_rollout_conversion_preserves_name_and_logical_path() {
        let uuid = Uuid::from_u128(1);
        let compressed_path = PathBuf::from(format!(
            "/tmp/sessions/2025/01/03/rollout-2025-01-03T12-00-00-{uuid}.jsonl.zst"
        ));
        let thread = stored_thread_from_rollout_item(
            ThreadItem {
                path: compressed_path.clone(),
                source: Some(SessionSource::SubAgent(SubAgentSource::Other(
                    "guardian".to_string(),
                ))),
                ..Default::default()
            },
            /*archived*/ false,
            "test-provider",
        )
        .expect("stored thread");

        assert_eq!(thread.name.as_deref(), Some("Guardian review"));
        assert_eq!(
            thread.rollout_path,
            Some(
                compressed_path.with_file_name(format!("rollout-2025-01-03T12-00-00-{uuid}.jsonl"))
            )
        );
    }
}
