use std::fs;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use codex_protocol::models::PermissionProfile;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_protocol::protocol::WorldStateItem;
use codex_rollout::ARCHIVED_SESSIONS_SUBDIR;
use codex_rollout::RolloutItem;
use codex_utils_absolute_path::test_support::PathExt;
use serde_json::json;
use uuid::Uuid;

use super::LocalThreadStoreConfig;

pub(super) fn test_config(codex_home: &Path) -> LocalThreadStoreConfig {
    LocalThreadStoreConfig {
        codex_home: codex_home.to_path_buf(),
        sqlite: codex_state::SqliteConfig::new_for_testing(codex_home.abs()),
        default_model_provider_id: "test-provider".to_string(),
    }
}

pub(super) fn write_session_file(root: &Path, ts: &str, uuid: Uuid) -> std::io::Result<PathBuf> {
    write_session_file_with(
        root,
        managed_branch(root.join("sessions/2025/01/03"), uuid),
        ts,
        uuid,
        "Hello from user",
        Some("test-provider"),
    )
}

pub(super) fn write_archived_session_file(
    root: &Path,
    ts: &str,
    uuid: Uuid,
) -> std::io::Result<PathBuf> {
    write_session_file_with(
        root,
        managed_branch(root.join(ARCHIVED_SESSIONS_SUBDIR).join("2025/01/03"), uuid),
        ts,
        uuid,
        "Archived user message",
        Some("test-provider"),
    )
}

// Merge-safety anchor: discoverable root fixtures include the session, thread and branch directories.
pub(super) fn managed_branch(day: PathBuf, id: impl std::fmt::Display) -> PathBuf {
    day.join(format!("{id}/{id}/{id}"))
}

pub(super) fn checkpoint(cwd: &Path) -> std::io::Result<[RolloutItem; 4]> {
    Ok([
        serde_json::from_value(json!({
            "type": "compacted",
            "payload": {"message": "summary", "window_id": "window-2", "replacement_history": []}
        }))?,
        RolloutItem::WorldState(WorldStateItem::full(Default::default())),
        RolloutItem::TurnContext(serde_json::from_value(json!({
            "turn_id": "turn",
            "cwd": cwd,
            "approval_policy": "never",
            "sandbox_policy": {"type": "danger-full-access"},
            "model": "test"
        }))?),
        RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(serde_json::from_value(
            json!({
                "thread_settings": {
                    "model": "test",
                    "model_provider_id": "test-provider",
                    "approval_policy": "never",
                    "approvals_reviewer": "user",
                    "permission_profile": PermissionProfile::read_only(),
                    "cwd": cwd,
                    "collaboration_mode": {"mode": "default", "settings": {"model": "test"}}
                }
            }),
        )?)),
    ])
}

pub(super) fn write_session_file_with(
    root: &Path,
    day_dir: PathBuf,
    ts: &str,
    uuid: Uuid,
    first_user_message: &str,
    model_provider: Option<&str>,
) -> std::io::Result<PathBuf> {
    write_session_file_with_fork(
        root,
        day_dir,
        ts,
        uuid,
        first_user_message,
        model_provider,
        /*forked_from_id*/ None,
    )
}

pub(super) fn write_session_file_with_fork(
    root: &Path,
    day_dir: PathBuf,
    ts: &str,
    uuid: Uuid,
    first_user_message: &str,
    model_provider: Option<&str>,
    forked_from_id: Option<Uuid>,
) -> std::io::Result<PathBuf> {
    fs::create_dir_all(&day_dir)?;
    let path = day_dir.join(format!("rollout-{ts}-{uuid}.jsonl"));
    let mut file = fs::File::create(&path)?;
    let meta = serde_json::json!({
        "ordinal": 0,
        "timestamp": ts,
        "type": "session_meta",
        "payload": {
            "session_id": uuid,
            "id": uuid,
            "forked_from_id": forked_from_id,
            "timestamp": ts,
            "cwd": root,
            "originator": "test_originator",
            "cli_version": "test_version",
            "source": "cli",
            "model_provider": model_provider,
            "history_mode": ThreadHistoryMode::Paginated,
            "git": {
                "commit_hash": "abcdef",
                "branch": "main",
                "repository_url": "https://example.com/repo.git"
            }
        },
    });
    writeln!(file, "{meta}")?;
    if !first_user_message.is_empty() {
        use codex_protocol::models::ContentItem;
        use codex_protocol::models::ResponseItem;
        // Merge-safety anchor: search reads the model message while preview reads the completed user item.
        let line = codex_rollout::RolloutLine {
            timestamp: ts.to_string(),
            ordinal: Some(1),
            item: RolloutItem::ResponseItem(
                ResponseItem::Message {
                    id: None,
                    status: None,
                    encrypted_content: None,
                    role: "user".to_string(),
                    content: vec![ContentItem::InputText {
                        text: first_user_message.to_string(),
                    }],
                    phase: None,
                    internal_chat_message_metadata_passthrough: None,
                }
                .into(),
            ),
        };
        writeln!(file, "{}", serde_json::to_string(&line)?)?;
        let line = codex_rollout::RolloutLine {
            timestamp: ts.to_string(),
            ordinal: Some(2),
            item: user_message_item(
                codex_protocol::ThreadId::from_u128(uuid.as_u128()),
                first_user_message,
            ),
        };
        writeln!(file, "{}", serde_json::to_string(&line)?)?;
    }
    Ok(path)
}

pub(super) fn user_message_item(thread_id: codex_protocol::ThreadId, message: &str) -> RolloutItem {
    use codex_protocol::items::TurnItem;
    use codex_protocol::items::UserMessageItem;
    use codex_protocol::protocol::ItemCompletedEvent;
    use codex_protocol::user_input::UserInput;

    RolloutItem::EventMsg(EventMsg::ItemCompleted(ItemCompletedEvent {
        thread_id,
        turn_id: "turn-1".to_string(),
        item: TurnItem::UserMessage(UserMessageItem::new(&[UserInput::Text {
            text: message.to_string(),
            text_elements: Vec::new(),
        }])),
        started_at_ms: Some(0),
        completed_at_ms: 1,
        content_token_count: None,
    }))
}
