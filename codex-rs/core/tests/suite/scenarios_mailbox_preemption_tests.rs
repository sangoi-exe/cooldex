//! Mailbox scheduling preserves deferred responses and drains graceful interrupts.
//! Queued mail reaches the next request without losing completed response items.

use codex_core::TurnInputRequest;
use codex_core::TurnInputSubmission;
use codex_features::Feature;
use codex_protocol::AgentPath;
use codex_protocol::config_types::AutoCompactTokenLimitScope;
use codex_protocol::items::TurnItem;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::InterAgentCommunication;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::ThreadSettingsOverrides;
use core_test_support::context_snapshot;
use core_test_support::context_snapshot::ContextSnapshotOptions;
use core_test_support::context_snapshot::SnapshotEntry;
use core_test_support::responses;
use core_test_support::streaming_sse::StreamingSseChunk;
use core_test_support::streaming_sse::start_streaming_sse_server;
use core_test_support::test_codex::TestCodex;
use core_test_support::test_codex::TestCodexBuilder;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use core_test_support::wait_for_successful_turn;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use test_case::test_case;
use tokio::sync::oneshot;

// Merge-safety anchor: an admitted Lite final survives mail-only exits and provisional joined steers until genuine work supersedes it.
#[path = "scenarios_mailbox_retained_final_tests.rs"]
mod retained_final;

#[derive(Clone, Copy)]
enum Boundary {
    Reasoning,
    Commentary,
    PartialAnswer,
}

#[tracing_test::traced_test]
#[test_case(Boundary::Reasoning, false; "reasoning_default")]
#[test_case(Boundary::Commentary, false; "commentary_default")]
#[test_case(Boundary::PartialAnswer, false; "partial_answer_default")]
#[test_case(Boundary::Reasoning, true; "reasoning_deferred")]
#[test_case(Boundary::Commentary, true; "commentary_deferred")]
#[test_case(Boundary::PartialAnswer, true; "partial_answer_deferred")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mailbox_preemption_preserves_response_when_deferred(
    boundary: Boundary,
    defer_mailbox_preemption: bool,
) -> anyhow::Result<()> {
    let (release, gate) = oneshot::channel();
    let (added, done, boundary_name) = match boundary {
        Boundary::Reasoning => (
            responses::ev_reasoning_item_added("boundary", &["Preparing the next action"]),
            responses::ev_reasoning_item("boundary", &["Preparing the next action"], &[]),
            "reasoning",
        ),
        Boundary::Commentary | Boundary::PartialAnswer => {
            let phase = match boundary {
                Boundary::Commentary => "commentary",
                Boundary::PartialAnswer => "partial_answer",
                Boundary::Reasoning => unreachable!(),
            };
            let mut done = responses::ev_assistant_message("boundary", "I will update the plan.");
            done["item"]["phase"] = json!(phase);
            let mut added = responses::ev_message_item_added("boundary", "");
            added["item"]["phase"] = json!(phase);
            (added, done, phase)
        }
    };
    let (streaming, _completions) = start_streaming_sse_server(vec![
        vec![
            StreamingSseChunk {
                gate: None,
                body: responses::sse(vec![responses::ev_response_created("first"), added]),
            },
            StreamingSseChunk {
                gate: Some(gate),
                body: responses::sse(vec![
                    done,
                    responses::ev_function_call(
                        "planned-action",
                        "update_plan",
                        r#"{"plan":[{"step":"Reply to the user","status":"in_progress"}]}"#,
                    ),
                    responses::ev_completed("first"),
                ]),
            },
        ],
        vec![StreamingSseChunk {
            gate: None,
            body: responses::sse(vec![
                responses::ev_response_created("follow-up"),
                responses::ev_assistant_message("answer", "The worker update is now included."),
                responses::ev_completed("follow-up"),
            ]),
        }],
    ])
    .await;
    let config_server = responses::start_mock_server().await;
    let base_url = format!("{}/v1", streaming.uri());
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_config(move |config| {
            config.model_provider.base_url = Some(base_url);
            config.update_plan_enabled = true;
            config
                .features
                .set_enabled(Feature::DeferMailboxPreemption, defer_mailbox_preemption)
                .expect("set mailbox policy");
            // The gated server captures uncompressed request bodies for assertions.
            config
                .features
                .disable(Feature::EnableRequestCompression)
                .expect("disable request compression");
        })
        .build_with_auto_env(&config_server)
        .await?;
    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![super::text(
            "Plan the next action while the worker finishes.",
        )]))
        .await?;
    wait_for_event(
        &test.codex,
        |event| matches!(event, EventMsg::ItemStarted(item) if item.item.id() == "boundary"),
    )
    .await;
    for message in ["Worker found the result.", "Worker checked the result."] {
        test.codex
            .submit(Op::InterAgentCommunication {
                communication: InterAgentCommunication::new(
                    AgentPath::root().join("worker").expect("worker path"),
                    AgentPath::root(),
                    Vec::new(),
                    message.to_string(),
                    /*trigger_turn*/ false,
                ),
                start_options: Default::default(),
            })
            .await?;
    }
    // The barrier confirms that both messages were queued before finishing the item.
    test.codex
        .submit(Op::RealtimeConversationListVoices)
        .await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::RealtimeConversationListVoicesResponse(_))
    })
    .await;
    release.send(()).expect("release response");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    let logs = String::from_utf8(
        tracing_test::internal::global_buf()
            .lock()
            .expect("test log buffer is not poisoned")
            .clone(),
    )?;
    let thread_id = test.session_configured.thread_id.to_string();
    assert_eq!(
        logs.lines()
            .filter(|line| line.contains("codex.mailbox_preemption") && line.contains(&thread_id))
            .count(),
        usize::from(!defer_mailbox_preemption),
    );
    let requests = streaming
        .requests()
        .await
        .iter()
        .map(|body| serde_json::from_slice::<Value>(body))
        .collect::<serde_json::Result<Vec<_>>>()?;
    assert_eq!(requests.len(), 2);
    let input = requests[1]["input"].as_array().expect("follow-up input");
    let output = input
        .iter()
        .find(|item| item["type"] == "function_call_output" && item["call_id"] == "planned-action");
    assert_eq!(
        output.map(|item| &item["output"]),
        defer_mailbox_preemption.then_some(&json!("Plan updated")),
    );
    let messages = input
        .iter()
        .filter(|item| item["type"] == "agent_message")
        .map(|item| item["content"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        messages,
        vec![
            json!([{"type": "input_text", "text": "Worker found the result."}]),
            json!([{"type": "input_text", "text": "Worker checked the result."}]),
        ],
    );
    let entries = requests.iter().map(SnapshotEntry::body).collect::<Vec<_>>();
    insta::assert_snapshot!(
        format!("mailbox_preemption_{boundary_name}_deferred_{defer_mailbox_preemption}"),
        context_snapshot::format_context_snapshot(
            "Worker messages arrive during a response. Deferred mailbox preemption lets the planned tool execute before the next request receives both messages.",
            &entries,
            &ContextSnapshotOptions::default().rewrite_known_segments(),
        )
    );
    streaming.shutdown().await;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MailboxDrain {
    CompleteWithoutAcknowledgement,
    CompleteBeforeInterrupt,
    BufferedItems,
    UserSteering,
}

fn buffered_plan_call() -> Value {
    let mut call = responses::ev_function_call(
        "buffered-tool",
        "update_plan",
        r#"{"plan":[{"step":"Must not run before reading mail","status":"in_progress"}]}"#,
    );
    call["item"]["id"] = json!("buffered-tool-item");
    call
}

#[test_case(MailboxDrain::CompleteWithoutAcknowledgement; "without_acknowledgement")]
#[test_case(MailboxDrain::CompleteBeforeInterrupt; "completion_already_buffered")]
#[test_case(MailboxDrain::BufferedItems; "buffered_items")]
#[test_case(MailboxDrain::UserSteering; "user_steering_during_drain")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mailbox_preemption_drains_websocket(scenario: MailboxDrain) -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));

    let boundary = responses::ev_reasoning_item("boundary", &["Preparing the next action"], &[]);
    let mut exchanges = mailbox_initial_responses(&boundary);
    let mut completed = responses::ev_completed_with_tokens("first", /*total_tokens*/ 42);
    let trailing = match scenario {
        // The bridge can finish its single item without acknowledging the interrupt.
        MailboxDrain::CompleteWithoutAcknowledgement | MailboxDrain::CompleteBeforeInterrupt => {
            vec![completed]
        }
        MailboxDrain::BufferedItems | MailboxDrain::UserSteering => {
            let call = buffered_plan_call();
            completed["type"] = json!("response.incomplete");
            completed["response"]["status"] = json!("incomplete");
            completed["response"]["incomplete_details"] = json!({"reason": "interrupted"});
            let mut events =
                vec![json!({"type": "response.interrupt.accepted", "response_id": "first"})];
            if scenario == MailboxDrain::UserSteering {
                let mut added = call.clone();
                added["type"] = json!("response.output_item.added");
                events.push(added);
            }
            // Only the reasoning completion omits its ID; the overlapping tool keeps its own.
            let mut buffered =
                responses::ev_reasoning_item("buffered", &["Already completed"], &[]);
            buffered["item"]
                .as_object_mut()
                .expect("reasoning item")
                .remove("id");
            events.extend(vec![
                responses::ev_reasoning_item_added("buffered", &[]),
                buffered,
                call,
                responses::ev_reasoning_item_added("discarded", &[]),
                responses::ev_reasoning_summary_text_delta("Unfinished reasoning"),
                responses::ev_reasoning_text_delta("Unfinished reasoning text"),
                json!({"type": "response.output_item.interrupted", "item_id": "discarded", "output_index": 3}),
                completed,
            ]);
            events
        }
    };
    if scenario == MailboxDrain::CompleteBeforeInterrupt {
        exchanges[1].extend(trailing);
    } else {
        exchanges.push(trailing);
    }
    let follow_up_events = vec![
        responses::ev_response_created("follow-up"),
        responses::ev_assistant_message("answer", "The worker updates are included."),
        responses::ev_completed("follow-up"),
    ];
    let connections = if scenario == MailboxDrain::UserSteering {
        vec![exchanges, vec![follow_up_events]]
    } else {
        exchanges.push(follow_up_events);
        vec![exchanges]
    };
    let server = responses::start_websocket_server(connections).await;
    let release = server.gate_response_event(&boundary);
    let release_drain = if scenario == MailboxDrain::UserSteering {
        Some(server.gate_response_event(&buffered_plan_call()))
    } else {
        None
    };
    let test = start_mailbox_preemption(&server, release).await?;
    // Merge-safety anchor: the steering barrier consumes the buffered completion before the final wait.
    let mut drain = DrainEvents::default();
    if let Some(release_drain) = release_drain {
        server
            .wait_for_request(/*connection_index*/ 0, /*request_index*/ 2)
            .await;
        // This completed reasoning follows the call announcement, proving the call was admitted before steering.
        wait_for_event(&test.codex, |event| {
            drain.observe(event);
            matches!(event, EventMsg::ItemCompleted(item) if item.item.id() == "buffered")
        })
        .await;
        let steering = "Use both worker updates.";
        let submission = test
            .codex
            .start_or_steer_turn(TurnInputRequest::user_input(vec![super::text(steering)]))
            .await?;
        assert!(matches!(submission, TurnInputSubmission::Steered { .. }));
        // Steering must remain queued while the interrupted response is still draining.
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_secs(1),
                wait_for_event(&test.codex, |event| {
                    drain.observe(event);
                    matches!(event, EventMsg::UserMessage(_))
                }),
            )
            .await
            .is_err(),
            "steering must not abandon the mailbox drain"
        );
        release_drain.send(()).expect("release mailbox drain");
    }
    drain.finish(test).await?;
    if matches!(
        scenario,
        MailboxDrain::BufferedItems | MailboxDrain::UserSteering
    ) {
        let buffered = drain
            .completed
            .iter()
            .filter(|id| *id == "buffered")
            .count();
        assert_eq!(buffered, 1);
    }

    let connections = server.connections();
    let requests = &connections[0];
    assert_eq!(requests[0].body_json()["generate"], false);
    if scenario != MailboxDrain::CompleteBeforeInterrupt {
        assert_eq!(
            requests.len(),
            if scenario == MailboxDrain::UserSteering {
                3
            } else {
                4
            }
        );
        assert_eq!(
            requests[2].body_json(),
            json!({
                "type": "response.interrupt", "response_id": "first", "mode": "discard_partial_items",
            })
        );
    }
    let follow_up = connections
        .last()
        .expect("follow-up connection")
        .last()
        .expect("follow-up request")
        .body_json();
    assert_eq!(follow_up["type"], "response.create");
    if scenario == MailboxDrain::UserSteering {
        assert_eq!(connections.len(), 2);
        assert_eq!(follow_up["previous_response_id"], Value::Null);
        let input = follow_up["input"].as_array().expect("full follow-up input");
        assert!(
            input
                .iter()
                .any(|item| item["type"] == "function_call" && item["call_id"] == "buffered-tool")
        );
        assert!(
            input
                .iter()
                .any(|item| item["type"] == "function_call_output"
                    && item["call_id"] == "buffered-tool"
                    && item["output"] == "aborted before dispatch")
        );
        assert_eq!(
            input
                .iter()
                .filter(|item| item["type"] == "agent_message")
                .count(),
            2
        );
        assert!(follow_up.to_string().contains("Use both worker updates."));
        assert!(!follow_up.to_string().contains("Unfinished reasoning"));
        server.shutdown().await;
        return Ok(());
    }
    assert_eq!(follow_up["previous_response_id"], "first");
    let mut expected = expected_mailbox_input();
    if scenario == MailboxDrain::BufferedItems {
        // The completed call remains in server history, paired with an aborted output.
        expected.insert(
            0,
            json!({
                "type": "function_call_output", "call_id": "buffered-tool",
                "output": "aborted before dispatch",
            }),
        );
    }
    let input = responses::strip_response_item_ids_from_json(responses::strip_metadata_from_json(
        follow_up["input"].clone(),
    ));
    assert_eq!(input, json!(expected));
    server.shutdown().await;
    Ok(())
}

#[test_case("The answer is ready.", false; "visible_final")]
#[test_case("", false; "empty_final")]
#[test_case("The answer is ready.", true; "steer_after_final")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mailbox_preemption_retains_final(final_text: &str, steer: bool) -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));

    let boundary = responses::ev_reasoning_item("boundary", &["Preparing the answer"], &[]);
    let mut exchanges = mailbox_initial_responses(&boundary);
    let mut final_answer = responses::ev_assistant_message("retained-final", final_text);
    final_answer["item"]["phase"] = json!("final_answer");
    let completed = responses::ev_completed_with_tokens("first", /*total_tokens*/ 42);
    let mut drain = vec![
        json!({"type": "response.interrupt.accepted", "response_id": "first"}),
        final_answer,
    ];
    if steer {
        // Merge-safety anchor: steer only after the fork has admitted and recorded the final.
        // Its own ItemCompleted event precedes the change to the mailbox delivery phase.
        drain.push(responses::ev_reasoning_item("after-final", &["Done"], &[]));
    }
    drain.push(completed.clone());
    exchanges.push(drain);
    let follow_up = vec![
        responses::ev_response_created("next"),
        responses::ev_assistant_message("next-final", "Both updates received."),
        responses::ev_completed("next"),
    ];
    let connections = if steer {
        // A human cutoff invalidates the interrupted WebSocket continuation.
        vec![exchanges, vec![follow_up]]
    } else {
        exchanges.push(vec![
            responses::ev_response_created("next-boundary"),
            responses::ev_reasoning_item("next-reasoning", &["Reading the request"], &[]),
            responses::ev_completed("next-boundary"),
        ]);
        exchanges.push(follow_up);
        vec![exchanges]
    };
    let server = responses::start_websocket_server(connections).await;
    let release = server.gate_response_event(&boundary);
    let release_completion = steer.then(|| server.gate_response_event(&completed));
    let test = start_mailbox_preemption(&server, release).await?;
    let next_prompt = "Use both worker updates.";
    let mut answers = Vec::new();
    let mut observe = |event: &EventMsg| {
        assert!(
            !matches!(event, EventMsg::Error(_) | EventMsg::StreamError(_)),
            "{event:?}"
        );
        if let EventMsg::ItemCompleted(item) = event
            && let TurnItem::AgentMessage(message) = &item.item
        {
            answers.push(message.id.clone());
        }
    };
    if let Some(release_completion) = release_completion {
        wait_for_event(&test.codex, |event| {
            observe(event);
            matches!(event, EventMsg::ItemCompleted(item) if item.item.id() == "after-final")
        })
        .await;
        let submission = test
            .codex
            .start_or_steer_turn(TurnInputRequest::user_input(vec![super::text(next_prompt)]))
            .await?;
        assert!(matches!(submission, TurnInputSubmission::Steered { .. }));
        release_completion.send(()).expect("release completion");
    }
    let mut saw_usage = false;
    wait_for_event(&test.codex, |event| {
        observe(event);
        if let EventMsg::TokenCount(count) = event
            && count
                .info
                .as_ref()
                .is_some_and(|info| info.last_token_usage.total_tokens == 42)
        {
            saw_usage = true;
        }
        matches!(event, EventMsg::TurnComplete(done) if done.error.is_none())
    })
    .await;
    assert!(saw_usage, "the retained completion must report usage");
    if steer {
        assert_eq!(answers, ["retained-final", "next-final"]);
    } else {
        assert_eq!(
            server.single_connection().len(),
            3,
            "only warmup, generation and interrupt"
        );
        assert_eq!(answers, ["retained-final"]);
        let submission = test
            .codex
            .start_or_steer_turn(TurnInputRequest::user_input(vec![super::text(next_prompt)]))
            .await?;
        assert!(matches!(submission, TurnInputSubmission::Started { .. }));
        wait_for_successful_turn(&test.codex).await;
    }

    let connections = server.connections();
    let first = &connections[0];
    assert_eq!(first[0].body_json()["generate"], false);
    assert_eq!(
        first[2].body_json(),
        json!({"type": "response.interrupt", "response_id": "first", "mode": "discard_partial_items"}),
    );
    let requests = connections.last().expect("mail delivery connection");
    let prompt = if steer {
        assert_eq!(connections.len(), 2);
        assert_eq!(first.len(), 3);
        assert_eq!(requests.len(), 1);
        let request = requests[0].body_json();
        assert_eq!(request["previous_response_id"], Value::Null);
        request
    } else {
        assert_eq!(connections.len(), 1);
        assert_eq!(requests.len(), 5);
        let request = requests[3].body_json();
        assert!(
            request["input"]
                .as_array()
                .expect("fresh prompt")
                .iter()
                .all(|item| item["type"] != "agent_message")
        );
        request
    };
    assert!(
        prompt["input"]
            .as_array()
            .expect("user input")
            .iter()
            .any(|item| {
                item["role"] == "user"
                    && item["content"] == json!([{"type": "input_text", "text": next_prompt}])
            })
    );
    assert_worker_updates(requests.last().expect("mail delivery"));
    test.codex.shutdown_and_wait().await?;
    server.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mailbox_preemption_delivers_mail_on_first_request_after_compaction() -> anyhow::Result<()>
{
    core_test_support::skip_if_no_network!(Ok(()));

    let boundary = responses::ev_reasoning_item("boundary", &["Preparing the answer"], &[]);
    let mut exchanges = mailbox_initial_responses(&boundary);
    // Only the two worker updates require continuation. Force a rollover during that drain.
    exchanges.push(vec![
        json!({"type": "response.interrupt.accepted", "response_id": "first"}),
        responses::ev_completed_with_tokens("first", /*total_tokens*/ 330_000),
    ]);
    exchanges.push(vec![
        json!({
            "type": "response.output_item.done",
            "item": {"type": "compaction", "encrypted_content": "COMPACT_SUMMARY"}
        }),
        responses::ev_completed("compact"),
    ]);
    exchanges.push(vec![
        responses::ev_response_created("continuation"),
        responses::ev_assistant_message("answer", "Both updates received."),
        responses::ev_completed("continuation"),
    ]);
    let handoff = vec![
        responses::ev_assistant_message("handoff", "Continue with the worker updates."),
        responses::ev_completed("handoff"),
    ];
    let server = responses::start_websocket_server(vec![exchanges, vec![handoff]]).await;
    let release = server.gate_response_event(&boundary);
    let test = start_mailbox_preemption(&server, release).await?;
    wait_for_successful_turn(&test.codex).await;

    let connections = server.connections();
    let requests = &connections[0];
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[2].body_json()["type"], "response.interrupt");
    assert!(
        requests[3].body_json()["input"]
            .as_array()
            .expect("compact input")
            .iter()
            .any(|item| item["type"] == "compaction_trigger")
    );
    assert_worker_updates(&requests[4]);
    test.codex.shutdown_and_wait().await?;
    server.shutdown().await;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LiteExit {
    Disconnect,
    ContentFilter,
    ContentFilterBudget,
    BufferedTool,
    Interrupted,
    ModelContinuation,
}

impl LiteExit {
    fn content_filter(self) -> bool {
        matches!(self, Self::ContentFilter | Self::ContentFilterBudget)
    }
}

fn lite_drain_events(exit: LiteExit) -> Vec<Value> {
    let mut terminal = responses::ev_completed_with_tokens("first", /*total_tokens*/ 30_000);
    let mut drain = vec![json!({"type": "response.interrupt.accepted", "response_id": "first"})];
    match exit {
        LiteExit::Disconnect => {}
        LiteExit::ContentFilter | LiteExit::ContentFilterBudget => drain.push(json!({
            "type": "response.incomplete",
            "response": {"id": "first", "incomplete_details": {"reason": "content_filter"}},
        })),
        LiteExit::BufferedTool => drain.extend([buffered_plan_call(), terminal]),
        LiteExit::Interrupted => {
            terminal["type"] = json!("response.incomplete");
            terminal["response"]["status"] = json!("incomplete");
            terminal["response"]["incomplete_details"] = json!({"reason": "interrupted"});
            drain.push(terminal);
        }
        LiteExit::ModelContinuation => {
            terminal["response"]["end_turn"] = json!(false);
            drain.push(terminal);
        }
    }
    drain
}

// Merge-safety anchor: the Lite interrupt and its cancelled calls do not independently authorize sampling ahead of mail after rollover.
#[test_case(LiteExit::Disconnect; "plain_close")]
#[test_case(LiteExit::ContentFilter; "authorized_retry")]
#[test_case(LiteExit::ContentFilterBudget; "authorized_retry_without_note_or_summary")]
#[test_case(LiteExit::BufferedTool; "buffered_tool")]
#[test_case(LiteExit::Interrupted; "interrupted_completion")]
#[test_case(LiteExit::ModelContinuation; "independent_model_continuation")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lite_mailbox_exit_preserves_rollover_delivery(exit: LiteExit) -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let reconnect = exit == LiteExit::Disconnect || exit.content_filter();
    let budget = exit == LiteExit::ContentFilterBudget;
    // Without a terminal usage report, the charged commentary must cross the limit on its own.
    let commentary = "Checking the worker result. ".repeat(if reconnect { 3_000 } else { 1 });
    let mut boundary = responses::ev_assistant_message("boundary", &commentary);
    boundary["item"]["phase"] = json!("commentary");
    let mut first = mailbox_initial_responses(&boundary);
    first.push(lite_drain_events(exit));
    let mut handoff = Vec::new();
    let mut after_drain = Vec::new();
    if !budget {
        handoff.push(responses::ev_assistant_message(
            "note",
            "Continue with the worker updates.",
        ));
        after_drain.push(vec![
            json!({
                "type": "response.output_item.done",
                "item": {"type": "compaction", "encrypted_content": "COMPACT_SUMMARY"}
            }),
            responses::ev_completed("compact"),
        ]);
    }
    handoff.push(responses::ev_completed("handoff"));
    let handoff = vec![handoff];
    if exit == LiteExit::ModelContinuation {
        after_drain.push(vec![
            responses::ev_response_created("independent"),
            responses::ev_reasoning_item("checking", &["Checking progress"], &[]),
            responses::ev_completed("independent"),
        ]);
    }
    after_drain.push(vec![
        responses::ev_response_created("delivery"),
        responses::ev_assistant_message("answer", "Both updates received."),
        responses::ev_completed("delivery"),
    ]);
    let connections = if reconnect {
        vec![first, handoff, after_drain]
    } else {
        first.extend(after_drain);
        vec![first, handoff]
    };
    let server = responses::start_websocket_server(connections).await;
    let release = server.gate_response_event(&boundary);
    let config_server = responses::start_mock_server().await;
    let test = lite_mailbox_test(&server)
        .with_config(move |config| {
            config.model_auto_compact_token_limit = Some(20_000);
            config.model_auto_compact_token_limit_scope = AutoCompactTokenLimitScope::Total;
            config.model_post_turn_compact_threshold_percent = 0;
            config.token_budget = None;
            config
                .features
                .set_enabled(Feature::TokenBudget, budget)
                .unwrap();
            for feature in [Feature::AsyncCompaction, Feature::WakeOnAgentMessages] {
                config.features.disable(feature).unwrap();
            }
        })
        .build_with_auto_env(&config_server)
        .await?;
    queue_worker_updates(&test, &WORKER_UPDATES[..1]).await?;
    start_held_opener(&test).await?;
    queue_worker_updates(&test, &WORKER_UPDATES[1..]).await?;
    release.send(()).expect("release commentary");
    wait_for_event(&test.codex, |event| {
        match event {
            EventMsg::Error(_) | EventMsg::TurnAborted(_) | EventMsg::PlanUpdate(_) => {
                panic!("{event:?}")
            }
            EventMsg::StreamError(error) => {
                assert!(exit.content_filter());
                assert!(
                    error
                        .additional_details
                        .as_deref()
                        .is_some_and(|details| details.contains("content_filter"))
                );
            }
            EventMsg::TurnComplete(done) => {
                assert!(done.error.is_none());
                assert_eq!(
                    done.last_agent_message.as_deref(),
                    Some("Both updates received.")
                );
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
    test.codex.shutdown_and_wait().await?;
    let connections = server.connections();
    server.shutdown().await;
    assert_lite_rollover_requests(&connections, exit, &commentary)
}

fn assert_lite_rollover_requests(
    connections: &[Vec<responses::WebSocketRequest>],
    exit: LiteExit,
    commentary: &str,
) -> anyhow::Result<()> {
    let reconnect = exit == LiteExit::Disconnect || exit.content_filter();
    assert_eq!(connections.len(), 2 + usize::from(reconnect));
    let [warmup, opener, interrupt, same_socket @ ..] = connections[0].as_slice() else {
        panic!("expected a warmup, opener and interrupt")
    };
    assert_eq!(warmup.body_json()["generate"], false);
    assert!(
        opener.body_json()["input"]
            .to_string()
            .contains("Plan the next action")
    );
    assert_eq!(
        interrupt.body_json(),
        json!({
            "type": "response.interrupt", "response_id": "first", "mode": "discard_partial_items"
        })
    );
    let [handoff] = connections[1].as_slice() else {
        panic!("expected one handoff on its own connection")
    };
    let synthesis = handoff.body_json();
    assert!(synthesis["input"].to_string().contains(commentary));
    if exit == LiteExit::BufferedTool {
        let pair = synthesis["input"]
            .as_array()
            .expect("handoff input")
            .iter()
            .filter(|item| item["call_id"] == "buffered-tool")
            .collect::<Vec<_>>();
        assert_eq!(pair.len(), 2);
        assert_eq!(pair[0]["type"], "function_call");
        assert_eq!(pair[1]["type"], "function_call_output");
        assert_eq!(pair[1]["output"], "aborted before dispatch");
    }
    let after_drain = if reconnect {
        assert!(same_socket.is_empty());
        connections[2].as_slice()
    } else {
        same_socket
    };
    let (summaries, ordinary) =
        after_drain.split_at(usize::from(exit != LiteExit::ContentFilterBudget));
    if let [compact] = summaries {
        assert!(
            compact.body_json()["input"]
                .as_array()
                .expect("compact input")
                .iter()
                .any(|item| item["type"] == "compaction_trigger")
        );
    }
    assert_eq!(
        ordinary.len(),
        1 + usize::from(exit == LiteExit::ModelContinuation)
    );
    let (delivery, independent) = ordinary.split_last().expect("ordinary delivery");
    for (request, kind) in [(opener, "turn"), (handoff, "pre_compact_handoff")]
        .into_iter()
        .chain(summaries.iter().map(|request| (request, "compaction")))
        .chain(ordinary.iter().map(|request| (request, "turn")))
    {
        let metadata: Value = serde_json::from_str(
            request.body_json()["client_metadata"]["x-codex-turn-metadata"]
                .as_str()
                .expect("request metadata"),
        )?;
        assert_eq!(metadata["request_kind"], kind);
    }
    for earlier in [warmup, opener, handoff]
        .into_iter()
        .chain(summaries)
        .chain(independent)
    {
        let input = earlier.body_json()["input"].to_string();
        assert!(!input.contains("<content_filter_guidance>"));
        for message in WORKER_UPDATES {
            assert!(!input.contains(message));
        }
    }
    assert_worker_updates(delivery);
    assert_rollover_guidance(delivery, exit);
    Ok(())
}

// Merge-safety anchor: the actual developer guidance belongs to ordinary recovery, not the summary or its synthetic note.
fn assert_rollover_guidance(delivery: &responses::WebSocketRequest, exit: LiteExit) {
    let body = delivery.body_json();
    let input = body["input"].as_array().expect("delivery input");
    assert_eq!(
        body["input"]
            .to_string()
            .matches("<content_filter_guidance>")
            .count(),
        usize::from(exit.content_filter())
    );
    if exit.content_filter() {
        assert!(input.iter().any(|item| {
            item["role"] == "developer"
                && item["content"][0]["type"] == "input_text"
                && item["content"][0]["text"].as_str().is_some_and(|text| {
                    text.strip_prefix("<content_filter_guidance>")
                        .and_then(|body| body.strip_suffix("</content_filter_guidance>"))
                        .is_some_and(|body| !body.trim().is_empty())
                })
        }));
    }
    if exit == LiteExit::ContentFilterBudget {
        assert!(input.iter().any(|item| {
            item["role"] == "developer"
                && item["content"][0]["text"]
                    .as_str()
                    .is_some_and(|text| text.starts_with("<post_compact_recovery>"))
        }));
        assert!(!input.iter().any(|item| {
            item["type"] == "compaction"
                || item["content"][0]["text"]
                    .as_str()
                    .is_some_and(|text| text.starts_with(responses::CONTINUATION_NOTE_PREFIX))
        }));
    }
}

fn assert_worker_updates(request: &responses::WebSocketRequest) {
    let input = responses::strip_response_item_ids_from_json(responses::strip_metadata_from_json(
        request.body_json()["input"].clone(),
    ));
    let mail = input
        .as_array()
        .expect("delivery input")
        .iter()
        .filter(|item| item["type"] == "agent_message")
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(mail, expected_mailbox_input());
}

#[test_case(2; "disconnect_before_interrupt")]
#[test_case(3; "disconnect_after_interrupt")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mailbox_preemption_recovers_from_disconnect(
    requests_before_disconnect: usize,
) -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));

    let boundary = responses::ev_reasoning_item("boundary", &["Preparing the next action"], &[]);
    let mut first_connection = mailbox_initial_responses(&boundary);
    // Close after the boundary, or after receiving the interrupt, without completing.
    first_connection.resize(requests_before_disconnect, Vec::new());
    let server = responses::start_websocket_server(vec![
        first_connection,
        vec![vec![
            responses::ev_response_created("follow-up"),
            responses::ev_assistant_message("answer", "The worker updates are included."),
            responses::ev_completed("follow-up"),
        ]],
    ])
    .await;
    let release = server.gate_response_event(&boundary);
    let test = start_mailbox_preemption(&server, release).await?;
    DrainEvents::default().finish(test).await?;

    // The first request after reconnect must include mail, rather than retry without it.
    let connections = server.connections();
    assert_eq!(connections.len(), 2);
    assert_eq!(connections[0].len(), requests_before_disconnect);
    assert_eq!(connections[1].len(), 1);
    let follow_up = connections[1][0].body_json();
    assert_eq!(follow_up["type"], "response.create");
    assert_eq!(follow_up["previous_response_id"], Value::Null);
    let input = responses::strip_response_item_ids_from_json(responses::strip_metadata_from_json(
        follow_up["input"].clone(),
    ));
    let mail = input
        .as_array()
        .expect("input array")
        .iter()
        .filter(|item| item["type"] == "agent_message")
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(mail, expected_mailbox_input());
    server.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mailbox_preemption_preserves_mail_on_content_filter_retry() -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));

    let boundary = responses::ev_reasoning_item("boundary", &["Preparing the next action"], &[]);
    let mut first_connection = mailbox_initial_responses(&boundary);
    first_connection.push(vec![json!({
        "type": "response.incomplete",
        "response": {"id": "first", "incomplete_details": {"reason": "content_filter"}},
    })]);
    let server = responses::start_websocket_server(vec![
        first_connection,
        vec![
            vec![
                responses::ev_response_created("recovery"),
                responses::ev_function_call(
                    "planned-action",
                    "update_plan",
                    r#"{"plan":[{"step":"Reply after reading mail","status":"in_progress"}]}"#,
                ),
                responses::ev_completed("recovery"),
            ],
            vec![
                responses::ev_response_created("follow-up"),
                responses::ev_assistant_message("answer", "The worker updates are included."),
                responses::ev_completed("follow-up"),
            ],
        ],
    ])
    .await;
    let release = server.gate_response_event(&boundary);
    let test = start_mailbox_preemption(&server, release).await?;
    let mut plan_updates = 0;
    wait_for_event(&test.codex, |event| {
        assert!(!matches!(event, EventMsg::Error(_)), "{event:?}");
        if let EventMsg::StreamError(error) = event {
            assert_eq!(error.additional_details.as_deref(), Some(
                "stream disconnected before completion: Incomplete response returned, reason: content_filter"
            ));
        }
        if matches!(event, EventMsg::PlanUpdate(_)) {
            plan_updates += 1;
        }
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    assert_eq!(plan_updates, 1);
    test.codex.shutdown_and_wait().await?;

    let connections = server.connections();
    assert_eq!(connections.len(), 2);
    assert_eq!(connections[0].len(), 3);
    assert_eq!(connections[1].len(), 2);
    // The tool-first retry must already contain both queued mail and filter guidance.
    let recovery = connections[1][0].body_json();
    let input = responses::strip_response_item_ids_from_json(responses::strip_metadata_from_json(
        recovery["input"].clone(),
    ));
    let input = input.as_array().expect("recovery input");
    let mail = input
        .iter()
        .filter(|item| item["type"] == "agent_message")
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(mail, expected_mailbox_input());
    assert_eq!(
        input
            .iter()
            .filter(|item| item["role"] == "developer")
            .filter(|item| item["content"][0]["text"]
                .as_str()
                .is_some_and(|text| text.contains("<content_filter_guidance>")))
            .count(),
        1,
    );
    server.shutdown().await;
    Ok(())
}

fn mailbox_initial_responses(boundary: &Value) -> Vec<Vec<Value>> {
    let added = if boundary["item"]["phase"] == "commentary" {
        let mut added = responses::ev_message_item_added("boundary", "");
        added["item"]["phase"] = json!("commentary");
        added
    } else {
        responses::ev_reasoning_item_added("boundary", &["Preparing the next action"])
    };
    vec![
        vec![
            responses::ev_response_created("warmup"),
            responses::ev_completed("warmup"),
        ],
        vec![
            responses::ev_response_created("first"),
            added,
            boundary.clone(),
        ],
    ]
}

const WORKER_UPDATES: [&str; 2] = ["Worker found the result.", "Worker checked the result."];

fn expected_mailbox_input() -> Vec<Value> {
    WORKER_UPDATES
        .into_iter()
        .map(|message| {
            json!({
                "type": "agent_message", "author": "/root/worker", "recipient": "/root",
                "content": [{"type": "input_text", "text": message}],
            })
        })
        .collect()
}

fn lite_mailbox_test(server: &responses::WebSocketTestServer) -> TestCodexBuilder {
    let base_url = format!("{}/v1", server.uri());
    test_codex()
        .with_model("gpt-5.4")
        .with_model_info_override("gpt-5.4", |model_info| {
            model_info.use_responses_lite = true;
        })
        .with_config(move |config| {
            config
                .features
                .enable(Feature::InstantInterrupt)
                .expect("enable InstantInterrupt feature");
            config.update_plan_enabled = true;
            config.model_provider.base_url = Some(base_url);
            config.model_provider.supports_websockets = true;
        })
}

async fn start_held_opener(test: &TestCodex) -> anyhow::Result<()> {
    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![super::text(
            "Plan the next action while the worker finishes.",
        )]))
        .await?;
    wait_for_event(&test.codex, |event| {
        assert!(!matches!(event, EventMsg::Error(_)), "{event:?}");
        matches!(event, EventMsg::ItemStarted(item) if item.item.id() == "boundary")
    })
    .await;
    Ok(())
}

async fn queue_worker_updates(test: &TestCodex, messages: &[&str]) -> anyhow::Result<()> {
    for message in messages {
        test.codex
            .submit(Op::InterAgentCommunication {
                communication: InterAgentCommunication::new(
                    AgentPath::root().join("worker").expect("worker path"),
                    AgentPath::root(),
                    Vec::new(),
                    message.to_string(),
                    /*trigger_turn*/ false,
                ),
                start_options: Default::default(),
            })
            .await?;
    }
    test.codex
        .update_thread_settings(ThreadSettingsOverrides::default())
        .await?;
    Ok(())
}

async fn start_mailbox_preemption(
    server: &responses::WebSocketTestServer,
    release: oneshot::Sender<()>,
) -> anyhow::Result<TestCodex> {
    let config_server = responses::start_mock_server().await;
    let test = lite_mailbox_test(server)
        .build_with_auto_env(&config_server)
        .await?;
    start_held_opener(&test).await?;
    queue_worker_updates(&test, &WORKER_UPDATES).await?;
    release.send(()).expect("release response");
    Ok(test)
}

#[derive(Default)]
struct DrainEvents {
    started: Vec<String>,
    completed: Vec<String>,
}

impl DrainEvents {
    fn observe(&mut self, event: &EventMsg) {
        assert!(
            !matches!(event, EventMsg::Error(_) | EventMsg::StreamError(_)),
            "{event:?}"
        );
        assert!(
            !matches!(event, EventMsg::PlanUpdate(_)),
            "buffered tool must not run"
        );
        match event {
            EventMsg::ItemStarted(item) => self.started.push(item.item.id()),
            EventMsg::ItemCompleted(item) => self.completed.push(item.item.id()),
            EventMsg::ReasoningContentDelta(delta) => assert_ne!(delta.item_id, "discarded"),
            EventMsg::ReasoningRawContentDelta(delta) => assert_ne!(delta.item_id, "discarded"),
            _ => {}
        }
    }

    async fn finish(&mut self, test: TestCodex) -> anyhow::Result<()> {
        wait_for_event(&test.codex, |event| {
            self.observe(event);
            matches!(event, EventMsg::TurnComplete(_))
        })
        .await;
        // The boundary's start was consumed above. Every newly exposed item must finish.
        self.completed.retain(|id| id != "boundary");
        assert_eq!(self.started, self.completed);
        test.codex.shutdown_and_wait().await?;
        Ok(())
    }
}
