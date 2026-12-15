use super::*;
use codex_protocol::models::PermissionProfile;
use codex_protocol::protocol::WorldStateItem;
use pretty_assertions::assert_eq;
use serde_json::json;

fn checkpoint(cwd: &Path, id: &str) -> std::io::Result<[RolloutItem; 4]> {
    Ok([
        serde_json::from_value(json!({
            "type": "compacted",
            "payload": {"message": "summary", "window_id": id, "replacement_history": []}
        }))?,
        RolloutItem::WorldState(WorldStateItem::full(Default::default())),
        RolloutItem::TurnContext(serde_json::from_value(json!({
            "turn_id": "same-turn",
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

#[tokio::test]
async fn only_installed_checkpoints_rotate_and_resume_at_global_positions() -> std::io::Result<()> {
    let home = TempDir::new()?;
    let config = test_config(home.path());
    let session = SessionId::new();
    let thread = ThreadId::new();
    let branch = ThreadId::new();
    let params = RolloutRecorderParams::new(
        thread,
        None,
        None,
        SessionSource::Exec,
        None,
        "test".into(),
        BaseInstructions::default(),
        Vec::new(),
    )
    .with_session_id(session)
    .with_family_day(chrono::NaiveDate::from_ymd_opt(2024, 2, 29).unwrap())
    .with_rollout_id(branch);
    let recorder = RolloutRecorder::new(&config, params).await?;
    let anchor = recorder.rollout_path().to_path_buf();
    let dir = home
        .path()
        .join(format!("sessions/2024/02/29/{session}/{thread}/{branch}"));
    assert_eq!(anchor.parent(), Some(dir.as_path()));
    let first = checkpoint(home.path(), "first")?;
    let second = checkpoint(home.path(), "second")?;
    recorder.record_canonical_items(&first[..1]).await?;
    recorder.persist().await?;
    assert!(!dir.join("parts").exists());
    let birth = fs::read(&anchor)?;
    let first_result = recorder.install_compaction(&first).await?;
    let first_part = Part::head(&anchor)?;
    assert_eq!(first_part.number, 1);
    assert_eq!(first_part.line_start, 2);
    assert_eq!(first_part.byte_start, birth.len() as u64);
    assert_eq!(first_part.ordinal_start, Some(2));
    assert_eq!(first_part.window_id.as_deref(), Some("first"));
    assert_eq!(read_rollout_lines(&first_part.path(&anchor))?.len(), 4);
    let middle = [agent_message_item("after checkpoint α")];
    let middle_result = recorder.record_canonical_items_and_flush(&middle).await?;
    let sealed = fs::read(first_part.path(&anchor))?;
    let second_result = recorder.install_compaction(&second).await?;
    assert_eq!(recorder.rollout_path(), anchor.as_path());
    let head = Part::head(&anchor)?;
    assert_eq!(head.number, 2);
    assert_eq!(head.line_start, 7);
    assert_eq!(head.byte_start, (birth.len() + sealed.len()) as u64);
    assert_eq!(head.ordinal_start, Some(7));
    assert_eq!(head.window_id.as_deref(), Some("second"));
    recorder.shutdown().await?;
    drop(recorder);

    let resumed =
        RolloutRecorder::new(&config, RolloutRecorderParams::resume(anchor.clone())).await?;
    let tail = [agent_message_item("resumed")];
    let resumed_result = resumed.record_canonical_items_and_flush(&tail).await?;
    resumed.shutdown().await?;
    drop(resumed);
    append_rollout_item_to_path(&anchor, &agent_message_item("offline")).await?;
    assert_eq!(fs::read(&anchor)?, birth);
    assert_eq!(fs::read(first_part.path(&anchor))?, sealed);
    let bytes = [birth, sealed, fs::read(head.path(&anchor))?].concat();
    let mut logical = Vec::new();
    crate::open_rollout_seekable_reader(&anchor, || false)?.read_to_end(&mut logical)?;
    assert_eq!(logical, bytes);
    let mut cursor = first_part.byte_start;
    for (result, items) in [
        (first_result, first.as_slice()),
        (middle_result, middle.as_slice()),
        (second_result, second.as_slice()),
        (resumed_result, tail.as_slice()),
    ] {
        assert_eq!(result.records[0].byte_start, cursor);
        assert_record_spans(&bytes, &result.records, items)?;
        assert_eq!(result.records.last().unwrap().byte_end, result.frontier);
        cursor = result.frontier;
    }
    let ordinals = bytes
        .split_inclusive(|byte| *byte == b'\n')
        .map(|line| crate::parse_rollout_line_bytes(line).map(|line| line.ordinal))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(ordinals, (0..13).map(Some).collect::<Vec<_>>());
    fs::remove_file(head.path(&anchor))?;
    assert!(
        append_rollout_item_to_path(&anchor, &tail[0])
            .await
            .is_err()
    );
    assert!(!head.path(&anchor).exists());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn resume_and_writer_reopen_reject_redirected_active_parts() -> std::io::Result<()> {
    let home = TempDir::new()?;
    let outside = TempDir::new()?;
    let config = test_config(home.path());
    let thread = ThreadId::new();
    let branch = home.path().join(thread.to_string());
    fs::create_dir(&branch)?;
    let anchor = branch.join(format!("rollout-2025-01-03T12-00-00-{thread}.jsonl"));
    write_paginated_rollout(&anchor, thread, &[])?;
    let resume = || RolloutRecorder::new(&config, RolloutRecorderParams::resume(anchor.clone()));
    let recorder = resume().await?;
    recorder
        .install_compaction(&checkpoint(home.path(), "first")?)
        .await?;
    recorder.shutdown().await?;
    drop(recorder);
    let (rollout_path, part, writer, ordinal_state) =
        open_rollout_for_append(&anchor, None).await?;
    drop(writer);
    let active = part.path(&anchor);
    let mut state = RolloutWriterState {
        writer: None,
        part,
        deferred_creation: false,
        pending_items: Vec::new(),
        meta: None,
        cwd: home.path().to_owned(),
        rollout_path,
        ordinal_state,
        last_logged_error: None,
    };
    let mut bytes = fs::read(&active)?;
    assert_eq!(bytes.pop(), Some(b'\n'));
    fs::remove_file(&active)?;
    for (path, contents) in [
        (active.clone(), bytes.clone()),
        (
            active.with_extension("jsonl.zst"),
            zstd::encode_all(bytes.as_slice(), 0)?,
        ),
    ] {
        let target = outside.path().join("redirected");
        fs::write(&target, &contents)?;
        std::os::unix::fs::symlink(&target, &path)?;
        assert!(resume().await.is_err());
        assert!(state.ensure_writer_open().await.is_err());
        assert_eq!(fs::read(&target)?, contents);
        assert!(path.is_symlink());
        fs::remove_file(&path)?;
        assert!(!active.exists());
    }
    Ok(())
}

#[tokio::test]
async fn sealed_positions_use_local_raw_lines_and_decoded_bytes_without_copying_messages()
-> std::io::Result<()> {
    let home = TempDir::new()?;
    let config = test_config(home.path());
    let thread = ThreadId::new();
    let branch = home.path().join(thread.to_string());
    fs::create_dir(&branch)?;
    let anchor = branch.join(format!("rollout-2025-01-03T12-00-00-{thread}.jsonl"));
    write_paginated_rollout(&anchor, thread, &[])?;
    let mut bytes = fs::read(&anchor)?;
    let user = bytes.len();
    let human = json!({
        "timestamp": "t", "ordinal": 1, "type": "response_item",
        "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "human 界🙂"}]}
    });
    write!(bytes, "{human}\r\n")?;
    let tool = json!({
        "timestamp": "t", "ordinal": 2, "type": "response_item",
        "payload": {"type": "function_call_output", "call_id": "call", "output": "x".repeat(256 * 1024)}
    });
    writeln!(bytes, "{tool}")?;
    let assistant = |ordinal: u64, phase: &str| {
        json!({
            "timestamp": "t", "ordinal": ordinal, "type": "response_item",
            "payload": {"type": "message", "role": "assistant", "phase": phase, "content": []}
        })
    };
    let commentary = bytes.len();
    writeln!(bytes, "{}", assistant(3, "commentary"))?;
    let malformed = bytes.len();
    bytes.extend_from_slice(b"not json\r\n");
    writeln!(bytes, "{}", assistant(4, "final_answer"))?;
    fs::write(&anchor, &bytes)?;
    let recorder =
        RolloutRecorder::new(&config, RolloutRecorderParams::resume(anchor.clone())).await?;
    recorder
        .install_compaction(&checkpoint(home.path(), "a")?)
        .await?;
    let parts = branch.join("parts");
    let start: Value = serde_json::from_slice(&fs::read(parts.join("0.start.json"))?)?;
    assert_eq!(
        start,
        json!({
            "number": 0, "byte_start": 0, "line_start": 0, "ordinal_start": null, "window_id": null,
            "messages": {"users": [[2, user], [5, malformed]], "commentary": [[4, commentary], [5, malformed]]}
        })
    );
    let first = fs::read(parts.join("1.jsonl"))?;
    let event = RolloutItem::EventMsg(EventMsg::UserMessage(UserMessageEvent {
        message: "second part".into(),
        ..Default::default()
    }));
    recorder.record_canonical_items(&[event]).await?;
    recorder
        .install_compaction(&checkpoint(home.path(), "b")?)
        .await?;
    recorder.shutdown().await?;
    let start: Value = serde_json::from_slice(&fs::read(parts.join("1.start.json"))?)?;
    assert_eq!(
        start,
        json!({
            "number": 1, "byte_start": bytes.len(), "line_start": 6, "ordinal_start": 5, "window_id": "a",
            "messages": {"users": [[5, first.len()]], "commentary": []}
        })
    );
    let head: Value = serde_json::from_slice(&fs::read(parts.join("head.json"))?)?;
    assert_eq!(head["line_start"], 11);
    assert!(head.get("messages").is_none());
    assert!(!parts.join("2.start.json").exists());
    assert_eq!(fs::read(anchor)?, bytes);
    Ok(())
}

#[tokio::test]
async fn failed_publication_stops_the_writer_without_retrying_the_checkpoint() -> std::io::Result<()>
{
    let home = TempDir::new()?;
    let config = test_config(home.path());
    let recorder = RolloutRecorder::new(
        &config,
        RolloutRecorderParams::new(
            ThreadId::new(),
            None,
            None,
            SessionSource::Exec,
            None,
            "test".into(),
            BaseInstructions::default(),
            Vec::new(),
        ),
    )
    .await?;
    recorder.persist().await?;
    let anchor = recorder.rollout_path();
    let birth = fs::read(anchor)?;
    let blocker = anchor.with_file_name("parts");
    File::create(&blocker)?;
    let items = checkpoint(home.path(), "blocked")?;
    assert!(recorder.install_compaction(&items).await.is_err());
    fs::remove_file(blocker)?;
    assert!(
        recorder
            .record_canonical_items_and_flush(&items)
            .await
            .is_err()
    );
    assert_eq!(fs::read(anchor)?, birth);
    assert_eq!(Part::head(anchor)?, Part::first());
    Ok(())
}
