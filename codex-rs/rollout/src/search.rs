use std::collections::HashMap;
use std::collections::HashSet;
use std::io;
use std::ops::ControlFlow;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;

use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::HistoryPosition;
use codex_protocol::protocol::strip_user_message_prefix;
use codex_utils_absolute_path::normalize_windows_device_path;
use futures::future::join_all;
use regex::Regex;
use regex::RegexBuilder;
use tokio::process::Command;

use super::ARCHIVED_SESSIONS_SUBDIR;
use super::SESSIONS_SUBDIR;
use super::compression;
use crate::ResponseItemEnvelope;
use crate::RolloutItem;
use crate::list::visit_rollout_filenames;
use crate::segments::Part;

const MATCH_CONTEXT_BEFORE_CHARS: usize = 48;
const MATCH_CONTEXT_AFTER_CHARS: usize = 96;

/// Physical candidates in decoded byte order, keyed by the canonical rollout birth path.
pub type RolloutSearchMatches = HashMap<PathBuf, Vec<RolloutSearchHit>>;

pub struct RolloutSearchHit {
    file: SearchFile,
    first: Option<ContentMatch>,
}

impl RolloutSearchHit {
    /// A complete uncut compressed source already supplied its first visible snippet.
    pub fn legacy_snippet(&self) -> Option<&str> {
        if self.file.byte_start == 0 && self.file.byte_end.is_none() {
            return self.first.as_ref().map(|hit| hit.snippet.as_str());
        }
        None
    }
}

struct ContentMatch {
    ordinal: Option<u64>,
    local_end: u64,
    snippet: String,
}

pub async fn search_rollout_paths(
    rg_command: &Path,
    codex_home: &Path,
    archived: bool,
    search_term: &str,
) -> io::Result<HashSet<PathBuf>> {
    Ok(
        search_rollout_matches(rg_command, codex_home, archived, search_term)
            .await?
            .into_keys()
            .collect(),
    )
}

pub async fn search_rollout_matches(
    rg_command: &Path,
    codex_home: &Path,
    archived: bool,
    search_term: &str,
) -> io::Result<RolloutSearchMatches> {
    let root = codex_home.join(if archived {
        ARCHIVED_SESSIONS_SUBDIR
    } else {
        SESSIONS_SUBDIR
    });
    let json_search_term = json_escaped_search_term(search_term)?;
    let plain_matches = ripgrep_rollout_paths(rg_command, &root, &json_search_term).await?;
    let fallback = plain_matches
        .is_none()
        .then(|| case_insensitive_literal_regex(&json_search_term))
        .transpose()?;
    let mut matches = RolloutSearchMatches::new();
    let mut compressed = Vec::new();
    for file in search_files(&root).await? {
        if file.path.extension().is_some_and(|ext| ext == "zst") {
            compressed.push(file);
            continue;
        }
        let matched = if let Some(pattern) = &fallback {
            let pattern = pattern.clone();
            compression::read_physical_records(&file.path, file.local_limit(None), move |records| {
                for record in records {
                    if pattern.is_match(&record?.text) {
                        return Ok(true);
                    }
                }
                Ok(false)
            })
            .await?
        } else {
            plain_matches
                .as_ref()
                .is_some_and(|hits| hits.contains(&rollout_search_path(&file.path)))
        };
        if matched {
            matches
                .entry(file.anchor.clone())
                .or_default()
                .push(RolloutSearchHit { file, first: None });
        }
    }
    for hit in scan_compressed_rollout_matches(&compressed, search_term).await {
        matches
            .entry(hit.file.anchor.clone())
            .or_default()
            .push(hit);
    }
    for hits in matches.values_mut() {
        hits.sort_unstable_by_key(|hit| hit.file.byte_start);
    }
    Ok(matches)
}

async fn ripgrep_rollout_paths(
    rg_command: &Path,
    root: &Path,
    search_term: &str,
) -> io::Result<Option<HashSet<PathBuf>>> {
    if !tokio::fs::try_exists(root).await.unwrap_or(false) {
        return Ok(Some(HashSet::new()));
    }

    let output = match Command::from(codex_utils_process::background_command(rg_command))
        .arg("-l")
        .arg("--fixed-strings")
        .arg("--ignore-case")
        .arg("--no-ignore")
        .arg("--glob")
        .arg("*.jsonl")
        .arg("--")
        .arg(search_term)
        .arg(root)
        .stdin(Stdio::null())
        .output()
        .await
    {
        Ok(output) => output,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(err) => return Err(err),
    };
    if !output.status.success() {
        if output.status.code() == Some(1) && output.stderr.is_empty() {
            return Ok(Some(HashSet::new()));
        }

        return Err(io::Error::other(format!(
            "ripgrep rollout search failed under {}",
            root.display()
        )));
    }

    let mut matches = HashSet::new();
    for line in String::from_utf8_lossy(output.stdout.as_slice()).lines() {
        let path = PathBuf::from(line);
        let path = if path.is_absolute() {
            path
        } else {
            root.join(path)
        };
        matches.insert(rollout_search_path(&path));
    }

    Ok(Some(matches))
}

/// Normalize both candidate and selection keys without requiring the plain file to exist.
pub fn rollout_search_path(path: &Path) -> PathBuf {
    let path = compression::plain_rollout_path(path);
    if cfg!(windows)
        && let Some(normalized) = path.to_str().and_then(normalize_windows_device_path)
    {
        return PathBuf::from(normalized);
    }
    path
}

#[derive(Clone)]
struct SearchFile {
    anchor: PathBuf,
    path: PathBuf,
    byte_start: u64,
    byte_end: Option<u64>,
}

impl SearchFile {
    fn local_limit(&self, end: Option<HistoryPosition>) -> Option<u64> {
        self.byte_end
            .into_iter()
            .chain(end.map(|end| end.end_byte_offset))
            .min()
            .map(|limit| limit.saturating_sub(self.byte_start))
    }
}

// Merge-safety anchor: ripgrep hits and compressed scans are physical evidence only. Admit numbered files through the published branch head, never through directory order.
async fn search_files(root: &Path) -> io::Result<Vec<SearchFile>> {
    let mut births = Vec::new();
    visit_rollout_filenames(
        root,
        None,
        |_| true,
        |_, path| {
            births.push(path);
            ControlFlow::<()>::Continue(())
        },
    )
    .await?;
    tokio::task::spawn_blocking(move || {
        let mut files = Vec::new();
        for path in births {
            let anchor = compression::plain_rollout_path(&path);
            let head = Part::head(&anchor)?;
            let mut byte_end = None;
            for number in (1..=head.number).rev() {
                let part = head.at(&anchor, number)?;
                if let Some((path, _)) =
                    compression::existing_rollout_with_metadata_sync(&part.path(&anchor))
                {
                    files.push(SearchFile {
                        anchor: anchor.clone(),
                        path,
                        byte_start: part.byte_start,
                        byte_end,
                    });
                }
                byte_end = Some(part.byte_start);
            }
            files.push(SearchFile {
                anchor,
                path,
                byte_start: 0,
                byte_end,
            });
        }
        Ok(files)
    })
    .await
    .map_err(io::Error::other)?
}

pub async fn first_rollout_content_match_snippet(
    path: &Path,
    search_term: &str,
) -> io::Result<Option<String>> {
    let lines = compression::open_rollout_line_reader(path).await?;
    let (json_term, term) = search_patterns(search_term)?;
    lines
        .find_map(move |line| {
            if !json_term.is_match(line) {
                return None;
            }
            content_match_snippet(line, &term, None).map(|(_, snippet)| snippet)
        })
        .await
}

/// Search matching physical parts in source order, clipped to the selected lineage.
pub async fn first_rollout_range_match_snippet(
    hits: &[RolloutSearchHit],
    search_term: &str,
    start_ordinal: u64,
    end: Option<HistoryPosition>,
) -> io::Result<Option<String>> {
    let ordinals = start_ordinal..end.map_or(u64::MAX, |end| end.end_ordinal_exclusive);
    let mut patterns = None;
    for hit in hits {
        let limit = hit.file.local_limit(end);
        if limit == Some(0) {
            break;
        }
        // Merge-safety anchor: a compressed scan proves only its first content match.
        // A copied or excluded first item does not rule out later admitted records.
        if let Some(first) = &hit.first {
            if limit.is_some_and(|limit| first.local_end > limit) {
                continue;
            }
            if first.ordinal.is_some_and(|n| ordinals.contains(&n)) {
                return Ok(Some(first.snippet.clone()));
            }
        }
        if let Some(found) = first_part_match(
            &hit.file,
            limit,
            search_term,
            &mut patterns,
            Some(ordinals.clone()),
        )
        .await?
        {
            return Ok(Some(found.snippet));
        }
    }
    Ok(None)
}

fn search_patterns(search_term: &str) -> io::Result<(Regex, Regex)> {
    Ok((
        case_insensitive_literal_regex(json_escaped_search_term(search_term)?)?,
        case_insensitive_literal_regex(search_term)?,
    ))
}

async fn first_part_match(
    file: &SearchFile,
    limit: Option<u64>,
    search_term: &str,
    patterns: &mut Option<(Regex, Regex)>,
    ordinals: Option<std::ops::Range<u64>>,
) -> io::Result<Option<ContentMatch>> {
    // Keep compilation errors inside the caller's per-file error handler.
    let (json_term, term) = match patterns {
        Some(patterns) => patterns,
        None => patterns.insert(search_patterns(search_term)?),
    };
    let json_term = json_term.clone();
    let term = term.clone();
    compression::read_physical_records(&file.path, limit, move |records| {
        for record in records {
            let record = record?;
            if json_term.is_match(&record.text)
                && let Some((ordinal, snippet)) =
                    content_match_snippet(&record.text, &term, ordinals.as_ref())
            {
                return Ok(Some(ContentMatch {
                    ordinal,
                    local_end: record.byte_end,
                    snippet,
                }));
            }
        }
        Ok(None)
    })
    .await
}

async fn scan_compressed_rollout_matches(
    files: &[SearchFile],
    search_term: &str,
) -> Vec<RolloutSearchHit> {
    const COMPRESSED_SEARCH_WORKERS: usize = 4;
    let scan = async |files: &[SearchFile]| {
        let mut matches = Vec::new();
        let mut patterns = None;
        for file in files {
            match first_part_match(
                file,
                file.local_limit(None),
                search_term,
                &mut patterns,
                None,
            )
            .await
            {
                Ok(Some(first)) => matches.push(RolloutSearchHit {
                    file: file.clone(),
                    first: Some(first),
                }),
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(path = %file.path.display(), %err, "Failed to search compressed rollout")
                }
            }
        }
        matches
    };
    let mut matches = Vec::new();
    let chunk_size = files.len().div_ceil(COMPRESSED_SEARCH_WORKERS).max(1);
    for batch in join_all(files.chunks(chunk_size).map(scan)).await {
        matches.extend(batch);
    }
    matches
}

fn json_escaped_search_term(search_term: &str) -> io::Result<String> {
    let serialized = serde_json::to_string(search_term).map_err(io::Error::other)?;
    Ok(serialized[1..serialized.len() - 1].to_string())
}

fn case_insensitive_literal_regex(search_term: impl AsRef<str>) -> io::Result<Regex> {
    RegexBuilder::new(regex::escape(search_term.as_ref()).as_str())
        .case_insensitive(true)
        .build()
        .map_err(io::Error::other)
}

fn content_match_snippet(
    jsonl_line: &str,
    search_term: &Regex,
    ordinals: Option<&std::ops::Range<u64>>,
) -> Option<(Option<u64>, String)> {
    let rollout_line = crate::parse_rollout_line(jsonl_line.trim()).ok()?;
    if let Some(ordinals) = ordinals
        && !ordinals.contains(&rollout_line.ordinal?)
    {
        return None;
    }
    let text = conversation_text_from_item(&rollout_line.item)?;
    Some((
        rollout_line.ordinal,
        excerpt_around_match(text.as_str(), search_term)?,
    ))
}

fn conversation_text_from_item(item: &RolloutItem) -> Option<String> {
    match item {
        RolloutItem::EventMsg(EventMsg::UserMessage(user)) => {
            let text = strip_user_message_prefix(user.message.as_str());
            if text.is_empty() {
                None
            } else {
                Some(text.to_string())
            }
        }
        RolloutItem::EventMsg(EventMsg::AgentMessage(agent)) => {
            if agent.message.trim().is_empty() {
                None
            } else {
                Some(agent.message.trim().to_string())
            }
        }
        RolloutItem::ResponseItem(ResponseItemEnvelope {
            item: ResponseItem::Message { role, content, .. },
            ..
        }) => {
            let text = content
                .iter()
                .filter_map(content_item_text)
                .collect::<Vec<_>>()
                .join(" ");
            if text.trim().is_empty() || (role != "user" && role != "assistant") {
                None
            } else {
                Some(text)
            }
        }
        RolloutItem::DynamicToolsUpdated { .. }
        | RolloutItem::SessionMeta(_)
        | RolloutItem::TurnContext(_)
        | RolloutItem::EventMsg(_)
        | RolloutItem::ResponseItem(_)
        | RolloutItem::InterAgentCommunication(_)
        | RolloutItem::InterAgentCommunicationMetadata { .. }
        | RolloutItem::Compacted(_)
        // Merge-safety anchor: internal recovery proof records produce no user-visible
        // conversation-search text.
        | RolloutItem::PostCompactRecoveryApplied(_)
        | RolloutItem::RealtimeItem(_)
        | RolloutItem::RetainedContext(_)
        | RolloutItem::SecurityRiskScore(_)
        | RolloutItem::TokenUsageRecord(_)
        | RolloutItem::WorldState(_) => None,
    }
}

fn content_item_text(item: &ContentItem) -> Option<&str> {
    match item {
        ContentItem::InputText { text } | ContentItem::OutputText { text, .. } => {
            Some(text.as_str())
        }
        ContentItem::InputImage { .. } | ContentItem::InputAudio { .. } => None,
    }
}

fn excerpt_around_match(text: &str, search_term: &Regex) -> Option<String> {
    let normalized = normalize_preview_text(text);
    let matched = search_term.find(normalized.as_str())?;
    let match_start = matched.start();
    let match_end = matched.end();
    let excerpt_start =
        char_start_before(normalized.as_str(), match_start, MATCH_CONTEXT_BEFORE_CHARS);
    let excerpt_end = char_end_after(normalized.as_str(), match_end, MATCH_CONTEXT_AFTER_CHARS);
    let excerpt = normalized[excerpt_start..excerpt_end].trim();
    if excerpt.is_empty() {
        return None;
    }

    let mut snippet = String::new();
    if excerpt_start > 0 {
        snippet.push_str("... ");
    }
    snippet.push_str(excerpt);
    if excerpt_end < normalized.len() {
        snippet.push_str(" ...");
    }
    Some(snippet)
}

fn normalize_preview_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn char_start_before(text: &str, byte_index: usize, chars_before: usize) -> usize {
    text[..byte_index]
        .char_indices()
        .rev()
        .nth(chars_before)
        .map(|(idx, _)| idx)
        .unwrap_or(0)
}

fn char_end_after(text: &str, byte_index: usize, chars_after: usize) -> usize {
    text[byte_index..]
        .char_indices()
        .nth(chars_after)
        .map(|(offset, _)| byte_index.saturating_add(offset))
        .unwrap_or(text.len())
}

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
