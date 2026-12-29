use super::HandleOutputCtx;
use super::ToolDispatch;
use super::TurnItemContributorPolicy;
use super::completed_item_defers_mailbox_delivery_to_next_turn;
use super::finalize_non_tool_response_item;
use super::handle_non_tool_response_item;
use super::handle_output_item_done;
use super::last_assistant_message_from_item;
use super::record_direct_call;
use super::response_item_may_include_external_context;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::tests::make_session_and_context;
use crate::session::tests::make_session_and_context_with_auth_and_config_and_rx;
use crate::session::tests::tool_registry_for_test_step;
use crate::session::turn_context::TurnContext;
use crate::tools::ToolRouter;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::parallel::ToolCallRuntime;
use crate::turn_diff_tracker::TurnDiffTracker;
use codex_extension_api::ExtensionData;
use codex_extension_api::TurnItemContributor;
use codex_features::Feature;
use codex_login::CodexAuth;
use codex_protocol::ResponseItemId;
use codex_protocol::dynamic_tools::DynamicToolFunctionSpec;
use codex_protocol::dynamic_tools::DynamicToolResponse;
use codex_protocol::dynamic_tools::DynamicToolSpec;
use codex_protocol::items::AgentMessageContent;
use codex_protocol::items::TurnItem;
use codex_protocol::memory_citation::MemoryCitation;
use codex_protocol::models::ContentItem;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::LocalShellAction;
use codex_protocol::models::LocalShellExecAction;
use codex_protocol::models::LocalShellStatus;
use codex_protocol::models::MessagePhase;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;
use codex_protocol::request_user_input::RequestUserInputAnswer;
use codex_protocol::request_user_input::RequestUserInputResponse;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn assistant_output_text(text: &str) -> ResponseItem {
    assistant_output_text_with_phase(text, /*phase*/ None)
}

fn assistant_output_text_with_phase(text: &str, phase: Option<MessagePhase>) -> ResponseItem {
    ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: Some(ResponseItemId::with_suffix("msg", "1")),
        role: "assistant".to_string(),
        content: vec![ContentItem::OutputText {
            annotations: None,
            logprobs: None,
            text: text.to_string(),
        }],
        phase,
        internal_chat_message_metadata_passthrough: None,
    }
}

#[test]
fn external_context_pollution_items_include_web_search_and_tool_search() {
    let polluting_items = [
        ResponseItem::WebSearchCall {
            encrypted_content: None,
            id: None,
            status: Some("completed".to_string()),
            action: None,
            internal_chat_message_metadata_passthrough: None,
        },
        ResponseItem::ToolSearchCall {
            encrypted_content: None,
            id: None,
            call_id: Some("search-1".to_string()),
            status: None,
            execution: "client".to_string(),
            arguments: serde_json::json!({"query": "calendar"}),
            internal_chat_message_metadata_passthrough: None,
        },
        ResponseItem::ToolSearchOutput {
            id: None,
            call_id: Some("search-1".to_string()),
            status: "completed".to_string(),
            execution: "client".to_string(),
            tools: Vec::new(),
            internal_chat_message_metadata_passthrough: None,
        },
        ResponseItem::FunctionCallOutput {
            id: None,
            call_id: None,
            name: Some("notifications".to_string()),
            namespace: Some("slack".to_string()),
            output: FunctionCallOutputPayload::from_text("new message".to_string()),
            internal_chat_message_metadata_passthrough: None,
        },
    ];

    assert!(
        polluting_items
            .iter()
            .all(response_item_may_include_external_context)
    );
}

#[test]
fn external_context_pollution_items_exclude_local_tool_calls() {
    let non_polluting_items = [
        ResponseItem::LocalShellCall {
            encrypted_content: None,
            id: None,
            call_id: Some("shell-1".to_string()),
            status: LocalShellStatus::Completed,
            action: LocalShellAction::Exec(LocalShellExecAction {
                command: vec!["cat".to_string(), "README.md".to_string()],
                timeout_ms: None,
                working_directory: None,
                env: None,
                user: None,
            }),
            internal_chat_message_metadata_passthrough: None,
        },
        ResponseItem::FunctionCall {
            status: None,
            encrypted_content: None,
            id: None,
            name: "shell".to_string(),
            namespace: None,
            arguments: "{}".to_string(),
            call_id: "call-1".to_string(),
            encrypted_function_args: None,
            internal_chat_message_metadata_passthrough: None,
        },
        ResponseItem::FunctionCallOutput {
            id: None,
            call_id: Some("call-1".to_string()),
            name: None,
            namespace: None,
            output: FunctionCallOutputPayload::from_text("ok".to_string()),
            internal_chat_message_metadata_passthrough: None,
        },
        ResponseItem::CustomToolCall {
            encrypted_content: None,
            id: None,
            status: None,
            call_id: "custom-1".to_string(),
            name: "apply_patch".to_string(),
            namespace: None,
            input: "*** Begin Patch\n*** End Patch\n".to_string(),
            internal_chat_message_metadata_passthrough: None,
        },
        ResponseItem::CustomToolCallOutput {
            id: None,
            call_id: "custom-1".to_string(),
            name: Some("apply_patch".to_string()),
            output: FunctionCallOutputPayload::from_text("ok".to_string()),
            internal_chat_message_metadata_passthrough: None,
        },
        assistant_output_text("plain assistant text"),
    ];

    assert!(
        !non_polluting_items
            .iter()
            .any(response_item_may_include_external_context)
    );
}

#[tokio::test]
async fn handle_non_tool_response_item_strips_citations_from_assistant_message() {
    let (session, _) = make_session_and_context().await;
    let item = assistant_output_text(
        "hello<oai-mem-citation><citation_entries>\nMEMORY.md:1-2|note=[x]\n</citation_entries>\n<rollout_ids>\n019cc2ea-1dff-7902-8d40-c8f6e5d83cc4\n</rollout_ids></oai-mem-citation> world",
    );

    let turn_item = handle_non_tool_response_item(&session, TurnItemContributorPolicy::Skip, &item)
        .await
        .expect("assistant message should parse");

    let TurnItem::AgentMessage(agent_message) = turn_item else {
        panic!("expected agent message");
    };
    let text = agent_message
        .content
        .iter()
        .map(|entry| match entry {
            codex_protocol::items::AgentMessageContent::Text { text } => text.as_str(),
        })
        .collect::<String>();
    assert_eq!(text, "hello world");
    let memory_citation = agent_message
        .memory_citation
        .expect("memory citation should be parsed");
    assert_eq!(memory_citation.entries.len(), 1);
    assert_eq!(memory_citation.entries[0].path, "MEMORY.md");
    assert_eq!(
        memory_citation.rollout_ids,
        vec!["019cc2ea-1dff-7902-8d40-c8f6e5d83cc4".to_string()]
    );
}

struct TestTurnItemContributor;

#[derive(Debug)]
struct TurnItemContributorRan;

impl TurnItemContributor for TestTurnItemContributor {
    fn contribute<'a>(
        &'a self,
        _thread_store: &'a ExtensionData,
        turn_store: &'a ExtensionData,
        item: &'a mut TurnItem,
    ) -> codex_extension_api::ExtensionFuture<'a, Result<(), String>> {
        Box::pin(async move {
            turn_store.insert(TurnItemContributorRan);
            if let TurnItem::AgentMessage(agent_message) = item {
                agent_message.memory_citation = Some(MemoryCitation {
                    entries: Vec::new(),
                    rollout_ids: Vec::new(),
                });
            }
            Ok(())
        })
    }
}

struct RewriteAgentMessageContributor;

impl TurnItemContributor for RewriteAgentMessageContributor {
    fn contribute<'a>(
        &'a self,
        _thread_store: &'a ExtensionData,
        _turn_store: &'a ExtensionData,
        item: &'a mut TurnItem,
    ) -> codex_extension_api::ExtensionFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if let TurnItem::AgentMessage(agent_message) = item {
                agent_message.content = vec![AgentMessageContent::Text {
                    text: "contributed assistant text".to_string(),
                }];
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn handle_non_tool_response_item_runs_turn_item_contributors_only_when_requested() {
    let (mut session, turn_context) = make_session_and_context().await;
    let mut builder = codex_extension_api::ExtensionRegistryBuilder::new();
    builder.turn_item_contributor(Arc::new(TestTurnItemContributor));
    session.services.extensions = Arc::new(builder.build());
    let turn_store = ExtensionData::new(turn_context.sub_id.clone());
    let item = assistant_output_text(
        "hello<oai-mem-citation>ignored by memory parser</oai-mem-citation> world",
    );

    let provisional_turn_item =
        handle_non_tool_response_item(&session, TurnItemContributorPolicy::Skip, &item)
            .await
            .expect("assistant message should parse");

    assert!(turn_store.get::<TurnItemContributorRan>().is_none());
    let TurnItem::AgentMessage(provisional_agent_message) = provisional_turn_item else {
        panic!("expected agent message");
    };
    assert_eq!(provisional_agent_message.memory_citation, None);

    let turn_item =
        handle_non_tool_response_item(&session, TurnItemContributorPolicy::Run(&turn_store), &item)
            .await
            .expect("assistant message should parse");

    assert!(turn_store.get::<TurnItemContributorRan>().is_some());
    let TurnItem::AgentMessage(agent_message) = turn_item else {
        panic!("expected agent message");
    };
    assert!(agent_message.memory_citation.is_some());
    let text = agent_message
        .content
        .iter()
        .map(|entry| match entry {
            codex_protocol::items::AgentMessageContent::Text { text } => text.as_str(),
        })
        .collect::<String>();
    assert_eq!(text, "hello world");
}

async fn output_context(session: Arc<Session>, turn_context: Arc<TurnContext>) -> HandleOutputCtx {
    let step_context = StepContext::for_test(Arc::clone(&turn_context));
    let (registry, hosted_specs) =
        tool_registry_for_test_step(&session, step_context.as_ref()).await;
    let router = Arc::new(ToolRouter::from_registry(
        step_context.turn.as_ref(),
        step_context.turn.model_info(),
        registry,
        hosted_specs,
        &Default::default(),
    ));
    let step_context = step_context.with_tool_router_for_test(router);
    let tracker = Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new()));
    let tool_runtime =
        ToolCallRuntime::new(Arc::clone(&session), Arc::clone(&step_context), tracker);
    HandleOutputCtx {
        sess: session,
        step_context,
        turn_store: Arc::new(ExtensionData::new(turn_context.sub_id.clone())),
        tool_runtime,
        tool_dispatch: ToolDispatch::Immediate,
        cancellation_token: CancellationToken::new(),
    }
}

#[tokio::test]
async fn handle_output_item_done_returns_contributed_last_agent_message() {
    let (mut session, turn_context) = make_session_and_context().await;
    let mut builder = codex_extension_api::ExtensionRegistryBuilder::new();
    builder.turn_item_contributor(Arc::new(RewriteAgentMessageContributor));
    session.services.extensions = Arc::new(builder.build());
    let mut ctx = output_context(Arc::new(session), Arc::new(turn_context)).await;
    let item = assistant_output_text("original assistant text");

    let output = handle_output_item_done(&mut ctx, item, /*previously_active_item*/ None)
        .await
        .expect("assistant message should complete");

    assert_eq!(
        output.last_agent_message.as_deref(),
        Some("contributed assistant text")
    );
}

// Merge-safety anchor: distinguish deferred origin capture from looking up the latest call by provider ID.
#[tokio::test]
async fn deferred_exec_keeps_recorded_source_when_provider_id_repeats() {
    let (session, turn) = make_session_and_context().await;
    let mut ctx = output_context(Arc::new(session), Arc::new(turn)).await;
    ctx.tool_dispatch = ToolDispatch::AfterPostRequestHook;
    let exec = |input: &str| {
        serde_json::from_value::<ResponseItem>(json!({
            "type": "custom_tool_call", "name": "exec", "call_id": "shared", "input": input,
        }))
        .expect("exec call")
    };
    let first = handle_output_item_done(&mut ctx, exec("text('first')"), None)
        .await
        .unwrap()
        .tool_future
        .unwrap();
    let middle = exec("text('middle')");
    let call = ctx
        .step_context
        .tool_router
        .build_tool_call(middle.clone())
        .unwrap()
        .unwrap();
    let source = record_direct_call(&ctx, &call, middle).await;
    let last = handle_output_item_done(&mut ctx, exec("text('last')"), None)
        .await
        .unwrap()
        .tool_future
        .unwrap();
    let history = ctx.sess.clone_history().await;
    let calls = history
        .raw_items()
        .filter(|item| matches!(item, ResponseItem::CustomToolCall { .. }))
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 3);
    assert!(calls[0].id().is_some());
    assert_ne!(calls[0].id(), calls[1].id());
    assert_ne!(calls[1].id(), calls[2].id());
    let invocation = ToolInvocation {
        session: Arc::clone(&ctx.sess),
        turn: Arc::clone(&ctx.step_context.turn),
        step_context: Arc::clone(&ctx.step_context),
        cancellation_token: CancellationToken::new(),
        tracker: Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new())),
        call_id: call.call_id,
        tool_name: call.tool_name,
        source,
        payload: ToolPayload::Custom {
            input: "rewritten".into(),
        },
        environments: Default::default(),
    };
    let origin = invocation.originating_call().await.unwrap();
    assert_eq!(origin.exec_call.as_deref(), Some(calls[1]));
    assert_eq!(origin.item_id.as_ref(), calls[1].id());
    assert_eq!(origin.window_id, ctx.sess.current_window_id().await);
    ctx.cancellation_token.cancel();
    for (future, original) in [(last, calls[2]), (first, calls[0])] {
        let output = future.await.unwrap();
        assert!(!output.human_answer);
        assert_eq!(
            output
                .envelope
                .metadata
                .unwrap()
                .exec_source_item_id
                .as_ref(),
            original.id()
        );
    }
}

#[tokio::test]
async fn mailbox_aborted_exec_keeps_its_source_without_independent_work() {
    let (session, turn) = make_session_and_context().await;
    let mut ctx = output_context(Arc::new(session), Arc::new(turn)).await;
    ctx.tool_dispatch = ToolDispatch::AbortForMailbox;
    let call = serde_json::from_value(json!({
        "type": "custom_tool_call", "name": "exec", "call_id": "buffered", "input": "text('unread')",
    }))
    .expect("exec call");
    let result = handle_output_item_done(&mut ctx, call, None)
        .await
        .expect("record buffered call");
    assert!(!result.needs_follow_up);
    let output = result.tool_future.expect("paired output").await.unwrap();
    assert!(!output.human_answer);
    assert!(matches!(
        output.envelope.item,
        ResponseItem::CustomToolCallOutput { call_id, output, .. }
            if call_id == "buffered" && output.text_content() == Some("aborted before dispatch")
    ));
    let history = ctx.sess.clone_history().await;
    let source = history.raw_items().find_map(|item| match item {
        ResponseItem::CustomToolCall { call_id, .. } if call_id == "buffered" => item.id(),
        _ => None,
    });
    assert!(source.is_some());
    assert_eq!(
        output
            .envelope
            .metadata
            .unwrap()
            .exec_source_item_id
            .as_ref(),
        source
    );
}

#[tokio::test]
async fn direct_user_input_marks_only_successful_answers() {
    let (session, turn, events) = make_session_and_context_with_auth_and_config_and_rx(
        CodexAuth::from_api_key("Test API Key"),
        Vec::new(),
        |config| {
            config.experimental_request_user_input_enabled = true;
            config
                .features
                .enable(Feature::DefaultModeRequestUserInput)
                .unwrap();
        },
    )
    .await;
    *session.active_turn.lock().await = crate::session::tests::active_turn_for_tests();
    let mut ctx = output_context(Arc::clone(&session), turn).await;
    let request = |id: &str, args: serde_json::Value| {
        serde_json::from_value(json!({
            "type": "function_call", "call_id": id, "name": "request_user_input", "arguments": args.to_string(),
        }))
        .expect("user input call")
    };
    let failed = handle_output_item_done(&mut ctx, request("invalid", json!({})), None)
        .await
        .unwrap()
        .tool_future
        .unwrap()
        .await
        .unwrap();
    assert!(!failed.human_answer);
    let args = json!({"questions": [{
        "header": "Choice", "question": "Pick one", "id": "choice",
        "options": [{"label":"A","description":"First"},{"label":"B","description":"Second"}]
    }]});
    for (call_id, key, values, submitted) in [
        ("answered", Some("choice"), vec!["my answer".into()], true),
        ("unanswered", Some("choice"), Vec::new(), true),
        ("empty", None, Vec::new(), false),
        ("unrelated", Some("unknown"), vec!["other".into()], false),
    ] {
        let pending = handle_output_item_done(&mut ctx, request(call_id, args.clone()), None)
            .await
            .unwrap()
            .tool_future
            .unwrap();
        let answer = async {
            loop {
                if let EventMsg::RequestUserInput(event) = events.recv().await.unwrap().msg {
                    session
                        .notify_user_input_response(
                            &event.turn_id,
                            RequestUserInputResponse {
                                answers: key
                                    .map(|id| {
                                        (id.into(), RequestUserInputAnswer { answers: values })
                                    })
                                    .into_iter()
                                    .collect(),
                            },
                        )
                        .await;
                    break;
                }
            }
        };
        let (output, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(pending, answer)
        })
        .await
        .expect("answer should complete");
        let output = output.unwrap();
        assert_eq!(output.human_answer, submitted, "{call_id}");
        assert!(
            matches!(output.envelope.item, ResponseItem::FunctionCallOutput { output, .. } if output.success == Some(true))
        );
    }
}

#[tokio::test]
async fn dynamic_request_user_input_success_is_not_a_human_answer() {
    let (session, turn, events) = make_session_and_context_with_auth_and_config_and_rx(
        CodexAuth::from_api_key("Test API Key"),
        vec![DynamicToolSpec::Function(DynamicToolFunctionSpec {
            name: "request_user_input".into(),
            description: "Machine response".into(),
            input_schema: json!({"type": "object"}),
            defer_loading: false,
        })],
        |config| config.experimental_request_user_input_enabled = false,
    )
    .await;
    *session.active_turn.lock().await = crate::session::tests::active_turn_for_tests();
    let mut ctx = output_context(Arc::clone(&session), turn).await;
    let call = serde_json::from_value(json!({
        "type": "function_call", "call_id": "dynamic", "name": "request_user_input", "arguments": "{}",
    }))
    .unwrap();
    let pending = handle_output_item_done(&mut ctx, call, None)
        .await
        .unwrap()
        .tool_future
        .unwrap();
    let respond = async {
        loop {
            if let EventMsg::ItemStarted(event) = events.recv().await.unwrap().msg
                && let TurnItem::DynamicToolCall(item) = event.item
            {
                session
                    .notify_dynamic_tool_response(
                        &item.id,
                        DynamicToolResponse {
                            content_items: Vec::new(),
                            success: true,
                        },
                    )
                    .await;
                break;
            }
        }
    };
    let (output, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(pending, respond)
    })
    .await
    .expect("dynamic response should complete");
    let output = output.unwrap();
    assert!(!output.human_answer);
    assert!(
        matches!(output.envelope.item, ResponseItem::FunctionCallOutput { output, .. } if output.success == Some(true))
    );
}

#[tokio::test]
async fn direct_results_keep_their_own_records_when_call_ids_repeat() {
    let (session, turn_context, _events) = make_session_and_context_with_auth_and_config_and_rx(
        CodexAuth::from_api_key("Test API Key"),
        Vec::new(),
        |config| {
            config
                .features
                .enable(Feature::ExecutedToolCallMetadata)
                .expect("enable metadata");
            config.update_plan_enabled = true;
        },
    )
    .await;
    let mut ctx = output_context(Arc::clone(&session), turn_context).await;
    let mut pending = Vec::new();
    for step in ["read", "write"] {
        let arguments = json!({"plan": [{"step": step, "status": "in_progress"}]});
        let call = serde_json::from_value(json!({
            "type": "function_call", "call_id": "reused", "name": "update_plan",
            "arguments": arguments.to_string(),
        }))
        .expect("direct input");
        let result = handle_output_item_done(&mut ctx, call, /*previously_active_item*/ None)
            .await
            .expect("direct call should be handled");
        assert!(result.needs_follow_up);
        pending.push((
            arguments,
            result.tool_future.expect("dispatched direct call"),
        ));
    }

    // Reapplying an enabled config keeps the same recording lifetime.
    let current_config = session.get_config().await;
    let config = current_config.as_ref().clone();
    assert_eq!(
        session.refresh_runtime_config(current_config, config).await,
        crate::ConfigRefreshOutcome::Published
    );
    // Await in reverse order: each result must already own its record before history attachment.
    let mut outputs = Vec::new();
    for (arguments, future) in pending.into_iter().rev() {
        let result = future.await.expect("plan result");
        assert!(!result.human_answer);
        let envelope = result.envelope;
        let item = &envelope.item;
        let ResponseItem::FunctionCallOutput {
            call_id: output_call_id,
            output,
            ..
        } = item
        else {
            panic!("expected plan output");
        };
        assert_eq!(output_call_id.as_deref(), Some("reused"));
        assert_eq!(output.text_content(), Some("Plan updated"));
        let metadata = item
            .executed_tool_call_metadata()
            .expect("recorded direct call");
        assert_eq!(metadata.tool_calls_complete, Some(true));
        assert_eq!(
            serde_json::to_value(&metadata.executed_tool_calls).expect("call metadata"),
            json!([{
                "name": "update_plan", "arguments": arguments,
            }])
        );
        outputs.push(envelope.item);
    }
    let original = outputs.clone();
    session
        .services
        .executed_tool_calls
        .attach_to_prompt(&mut outputs, &mut Default::default());
    assert_eq!(outputs, original);

    let mut pending = Vec::new();
    for call_id in ["disabled", "re-enabled"] {
        let call = serde_json::from_value(json!({
            "type": "function_call", "call_id": call_id, "name": "update_plan",
            "arguments": "{\"plan\": []}",
        }))
        .expect("direct input");
        pending.push(
            handle_output_item_done(&mut ctx, call, /*previously_active_item*/ None)
                .await
                .expect("direct call should be handled")
                .tool_future
                .expect("dispatched direct call"),
        );
    }
    let current_config = session.get_config().await;
    let mut config = current_config.as_ref().clone();
    config
        .features
        .disable(Feature::ExecutedToolCallMetadata)
        .expect("disable metadata");
    let _ = session
        .refresh_runtime_config(current_config, config.clone())
        .await;
    let result = pending
        .remove(0)
        .await
        .expect("plan result after capture disabled");
    assert!(result.envelope.item.executed_tool_call_metadata().is_none());
    session
        .services
        .executed_tool_calls
        .attach_to_prompt(&mut outputs, &mut Default::default());
    let mut expected = original;
    for item in &mut expected {
        item.clear_executed_tool_calls();
    }
    assert_eq!(outputs, expected);

    config
        .features
        .enable(Feature::ExecutedToolCallMetadata)
        .expect("re-enable metadata");
    let current_config = session.get_config().await;
    let _ = session.refresh_runtime_config(current_config, config).await;
    let result = pending
        .pop()
        .expect("call prepared before disable")
        .await
        .expect("plan result after capture re-enabled");
    assert!(result.envelope.item.executed_tool_call_metadata().is_none());
}

#[tokio::test]
async fn finalized_turn_item_defers_mailbox_for_contributed_visible_text() {
    let (mut session, turn_context) = make_session_and_context().await;
    let mut builder = codex_extension_api::ExtensionRegistryBuilder::new();
    builder.turn_item_contributor(Arc::new(RewriteAgentMessageContributor));
    session.services.extensions = Arc::new(builder.build());
    let turn_store = ExtensionData::new(turn_context.sub_id.clone());
    let mut item = assistant_output_text("<oai-mem-citation>hidden only</oai-mem-citation>");
    let ResponseItem::Message {
        internal_chat_message_metadata_passthrough,
        ..
    } = &mut item
    else {
        panic!("expected assistant message");
    };
    internal_chat_message_metadata_passthrough
        .get_or_insert_default()
        .content_token_count = Some(23);

    let finalized = finalize_non_tool_response_item(
        &session,
        TurnItemContributorPolicy::Run(&turn_store),
        &item,
    )
    .await
    .expect("assistant message should parse");

    assert_eq!(
        finalized.facts.last_agent_message.as_deref(),
        Some("contributed assistant text")
    );
    assert!(finalized.facts.defers_mailbox_delivery_to_next_turn);
    assert_eq!(finalized.content_token_count, Some(23));
}

#[test_case::test_case(MessagePhase::Commentary; "commentary")]
#[test_case::test_case(MessagePhase::PartialAnswer; "partial_answer")]
#[tokio::test]
async fn finalized_turn_item_keeps_mailbox_open_for_nonterminal_text(phase: MessagePhase) {
    let (mut session, turn_context) = make_session_and_context().await;
    let mut builder = codex_extension_api::ExtensionRegistryBuilder::new();
    builder.turn_item_contributor(Arc::new(RewriteAgentMessageContributor));
    session.services.extensions = Arc::new(builder.build());
    let turn_store = ExtensionData::new(turn_context.sub_id.clone());
    let item = assistant_output_text_with_phase("still working", Some(phase));

    let finalized = finalize_non_tool_response_item(
        &session,
        TurnItemContributorPolicy::Run(&turn_store),
        &item,
    )
    .await
    .expect("assistant message should parse");

    assert_eq!(
        finalized.facts.last_agent_message.as_deref(),
        Some("contributed assistant text")
    );
    assert!(!finalized.facts.defers_mailbox_delivery_to_next_turn);
}

#[test]
fn last_assistant_message_from_item_strips_citations_but_preserves_plan_markup() {
    let item = assistant_output_text(
        "before<oai-mem-citation>doc1</oai-mem-citation>\n<proposed_plan>\n- x\n</proposed_plan>\nafter",
    );

    let message = last_assistant_message_from_item(&item)
        .expect("assistant text should remain after stripping");

    assert_eq!(
        message,
        "before\n<proposed_plan>\n- x\n</proposed_plan>\nafter"
    );
}

#[test]
fn last_assistant_message_from_item_returns_none_for_citation_only_message() {
    let item = assistant_output_text("<oai-mem-citation>doc1</oai-mem-citation>");

    assert_eq!(last_assistant_message_from_item(&item), None);
}

#[test_case::test_case(Some(MessagePhase::FinalAnswer), "", true; "explicit_empty_final")]
#[test_case::test_case(None, "final answer", true; "untagged_visible_answer")]
#[test_case::test_case(None, "<proposed_plan>\n- x\n</proposed_plan>", true; "untagged_plan_markup_is_visible")]
#[test_case::test_case(None, "", false; "untagged_empty_message")]
fn completed_item_defers_mailbox_delivery_for_final_answers(
    phase: Option<MessagePhase>,
    text: &str,
    expected: bool,
) {
    let item = assistant_output_text_with_phase(text, phase);

    assert_eq!(
        completed_item_defers_mailbox_delivery_to_next_turn(&item),
        expected
    );
}

#[test_case::test_case(MessagePhase::Commentary; "commentary")]
#[test_case::test_case(MessagePhase::PartialAnswer; "partial_answer")]
fn completed_item_keeps_mailbox_delivery_open_for_nonterminal_messages(phase: MessagePhase) {
    let item = assistant_output_text_with_phase("still working", Some(phase));

    assert!(!completed_item_defers_mailbox_delivery_to_next_turn(&item));
}
