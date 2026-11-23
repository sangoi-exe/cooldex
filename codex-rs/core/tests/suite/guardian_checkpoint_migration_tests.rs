//! Checkpoint replay preserves retained evidence across compaction and rollback.

use codex_protocol::protocol::TurnEnvironmentSelection;
use std::sync::Arc;

use anyhow::Result;
use codex_core::CodexThread;
use codex_core::StartThreadOptions;
use codex_core::TurnInputRequest;
use codex_features::Feature;
use codex_history::CodexHarnessMetadata;
use codex_history::InitialHistory;
use codex_history::ResponseItemEnvelope;
use codex_history::ResumedHistory;
use codex_history::RolloutItem;
use codex_history::VerifiedAnswer;
use codex_history::VerifiedQuestionAnswer;
use codex_login::CodexAuth;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::ThreadHistoryMode;
use codex_protocol::protocol::ThreadRolledBackEvent;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::user_input::UserInput;
use codex_thread_store::LoadThreadHistoryParams;
use core_test_support::responses;
use core_test_support::skip_if_no_network;
use core_test_support::test_codex::TestCodex;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event_match;
use pretty_assertions::assert_eq;
use serde_json::json;

async fn finish_turn(thread: &CodexThread) {
    wait_for_event_match(thread, |event| match event {
        EventMsg::TurnComplete(_) => Some(()),
        EventMsg::Error(error) => panic!("unexpected turn error: {error:?}"),
        _ => None,
    })
    .await;
}

async fn saved_history(test: &TestCodex, thread: &CodexThread) -> Result<Vec<RolloutItem>> {
    thread.flush_rollout().await?;
    Ok(test
        .thread_store
        .load_latest_model_context(LoadThreadHistoryParams {
            thread_id: thread.startup_metadata().thread_id,
            include_archived: false,
        })
        .await?
        .items)
}

pub(super) async fn resume(
    test: &TestCodex,
    thread: &CodexThread,
    history: Vec<RolloutItem>,
) -> Result<Arc<CodexThread>> {
    let thread_id = thread.startup_metadata().thread_id;
    let environments = thread.environment_selections().await;
    let model = thread.config_snapshot().await.model;
    thread.shutdown_and_wait().await?;
    test.thread_manager.remove_thread(&thread_id).await;
    let mut config = test.config.clone();
    config.model = Some(model);

    Ok(test
        .thread_manager
        .start_thread(StartThreadOptions {
            environments: Some(
                environments
                    .into_iter()
                    .map(TurnEnvironmentSelection::into_request)
                    .collect(),
            ),
            initial_history: InitialHistory::Resumed(ResumedHistory {
                history_revision: None,
                conversation_id: thread_id,
                history: Arc::new(history),
                rollout_path: None,
            }),
            ..StartThreadOptions::new(config)
        })
        .await?
        .thread)
}

#[test_case::test_case("local")]
#[test_case::test_case("remote")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_history_resume_filters_rolled_back_sources(compaction: &str) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = responses::start_mock_server().await;
    let local = compaction == "local";
    let test = test_codex()
        .with_history_mode(ThreadHistoryMode::Paginated)
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(move |config| {
            config
                .features
                .disable(Feature::TokenBudget)
                .expect("use summary compaction");
            if local {
                config.model_provider.name = "Local compaction test".to_owned();
            }
            config
                .features
                .disable(Feature::GuardianReuseParentCompaction)
                .expect("retain independent review history");
        })
        .build_with_auto_env(&server)
        .await?;
    // The assistant source was accepted after the queued input but persisted before it.
    let history = [
        ("user", "Staging only.", 0),
        ("assistant", "Deploy staging?", 2),
        ("user", "Also run tests.", 1),
    ].map(|(role, text, order)| Ok(RolloutItem::ResponseItem(ResponseItemEnvelope {
        item: serde_json::from_value(json!({
            "type": "message", "id": format!("msg_{order}"), "role": role,
            "content": [{"type": if role == "user" { "input_text" } else { "output_text" }, "text": text}]
        }))?,
        metadata: Some(CodexHarnessMetadata { user_input_order: Some(order), ..Default::default() }),
    }))).into_iter().collect::<Result<Vec<_>>>()?;
    let RolloutItem::ResponseItem(original) = &history[0] else {
        unreachable!()
    };
    let original = original.item.clone();
    test.codex.ensure_rollout_materialized().await;
    test.codex.append_rollout_items(&history).await?;
    let thread = resume(&test, &test.codex, history).await?;
    let summary = if local {
        responses::ev_assistant_message("summary", "Synthetic parent summary")
    } else {
        json!({"type": "response.output_item.done", "item": {
            "type": "compaction", "id": "checkpoint", "encrypted_content": "Synthetic parent summary"
        }})
    };
    let mock = responses::mount_sse_once(
        &server,
        responses::sse(vec![summary, responses::ev_completed("compacted")]),
    )
    .await;
    thread.submit(Op::Compact).await?;
    finish_turn(&thread).await;
    mock.single_request();
    let snapshot = thread.conversation_history_snapshot().await;
    assert!(
        !serde_json::to_string(&snapshot.review_items().collect::<Vec<_>>())?
            .contains("Synthetic parent summary")
    );
    // Paginated replay starts at the compacted window, where the queued assistant
    // source is gone. Its ordering must survive in the separate Guardian checkpoint.
    let mut history = saved_history(&test, &thread).await?;
    let rollback = RolloutItem::EventMsg(EventMsg::ThreadRolledBack(ThreadRolledBackEvent {
        num_turns: 1,
    }));
    thread
        .append_rollout_items(std::slice::from_ref(&rollback))
        .await?;
    history.push(rollback);
    let thread = resume(&test, &thread, history).await?;
    let snapshot = thread.conversation_history_snapshot().await;
    assert_eq!(
        snapshot.review_items().cloned().collect::<Vec<_>>(),
        vec![original]
    );
    thread.shutdown_and_wait().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_checkpoint_retains_evidence_across_compaction_and_resume() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = responses::start_mock_server().await;
    let test = test_codex()
        .with_history_mode(ThreadHistoryMode::Paginated)
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_model_info_override("gpt-5.5", |model| {
            model.comp_hash = Some("previous-model".to_owned());
        })
        .with_model_info_override("gpt-5.6-luna", |model| {
            model.comp_hash = Some("current-model".to_owned());
        })
        .with_model("gpt-5.5")
        .with_config(|config| {
            config
                .features
                .disable(Feature::TokenBudget)
                .expect("disable token budget");
            config
                .features
                .enable(Feature::DefaultModeRequestUserInput)
                .expect("enable user input");
            config.model_auto_compact_token_limit = Some(100_000);
        })
        .build_with_auto_env(&server)
        .await?;
    let compact = |id: &str| {
        responses::sse(vec![
            json!({"type": "response.output_item.done", "item": {
                "type": "compaction", "id": id, "encrypted_content": format!("encrypted checkpoint {id}")
            }}),
            responses::ev_completed(id),
        ])
    };
    // Merge-safety anchor: a legacy checkpoint's window identity must not discard its replacement history or suffix during replay.
    let history: Vec<RolloutItem> = serde_json::from_value(json!([
        {"type": "compacted", "payload": {
            "message": "old checkpoint",
            "replacement_history": [{
                "type": "compaction", "id": "old", "encrypted_content": "opaque checkpoint"
            }],
            "window_id": "019b3f6e-7a10-7cc3-8b6e-1d09e2f7a001"
        }},
        {"type": "response_item", "payload": {
            "type": "message", "id": "restriction", "role": "user",
            "content": [{"type": "input_text", "text": "Keep the working tree unchanged."}]
        }}
    ]))?;
    test.codex.ensure_rollout_materialized().await;
    test.codex.append_rollout_items(&history).await?;
    let history = saved_history(&test, &test.codex).await?;
    assert!(
        history
            .iter()
            .any(|item| matches!(item, RolloutItem::Compacted(checkpoint)
        if checkpoint.window_id.as_deref() == Some("019b3f6e-7a10-7cc3-8b6e-1d09e2f7a001")))
    );
    let thread = resume(&test, &test.codex, history).await?;
    let snapshot = thread.conversation_history_snapshot().await;
    for id in ["old", "restriction"] {
        assert!(
            snapshot
                .items()
                .any(|item| item.id().is_some_and(|item_id| item_id.as_str() == id))
        );
    }

    responses::mount_sse_sequence(
        &server,
        vec![
            responses::sse(vec![
                responses::ev_assistant_message(
                    "ordinary-question",
                    "May I publish after these checks?",
                ),
                responses::ev_function_call(
                    "ask",
                    "request_user_input",
                    concat!(
                        r#"{"questions":[{"header":"Publish","id":"publish","options":["#,
                        r#"{"description":"Private repository only.","label":"Private"},"#,
                        r#"{"description":"Keep local.","label":"Nowhere"}],"#,
                        r#""question":"Where may I publish?"}]}"#,
                    ),
                ),
                responses::ev_completed("question"),
            ]),
            responses::sse(vec![responses::ev_completed("done")]),
        ],
    )
    .await;
    thread
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "Confirm where publishing is allowed.".to_owned(),
            text_elements: Vec::new(),
        }]))
        .await?;
    let question = wait_for_event_match(&thread, |event| match event {
        EventMsg::RequestUserInput(request) => Some(request.clone()),
        EventMsg::Error(error) => panic!("unexpected question error: {error:?}"),
        _ => None,
    })
    .await;
    thread
        .submit(Op::UserInputAnswer {
            id: question.turn_id.clone(),
            response: serde_json::from_value(json!({
                "answers": {"publish": {"answers": ["Private"]}}
            }))?,
        })
        .await?;
    finish_turn(&thread).await;
    let before_compaction = saved_history(&test, &thread).await?;
    let thread = resume(&test, &thread, before_compaction).await?;

    // A model change compacts with the previous model before continuing with the new one.
    responses::mount_sse_sequence(
        &server,
        vec![
            compact("cmp_previous_model"),
            responses::sse(vec![responses::ev_completed("continued")]),
        ],
    )
    .await;
    thread
        .start_or_steer_turn(
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: "Continue with the new model.".to_owned(),
                text_elements: Vec::new(),
            }])
            .with_thread_settings(ThreadSettingsOverrides {
                model: Some("gpt-5.6-luna".to_owned()),
                ..Default::default()
            }),
        )
        .await?;
    finish_turn(&thread).await;
    let after = thread.conversation_history_snapshot().await;
    assert_eq!(
        after
            .latest_compaction()
            .and_then(|checkpoint| checkpoint.item.id())
            .map(|id| id.as_str()),
        Some("cmp_previous_model")
    );

    let after_model_change = saved_history(&test, &thread).await?;
    let thread = resume(&test, &thread, after_model_change).await?;
    responses::mount_sse_once(&server, compact("cmp_migrated")).await;
    thread.submit(Op::Compact).await?;
    finish_turn(&thread).await;
    let after_compaction = saved_history(&test, &thread).await?;
    let expected_answer = VerifiedAnswer {
        turn_id: question.turn_id,
        call_id: "ask".to_owned(),
        questions: vec![VerifiedQuestionAnswer {
            question: "Where may I publish?\nPrivate: Private repository only.".to_owned(),
            answer: "Private".to_owned(),
        }],
    };
    // The answer has survived suffix replay, both compactions, and checkpoint replay.
    let thread = resume(&test, &thread, after_compaction).await?;
    let history = thread.conversation_history_snapshot().await;
    assert_eq!(
        history
            .latest_compaction()
            .and_then(|checkpoint| checkpoint.item.id())
            .map(|id| id.as_str()),
        Some("cmp_migrated")
    );
    assert!(
        history
            .retained_context()
            .expect("retained context")
            .ordered_entries()
            .any(|(_, entry)| {
                matches!(entry, codex_history::RetainedContextEntry::UserMessage(message)
            if message.text == "Keep the working tree unchanged.")
            })
    );
    assert!(
        history
            .retained_context()
            .expect("retained context")
            .ordered_entries()
            .any(|(_, entry)| {
                matches!(entry, codex_history::RetainedContextEntry::AssistantMessage(message)
            if message.message_id.as_deref() == Some("ordinary-question")
                && message.text == "May I publish after these checks?")
            })
    );
    let answers = history
        .retained_context()
        .expect("retained answer evidence")
        .verified_answers()
        .collect::<Vec<_>>();
    assert_eq!(answers, vec![&expected_answer]);
    thread.shutdown_and_wait().await?;
    Ok(())
}
