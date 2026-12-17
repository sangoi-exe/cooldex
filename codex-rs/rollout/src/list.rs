#![allow(warnings, clippy::all)]

use codex_utils_path as path_utils;
use memchr::memmem::Finder;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::ops::ControlFlow;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::LazyLock;
use time::OffsetDateTime;
use time::PrimitiveDateTime;
use time::format_description::FormatItem;
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;
use uuid::Uuid;

#[path = "list_files.rs"]
mod files;
pub use files::ManagedRolloutLayout;
pub use files::RolloutCollection;
pub(crate) use files::managed_directory;
pub(crate) use files::managed_rollout;
pub use files::managed_rollout_layout;

use super::ARCHIVED_SESSIONS_SUBDIR;
use super::SESSIONS_SUBDIR;
use super::compression;
use super::rollout_file_name::RolloutFileName;
use crate::RolloutItem;
use crate::protocol::EventMsg;
use crate::state_db;
use codex_protocol::RolloutId;
use codex_protocol::SanitizedGitUrl;
use codex_protocol::ThreadId;
use codex_protocol::items::TurnItem;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::SessionMetaLine;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::user_message_preview;
use serde_json::Value;

/// Returned page of thread (thread) summaries.
#[derive(Debug, Default, PartialEq)]
pub struct ThreadsPage {
    /// Thread summaries ordered newest first.
    pub items: Vec<ThreadItem>,
    /// Opaque pagination token to resume after the last item, or `None` if end.
    pub next_cursor: Option<Cursor>,
    /// Total number of files touched while scanning this request.
    pub num_scanned_files: usize,
    /// True if a hard scan cap was hit; consider resuming with `next_cursor`.
    pub reached_scan_cap: bool,
}

/// Summary information for a thread rollout file.
#[derive(Debug, PartialEq, Default)]
pub struct ThreadItem {
    /// Originator recorded at creation, if available.
    pub originator: Option<String>,
    /// Absolute path to the rollout file.
    pub path: PathBuf,
    /// Thread ID from session metadata.
    pub thread_id: Option<ThreadId>,
    /// First user message captured for this thread, if any.
    pub first_user_message: Option<String>,
    /// Best available user-facing preview for discovery and list display.
    pub preview: Option<String>,
    /// The user-selected section in SQLite-owned metadata.
    pub section: Option<codex_state::ThreadSection>,
    /// Canonical project assignment in SQLite-owned metadata.
    pub project_id: Option<String>,
    /// Saved Daybreak choice in SQLite-owned metadata, when available.
    pub daybreak_enabled: Option<bool>,
    /// Working directory from session metadata.
    pub cwd: Option<PathBuf>,
    /// Git branch from session metadata.
    pub git_branch: Option<String>,
    /// Git commit SHA from session metadata.
    pub git_sha: Option<String>,
    /// Git origin URL from session metadata.
    pub git_origin_url: Option<SanitizedGitUrl>,
    /// Session source from session metadata.
    pub source: Option<SessionSource>,
    /// Immediate control/spawn parent thread id from session metadata.
    pub parent_thread_id: Option<ThreadId>,
    /// Random unique nickname from session metadata for AgentControl-spawned sub-agents.
    pub agent_nickname: Option<String>,
    /// Role (agent_role) from session metadata for AgentControl-spawned sub-agents.
    pub agent_role: Option<String>,
    /// Model provider from session metadata.
    pub model_provider: Option<String>,
    /// Latest persisted model in SQLite-owned metadata, when available.
    pub model: Option<String>,
    /// Latest persisted reasoning effort in SQLite-owned metadata, when available.
    pub reasoning_effort: Option<ReasoningEffort>,
    /// CLI version from session metadata.
    pub cli_version: Option<String>,
    /// RFC3339 timestamp string for when the session was created, if available.
    /// created_at comes from the filename timestamp with second precision.
    pub created_at: Option<String>,
    /// RFC3339 timestamp string for the most recent update (from file mtime).
    pub updated_at: Option<String>,
    /// RFC3339 timestamp string used for product recency ordering.
    pub recency_at: Option<String>,
}

#[allow(dead_code)]
#[deprecated(note = "use ThreadItem")]
pub type ConversationItem = ThreadItem;
#[allow(dead_code)]
#[deprecated(note = "use ThreadsPage")]
pub type ConversationsPage = ThreadsPage;

#[derive(Default)]
struct HeadTailSummary {
    originator: Option<String>,
    saw_session_meta: bool,
    attached_to_parent: bool,
    thread_id: Option<ThreadId>,
    first_user_message: Option<String>,
    preview: Option<String>,
    cwd: Option<PathBuf>,
    git_branch: Option<String>,
    git_sha: Option<String>,
    git_origin_url: Option<SanitizedGitUrl>,
    source: Option<SessionSource>,
    parent_thread_id: Option<ThreadId>,
    agent_nickname: Option<String>,
    agent_role: Option<String>,
    model_provider: Option<String>,
    cli_version: Option<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
}

/// Bound metadata and content reads; filename ownership must span the collection.
const MAX_SCAN_FILES: usize = 10000;
const HEAD_RECORD_LIMIT: usize = 10;
const USER_EVENT_SCAN_LIMIT: usize = 200;

// Unicode escapes can spell part of the outer event tag.
static EVENT_MSG_MARKERS: LazyLock<[Finder<'static>; 2]> =
    LazyLock::new(|| [Finder::new(br#""event_msg""#), Finder::new(br"\u")]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadSortKey {
    CreatedAt,
    UpdatedAt,
    RecencyAt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDirection {
    Asc,
    Desc,
}

pub struct ThreadListConfig<'a> {
    pub allowed_sources: &'a [SessionSource],
    pub model_providers: Option<&'a [String]>,
    pub cwd_filters: Option<&'a [PathBuf]>,
    pub default_provider: &'a str,
    pub state_db_ctx: Option<&'a codex_state::StateRuntime>,
}

/// Pagination cursor identifying the last item in a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    ts: OffsetDateTime,
    id: Option<ThreadId>,
}

impl Cursor {
    pub(crate) fn with_thread_id(ts: OffsetDateTime, id: ThreadId) -> Self {
        Self { ts, id: Some(id) }
    }

    pub(crate) fn timestamp(&self) -> OffsetDateTime {
        self.ts
    }

    pub(crate) fn thread_id(&self) -> Option<ThreadId> {
        self.id
    }
}

/// Resume the descending file scan after the previous row. A legacy cursor
/// without a thread ID skips every file at its timestamp.
#[derive(Clone, Copy)]
struct AnchorState {
    ts: OffsetDateTime,
    id: Option<Uuid>,
}

impl AnchorState {
    fn new(cursor: &Cursor) -> Self {
        Self {
            ts: cursor.ts,
            id: cursor
                .id
                .and_then(|id| Uuid::parse_str(&id.to_string()).ok()),
        }
    }

    fn should_skip(&self, ts: OffsetDateTime, id: Uuid) -> bool {
        ts > self.ts || (ts == self.ts && self.id.is_none_or(|anchor| id >= anchor))
    }
}

impl serde::Serialize for Cursor {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let ts_str = self
            .ts
            .format(&Rfc3339)
            .map_err(|e| serde::ser::Error::custom(format!("format error: {e}")))?;
        match self.id {
            Some(id) => serializer.serialize_str(&format!("{ts_str}|{id}")),
            None => serializer.serialize_str(&ts_str),
        }
    }
}

impl<'de> serde::Deserialize<'de> for Cursor {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        parse_cursor(&s).ok_or_else(|| serde::de::Error::custom("invalid cursor"))
    }
}

impl From<codex_state::Anchor> for Cursor {
    fn from(anchor: codex_state::Anchor) -> Self {
        let ts = anchor
            .ts
            .timestamp_nanos_opt()
            .and_then(|nanos| OffsetDateTime::from_unix_timestamp_nanos(nanos as i128).ok())
            .unwrap_or(OffsetDateTime::UNIX_EPOCH);
        Self { ts, id: anchor.id }
    }
}

/// Retrieve recorded thread file paths with token pagination. The returned `next_cursor`
/// can be supplied on the next call to resume after the last returned item, resilient to
/// concurrent new sessions being appended. Ordering is stable by the requested sort key
/// (timestamp desc).
pub async fn get_threads(
    codex_home: &Path,
    page_size: usize,
    cursor: Option<&Cursor>,
    sort_key: ThreadSortKey,
    allowed_sources: &[SessionSource],
    model_providers: Option<&[String]>,
    cwd_filters: Option<&[PathBuf]>,
    default_provider: &str,
) -> io::Result<ThreadsPage> {
    let root = codex_home.join(SESSIONS_SUBDIR);
    get_threads_in_root(
        root,
        page_size,
        cursor,
        sort_key,
        ThreadListConfig {
            allowed_sources,
            model_providers,
            cwd_filters,
            default_provider,
            state_db_ctx: None,
        },
    )
    .await
}

pub async fn get_threads_in_root(
    root: PathBuf,
    page_size: usize,
    cursor: Option<&Cursor>,
    sort_key: ThreadSortKey,
    config: ThreadListConfig<'_>,
) -> io::Result<ThreadsPage> {
    if !root.exists() {
        return Ok(ThreadsPage {
            items: Vec::new(),
            next_cursor: None,
            num_scanned_files: 0,
            reached_scan_cap: false,
        });
    }

    let anchor = cursor.map(AnchorState::new);

    let filters = Arc::new(SummaryFilters {
        allowed_sources: config.allowed_sources.to_vec(),
        provider_matcher: config
            .model_providers
            .and_then(|providers| ProviderMatcher::new(providers, config.default_provider)),
        cwd_filters: config.cwd_filters.map(<[PathBuf]>::to_vec),
        include_attached_threads: false,
    });

    let archived = root.file_name() == Some(OsStr::new(ARCHIVED_SESSIONS_SUBDIR));
    let preview_filter = if archived {
        PreviewFilter::IncludeEmpty
    } else {
        PreviewFilter::RequirePreview
    };
    let collection = RolloutCollection::from_root(root)?;
    let (mut candidates, scanned_files) =
        files::collect_candidates(&collection.configured, sort_key, anchor, MAX_SCAN_FILES).await?;
    let reached_scan_cap = candidates.len() == MAX_SCAN_FILES;
    candidates.sort_by_key(|candidate| Reverse((candidate.timestamp(sort_key), candidate.id)));

    let mut items = Vec::with_capacity(page_size);
    let mut more_matches_available = false;
    let mut selections = HashMap::new();
    for candidate in candidates {
        if sort_key != ThreadSortKey::CreatedAt
            && anchor.is_some_and(|anchor| {
                anchor.should_skip(candidate.timestamp(sort_key), candidate.id)
            })
        {
            continue;
        }
        let id = ThreadId::from_u128(candidate.id.as_u128());
        // Merge-safety anchor: neither an unsupported catalog owner nor a later edit authorizes filesystem selection or repair.
        let selected = match selections.entry(id) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let selected = match config.state_db_ctx {
                    Some(db) => db
                        .get_thread_for_discovery(id)
                        .await
                        .map_err(io::Error::other)?
                        .map_continue(|metadata| metadata.map(|thread| thread.rollout_path)),
                    None => ControlFlow::Continue(None),
                };
                entry.insert(selected)
            }
        };
        let ControlFlow::Continue(selected) = selected else {
            continue;
        };
        if let Some(selected) = selected {
            if collection.rollout_key(selected) != collection.rollout_key(&candidate.path) {
                continue;
            }
        } else if !candidate.unique {
            tracing::warn!(%id, "skipping thread without a unique rollout selection");
            continue;
        }
        let Some(updated_at) = candidate.updated_at else {
            tracing::warn!(%id, "skipping thread without readable active rollout metadata");
            continue;
        };
        if items.len() == page_size {
            more_matches_available = true;
            break;
        }
        if let Some(item) = build_thread_item(
            candidate.path,
            Arc::clone(&filters),
            format_rfc3339(updated_at),
            preview_filter,
        )
        .await
            && item.thread_id == Some(id)
        {
            items.push(item);
        }
    }
    let next_cursor = if more_matches_available || reached_scan_cap {
        items
            .last()
            .and_then(|item| item.filesystem_cursor(sort_key))
    } else {
        None
    };
    Ok(ThreadsPage {
        items,
        next_cursor,
        num_scanned_files: scanned_files,
        reached_scan_cap,
    })
}

/// Pagination cursor token format: an RFC3339 timestamp with an optional thread ID tie-breaker.
pub fn parse_cursor(token: &str) -> Option<Cursor> {
    let (timestamp, id) = match token.rsplit_once('|') {
        Some((timestamp, id)) => (timestamp, Some(ThreadId::from_string(id).ok()?)),
        None => (token, None),
    };

    let ts = OffsetDateTime::parse(timestamp, &Rfc3339)
        .ok()
        .or_else(|| {
            let format: &[FormatItem] =
                format_description!("[year]-[month]-[day]T[hour]-[minute]-[second]");
            PrimitiveDateTime::parse(timestamp, format)
                .ok()
                .map(PrimitiveDateTime::assume_utc)
        })?;

    Some(Cursor { ts, id })
}

impl ThreadItem {
    pub(crate) fn filesystem_sort_key(
        &self,
        sort_key: ThreadSortKey,
    ) -> Option<(OffsetDateTime, Uuid)> {
        let (created_at, id) =
            parse_timestamp_uuid_from_filename(self.path.file_name()?.to_str()?)?;
        let timestamp = match sort_key {
            ThreadSortKey::CreatedAt => created_at,
            ThreadSortKey::UpdatedAt => {
                let updated_at = self.updated_at.as_deref().or(self.created_at.as_deref())?;
                OffsetDateTime::parse(updated_at, &Rfc3339).ok()?
            }
            ThreadSortKey::RecencyAt => {
                let recency_at = self
                    .recency_at
                    .as_deref()
                    .or(self.updated_at.as_deref())
                    .or(self.created_at.as_deref())?;
                OffsetDateTime::parse(recency_at, &Rfc3339).ok()?
            }
        };
        Some((timestamp, id))
    }

    /// Cursor for this row in a filesystem listing, where creation order uses the rollout filename.
    pub fn filesystem_cursor(&self, sort_key: ThreadSortKey) -> Option<Cursor> {
        let (timestamp, id) = self.filesystem_sort_key(sort_key)?;
        Some(Cursor::with_thread_id(
            timestamp,
            ThreadId::from_u128(id.as_u128()),
        ))
    }
}

#[derive(Clone, Copy)]
enum PreviewFilter {
    RequirePreview,
    IncludeEmpty,
}

async fn build_thread_item(
    path: PathBuf,
    filters: Arc<SummaryFilters>,
    updated_at: Option<String>,
    preview_filter: PreviewFilter,
) -> Option<ThreadItem> {
    // Merge-safety anchor: scan the selected logical rollout, including published parts after the birth file.
    let summary =
        compression::read_rollout_lines(&path, move |lines| read_head_summary(lines, &filters))
            .await
            .ok()??;
    if matches!(preview_filter, PreviewFilter::IncludeEmpty) || summary.preview.is_some() {
        let HeadTailSummary {
            originator,
            thread_id,
            first_user_message,
            preview,
            cwd,
            git_branch,
            git_sha,
            git_origin_url,
            source,
            parent_thread_id,
            agent_nickname,
            agent_role,
            model_provider,
            cli_version,
            created_at,
            updated_at: mut summary_updated_at,
            ..
        } = summary;
        if summary_updated_at.is_none() {
            summary_updated_at = updated_at.or_else(|| created_at.clone());
        }
        return Some(ThreadItem {
            originator,
            path,
            thread_id,
            first_user_message,
            preview,
            section: None,
            project_id: None,
            daybreak_enabled: None,
            cwd,
            git_branch,
            git_sha,
            git_origin_url,
            source,
            parent_thread_id,
            agent_nickname,
            agent_role,
            model_provider,
            model: None,
            reasoning_effort: None,
            cli_version,
            created_at,
            recency_at: summary_updated_at.clone(),
            updated_at: summary_updated_at,
        });
    }
    None
}

/// Read a single rollout file into the same summary item shape used by thread listing.
///
/// This is for callers that already resolved a rollout path and need the same
/// metadata/preview extraction as list operations without scanning the whole
/// sessions tree.
pub async fn read_thread_item_from_rollout(path: PathBuf) -> Option<ThreadItem> {
    build_thread_item(
        path,
        Arc::new(SummaryFilters {
            allowed_sources: Vec::new(),
            provider_matcher: None,
            cwd_filters: None,
            include_attached_threads: true,
        }),
        /*updated_at*/ None,
        PreviewFilter::RequirePreview,
    )
    .await
}

pub(crate) fn parse_timestamp_uuid_from_filename(name: &str) -> Option<(OffsetDateTime, Uuid)> {
    let file_name = RolloutFileName::parse(name)?;
    let thread_id = Uuid::parse_str(&file_name.thread_id().to_string()).ok()?;
    Some((file_name.timestamp(), thread_id))
}

struct ThreadCandidate {
    path: PathBuf,
    id: Uuid,
    created_at: OffsetDateTime,
    updated_at: Option<OffsetDateTime>,
    unique: bool,
}

impl ThreadCandidate {
    fn timestamp(&self, sort_key: ThreadSortKey) -> OffsetDateTime {
        match sort_key {
            ThreadSortKey::CreatedAt => self.created_at,
            ThreadSortKey::UpdatedAt | ThreadSortKey::RecencyAt => {
                self.updated_at.unwrap_or(self.created_at)
            }
        }
    }
}

struct SummaryFilters {
    allowed_sources: Vec<SessionSource>,
    provider_matcher: Option<ProviderMatcher>,
    cwd_filters: Option<Vec<PathBuf>>,
    include_attached_threads: bool,
}

impl SummaryFilters {
    fn matches(&self, summary: &HeadTailSummary) -> bool {
        (self.include_attached_threads || !summary.attached_to_parent)
            && (self.allowed_sources.is_empty()
                || summary
                    .source
                    .as_ref()
                    .is_some_and(|source| self.allowed_sources.contains(source)))
            && self
                .provider_matcher
                .as_ref()
                .is_none_or(|matcher| matcher.matches(summary.model_provider.as_deref()))
            && self.cwd_filters.as_deref().is_none_or(|filters| {
                summary.cwd.as_ref().is_some_and(|cwd| {
                    filters
                        .iter()
                        .any(|filter| path_utils::paths_match_after_normalization(cwd, filter))
                })
            })
    }
}

struct ProviderMatcher {
    filters: Vec<String>,
    matches_default_provider: bool,
}

impl ProviderMatcher {
    fn new(filters: &[String], default_provider: &str) -> Option<Self> {
        if filters.is_empty() {
            return None;
        }

        let matches_default_provider = filters.iter().any(|provider| provider == default_provider);
        Some(Self {
            filters: filters.to_vec(),
            matches_default_provider,
        })
    }

    fn matches(&self, session_provider: Option<&str>) -> bool {
        match session_provider {
            Some(provider) => self.filters.iter().any(|candidate| candidate == provider),
            None => self.matches_default_provider,
        }
    }
}

fn parse_head_record(line: &str, saw_session_meta: bool) -> io::Result<Option<crate::RolloutLine>> {
    match crate::parse_rollout_line(line) {
        Ok(record) => Ok(Some(record)),
        Err(error) => {
            // Merge-safety anchor: never promote a copied header over an undecodable birth header.
            if !saw_session_meta
                && let Ok(value) = serde_json::from_str::<Value>(line)
                && value.get("type").and_then(Value::as_str) == Some("session_meta")
            {
                let (reason, error) =
                    match crate::recorder::reject_unknown_thread_history_mode(&value) {
                        Err(error) => ("invalid_history_mode", error),
                        Ok(()) => (
                            "invalid_metadata",
                            io::Error::new(io::ErrorKind::InvalidData, error),
                        ),
                    };
                return Err(io::Error::new(
                    error.kind(),
                    MetadataReadError { reason, error },
                ));
            }
            Ok(None)
        }
    }
}

fn read_head_summary(
    lines: &mut dyn Iterator<Item = io::Result<String>>,
    filters: &SummaryFilters,
) -> io::Result<Option<HeadTailSummary>> {
    let mut summary = HeadTailSummary::default();
    let mut lines_scanned = 0usize;
    let markers = LazyLock::force(&EVENT_MSG_MARKERS);

    while lines_scanned < HEAD_RECORD_LIMIT
        || (summary.saw_session_meta
            && (summary.preview.is_none() || summary.first_user_message.is_none())
            && lines_scanned < HEAD_RECORD_LIMIT + USER_EVENT_SCAN_LIMIT)
    {
        let Some(line) = lines.next().transpose()? else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        lines_scanned += 1;

        if summary.saw_session_meta
            && !markers
                .iter()
                .any(|marker| marker.find(trimmed.as_bytes()).is_some())
        {
            continue;
        }
        let Some(rollout_line) = parse_head_record(trimmed, summary.saw_session_meta)? else {
            continue;
        };

        match rollout_line.item {
            RolloutItem::SessionMeta(session_meta_line) => {
                if !summary.saw_session_meta {
                    summary.originator = (!session_meta_line.meta.originator.is_empty())
                        .then(|| session_meta_line.meta.originator.clone());
                    summary.source = Some(session_meta_line.meta.source.clone());
                    summary.attached_to_parent = session_meta_line.meta.attached_thread;
                    summary.parent_thread_id = session_meta_line.meta.parent_thread_id;
                    summary.agent_nickname = session_meta_line.meta.agent_nickname.clone();
                    summary.agent_role = session_meta_line.meta.agent_role.clone();
                    summary.model_provider = session_meta_line.meta.model_provider.clone();
                    summary.thread_id = Some(session_meta_line.meta.id);
                    summary.cwd = Some(session_meta_line.meta.cwd.clone());
                    summary.git_branch = session_meta_line
                        .git
                        .as_ref()
                        .and_then(|git| git.branch.clone());
                    summary.git_sha = session_meta_line
                        .git
                        .as_ref()
                        .and_then(|git| git.commit_hash.as_ref().map(|sha| sha.0.clone()));
                    summary.git_origin_url = session_meta_line
                        .git
                        .as_ref()
                        .and_then(|git| git.repository_url.clone());
                    summary.cli_version = Some(session_meta_line.meta.cli_version);
                    summary.created_at = Some(session_meta_line.meta.timestamp.clone());
                    summary.saw_session_meta = true;
                    if !filters.matches(&summary) {
                        return Ok(None);
                    }

                    if codex_state::is_guardian_review_source(&session_meta_line.meta.source) {
                        // The synthetic prompt is not needed for the thread summary.
                        summary.preview = Some(codex_state::GUARDIAN_THREAD_PREVIEW.to_string());
                        break;
                    }
                }
            }
            RolloutItem::ResponseItem(_) | RolloutItem::InterAgentCommunication(_) => {
                summary
                    .created_at
                    .get_or_insert_with(|| rollout_line.timestamp.clone());
            }
            RolloutItem::InterAgentCommunicationMetadata { .. } => {}
            RolloutItem::TurnContext(_) => {
                // Not included in `head`; skip.
            }
            RolloutItem::TokenUsageRecord(_) => {
                // Not included in `head`; skip.
            }
            RolloutItem::RetainedContext(_)
            | RolloutItem::WorldState(_)
            | RolloutItem::DynamicToolsUpdated { .. }
            | RolloutItem::SecurityRiskScore(_) => {
                // Not included in `head`; skip.
            }
            RolloutItem::RealtimeItem(_) => {
                // Realtime presentation does not affect model-visible thread summaries.
            }
            RolloutItem::Compacted(_) => {
                // Not included in `head`; skip.
            }
            // Merge-safety anchor: post-compaction recovery proof stays out of user-visible thread summaries and metadata scanning.
            RolloutItem::PostCompactRecoveryApplied(_) => {
                // Internal recovery proof; skip.
            }
            RolloutItem::EventMsg(ev) => {
                if let Some(preview) = event_msg_preview(&ev) {
                    let is_user_message = match &ev {
                        EventMsg::UserMessage(_) => true,
                        EventMsg::ItemCompleted(event) => {
                            matches!(event.item, TurnItem::UserMessage(_))
                        }
                        _ => false,
                    };
                    if summary.preview.is_none() {
                        summary.preview = Some(preview.clone());
                    }
                    if is_user_message && summary.first_user_message.is_none() {
                        summary.first_user_message = Some(preview);
                    }
                }
            }
        }

        if summary.saw_session_meta
            && summary.preview.is_some()
            && summary.first_user_message.is_some()
        {
            break;
        }
    }

    Ok(summary.saw_session_meta.then_some(summary))
}

/// Read up to `HEAD_RECORD_LIMIT` records from the start of the rollout file at `path`.
/// This should be enough to produce a summary including the session meta line.
pub async fn read_head_for_summary(path: &Path) -> io::Result<Vec<serde_json::Value>> {
    let mut lines = compression::open_rollout_line_reader(path).await?;
    let mut head = Vec::new();
    let mut saw_session_meta = false;

    while head.len() < HEAD_RECORD_LIMIT {
        let Some(line) = lines.next_line().await? else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(record) = parse_head_record(trimmed, saw_session_meta)? {
            match record.item {
                RolloutItem::SessionMeta(session_meta_line) => {
                    saw_session_meta = true;
                    if let Ok(value) = serde_json::to_value(session_meta_line) {
                        head.push(value);
                    }
                }
                RolloutItem::ResponseItem(item) => {
                    if let Ok(value) = serde_json::to_value(&item.item) {
                        head.push(value);
                    }
                }
                RolloutItem::InterAgentCommunication(communication) => {
                    if let Ok(value) = serde_json::to_value(communication.to_model_input_item()) {
                        head.push(value);
                    }
                }
                RolloutItem::InterAgentCommunicationMetadata { .. }
                | RolloutItem::Compacted(_)
                | RolloutItem::PostCompactRecoveryApplied(_)
                | RolloutItem::TurnContext(_)
                | RolloutItem::TokenUsageRecord(_)
                | RolloutItem::WorldState(_)
                | RolloutItem::RealtimeItem(_)
                | RolloutItem::RetainedContext(_)
                | RolloutItem::DynamicToolsUpdated { .. }
                | RolloutItem::SecurityRiskScore(_)
                | RolloutItem::EventMsg(_) => {}
            }
        }
    }

    Ok(head)
}

fn event_msg_preview(event: &EventMsg) -> Option<String> {
    match event {
        EventMsg::UserMessage(user) => user_message_preview(user),
        EventMsg::ItemCompleted(event) => match &event.item {
            TurnItem::UserMessage(user) => {
                user_message_preview(&user.as_legacy_user_message_event())
            }
            _ => None,
        },
        EventMsg::ThreadGoalUpdated(event) => {
            let objective = event.goal.objective.trim();
            (!objective.is_empty()).then(|| objective.to_string())
        }
        _ => None,
    }
}

/// A bounded diagnostic reason that preserves the original I/O error and redacts debug output.
pub(crate) struct MetadataReadError {
    pub(crate) reason: &'static str,
    error: io::Error,
}

impl fmt::Debug for MetadataReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MetadataReadError")
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl fmt::Display for MetadataReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(formatter)
    }
}

impl std::error::Error for MetadataReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Read the SessionMetaLine from the head of a rollout file for reuse by
/// callers that need the session metadata (e.g. to derive a cwd for config).
pub async fn read_session_meta_line(path: &Path) -> io::Result<SessionMetaLine> {
    // Merge-safety anchor: the birth header protects history references even when a later part is unavailable.
    let mut lines = compression::open_birth_line_reader(path).await?;
    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(record) = parse_head_record(trimmed, false)? else {
            continue;
        };
        match record.item {
            RolloutItem::SessionMeta(session_meta_line) => return Ok(*session_meta_line),
            RolloutItem::ResponseItem(_) | RolloutItem::InterAgentCommunication(_) => {
                return Err(io::Error::other(MetadataReadError {
                    reason: "response_before_metadata",
                    error: io::Error::other(format!(
                        "rollout at {} does not start with session metadata",
                        path.display()
                    )),
                }));
            }
            RolloutItem::InterAgentCommunicationMetadata { .. }
            | RolloutItem::Compacted(_)
            | RolloutItem::PostCompactRecoveryApplied(_)
            | RolloutItem::TurnContext(_)
            | RolloutItem::TokenUsageRecord(_)
            | RolloutItem::WorldState(_)
            | RolloutItem::RealtimeItem(_)
            | RolloutItem::RetainedContext(_)
            | RolloutItem::DynamicToolsUpdated { .. }
            | RolloutItem::SecurityRiskScore(_)
            | RolloutItem::EventMsg(_) => {}
        }
    }
    Err(io::Error::other(MetadataReadError {
        reason: "missing_metadata",
        error: io::Error::other(format!("rollout at {} is empty", path.display())),
    }))
}

fn format_rfc3339(dt: OffsetDateTime) -> Option<String> {
    dt.format(&Rfc3339).ok()
}

fn truncate_to_millis(dt: OffsetDateTime) -> Option<OffsetDateTime> {
    let millis_nanos = (dt.nanosecond() / 1_000_000) * 1_000_000;
    dt.replace_nanosecond(millis_nanos).ok()
}

async fn find_thread_path_by_id_str_in_subdir(
    codex_home: &Path,
    subdir: &str,
    id_str: &str,
    state_db_ctx: Option<&codex_state::StateRuntime>,
) -> io::Result<Option<PathBuf>> {
    // Validate UUID format early.
    if Uuid::parse_str(id_str).is_err() {
        return Ok(None);
    }

    // Prefer DB lookup, then fall back to rollout file search.
    // TODO(jif): sqlite migration phase 1
    let archived_only = match subdir {
        SESSIONS_SUBDIR => Some(false),
        ARCHIVED_SESSIONS_SUBDIR => Some(true),
        _ => None,
    };
    let thread_id = ThreadId::from_string(id_str).ok();
    let mut selected_source = None;
    let mut fallback_reason = state_db_ctx.is_none().then_some("db_unavailable");
    if let Some(state_db_ctx) = state_db_ctx
        && let Some(thread_id) = thread_id
    {
        match state_db_ctx
            .find_rollout_path_by_id(thread_id, archived_only)
            .await
        {
            Ok(Some(db_path)) => {
                if let Some(existing_db_path) =
                    compression::existing_rollout_path(db_path.as_path()).await
                {
                    match read_session_meta_line(&existing_db_path).await {
                        Ok(meta_line) if meta_line.meta.id == thread_id => {
                            return Ok(Some(existing_db_path));
                        }
                        Ok(meta_line) => {
                            tracing::error!(
                                "state db returned rollout path for thread {id_str} but file belongs to thread {}: {}",
                                meta_line.meta.id,
                                existing_db_path.display()
                            );
                            tracing::warn!(
                                "state db discrepancy during find_thread_path_by_id_str_in_subdir: mismatched_db_path"
                            );
                            codex_state::record_fallback(
                                "find_thread_path",
                                "mismatch",
                                /*telemetry_override*/ None,
                            );
                        }
                        Err(err) => {
                            tracing::debug!(
                                "state db returned rollout path for thread {id_str} that could not be verified: {}: {err}",
                                existing_db_path.display()
                            );
                            return Ok(Some(existing_db_path));
                        }
                    }
                } else {
                    let Some(source) = crate::rollout_id_from_path(&db_path) else {
                        return Ok(None);
                    };
                    selected_source = Some(source);
                    tracing::error!(
                        "state db returned stale rollout path for thread {id_str}: {}",
                        db_path.display()
                    );
                    tracing::warn!(
                        "state db discrepancy during find_thread_path_by_id_str_in_subdir: stale_db_path"
                    );
                    codex_state::record_fallback(
                        "find_thread_path",
                        "stale_path",
                        /*telemetry_override*/ None,
                    );
                }
            }
            Ok(None) => {
                // A selected branch in the other store is not a missing catalog row.
                if let Ok(Some(_)) = state_db_ctx.find_rollout_path_by_id(thread_id, None).await {
                    return Ok(None);
                }
                fallback_reason = Some("missing_row");
            }
            Err(err) => {
                tracing::warn!(
                    "state db find_rollout_path_by_id failed during find_path_query: {err}"
                );
                fallback_reason = Some("db_error");
            }
        }
    }

    let root = codex_home.join(subdir);
    let found = find_thread_path_by_id_from_filenames(&root, id_str, selected_source).await?;
    if let Some(found_path) = found.as_ref() {
        tracing::debug!("state db missing rollout path for thread {id_str}");
        tracing::warn!(
            "state db discrepancy during find_thread_path_by_id_str_in_subdir: falling_back"
        );
        if let Some(reason) = fallback_reason {
            codex_state::record_fallback(
                "find_thread_path",
                reason,
                /*telemetry_override*/ None,
            );
        }
        state_db::read_repair_rollout_path(
            state_db_ctx,
            thread_id,
            archived_only,
            found_path.as_path(),
        )
        .await;
    }

    Ok(found)
}

async fn find_thread_path_by_id_from_filenames(
    root: &Path,
    id_str: &str,
    selected_source: Option<RolloutId>,
) -> io::Result<Option<PathBuf>> {
    let Ok(target) = ThreadId::from_string(id_str) else {
        return Ok(None);
    };
    let mut found = None;
    let duplicate = visit_rollout_filenames(
        root,
        /*excluded_path*/ None,
        |name| {
            name.thread_id() == target && selected_source.is_none_or(|id| name.rollout_id() == id)
        },
        |_, path| {
            if found.replace(path).is_some() {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        },
    )
    .await?;
    if duplicate.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("ambiguous rollout selection for thread {target}"),
        ));
    }
    Ok(found)
}

pub(crate) async fn visit_rollout_filenames<T>(
    root: &Path,
    excluded_path: Option<&Path>,
    matches: impl Fn(&RolloutFileName) -> bool,
    mut visitor: impl FnMut(RolloutFileName, PathBuf) -> ControlFlow<T>,
) -> io::Result<Option<T>> {
    let mut stack = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let mut read_dir = match tokio::fs::read_dir(dir.as_path()).await {
            Ok(read_dir) => read_dir,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        while let Some(entry) = read_dir.next_entry().await? {
            let path = entry.path();
            let file_type = entry.file_type().await?;
            if file_type.is_dir()
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| managed_directory(depth, name))
            {
                stack.push((path, depth + 1));
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            // Check filename matches before RolloutFile::from_path(), which calls
            // Path::exists() to check for a compressed rollout's plain sibling.
            let Some((_, file_name)) = managed_rollout(root, &path) else {
                continue;
            };
            if !matches(&file_name) {
                continue;
            }
            let Some(rollout_file) = compression::RolloutFile::from_path(path) else {
                continue;
            };
            let path = rollout_file.into_path();
            if let Some(excluded) = excluded_path
                && (path == excluded
                    || !tokio::fs::canonicalize(&path)
                        .await
                        .is_ok_and(|path| path != excluded))
            {
                continue;
            }
            if let ControlFlow::Break(found) = visitor(file_name, path) {
                return Ok(Some(found));
            }
        }
    }
    Ok(None)
}

/// Returns every managed filename claiming this thread in one collection. Retain conflicting
/// copies and unreadable files: the writable owner must validate them before conversion.
pub async fn managed_thread_rollouts(root: &Path, thread_id: ThreadId) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    visit_rollout_filenames::<()>(
        root,
        /*excluded_path*/ None,
        |name| name.thread_id() == thread_id,
        |_, path| {
            paths.push(path);
            ControlFlow::Continue(())
        },
    )
    .await?;
    Ok(paths)
}

async fn find_rollout_path_by_rollout_id_from_filenames(
    root: &Path,
    rollout_id: RolloutId,
    excluded_canonical_path: Option<&Path>,
) -> io::Result<Option<PathBuf>> {
    visit_rollout_filenames(
        root,
        excluded_canonical_path,
        |file_name| file_name.rollout_id() == rollout_id,
        |_file_name, path| ControlFlow::Break(path),
    )
    .await
}

/// Locate the catalog-selected branch, or the sole managed source when no selection is known.
/// A thread with multiple branches has no filesystem ordering that proves its current source.
pub async fn find_thread_path_by_id_str(
    codex_home: &Path,
    id_str: &str,
    state_db_ctx: Option<&codex_state::StateRuntime>,
) -> io::Result<Option<PathBuf>> {
    find_thread_path_by_id_str_in_subdir(codex_home, SESSIONS_SUBDIR, id_str, state_db_ctx).await
}

/// Resolve an archived thread under the same selection rules as active storage.
pub async fn find_archived_thread_path_by_id_str(
    codex_home: &Path,
    id_str: &str,
    state_db_ctx: Option<&codex_state::StateRuntime>,
) -> io::Result<Option<PathBuf>> {
    find_thread_path_by_id_str_in_subdir(codex_home, ARCHIVED_SESSIONS_SUBDIR, id_str, state_db_ctx)
        .await
}

/// Locate one immutable rollout file by its rollout ID across unarchived and archived storage.
///
/// Unlike [`find_thread_path_by_id_str`], this does not consult SQLite or choose among several
/// rollout files owned by one thread. It is for following `SessionMeta.history_base`.
pub async fn find_rollout_path_by_rollout_id(
    codex_home: &Path,
    rollout_id: RolloutId,
) -> io::Result<Option<PathBuf>> {
    find_rollout_path_by_rollout_id_excluding(
        codex_home, rollout_id, /*excluded_canonical_path*/ None,
    )
    .await
}

/// Find an immutable rollout, skipping the canonical path of a rejected copy when supplied.
pub async fn find_rollout_path_by_rollout_id_excluding(
    codex_home: &Path,
    rollout_id: RolloutId,
    excluded_canonical_path: Option<&Path>,
) -> io::Result<Option<PathBuf>> {
    for subdir in [SESSIONS_SUBDIR, ARCHIVED_SESSIONS_SUBDIR] {
        let path = find_rollout_path_by_rollout_id_from_filenames(
            codex_home.join(subdir).as_path(),
            rollout_id,
            excluded_canonical_path,
        )
        .await?;
        if path.is_some() {
            return Ok(path);
        }
    }
    Ok(None)
}

/// Locate a page's rollout IDs with one filename traversal per storage root.
///
/// Keeps the first match, searching active storage before archives. On a read error, stops
/// scanning and retains earlier matches, just as individual lookups would have found them.
pub async fn find_rollout_paths_by_rollout_ids(
    codex_home: &Path,
    rollout_ids: &[RolloutId],
) -> HashMap<RolloutId, PathBuf> {
    let ids: std::collections::HashSet<_> = rollout_ids.iter().copied().collect();
    let mut paths = HashMap::new();
    for subdir in [SESSIONS_SUBDIR, ARCHIVED_SESSIONS_SUBDIR] {
        if paths.len() == ids.len() {
            break;
        }
        if visit_rollout_filenames(
            &codex_home.join(subdir),
            /*excluded_path*/ None,
            |file_name| ids.contains(&file_name.rollout_id()),
            |file_name, path| {
                paths.entry(file_name.rollout_id()).or_insert(path);
                if paths.len() == ids.len() {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
        )
        .await
        .is_err()
        {
            break;
        }
    }
    paths
}

/// Prefetch a bounded set of active rollout paths for a history page.
///
/// The sibling directory supplies candidate IDs. They are resolved in the same traversal order as
/// [`find_rollout_path_by_rollout_id`] to preserve duplicate-ID selection; missing or stale paths
/// still require the normal lookup.
pub async fn prefetch_sibling_rollout_paths(
    codex_home: &Path,
    child_path: &Path,
    first_ancestor_id: RolloutId,
) -> io::Result<HashMap<RolloutId, PathBuf>> {
    let Some(child_name) = child_path
        .file_name()
        .and_then(OsStr::to_str)
        .and_then(RolloutFileName::parse)
    else {
        return Ok(HashMap::new());
    };
    // A thread's original rollout ends the chain of same-thread ancestors.
    if child_name.thread_id() == child_name.rollout_id()
        || first_ancestor_id == child_name.thread_id()
    {
        return Ok(HashMap::new());
    }
    let collection = RolloutCollection::resolve(codex_home, SESSIONS_SUBDIR)?;
    let canonical_child = tokio::fs::canonicalize(child_path).await?;
    let Some(configured_child) = collection.configured_path(&canonical_child) else {
        return Ok(HashMap::new());
    };
    if managed_rollout_layout(&collection.configured, &configured_child)
        != Some(ManagedRolloutLayout::Family)
    {
        return Ok(HashMap::new());
    }
    let Some(directory) = configured_child.parent().and_then(Path::parent) else {
        return Ok(HashMap::new());
    };
    let ids = files::collect_sibling_rollout_ids(
        &collection.configured,
        directory,
        child_name.thread_id(),
        child_name.rollout_id(),
        first_ancestor_id,
    )
    .await?;
    if ids.len() < 2 || !ids.contains(&first_ancestor_id) {
        return Ok(HashMap::new());
    }

    let mut paths = HashMap::new();
    visit_rollout_filenames(
        &collection.configured,
        /*excluded_path*/ None,
        |file_name| ids.contains(&file_name.rollout_id()),
        |file_name, path| {
            paths.entry(file_name.rollout_id()).or_insert(path);
            if paths.len() == ids.len() {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        },
    )
    .await?;
    Ok(paths)
}

/// Extract the `YYYY/MM/DD` directory components from a rollout filename.
pub fn rollout_date_parts(file_name: &OsStr) -> Option<(String, String, String)> {
    let name = file_name.to_string_lossy();
    let date = name.strip_prefix("rollout-")?.get(..10)?;
    let year = date.get(..4)?.to_string();
    let month = date.get(5..7)?.to_string();
    let day = date.get(8..10)?.to_string();
    Some((year, month, day))
}
