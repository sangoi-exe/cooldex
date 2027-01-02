//! A Lite drain can retain a final before transport completion or prompt inspection.

use super::super::text;
use super::*;
use codex_core::StartIfIdleSubmission;
use codex_core::TurnInput;
use codex_core::TurnStartOptions;
use codex_core::UserMessageAdmission;
use codex_core::UserMessageAdmissionError;
use codex_core::UserMessageRouting;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_protocol::models::ResponseItem;
use codex_protocol::turn_input::TurnInputMode;
use core_test_support::ThreadIdle;
use core_test_support::hooks::trust_discovered_hooks;
use pretty_assertions::assert_eq;
use std::path::Path;
use std::sync::Arc;
use test_case::test_case;

const ORIGINAL: &str = "Original answer.";
const REOPEN: &str = "Fresh request after the original answer.";
const REFUSED: &str = "Refuse this late steer.";
const ACCEPTED: &str = "Process this late steer.";
const DELIVERED: &str = "Worker updates received.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Exit {
    RefusedSteer,
    RefusedSteerAfterStart,
    CompletedAfterStart,
    RefusedSteerBeforeCompletion,
    RefusedHeartbeat,
    AcceptedSteer,
    Close,
    CloseAfterStart,
    CloseAfterDone,
    CloseAfterIgnoredPair,
    CloseAfterInterleavedPair,
    InterruptedAfterStart,
    Retry,
    RetryAfterStart,
    RetryAfterDone,
    Guidance,
    SearchFeedback,
}

impl Exit {
    fn keeps_connection(self) -> bool {
        matches!(
            self,
            Self::RefusedHeartbeat
                | Self::InterruptedAfterStart
                | Self::CompletedAfterStart
                | Self::SearchFeedback
        )
    }
}

fn install_hooks(home: &Path) {
    let script = home.join("boundary.py");
    std::fs::write(
        &script,
        format!(
            r#"import json, sys
from pathlib import Path
event = json.load(sys.stdin)
kind = event["hook_event_name"]
if kind == "UserPromptSubmit" and event["prompt"] == "{REFUSED}":
    print(json.dumps({{"decision": "block", "reason": "refused late steer"}}))
elif kind == "Stop":
    with Path(__file__).with_name("stops").open("a") as log:
        print(json.dumps(event.get("last_assistant_message")), file=log)
elif kind == "PostModelRequest":
    with Path(__file__).with_name("attempts").open("a") as log:
        print(event["status"], file=log)
"#
        ),
    )
    .expect("write observer");
    let handler = json!([{"hooks": [{
        "type": "command", "command": format!("python3 \"{}\"", script.display()), "async": false
    }]}]);
    let hooks = json!({"hooks": {
        "UserPromptSubmit": handler, "Stop": handler, "PostModelRequest": handler
    }});
    std::fs::write(home.join("hooks.json"), hooks.to_string()).expect("install hooks");
}

fn drain_after_final(exit: Exit, answer: &str) -> Vec<Value> {
    let mut final_item = responses::ev_assistant_message("retained-final", answer);
    final_item["item"]["phase"] = json!("final_answer");
    let failed_interrupt = matches!(
        exit,
        Exit::RetryAfterStart
            | Exit::RetryAfterDone
            | Exit::CloseAfterStart
            | Exit::CloseAfterDone
            | Exit::CloseAfterIgnoredPair
            | Exit::CloseAfterInterleavedPair
            | Exit::CompletedAfterStart
            | Exit::RefusedSteerBeforeCompletion
    );
    let ack = if failed_interrupt {
        "response.interrupt.failed"
    } else {
        "response.interrupt.accepted"
    };
    let mut drain = vec![json!({"type": ack, "response_id": "first"}), final_item];
    if matches!(
        exit,
        Exit::CloseAfterIgnoredPair | Exit::CloseAfterInterleavedPair
    ) {
        if exit == Exit::CloseAfterInterleavedPair {
            drain.push(responses::ev_reasoning_item_added("after-final", &["Done"]));
        }
        let item = json!({"type": "unknown_output_item"});
        drain.push(json!({"type": "response.output_item.added", "item": item}));
        drain.push(json!({"type": "response.output_item.done", "item": item}));
        if exit == Exit::CloseAfterInterleavedPair {
            // An omitted ID must still refer to the reasoning start before the ignored pair.
            let mut done = responses::ev_reasoning_item("after-final", &["Done"], &[]);
            done["item"].as_object_mut().unwrap().remove("id");
            drain.push(done);
        }
    } else if matches!(
        exit,
        Exit::RefusedSteerAfterStart
            | Exit::CompletedAfterStart
            | Exit::RefusedSteerBeforeCompletion
    ) {
        // The distinct after-final completion gates the steer without finishing this item.
        drain.push(responses::ev_reasoning_item_added("partial", &["Pending"]));
    } else if failed_interrupt || exit == Exit::InterruptedAfterStart {
        drain.push(responses::ev_reasoning_item_added("after-final", &["Done"]));
    }
    if matches!(exit, Exit::RetryAfterDone | Exit::CloseAfterDone) {
        drain.push(responses::ev_reasoning_item("after-final", &["Done"], &[]));
    }
    match exit {
        Exit::RefusedSteer
        | Exit::RefusedSteerAfterStart
        | Exit::RefusedHeartbeat
        | Exit::AcceptedSteer
        | Exit::InterruptedAfterStart => {
            let mut terminal = responses::ev_completed("first");
            terminal["type"] = json!("response.incomplete");
            terminal["response"]["status"] = json!("incomplete");
            terminal["response"]["incomplete_details"] = json!({"reason": "interrupted"});
            if exit != Exit::InterruptedAfterStart {
                drain.push(responses::ev_reasoning_item("after-final", &["Done"], &[]));
            }
            drain.push(terminal);
        }
        Exit::Close
        | Exit::CloseAfterStart
        | Exit::CloseAfterDone
        | Exit::CloseAfterIgnoredPair
        | Exit::CloseAfterInterleavedPair => {}
        Exit::CompletedAfterStart | Exit::RefusedSteerBeforeCompletion => {
            drain.push(responses::ev_reasoning_item("after-final", &["Done"], &[]));
            drain.push(responses::ev_completed("first"));
        }
        Exit::Retry | Exit::RetryAfterStart | Exit::RetryAfterDone => {
            drain.push(json!({
                "type": "response.failed",
                "response": {"id": "first", "error": {"code": "server_error", "message": "retryable disconnect"}},
            }));
        }
        Exit::Guidance => drain.push(json!({
            "type": "response.incomplete",
            "response": {"id": "first", "incomplete_details": {"reason": "content_filter"}},
        })),
        Exit::SearchFeedback => {
            let mut search = responses::ev_tool_search_call(
                "search-1",
                &json!({"query": "calendar", "limit": 1.5}),
            );
            search["item"]["id"] = json!("buffered-search");
            drain.push(search);
            drain.push(responses::ev_completed("first"));
        }
    }
    drain
}

async fn join_steer(
    test: &TestCodex,
    release: oneshot::Sender<()>,
    exit: Exit,
) -> anyhow::Result<()> {
    wait_for_event(
        &test.codex,
        |event| matches!(event, EventMsg::ItemCompleted(item) if item.item.id() == "after-final"),
    )
    .await;
    let turn_id = test
        .codex
        .installed_turn_id()
        .await
        .expect("draining opener");
    let mut request = TurnInputRequest::new(TurnInput::UserInput {
        client_id: Some("late-steer".into()),
        content: vec![text(if exit == Exit::AcceptedSteer {
            ACCEPTED
        } else {
            REFUSED
        })],
    });
    if exit == Exit::RefusedHeartbeat {
        request = request.on_start(TurnStartOptions {
            turn_trigger: Some("automation_heartbeat_scheduled".into()),
            ..Default::default()
        });
    }
    let mode = TurnInputMode::Steer {
        expected_turn_id: turn_id.clone(),
    };
    let UserMessageRouting::Pending(receipt) = test
        .codex
        .submit_user_input_for_recording(request, mode, None)
        .await
        .expect("route steer")
    else {
        panic!("steer did not join the drain")
    };
    release.send(()).expect("release terminal event");
    if exit == Exit::AcceptedSteer {
        assert_eq!(
            receipt.await.expect("record steer"),
            UserMessageAdmission::Steered { turn_id }
        );
    } else {
        assert!(matches!(
            receipt.await,
            Err(UserMessageAdmissionError::RejectedByHook)
        ));
    }
    Ok(())
}

async fn expect_stop(test: &TestCodex, answer: Option<&str>, exit: Exit) {
    let mut raw_unknown = 0;
    let mut reasoning_ids = Vec::new();
    wait_for_event(&test.codex, |event| {
        match event {
            EventMsg::TurnComplete(done) => {
                assert!(done.error.is_none());
                assert_eq!(done.last_agent_message.as_deref(), answer);
                return true;
            }
            EventMsg::TurnAborted(_) | EventMsg::Error(_) | EventMsg::PlanUpdate(_) => {
                panic!("{event:?}")
            }
            EventMsg::StreamError(_) => assert!(matches!(
                exit,
                Exit::Retry
                    | Exit::RetryAfterStart
                    | Exit::RetryAfterDone
                    | Exit::CloseAfterStart
                    | Exit::Guidance
            )),
            EventMsg::UserMessage(message) => assert!(!message.message.contains(REFUSED)),
            EventMsg::RawResponseItem(raw) => match &raw.item {
                ResponseItem::Other => raw_unknown += 1,
                ResponseItem::Reasoning { id, .. } if exit == Exit::CloseAfterInterleavedPair => {
                    reasoning_ids.push(id.as_ref().expect("mapped reasoning ID").to_string())
                }
                _ => {}
            },
            _ => {}
        }
        false
    })
    .await;
    ThreadIdle::wait(&test.codex).await;
    if answer == Some(ORIGINAL)
        && matches!(
            exit,
            Exit::CloseAfterIgnoredPair | Exit::CloseAfterInterleavedPair
        )
    {
        assert_eq!(
            raw_unknown, 1,
            "Done remains visible to raw-event subscribers"
        );
        if exit == Exit::CloseAfterInterleavedPair {
            assert_eq!(reasoning_ids, ["after-final"]);
        }
    }
}

#[test_case(Exit::RefusedSteer, ORIGINAL; "refused_joined_steer")]
#[test_case(Exit::RefusedSteerAfterStart, ORIGINAL; "refused_joined_steer_after_unfinished_reasoning")]
#[test_case(Exit::CompletedAfterStart, ORIGINAL; "normal_completion_with_unfinished_reasoning")]
#[test_case(Exit::RefusedSteerBeforeCompletion, ORIGINAL; "refused_steer_before_normal_completion_with_unfinished_reasoning")]
#[test_case(Exit::RefusedHeartbeat, ORIGINAL; "refused_joined_heartbeat")]
#[test_case(Exit::AcceptedSteer, ORIGINAL; "accepted_joined_steer")]
#[test_case(Exit::Close, ORIGINAL; "close_visible_final")]
#[test_case(Exit::Close, ""; "close_empty_final")]
#[test_case(Exit::CloseAfterStart, ORIGINAL; "close_after_unfinished_reasoning")]
#[test_case(Exit::CloseAfterDone, ORIGINAL; "close_after_finished_reasoning")]
#[test_case(Exit::CloseAfterIgnoredPair, ORIGINAL; "close_after_ignored_pair")]
#[test_case(Exit::CloseAfterInterleavedPair, ORIGINAL; "ignored_pair_preserves_reasoning_identity_on_close")]
#[test_case(Exit::InterruptedAfterStart, ORIGINAL; "interrupted_after_unfinished_reasoning")]
#[test_case(Exit::Retry, ORIGINAL; "retry_visible_final")]
#[test_case(Exit::Retry, ""; "retry_empty_final")]
#[test_case(Exit::RetryAfterStart, ORIGINAL; "retry_after_unfinished_reasoning")]
#[test_case(Exit::RetryAfterDone, ORIGINAL; "retry_after_finished_reasoning")]
#[test_case(Exit::Guidance, ORIGINAL; "content_filter_requires_recovery")]
#[test_case(Exit::SearchFeedback, ORIGINAL; "malformed_search_requires_feedback")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_final_requires_real_work_to_reopen(
    exit: Exit,
    answer: &str,
) -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let mut boundary = responses::ev_assistant_message("boundary", "Earlier commentary.");
    boundary["item"]["phase"] = json!("commentary");
    let mut first = mailbox_initial_responses(&boundary);
    let drain = drain_after_final(exit, answer);
    let terminal = matches!(
        exit,
        Exit::RefusedSteer
            | Exit::RefusedSteerAfterStart
            | Exit::RefusedSteerBeforeCompletion
            | Exit::RefusedHeartbeat
            | Exit::AcceptedSteer
    )
    .then(|| drain.last().expect("gated terminal event").clone());
    first.push(drain);
    let deferred = matches!(
        exit,
        Exit::RefusedSteer
            | Exit::RefusedSteerAfterStart
            | Exit::RefusedSteerBeforeCompletion
            | Exit::CompletedAfterStart
            | Exit::RefusedHeartbeat
            | Exit::Close
            | Exit::CloseAfterDone
            | Exit::CloseAfterIgnoredPair
            | Exit::CloseAfterInterleavedPair
            | Exit::InterruptedAfterStart
            | Exit::Retry
            | Exit::RetryAfterDone
    );
    let mut next = Vec::new();
    if deferred {
        next.push(vec![
            responses::ev_response_created("fresh"),
            responses::ev_reasoning_item("reading", &["Reading the prompt"], &[]),
            responses::ev_completed("fresh"),
        ]);
    }
    next.push(vec![
        responses::ev_response_created("delivery"),
        responses::ev_assistant_message("delivered", DELIVERED),
        responses::ev_completed("delivery"),
    ]);
    let connections = if exit.keeps_connection() {
        first.extend(next);
        vec![first]
    } else {
        vec![first, next]
    };
    let server = responses::start_websocket_server(connections).await;
    let release = server.gate_response_event(&boundary);
    let release_terminal = terminal.map(|event| server.gate_response_event(&event));
    let mut registry = ExtensionRegistryBuilder::new();
    registry.thread_lifecycle_contributor(Arc::new(ThreadIdle));
    let config_server = responses::start_mock_server().await;
    let test = lite_mailbox_test(&server)
        .with_extensions(Arc::new(registry.build()))
        .with_config(trust_discovered_hooks)
        .with_config(|config| {
            config
                .features
                .disable(Feature::WakeOnAgentMessages)
                .unwrap();
        })
        .with_pre_build_hook(install_hooks)
        .build_with_auto_env(&config_server)
        .await?;
    start_held_opener(&test).await?;
    queue_worker_updates(&test, &WORKER_UPDATES).await?;
    release.send(()).expect("release commentary");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::ItemCompleted(item) if item.item.id() == "retained-final")
    })
    .await;
    if let Some(release) = release_terminal {
        join_steer(&test, release, exit).await?;
    }
    let home = test.codex_home_path();
    let mut stops = String::new();
    if deferred {
        let original = (!answer.is_empty()).then_some(answer);
        expect_stop(&test, original, exit).await;
        stops.push_str(&format!("{}\n", json!(original)));
        assert_eq!(std::fs::read_to_string(home.join("stops"))?, stops);
        assert_eq!(server.single_connection().len(), 3);
        let request = TurnInputRequest::user_input(vec![text(REOPEN)]);
        assert!(matches!(
            test.codex.start_turn_if_idle(request).await?,
            StartIfIdleSubmission::Started { .. }
        ));
    }
    expect_stop(&test, Some(DELIVERED), exit).await;
    stops.push_str(&format!("{}\n", json!(DELIVERED)));
    assert_eq!(std::fs::read_to_string(home.join("stops"))?, stops);
    let attempts = std::fs::read_to_string(home.join("attempts"))?;
    let initial = match exit {
        Exit::Close
        | Exit::CloseAfterDone
        | Exit::CloseAfterIgnoredPair
        | Exit::CloseAfterInterleavedPair => "cancelled",
        Exit::Retry
        | Exit::RetryAfterStart
        | Exit::RetryAfterDone
        | Exit::CloseAfterStart
        | Exit::Guidance => "failed",
        _ => "completed",
    };
    let mut expected = vec![initial];
    if deferred {
        expected.push("completed");
    }
    expected.push("completed");
    assert_eq!(attempts.lines().collect::<Vec<_>>(), expected);
    test.codex.shutdown_and_wait().await?;
    let connections = server.connections();
    server.shutdown().await;
    assert_delivery(&connections, exit, deferred);
    Ok(())
}

fn assert_delivery(connections: &[Vec<responses::WebSocketRequest>], exit: Exit, deferred: bool) {
    let [warmup, opener, interrupt, tail @ ..] = connections[0].as_slice() else {
        panic!("missing the mailbox interrupt")
    };
    assert_eq!(warmup.body_json()["generate"], false);
    assert_eq!(opener.body_json()["type"], "response.create");
    assert_eq!(
        interrupt.body_json(),
        json!({
            "type": "response.interrupt", "response_id": "first", "mode": "discard_partial_items"
        })
    );
    let next = if exit.keeps_connection() {
        assert_eq!(connections.len(), 1);
        tail
    } else {
        assert!(tail.is_empty());
        assert_eq!(connections.len(), 2);
        connections[1].as_slice()
    };
    assert_eq!(next.len(), 1 + usize::from(deferred));
    if matches!(
        exit,
        Exit::CloseAfterStart
            | Exit::CloseAfterDone
            | Exit::CloseAfterIgnoredPair
            | Exit::CloseAfterInterleavedPair
    ) {
        assert_eq!(next[0].body_json()["previous_response_id"], Value::Null);
    }
    for request in next {
        assert_eq!(request.body_json()["type"], "response.create");
        assert_ne!(request.body_json()["generate"], false);
        assert!(!request.body_json()["input"].to_string().contains(REFUSED));
    }
    if deferred {
        let fresh = next[0].body_json();
        assert!(fresh["input"].to_string().contains(REOPEN));
        assert!(
            fresh["input"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["type"] != "agent_message")
        );
    }
    let delivery = next.last().expect("mail delivery");
    assert_worker_updates(delivery);
    let body = delivery.body_json();
    let input = body["input"].as_array().expect("delivery input");
    if exit == Exit::AcceptedSteer {
        assert!(body["input"].to_string().contains(ACCEPTED));
    }
    if exit == Exit::SearchFeedback {
        let outputs = input
            .iter()
            .filter(|item| item["type"] == "tool_search_output")
            .collect::<Vec<_>>();
        let [output] = outputs.as_slice() else {
            panic!("expected a single typed search result")
        };
        assert_eq!(output["call_id"], "search-1");
        assert_eq!(output["execution"], "client");
        assert_eq!(output["status"], "completed");
        assert_eq!(output["tools"], json!([]));
        assert!(
            !input
                .iter()
                .any(|item| item["type"] == "function_call_output" && item["call_id"] == "")
        );
    }
    assert_eq!(
        body["input"]
            .to_string()
            .contains("<content_filter_guidance>"),
        exit == Exit::Guidance
    );
}
