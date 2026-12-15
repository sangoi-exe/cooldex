use std::fs;
use std::io;

use codex_protocol::ThreadId;
use pretty_assertions::assert_eq;
use serde_json::json;
use tempfile::TempDir;

use super::super::RolloutRecordSpan;
use super::super::RolloutRecorder;
use crate::RolloutItem;
use crate::compression;

fn append_record(contents: &mut String, record: &str, terminator: &str) -> (u64, u64) {
    let start = contents.len() as u64;
    contents.push_str(record);
    contents.push_str(terminator);
    (start, contents.len() as u64)
}

#[tokio::test]
async fn positioned_admission_and_prefix_match_native_replay() -> anyhow::Result<()> {
    let home = TempDir::new()?;
    let thread_id = ThreadId::new();
    let timestamp = "2025-01-03T12:00:00Z";
    let mut contents = String::new();
    append_record(&mut contents, " ", "\r\n");
    append_record(&mut contents, "not json", "\n");
    append_record(&mut contents, "{}", "\n");
    let metadata = json!({
        "timestamp": timestamp,
        "type": "session_meta",
        "ordinal": 0,
        "payload": {
            "history_mode": "paginated",
            "id": thread_id,
            "timestamp": timestamp,
            "cwd": ".",
            "originator": "test",
            "cli_version": "test",
            "source": "cli",
            "model_provider": "test-provider"
        }
    });
    let metadata_span = append_record(&mut contents, &metadata.to_string(), "\r\n");
    let ghost = json!({
        "timestamp": timestamp,
        "type": "response_item",
        "ordinal": 1,
        "payload": {"type": "ghost_snapshot", "ghost_commit": {"id": "deadbeef"}}
    });
    append_record(&mut contents, &ghost.to_string(), "\n");
    let compacted = json!({
        "timestamp": timestamp,
        "ordinal": 8,
        "type": "compacted",
        "payload": {
            "message": "summary 界",
            "replacement_history": [
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "kept"}]},
                {"type": "ghost_snapshot", "ghost_commit": {"id": "deadbeef"}}
            ]
        }
    });
    let compacted_span = append_record(&mut contents, &compacted.to_string(), "\n");
    let limit = contents.len() as u64;
    let foreign_meta = json!({
        "timestamp": timestamp,
        "type": "session_meta",
        "ordinal": 9,
        "payload": {"history_mode": "future"}
    });
    append_record(&mut contents, &foreign_meta.to_string(), "\n");
    let message = json!({
        "ordinal": 10,
        "timestamp": timestamp,
        "type": "response_item",
        "payload": {
            "type": "message",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "hello 🙂"}]
        }
    });
    let message_span = append_record(&mut contents, &message.to_string(), "");

    for compressed in [false, true] {
        let path = home.path().join(format!("replay-{compressed}.jsonl"));
        if compressed {
            fs::write(
                compression::compressed_rollout_path(&path),
                zstd::stream::encode_all(contents.as_bytes(), 0)?,
            )?;
        } else {
            fs::write(&path, &contents)?;
        }

        let (plain_items, plain_id, plain_errors) =
            RolloutRecorder::load_rollout_items(&path).await?;
        let (positioned, positioned_id, positioned_errors) =
            RolloutRecorder::load_rollout_items_with_positions(&path, None).await?;
        assert_eq!((plain_id, plain_errors), (Some(thread_id), 3));
        assert_eq!((positioned_id, positioned_errors), (plain_id, plain_errors));
        assert_eq!(
            serde_json::to_value(positioned.iter().map(|(_, item)| item).collect::<Vec<_>>())?,
            serde_json::to_value(&plain_items)?
        );
        assert_eq!(
            positioned.iter().map(|(span, _)| span).collect::<Vec<_>>(),
            vec![
                &RolloutRecordSpan {
                    byte_start: metadata_span.0,
                    byte_end: metadata_span.1,
                    ordinal: Some(0)
                },
                &RolloutRecordSpan {
                    byte_start: compacted_span.0,
                    byte_end: compacted_span.1,
                    ordinal: Some(8)
                },
                &RolloutRecordSpan {
                    byte_start: message_span.0,
                    byte_end: message_span.1,
                    ordinal: Some(10)
                },
            ]
        );
        let RolloutItem::Compacted(compacted) = &positioned[1].1 else {
            panic!("expected sanitized checkpoint");
        };
        assert_eq!(compacted.replacement_history.as_ref().unwrap().len(), 1);

        let (bounded, bounded_id, bounded_errors) =
            RolloutRecorder::load_rollout_items_with_positions(&path, Some(limit)).await?;
        assert_eq!((bounded_id, bounded_errors), (Some(thread_id), 2));
        assert_eq!(
            bounded.iter().map(|(span, _)| span).collect::<Vec<_>>(),
            positioned[..2]
                .iter()
                .map(|(span, _)| span)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            serde_json::to_value(bounded.iter().map(|(_, item)| item).collect::<Vec<_>>())?,
            serde_json::to_value(
                positioned[..2]
                    .iter()
                    .map(|(_, item)| item)
                    .collect::<Vec<_>>()
            )?
        );
    }
    Ok(())
}

#[tokio::test]
async fn copied_metadata_cannot_replace_an_invalid_birth() -> anyhow::Result<()> {
    let home = TempDir::new()?;
    let path = home.path().join("rollout.jsonl");
    let copied = json!({
        "timestamp": "t", "ordinal": 1, "type": "session_meta",
        "payload": {
            "id": ThreadId::new(), "timestamp": "t", "cwd": ".", "originator": "test",
            "cli_version": "test", "source": "cli", "history_mode": "paginated"
        }
    });
    let mut birth = copied.clone();
    birth["ordinal"] = json!(0);
    birth["payload"]["id"] = json!(ThreadId::new());
    let mut missing = birth.clone();
    missing["payload"]
        .as_object_mut()
        .unwrap()
        .remove("history_mode");
    let mut legacy = birth.clone();
    legacy["payload"]["history_mode"] = json!("legacy");
    let mut unknown = birth.clone();
    unknown["payload"]["history_mode"] = json!("future");
    let mut malformed = birth;
    malformed["payload"]["id"] = json!("not-a-thread-id");
    for invalid in [missing, legacy, unknown, malformed] {
        let bytes = format!("{invalid}\n{copied}\n");
        fs::write(&path, &bytes)?;
        assert!(
            super::super::open_rollout_for_append(&path, None)
                .await
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path)?, bytes);
        assert!(RolloutRecorder::load_rollout_items(&path).await.is_err());
        assert!(
            RolloutRecorder::load_rollout_items_with_positions(&path, None)
                .await
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn positioned_replay_preserves_native_errors_and_first_metadata_rule() -> anyhow::Result<()> {
    let home = TempDir::new()?;
    for compressed in [false, true] {
        let path = home.path().join(format!("errors-{compressed}.jsonl"));
        for (contents, expected_kind, expected_text) in [
            (b" \r\n\n".as_slice(), io::ErrorKind::Other, "empty session file"),
            (b"valid utf8\n\xff".as_slice(), io::ErrorKind::InvalidData, ""),
            (
                b"{\"timestamp\":\"t\",\"type\":\"session_meta\",\"payload\":{\"history_mode\":\"future\"}}\n".as_slice(),
                io::ErrorKind::Other,
                "invalid session metadata history_mode",
            ),
        ] {
            if compressed {
                let target = compression::compressed_rollout_path(&path);
                fs::write(&target, zstd::stream::encode_all(contents, 0)?)?;
            } else {
                fs::write(&path, contents)?;
            }
            let old_error = RolloutRecorder::load_rollout_items(&path).await.unwrap_err();
            let positioned_error = RolloutRecorder::load_rollout_items_with_positions(&path, None)
                .await
                .unwrap_err();
            assert_eq!(
                (positioned_error.kind(), positioned_error.to_string()),
                (old_error.kind(), old_error.to_string())
            );
            assert_eq!(positioned_error.kind(), expected_kind);
            assert!(positioned_error.to_string().contains(expected_text));
        }
        if compressed {
            fs::write(
                compression::compressed_rollout_path(&path),
                zstd::stream::encode_all(b"{}\n\xff".as_slice(), 0)?,
            )?;
        } else {
            fs::write(&path, b"{}\n\xff")?;
        }
        let (bounded, thread_id, parse_errors) =
            RolloutRecorder::load_rollout_items_with_positions(&path, Some(3)).await?;
        assert!(bounded.is_empty());
        assert_eq!((thread_id, parse_errors), (None, 1));

        if compressed {
            fs::write(
                compression::compressed_rollout_path(&path),
                zstd::stream::encode_all(b"{}\n".as_slice(), 0)?,
            )?;
        } else {
            fs::write(&path, b"{}\n")?;
        }
        let err = RolloutRecorder::load_rollout_items_with_positions(&path, Some(4))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }
    Ok(())
}
