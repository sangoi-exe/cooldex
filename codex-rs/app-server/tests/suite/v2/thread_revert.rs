use anyhow::Result;
use app_test_support::MockResponsesConfig;
use app_test_support::TestAppServer;
use app_test_support::create_fake_paginated_rollout;
use app_test_support::create_final_assistant_message_sse_response;
use app_test_support::create_mock_responses_server_repeating_assistant;
use app_test_support::create_mock_responses_server_sequence;
use app_test_support::create_request_user_input_sse_response;
use app_test_support::rollout_path;
use app_test_support::write_models_cache_with_models;
use codex_app_server_protocol::ApprovalsReviewer;
use codex_app_server_protocol::AskForApproval;
use codex_app_server_protocol::ClientInfo;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::InitializeCapabilities;
use codex_app_server_protocol::JSONRPCError;
use codex_app_server_protocol::JSONRPCMessage;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::SortDirection;
use codex_app_server_protocol::ThreadForkParams;
use codex_app_server_protocol::ThreadForkResponse;
use codex_app_server_protocol::ThreadHistoryMode;
use codex_app_server_protocol::ThreadItemsListCursor;
use codex_app_server_protocol::ThreadItemsListParams;
use codex_app_server_protocol::ThreadItemsListResponse;
use codex_app_server_protocol::ThreadResumeParams;
use codex_app_server_protocol::ThreadResumeResponse;
use codex_app_server_protocol::ThreadRevertParams;
use codex_app_server_protocol::ThreadRevertResponse;
use codex_app_server_protocol::ThreadRevertedNotification;
use codex_app_server_protocol::ThreadSettingsUpdateParams;
use codex_app_server_protocol::ThreadSettingsUpdateResponse;
use codex_app_server_protocol::ThreadStartParams;
use codex_app_server_protocol::ThreadStartResponse;
use codex_app_server_protocol::ThreadTurnsListParams;
use codex_app_server_protocol::ThreadTurnsListResponse;
use codex_app_server_protocol::TurnCompletedNotification;
use codex_app_server_protocol::TurnStartParams;
use codex_app_server_protocol::TurnStartResponse;
use codex_app_server_protocol::TurnStatus;
use codex_app_server_protocol::UserInput;
use codex_features::Feature;
use codex_protocol::ThreadId;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::config_types::ModeKind;
use codex_protocol::config_types::Personality;
use codex_protocol::config_types::Settings;
use codex_protocol::models::PermissionProfile;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::protocol::ThreadSettingsAppliedEvent;
use codex_protocol::protocol::TurnCompleteEvent;
use codex_protocol::protocol::TurnContextItem;
use codex_protocol::protocol::TurnStartedEvent;
use codex_rollout::RolloutItem;
use codex_rollout::RolloutRecorder;
use codex_rollout::append_rollout_item_to_path;
use codex_rollout::read_session_meta_line;
use codex_utils_absolute_path::AbsolutePathBuf;
use core_test_support::load_default_config_for_test;
use core_test_support::responses;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;
use tokio::time::timeout;

const DEFAULT_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

#[test_case::test_case(None; "default_paginated")]
#[test_case::test_case(Some(ThreadHistoryMode::Legacy); "explicit_legacy")]
#[tokio::test]
async fn thread_revert_rejects_ephemeral_without_losing_context(
    history_mode: Option<ThreadHistoryMode>,
) -> Result<()> {
    let server = create_mock_responses_server_repeating_assistant("Remembered answer").await;
    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri()).write(codex_home.path())?;
    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build()
        .await?;
    initialize_experimental(&mut mcp).await?;
    let ThreadStartResponse { thread, .. } = mcp
        .start_thread(ThreadStartParams {
            ephemeral: Some(true),
            history_mode,
            ..Default::default()
        })
        .await?;
    let completed = mcp
        .start_turn_and_wait_for_completion(TurnStartParams {
            thread_id: thread.id.clone(),
            input: vec![UserInput::Text {
                text: "Remember this task".to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        })
        .await?;
    let request_id = mcp
        .send_request(
            "thread/revert",
            Some(serde_json::to_value(ThreadRevertParams {
                thread_id: thread.id.clone(),
                before_turn_id: completed.turn.id,
            })?),
        )
        .await?;
    let error = timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_error_message(RequestId::Integer(request_id)),
    )
    .await??;
    assert_eq!(
        error.error,
        codex_app_server_protocol::JSONRPCErrorError {
            code: -32600,
            message: "ephemeral threads do not support thread/revert".to_string(),
            data: None,
        }
    );
    mcp.start_turn_and_wait_for_completion(TurnStartParams {
        thread_id: thread.id,
        input: vec![UserInput::Text {
            text: "Continue".to_string(),
            text_elements: Vec::new(),
        }],
        ..Default::default()
    })
    .await?;
    let requests = server.received_requests().await.expect("response requests");
    let followup = requests
        .iter()
        .rev()
        .find(|request| request.url.path().ends_with("/responses"))
        .expect("followup request")
        .body_json::<Value>()?;
    let input = followup["input"].as_array().expect("model input");
    for (role, text) in [
        ("user", "Remember this task"),
        ("assistant", "Remembered answer"),
    ] {
        assert!(
            input.iter().any(|item| item["role"] == role
                && item["content"]
                    .as_array()
                    .is_some_and(|content| content.iter().any(|part| part["text"] == text))),
            "missing prior {role} message from followup: {followup}"
        );
    }
    Ok(())
}

#[test_case::test_case(false; "live_reload")]
#[test_case::test_case(true; "cold_resume")]
#[tokio::test]
async fn thread_revert_preserves_model_selected_multi_agent_version(restart: bool) -> Result<()> {
    let server = create_mock_responses_server_repeating_assistant("Done").await;
    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .disable_feature(Feature::MultiAgentV2)
        .write(codex_home.path())?;
    let config = load_default_config_for_test(&codex_home).await;
    let mut model = codex_core::test_support::construct_model_info_offline("mock-model", &config);
    model.multi_agent_version = Some(MultiAgentVersion::V2);
    write_models_cache_with_models(codex_home.path(), vec![model]).await?;
    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build()
        .await?;
    initialize_experimental(&mut mcp).await?;
    let ThreadStartResponse { thread, .. } = mcp
        .start_thread(ThreadStartParams {
            history_mode: Some(ThreadHistoryMode::Paginated),
            ..Default::default()
        })
        .await?;
    let completed = mcp
        .start_turn_and_wait_for_completion(TurnStartParams {
            thread_id: thread.id.clone(),
            input: vec![UserInput::Text {
                text: "First message".to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        })
        .await?;
    let _: ThreadRevertResponse = mcp
        .request(|request_id| ClientRequest::ThreadRevert {
            request_id,
            params: ThreadRevertParams {
                thread_id: thread.id.clone(),
                before_turn_id: completed.turn.id,
            },
        })
        .await?;
    if restart {
        // Restart before another turn can persist a replacement TurnContext.
        mcp.shutdown_gracefully().await?;
        mcp = TestAppServer::builder()
            .with_codex_home(codex_home.path())
            .build()
            .await?;
        initialize_experimental(&mut mcp).await?;
        let _: ThreadResumeResponse = mcp
            .request(|request_id| ClientRequest::ThreadResume {
                request_id,
                params: ThreadResumeParams {
                    thread_id: thread.id.clone(),
                    exclude_turns: true,
                    ..Default::default()
                },
            })
            .await?;
    }
    mcp.start_turn_and_wait_for_completion(TurnStartParams {
        thread_id: thread.id,
        input: vec![UserInput::Text {
            text: "Edited first message".to_string(),
            text_elements: Vec::new(),
        }],
        ..Default::default()
    })
    .await?;

    let requests = server.received_requests().await.expect("response requests");
    let mut multi_agent_namespaces = Vec::new();
    for request in requests
        .iter()
        .filter(|request| request.url.path().ends_with("/responses"))
    {
        let body = request.body_json::<Value>()?;
        multi_agent_namespaces.push(
            body["tools"]
                .as_array()
                .expect("tools")
                .iter()
                .filter_map(|tool| tool["name"].as_str())
                .filter(|name| matches!(*name, "collaboration" | "multi_agent_v1"))
                .map(str::to_owned)
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(
        multi_agent_namespaces,
        vec![vec!["collaboration"], vec!["collaboration"]]
    );
    Ok(())
}

#[tokio::test]
async fn thread_revert_preserves_fork_cutoff_after_cold_resume() -> Result<()> {
    let server = create_mock_responses_server_repeating_assistant("Done").await;
    let codex_home = TempDir::new()?;
    let updated_workspace = TempDir::new()?;
    let saved_cwd = AbsolutePathBuf::from_absolute_path(updated_workspace.path().canonicalize()?)?
        .into_path_buf();
    let extra_workspace = TempDir::new()?;
    let saved_roots = vec![
        AbsolutePathBuf::from_absolute_path(&saved_cwd)?,
        AbsolutePathBuf::from_absolute_path(extra_workspace.path().canonicalize()?)?,
    ];
    MockResponsesConfig::new(&server.uri()).write(codex_home.path())?;
    // This fixture checks host-native cwd and workspace restoration across fork and revert.
    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .without_auto_env()
        .build()
        .await?;
    initialize_experimental(&mut mcp).await?;
    let ThreadStartResponse { thread: parent, .. } = mcp
        .request(|request_id| ClientRequest::ThreadStart {
            request_id,
            params: ThreadStartParams {
                history_mode: Some(ThreadHistoryMode::Paginated),
                ..Default::default()
            },
        })
        .await?;
    let mut parent_turns = Vec::new();
    for text in ["parent first", "parent second"] {
        let completed = mcp
            .start_turn_and_wait_for_completion(TurnStartParams {
                thread_id: parent.id.clone(),
                cwd: Some(parent.cwd.as_path().to_path_buf()),
                input: vec![UserInput::Text {
                    text: text.to_string(),
                    text_elements: Vec::new(),
                }],
                ..Default::default()
            })
            .await?;
        parent_turns.push(completed.turn.id);
    }
    let ThreadForkResponse { thread: child, .. } = mcp
        .request(|request_id| ClientRequest::ThreadFork {
            request_id,
            params: ThreadForkParams {
                thread_id: parent.id.clone(),
                cwd: Some(codex_home.path().to_string_lossy().into_owned()),
                ..Default::default()
            },
        })
        .await?;
    let child_meta = read_session_meta_line(child.path.as_ref().expect("child rollout"))
        .await?
        .meta;
    let fork_cutoff = child_meta
        .history_base
        .expect("fork history base")
        .end_ordinal_exclusive;
    assert_eq!(child_meta.forked_from_ordinal_exclusive, Some(fork_cutoff));
    let inherited_revert_cutoff =
        std::fs::read_to_string(parent.path.as_ref().expect("parent rollout"))?
            .lines()
            .map(codex_rollout::parse_rollout_line)
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .find_map(|line| match line.item {
                RolloutItem::EventMsg(EventMsg::TurnStarted(turn))
                    if turn.turn_id == parent_turns[1] =>
                {
                    line.ordinal
                }
                _ => None,
            })
            .expect("inherited turn start ordinal");
    let mut child_turns = Vec::new();
    for (text, runtime_workspace_roots) in [
        ("child first", None),
        ("child second", Some(saved_roots.clone())),
    ] {
        let completed = mcp
            .start_turn_and_wait_for_completion(TurnStartParams {
                thread_id: child.id.clone(),
                cwd: Some(saved_cwd.clone()),
                runtime_workspace_roots,
                input: vec![UserInput::Text {
                    text: text.to_string(),
                    text_elements: Vec::new(),
                }],
                ..Default::default()
            })
            .await?;
        child_turns.push(completed.turn.id);
    }

    // First revert within the child, then revert into its inherited parent history.
    for (before_turn_id, expected_cutoff) in [
        (child_turns[1].clone(), fork_cutoff),
        (parent_turns[1].clone(), inherited_revert_cutoff),
    ] {
        let ThreadRevertResponse {
            thread: reverted, ..
        } = mcp
            .request(|request_id| ClientRequest::ThreadRevert {
                request_id,
                params: ThreadRevertParams {
                    thread_id: child.id.clone(),
                    before_turn_id,
                },
            })
            .await?;
        let meta = read_session_meta_line(reverted.path.as_ref().expect("reverted rollout"))
            .await?
            .meta;
        assert_eq!(meta.forked_from_ordinal_exclusive, Some(expected_cutoff));
        if expected_cutoff == fork_cutoff {
            assert!(
                meta.history_base
                    .expect("child revert base")
                    .end_ordinal_exclusive
                    > fork_cutoff
            );
        }

        mcp.shutdown_gracefully().await?;
        mcp = TestAppServer::builder()
            .with_codex_home(codex_home.path())
            .without_auto_env()
            .build()
            .await?;
        initialize_experimental(&mut mcp).await?;
        let ThreadResumeResponse {
            cwd,
            runtime_workspace_roots,
            ..
        } = mcp
            .request(|request_id| ClientRequest::ThreadResume {
                request_id,
                params: ThreadResumeParams {
                    thread_id: child.id.clone(),
                    ..Default::default()
                },
            })
            .await?;
        assert_eq!(
            (cwd.as_path(), runtime_workspace_roots),
            (saved_cwd.as_path(), saved_roots.clone())
        );
        mcp.start_turn_and_wait_for_completion(TurnStartParams {
            thread_id: child.id.clone(),
            input: vec![UserInput::Text {
                text: "continue after revert and cold resume".to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        })
        .await?;
        let requests = server.received_requests().await.expect("response requests");
        let body = requests
            .iter()
            .rev()
            .find(|request| request.url.path().ends_with("/responses"))
            .expect("resumed model request")
            .body_json::<Value>()?;
        let metadata: Value = serde_json::from_str(
            body["client_metadata"]["x-codex-turn-metadata"]
                .as_str()
                .expect("turn metadata"),
        )?;
        assert_eq!(
            (
                metadata["forked_from_thread_id"].as_str(),
                metadata["forked_from_ordinal_exclusive"].as_u64()
            ),
            (Some(parent.id.as_str()), Some(expected_cutoff))
        );
    }
    Ok(())
}

#[tokio::test]
async fn rejected_paginated_revert_preserves_accepted_settings_after_cold_resume() -> Result<()> {
    let server = create_mock_responses_server_repeating_assistant("Done").await;
    let codex_home = TempDir::new()?;
    let initial_workspace = TempDir::new()?;
    let initial_cwd =
        AbsolutePathBuf::from_absolute_path(initial_workspace.path().canonicalize()?)?;
    let updated_workspace = TempDir::new()?;
    let saved_cwd = AbsolutePathBuf::from_absolute_path(updated_workspace.path().canonicalize()?)?;
    let extra_workspace = TempDir::new()?;
    let saved_roots = vec![
        saved_cwd.clone(),
        AbsolutePathBuf::from_absolute_path(extra_workspace.path().canonicalize()?)?,
    ];
    MockResponsesConfig::new(&server.uri())
        .with_model("gpt-5.5")
        .write(codex_home.path())?;
    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .without_auto_env()
        .build()
        .await?;
    initialize_experimental(&mut mcp).await?;
    let ThreadStartResponse { thread, .. } = mcp
        .request(|request_id| ClientRequest::ThreadStart {
            request_id,
            params: ThreadStartParams {
                history_mode: Some(ThreadHistoryMode::Paginated),
                model: Some("gpt-5.5".to_string()),
                approvals_reviewer: Some(ApprovalsReviewer::User),
                cwd: Some(initial_cwd.as_path().to_string_lossy().into_owned()),
                runtime_workspace_roots: Some(vec![initial_cwd]),
                ..Default::default()
            },
        })
        .await?;
    let path = thread.path.clone().expect("thread rollout path");
    let mut turn_ids = Vec::new();
    for (text, update_settings) in [("first", false), ("second", true)] {
        let completed = mcp
            .start_turn_and_wait_for_completion(TurnStartParams {
                thread_id: thread.id.clone(),
                cwd: update_settings.then(|| saved_cwd.as_path().to_path_buf()),
                runtime_workspace_roots: update_settings.then(|| saved_roots.clone()),
                input: vec![UserInput::Text {
                    text: text.to_string(),
                    text_elements: Vec::new(),
                }],
                ..Default::default()
            })
            .await?;
        assert_eq!(completed.turn.status, TurnStatus::Completed);
        turn_ids.push(completed.turn.id);
    }

    // A warm paginated resume with turns flushes the accepted settings before the edit.
    let baseline: ThreadResumeResponse = mcp
        .request(|request_id| ClientRequest::ThreadResume {
            request_id,
            params: ThreadResumeParams {
                thread_id: thread.id.clone(),
                exclude_turns: false,
                ..Default::default()
            },
        })
        .await?;
    assert_eq!(baseline.model, "gpt-5.5");
    assert_eq!(baseline.approvals_reviewer, ApprovalsReviewer::User);
    assert_eq!(baseline.cwd, saved_cwd);
    assert_eq!(baseline.runtime_workspace_roots, saved_roots);
    assert_eq!(
        baseline
            .thread
            .turns
            .iter()
            .map(|turn| &turn.id)
            .collect::<Vec<_>>(),
        turn_ids.iter().collect::<Vec<_>>()
    );

    let thread_id = ThreadId::from_string(&thread.id)?;
    let owned_settings = |items: Vec<RolloutItem>| {
        items
            .into_iter()
            .filter_map(|item| match item {
                RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(event))
                    if event.thread_id == Some(thread_id) =>
                {
                    Some(event.thread_settings)
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let (items, _, parse_errors) = RolloutRecorder::load_rollout_items(&path).await?;
    assert_eq!(parse_errors, 0);
    let before = owned_settings(items);
    let accepted = before.last().expect("accepted settings checkpoint");
    assert_eq!(accepted.cwd, saved_cwd);
    assert_eq!(
        accepted.runtime_workspace_roots.as_ref(),
        Some(&saved_roots)
    );

    let request_id = mcp
        .send_raw_request(
            "thread/revert",
            Some(serde_json::to_value(ThreadRevertParams {
                thread_id: thread.id.clone(),
                before_turn_id: "missing-turn".to_string(),
            })?),
        )
        .await?;
    let error = timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_error_message(RequestId::Integer(request_id)),
    )
    .await??;
    assert_eq!(error.error.message, "turn not found: missing-turn");

    // Inspect durable state before a follow-up operation can publish another snapshot.
    let (items, _, parse_errors) = RolloutRecorder::load_rollout_items(&path).await?;
    assert_eq!(parse_errors, 0);
    assert_eq!(owned_settings(items), before);
    assert_eq!(
        turn_ids_from_cursor(&mut mcp, &thread.id, None, Some(SortDirection::Asc)).await?,
        turn_ids
    );
    let reattached: ThreadResumeResponse = mcp
        .request(|request_id| ClientRequest::ThreadResume {
            request_id,
            params: ThreadResumeParams {
                thread_id: thread.id.clone(),
                exclude_turns: true,
                ..Default::default()
            },
        })
        .await?;
    assert_eq!(reattached.cwd, saved_cwd);
    assert_eq!(reattached.runtime_workspace_roots, saved_roots);

    assert!(mcp.shutdown_gracefully().await?.success());
    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .without_auto_env()
        .build()
        .await?;
    initialize_experimental(&mut mcp).await?;
    let cold: ThreadResumeResponse = mcp
        .request(|request_id| ClientRequest::ThreadResume {
            request_id,
            params: ThreadResumeParams {
                thread_id: thread.id.clone(),
                ..Default::default()
            },
        })
        .await?;
    assert_eq!(cold.cwd, saved_cwd);
    assert_eq!(cold.runtime_workspace_roots, saved_roots);
    assert_eq!(
        cold.thread
            .turns
            .iter()
            .map(|turn| &turn.id)
            .collect::<Vec<_>>(),
        turn_ids.iter().collect::<Vec<_>>()
    );
    Ok(())
}

#[tokio::test]
async fn thread_revert_replaces_paginated_history_before_turn() -> Result<()> {
    let server = responses::start_mock_server().await;
    let response_mock =
        responses::mount_sse_sequence(&server, vec![responses::sse_completed("done"); 4]).await;
    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .with_model("gpt-5.5")
        .enable_feature(Feature::FastMode)
        .write(codex_home.path())?;
    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build()
        .await?;
    initialize_experimental(&mut mcp).await?;

    let ThreadStartResponse { thread, .. } = mcp
        .start_thread(ThreadStartParams {
            history_mode: Some(ThreadHistoryMode::Paginated),
            service_tier: Some(Some("priority".to_string())),
            personality: Some(Personality::Friendly),
            ..Default::default()
        })
        .await?;
    let stale_rollout_path = thread.path.clone().expect("thread rollout path");
    let mut turn_ids = Vec::new();
    for text in ["first", "second"] {
        let completed = mcp
            .start_turn_and_wait_for_completion(TurnStartParams {
                thread_id: thread.id.clone(),
                input: vec![UserInput::Text {
                    text: text.to_string(),
                    text_elements: Vec::new(),
                }],
                model: (text == "second").then_some("gpt-daybreak-blue-latest".to_string()),
                personality: (text == "second").then_some(Personality::None),
                ..Default::default()
            })
            .await?;
        turn_ids.push(completed.turn.id);
    }

    let ThreadRevertResponse {
        thread: reverted_thread,
        turns_backwards_cursor,
        items_backwards_cursor,
    } = mcp
        .request(|request_id| ClientRequest::ThreadRevert {
            request_id,
            params: ThreadRevertParams {
                thread_id: thread.id.clone(),
                before_turn_id: turn_ids[1].clone(),
            },
        })
        .await?;
    let reverted: ThreadRevertedNotification = timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_notification("thread/reverted"),
    )
    .await??;
    assert_eq!(reverted.thread_id, thread.id);

    assert_eq!(reverted_thread.id, thread.id);
    assert!(reverted_thread.turns.is_empty());
    assert!(items_backwards_cursor.is_some());
    assert_eq!(
        turn_ids_from_cursor(
            &mut mcp,
            &thread.id,
            turns_backwards_cursor,
            /*sort_direction*/ None,
        )
        .await?,
        turn_ids[..1]
    );
    let ThreadItemsListResponse {
        data: reverted_items,
        ..
    } = mcp
        .request(|request_id| ClientRequest::ThreadItemsList {
            request_id,
            params: ThreadItemsListParams {
                thread_id: thread.id.clone(),
                turn_id: None,
                cursor: items_backwards_cursor.map(ThreadItemsListCursor::Opaque),
                limit: None,
                sort_direction: None,
                history_window: None,
            },
        })
        .await?;
    assert!(!reverted_items.is_empty());
    assert!(
        reverted_items
            .iter()
            .all(|item| item.turn_id == turn_ids[0])
    );

    mcp.shutdown_gracefully().await?;
    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build()
        .await?;
    initialize_experimental(&mut mcp).await?;
    let stale_resume_id = mcp
        .send_thread_resume_request(ThreadResumeParams {
            thread_id: thread.id.clone(),
            path: Some(stale_rollout_path),
            ..Default::default()
        })
        .await?;
    let stale_resume_error: JSONRPCError = timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_error_message(RequestId::Integer(stale_resume_id)),
    )
    .await??;
    assert!(
        stale_resume_error.error.message.contains("stale path")
            && stale_resume_error
                .error
                .message
                .contains("omit path and resume by thread id"),
        "unexpected resume error: {}",
        stale_resume_error.error.message,
    );
    let resume_id = mcp
        .send_thread_resume_request(ThreadResumeParams {
            thread_id: thread.id.clone(),
            ..Default::default()
        })
        .await?;
    let _: ThreadResumeResponse =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(resume_id)).await??;
    let invalid_revert_id = mcp
        .send_raw_request(
            "thread/revert",
            Some(serde_json::to_value(ThreadRevertParams {
                thread_id: thread.id.clone(),
                before_turn_id: "missing-turn".to_string(),
            })?),
        )
        .await?;
    let invalid_revert_error: JSONRPCError = timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_error_message(RequestId::Integer(invalid_revert_id)),
    )
    .await??;
    assert_eq!(
        invalid_revert_error.error.message,
        "turn not found: missing-turn"
    );

    let third_turn = mcp
        .start_turn_and_wait_for_completion(TurnStartParams {
            thread_id: thread.id.clone(),
            input: vec![UserInput::Text {
                text: "third".to_string(),
                text_elements: Vec::new(),
            }],
            model: Some("gpt-5.5".to_string()),
            ..Default::default()
        })
        .await?;
    let body = response_mock
        .last_request()
        .expect("third turn request")
        .body_json();
    assert_eq!(body["service_tier"], "priority");
    assert!(
        !body["instructions"]
            .as_str()
            .is_some_and(|instructions| { instructions.contains("# Personality") })
    );
    let model_input = body["input"].clone();
    let model_input = serde_json::to_string(&model_input)?;
    assert!(model_input.contains(r#""text":"first""#));
    assert!(!model_input.contains(r#""text":"second""#));
    assert!(model_input.contains(r#""text":"third""#));
    assert_eq!(
        turn_ids_from_cursor(
            &mut mcp,
            &thread.id,
            /*cursor*/ None,
            Some(SortDirection::Asc),
        )
        .await?,
        vec![turn_ids[0].clone(), third_turn.turn.id]
    );
    Ok(())
}

// Merge-safety anchor: a paginated revert must not turn an unavailable default into a saved reviewer.
#[test_case::test_case(false, false, false; "successful_revert_absent_automatic_default")]
#[test_case::test_case(true, false, false; "invalid_revert_absent_automatic_default")]
#[test_case::test_case(false, true, false; "successful_revert_absent_protected_default")]
#[test_case::test_case(true, true, false; "invalid_revert_absent_protected_default")]
#[test_case::test_case(false, false, true; "successful_revert_saved_legacy_context")]
#[tokio::test]
async fn thread_revert_only_checkpoints_a_known_unavailable_reviewer(
    invalid_revert: bool,
    protected_model: bool,
    historical_reviewer: bool,
) -> Result<()> {
    let server = create_mock_responses_server_repeating_assistant("Done").await;
    let codex_home = TempDir::new()?;
    let model = if protected_model {
        "protected-model"
    } else {
        "mock-model"
    };
    let mut config = MockResponsesConfig::new(&server.uri()).with_model(model);
    if !protected_model {
        config = config.with_root_config("approvals_reviewer = \"auto_review\"");
    }
    config.write(codex_home.path())?;
    if protected_model {
        std::fs::write(
            codex_home.path().join("requirements.toml"),
            "[auto_review]\nrequired_on_models = [\"protected-model\"]\n",
        )?;
    }

    let thread_id = create_fake_paginated_rollout(
        codex_home.path(),
        "2025-01-05T12-00-00",
        "2025-01-05T12:00:00Z",
        "Legacy history",
        Some("mock_provider"),
        /*git_info*/ None,
    )?;
    let path = rollout_path(codex_home.path(), "2025-01-05T12-00-00", &thread_id);
    let turn_ids = ["legacy-first", "legacy-second"];
    for turn_id in turn_ids {
        let mut context: TurnContextItem = serde_json::from_value(json!({
            "turn_id": turn_id,
            "cwd": codex_home.path(),
            "approval_policy": "never",
            "sandbox_policy": { "type": "read-only" },
            "model": model,
        }))?;
        if historical_reviewer && turn_id == turn_ids[1] {
            context.approvals_reviewer = Some(ApprovalsReviewer::AutoReview.to_core());
        }
        for item in [
            RolloutItem::EventMsg(EventMsg::TurnStarted(TurnStartedEvent {
                turn_attribution: None,
                turn_id: turn_id.to_string(),
                root_turn_id: None,
                trace_id: None,
                started_at: None,
                model_context_window: None,
                collaboration_mode_kind: Default::default(),
            })),
            RolloutItem::TurnContext(context),
            RolloutItem::EventMsg(EventMsg::TurnComplete(TurnCompleteEvent {
                root_turn_id: None,
                turn_id: turn_id.to_string(),
                last_agent_message: None,
                error: None,
                started_at: None,
                completed_at: None,
                duration_ms: None,
                time_to_first_token_ms: None,
            })),
        ] {
            append_rollout_item_to_path(&path, &item).await?;
        }
    }
    if !historical_reviewer {
        assert!(!std::fs::read_to_string(&path)?.contains("approvals_reviewer"));
    }
    let (source_items, _, parse_errors) = RolloutRecorder::load_rollout_items(&path).await?;
    assert_eq!(parse_errors, 0);
    assert!(!source_items.iter().any(|item| matches!(
        item,
        RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(_))
    )));
    let contexts = source_items
        .iter()
        .filter_map(|item| match item {
            RolloutItem::TurnContext(context) => Some(context.approvals_reviewer),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        contexts,
        vec![
            None,
            historical_reviewer.then_some(ApprovalsReviewer::AutoReview.to_core())
        ]
    );

    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build()
        .await?;
    initialize_experimental(&mut mcp).await?;
    let resumed: ThreadResumeResponse = mcp
        .request(|request_id| ClientRequest::ThreadResume {
            request_id,
            params: ThreadResumeParams {
                thread_id: thread_id.clone(),
                ..Default::default()
            },
        })
        .await?;
    let current_reviewer = if protected_model {
        ApprovalsReviewer::User
    } else {
        ApprovalsReviewer::AutoReview
    };
    assert_eq!(resumed.model, model);
    assert_eq!(resumed.approvals_reviewer, current_reviewer);
    let before_turns = turn_ids_from_cursor(&mut mcp, &thread_id, None, None).await?;
    assert!(
        turn_ids
            .iter()
            .all(|turn_id| before_turns.iter().any(|id| id == turn_id))
    );

    let active_path = if invalid_revert {
        let request_id = mcp
            .send_raw_request(
                "thread/revert",
                Some(serde_json::to_value(ThreadRevertParams {
                    thread_id: thread_id.clone(),
                    before_turn_id: "missing-turn".to_string(),
                })?),
            )
            .await?;
        let error = timeout(
            DEFAULT_READ_TIMEOUT,
            mcp.read_stream_until_error_message(RequestId::Integer(request_id)),
        )
        .await??;
        assert_eq!(error.error.message, "turn not found: missing-turn");
        assert_eq!(
            turn_ids_from_cursor(&mut mcp, &thread_id, None, None).await?,
            before_turns
        );
        resumed.thread.path.expect("source rollout")
    } else {
        let reverted: ThreadRevertResponse = mcp
            .request(|request_id| ClientRequest::ThreadRevert {
                request_id,
                params: ThreadRevertParams {
                    thread_id: thread_id.clone(),
                    before_turn_id: turn_ids[1].to_string(),
                },
            })
            .await?;
        let notification: ThreadRevertedNotification = timeout(
            DEFAULT_READ_TIMEOUT,
            mcp.read_notification("thread/reverted"),
        )
        .await??;
        assert_eq!(notification.thread_id, thread_id);
        let remaining = turn_ids_from_cursor(&mut mcp, &thread_id, None, None).await?;
        assert!(remaining.iter().any(|id| id == turn_ids[0]));
        assert!(!remaining.iter().any(|id| id == turn_ids[1]));
        reverted.thread.path.expect("reverted rollout")
    };
    let reattached: ThreadResumeResponse = mcp
        .request(|request_id| ClientRequest::ThreadResume {
            request_id,
            params: ThreadResumeParams {
                thread_id: thread_id.clone(),
                ..Default::default()
            },
        })
        .await?;
    assert_eq!(reattached.model, model);
    assert_eq!(reattached.approvals_reviewer, current_reviewer);
    let request_id = mcp
        .send_turn_start_request(TurnStartParams {
            thread_id: thread_id.clone(),
            input: vec![UserInput::Text {
                text: "must not run".to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        })
        .await?;
    let error = timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_error_message(RequestId::Integer(request_id)),
    )
    .await??;
    assert!(error.error.message.contains(if protected_model {
        "requires automatic approval review"
    } else {
        "automatic approval review is unavailable"
    }));
    mcp.shutdown_gracefully().await?;
    let (active_items, _, parse_errors) = RolloutRecorder::load_rollout_items(&active_path).await?;
    assert_eq!(parse_errors, 0);
    let saved_reviewer = active_items.iter().rev().find_map(|item| match item {
        RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(event)) => {
            Some(event.thread_settings.approvals_reviewer)
        }
        _ => None,
    });
    assert_eq!(
        saved_reviewer,
        historical_reviewer.then_some(ApprovalsReviewer::AutoReview.to_core())
    );

    let mut config = MockResponsesConfig::new(&server.uri()).with_model(model);
    if protected_model {
        config = config.with_root_config("approvals_reviewer = \"auto_review\"");
    }
    config.write(codex_home.path())?;
    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build()
        .await?;
    initialize_experimental(&mut mcp).await?;
    let cold: ThreadResumeResponse = mcp
        .request(|request_id| ClientRequest::ThreadResume {
            request_id,
            params: ThreadResumeParams {
                thread_id,
                ..Default::default()
            },
        })
        .await?;
    assert_eq!(
        cold.approvals_reviewer,
        if protected_model || historical_reviewer {
            ApprovalsReviewer::AutoReview
        } else {
            ApprovalsReviewer::User
        }
    );
    let requests = server.received_requests().await.expect("response requests");
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.url.path().ends_with("/responses"))
            .count(),
        0
    );
    Ok(())
}

// Merge-safety anchor: reverting a readable historical model preserves its captured settings without admitting new work.
#[test_case::test_case(false, false; "protected_human_reviewer")]
#[test_case::test_case(true, false; "protected_historical_automatic_reviewer")]
#[test_case::test_case(true, true; "changed_reviewer_is_preseeded")]
#[tokio::test]
async fn thread_revert_preserves_now_protected_model_and_listener(
    historical_automatic_reviewer: bool,
    change_reviewer: bool,
) -> Result<()> {
    const MODEL: &str = "protected-model";
    let server = create_mock_responses_server_repeating_assistant("Done").await;
    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .with_model(MODEL)
        .write(codex_home.path())?;
    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build()
        .await?;
    initialize_experimental(&mut mcp).await?;
    let ThreadStartResponse { thread, .. } = mcp
        .start_thread(ThreadStartParams {
            history_mode: Some(ThreadHistoryMode::Paginated),
            ..Default::default()
        })
        .await?;
    let mut turn_ids = Vec::new();
    for text in ["keep this turn", "remove this turn"] {
        let completed = mcp
            .start_turn_and_wait_for_completion(TurnStartParams {
                thread_id: thread.id.clone(),
                input: vec![UserInput::Text {
                    text: text.to_string(),
                    text_elements: Vec::new(),
                }],
                ..Default::default()
            })
            .await?;
        turn_ids.push(completed.turn.id);
    }
    mcp.shutdown_gracefully().await?;
    if historical_automatic_reviewer {
        // Append a saved legacy reviewer to the test-owned rollout, not a new live selection.
        let path = thread.path.as_ref().expect("test rollout path");
        assert!(path.starts_with(codex_home.path()));
        let settings: ThreadSettingsAppliedEvent = serde_json::from_value(json!({
            "thread_id": thread.id,
            "thread_settings": {
                "model": MODEL,
                "model_provider_id": "mock_provider",
                "cwd": thread.cwd,
                "approval_policy": "never",
                "approvals_reviewer": "auto_review",
                "permission_profile": PermissionProfile::read_only(),
                "collaboration_mode": { "mode": "default", "settings": { "model": MODEL } },
            },
        }))?;
        append_rollout_item_to_path(
            path,
            &RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(settings)),
        )
        .await?;
    }
    let initial_reviewer = if historical_automatic_reviewer {
        ApprovalsReviewer::AutoReview
    } else {
        ApprovalsReviewer::User
    };

    MockResponsesConfig::new(&server.uri())
        .with_approval_policy("on-request")
        .write(codex_home.path())?;
    if !change_reviewer {
        std::fs::write(
            codex_home.path().join("requirements.toml"),
            "[auto_review]\nrequired_on_models = [\"protected-model\"]\n",
        )?;
    }
    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build()
        .await?;
    initialize_experimental(&mut mcp).await?;
    let resumed: ThreadResumeResponse = mcp
        .request(|request_id| ClientRequest::ThreadResume {
            request_id,
            params: ThreadResumeParams {
                thread_id: thread.id.clone(),
                ..Default::default()
            },
        })
        .await?;
    assert_eq!(resumed.model, MODEL);
    assert_eq!(resumed.approvals_reviewer, initial_reviewer);
    let expected_reviewer = if change_reviewer {
        let request_id = mcp
            .send_thread_settings_update_request(ThreadSettingsUpdateParams {
                thread_id: thread.id.clone(),
                approvals_reviewer: Some(ApprovalsReviewer::User),
                ..Default::default()
            })
            .await?;
        let _: ThreadSettingsUpdateResponse =
            timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(request_id)).await??;
        ApprovalsReviewer::User
    } else {
        initial_reviewer
    };

    let ThreadRevertResponse {
        thread: reverted_thread,
        turns_backwards_cursor,
        items_backwards_cursor,
    } = mcp
        .request(|request_id| ClientRequest::ThreadRevert {
            request_id,
            params: ThreadRevertParams {
                thread_id: thread.id.clone(),
                before_turn_id: turn_ids[1].clone(),
            },
        })
        .await?;
    let reverted: ThreadRevertedNotification = timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_notification("thread/reverted"),
    )
    .await??;
    assert_eq!(reverted.thread_id, thread.id);
    assert_eq!(reverted_thread.id, thread.id);
    assert_eq!(
        turn_ids_from_cursor(&mut mcp, &thread.id, turns_backwards_cursor, None).await?,
        turn_ids[..1]
    );
    let items: ThreadItemsListResponse = mcp
        .request(|request_id| ClientRequest::ThreadItemsList {
            request_id,
            params: ThreadItemsListParams {
                thread_id: thread.id.clone(),
                turn_id: None,
                cursor: items_backwards_cursor.map(ThreadItemsListCursor::Opaque),
                limit: None,
                sort_direction: None,
                history_window: None,
            },
        })
        .await?;
    assert!(!items.data.is_empty());
    assert!(items.data.iter().all(|item| item.turn_id == turn_ids[0]));

    let (items, _, _) = RolloutRecorder::load_rollout_items(
        reverted_thread.path.as_ref().expect("reverted rollout"),
    )
    .await?;
    let settings = items.iter().rev().find_map(|item| match item {
        RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(event)) => {
            Some(&event.thread_settings)
        }
        _ => None,
    });
    let settings = settings.expect("captured settings checkpoint");
    assert_eq!(settings.model, MODEL);
    assert_eq!(settings.approvals_reviewer, expected_reviewer.to_core());
    assert_eq!(settings.service_tier, resumed.service_tier);

    let reattached: ThreadResumeResponse = mcp
        .request(|request_id| ClientRequest::ThreadResume {
            request_id,
            params: ThreadResumeParams {
                thread_id: thread.id.clone(),
                ..Default::default()
            },
        })
        .await?;
    assert_eq!(reattached.model, MODEL);
    assert_eq!(reattached.approvals_reviewer, expected_reviewer);
    let request_id = mcp
        .send_turn_start_request(TurnStartParams {
            thread_id: thread.id,
            approvals_reviewer: change_reviewer.then_some(ApprovalsReviewer::AutoReview),
            input: vec![UserInput::Text {
                text: "must not run".to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        })
        .await?;
    let error = timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_error_message(RequestId::Integer(request_id)),
    )
    .await??;
    assert!(error.error.message.contains(if change_reviewer {
        "automatic approval review is unavailable"
    } else {
        "requires automatic approval review"
    }));
    let requests = server.received_requests().await.expect("response requests");
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.url.path().ends_with("/responses"))
            .count(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn thread_revert_interrupts_active_turn_and_keeps_thread_loaded() -> Result<()> {
    let home = TempDir::new()?;
    let server = create_mock_responses_server_sequence(vec![
        create_final_assistant_message_sse_response("first")?,
        create_request_user_input_sse_response("call_blocked")?,
        create_final_assistant_message_sse_response("third")?,
    ])
    .await;
    MockResponsesConfig::new(&server.uri())
        .enable_feature(Feature::DefaultModeRequestUserInput)
        .write(home.path())?;
    let mut mcp = TestAppServer::builder()
        .with_codex_home(home.path())
        .build()
        .await?;
    initialize_experimental(&mut mcp).await?;

    let ThreadStartResponse { thread, .. } = mcp
        .start_thread(ThreadStartParams {
            history_mode: Some(ThreadHistoryMode::Paginated),
            ..Default::default()
        })
        .await?;
    let first_turn = mcp
        .start_turn_and_wait_for_completion(TurnStartParams {
            thread_id: thread.id.clone(),
            input: vec![UserInput::Text {
                text: "first".to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        })
        .await?;

    let TurnStartResponse { turn: active_turn } = mcp
        .request(|request_id| ClientRequest::TurnStart {
            request_id,
            params: TurnStartParams {
                thread_id: thread.id.clone(),
                input: vec![UserInput::Text {
                    text: "sleep".to_string(),
                    text_elements: Vec::new(),
                }],
                collaboration_mode: Some(CollaborationMode {
                    mode: ModeKind::Default,
                    settings: Settings {
                        model: "mock-model".to_string(),
                        reasoning_effort: Some(ReasoningEffort::Medium),
                        developer_instructions: None,
                    },
                }),
                approval_policy: Some(AskForApproval::Never),
                ..Default::default()
            },
        })
        .await?;
    timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_request_message(),
    )
    .await??;

    let ThreadRevertResponse {
        thread: reverted_thread,
        turns_backwards_cursor,
        items_backwards_cursor,
    } = mcp
        .request(|request_id| ClientRequest::ThreadRevert {
            request_id,
            params: ThreadRevertParams {
                thread_id: thread.id.clone(),
                before_turn_id: active_turn.id.clone(),
            },
        })
        .await?;
    let completed: TurnCompletedNotification = timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_notification("turn/completed"),
    )
    .await??;
    assert_eq!(completed.thread_id, thread.id);
    assert_eq!(completed.turn.status, TurnStatus::Interrupted);
    assert!(reverted_thread.turns.is_empty());
    assert!(items_backwards_cursor.is_some());
    assert_eq!(
        turn_ids_from_cursor(
            &mut mcp,
            &thread.id,
            turns_backwards_cursor,
            /*sort_direction*/ None,
        )
        .await?,
        vec![first_turn.turn.id.clone()]
    );

    let resumed: ThreadResumeResponse = mcp
        .request(|request_id| ClientRequest::ThreadResume {
            request_id,
            params: ThreadResumeParams {
                thread_id: thread.id.clone(),
                ..Default::default()
            },
        })
        .await?;
    assert_eq!(resumed.approval_policy, AskForApproval::Never);
    assert_eq!(
        resumed
            .thread
            .turns
            .iter()
            .map(|turn| turn.id.as_str())
            .collect::<Vec<_>>(),
        vec![first_turn.turn.id.as_str()]
    );
    assert!(
        resumed
            .thread
            .turns
            .iter()
            .all(|turn| turn.id != active_turn.id)
    );

    mcp.start_turn_and_wait_for_completion(TurnStartParams {
        thread_id: thread.id,
        input: vec![UserInput::Text {
            text: "third".to_string(),
            text_elements: Vec::new(),
        }],
        ..Default::default()
    })
    .await?;
    Ok(())
}

async fn turn_ids_from_cursor(
    mcp: &mut TestAppServer,
    thread_id: &str,
    cursor: Option<String>,
    sort_direction: Option<SortDirection>,
) -> Result<Vec<String>> {
    let ThreadTurnsListResponse { data, .. } = mcp
        .request(|request_id| ClientRequest::ThreadTurnsList {
            request_id,
            params: ThreadTurnsListParams {
                thread_id: thread_id.to_string(),
                cursor,
                limit: None,
                sort_direction,
                items_view: None,
                history_window: None,
            },
        })
        .await?;
    Ok(data.into_iter().map(|turn| turn.id).collect())
}

async fn initialize_experimental(mcp: &mut TestAppServer) -> Result<()> {
    let initialized = timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.initialize_with_capabilities(
            ClientInfo {
                name: "test-client".to_string(),
                title: None,
                version: "0.1.0".to_string(),
            },
            Some(InitializeCapabilities {
                required_human_approval: false,
                explicit_gateway_oauth: false,
                experimental_api: true,
                request_attestation: false,
                opt_out_notification_methods: None,
                mcp_server_openai_form_elicitation: false,
                extensions: None,
            }),
        ),
    )
    .await??;
    assert!(matches!(initialized, JSONRPCMessage::Response(_)));
    Ok(())
}
