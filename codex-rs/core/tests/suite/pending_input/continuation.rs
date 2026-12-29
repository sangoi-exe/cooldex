//! A refused prompt cannot supersede a final, but lost work can.

use super::*;
use pretty_assertions::assert_eq;
use test_case::test_case;

fn opening_events(answer: &str) -> Vec<Value> {
    let mut final_item = ev_message_item_done("final", answer);
    final_item["item"]["phase"] = json!("final_answer");
    vec![
        ev_response_created("original"),
        final_item,
        ev_reasoning_item_added("after-final", &["Done"]),
    ]
}

async fn boundary_server(mut requests: Vec<Vec<Value>>) -> responses::WebSocketTestServer {
    let recovery = vec![
        ev_response_created("next"),
        ev_message_item_done("recovery", "recovered"),
        ev_completed("next"),
    ];
    requests.insert(0, vec![ev_response_created("warm"), ev_completed("warm")]);
    // An interrupted response may retain its connection; a failed stream cannot.
    requests.push(recovery.clone());
    responses::start_websocket_server(vec![requests, vec![recovery]]).await
}

async fn start_boundary_turn(
    server: &responses::WebSocketTestServer,
    lite: bool,
) -> anyhow::Result<TestCodex> {
    let test = refusal_at_response_boundary(/*hold_post_request*/ false)
        .with_model("gpt-5.4")
        .with_model_info_override("gpt-5.4", move |model| model.use_responses_lite = lite)
        .with_config(|config| {
            config.features.enable(Feature::InstantInterrupt).unwrap();
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_websocket_server(server)
        .await?;
    submit_user_input(&test.codex, "first prompt").await;
    Ok(test)
}

fn assert_requests(
    server: &responses::WebSocketTestServer,
    interrupt: bool,
    recovery: bool,
) -> Vec<Value> {
    let frames: Vec<_> = server
        .connections()
        .into_iter()
        .flatten()
        .map(|request| request.body_json())
        .collect();
    assert_eq!(
        frames.len(),
        2 + usize::from(interrupt) + usize::from(recovery)
    );
    assert_eq!(frames[0]["generate"], false);
    assert_eq!(frames[1]["type"], "response.create");
    if interrupt {
        assert_eq!(
            frames[2],
            json!({"type": "response.interrupt", "response_id": "original", "mode": "discard_partial_items"})
        );
    }
    if recovery {
        assert_eq!(frames.last().unwrap()["type"], "response.create");
    }
    assert!(
        frames
            .iter()
            .all(|frame| !frame.to_string().contains("refused document:"))
    );
    frames
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScheduledExit {
    Full,
    Rejected,
    Interrupted,
}

#[test_case(ScheduledExit::Full, "original answer"; "full_normal_completion")]
#[test_case(ScheduledExit::Rejected, "original answer"; "lite_rejected_interrupt")]
#[test_case(ScheduledExit::Rejected, ""; "lite_rejected_empty_final")]
#[test_case(ScheduledExit::Interrupted, "original answer"; "lite_interrupted")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_scheduled_steer_after_final(
    exit: ScheduledExit,
    answer: &str,
) -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let lite = exit != ScheduledExit::Full;
    let interrupted = exit == ScheduledExit::Interrupted;
    let mut opening = opening_events(answer);
    opening.push(ev_reasoning_item("after-final", &["Done"], &[]));
    let mut terminal = ev_completed("original");
    if interrupted {
        terminal["type"] = json!("response.incomplete");
        terminal["response"]["status"] = json!("incomplete");
        terminal["response"]["incomplete_details"] = json!({"reason": "interrupted"});
    }
    let requests = if lite {
        let ack = if interrupted {
            "response.interrupt.accepted"
        } else {
            "response.interrupt.failed"
        };
        vec![
            opening,
            vec![
                json!({"type": ack, "response_id": "original"}),
                terminal.clone(),
            ],
        ]
    } else {
        opening.push(terminal.clone());
        vec![opening]
    };
    let server = boundary_server(requests).await;
    let release = server.gate_response_event(&terminal);
    let test = start_boundary_turn(&server, lite).await?;
    // The final's own ItemCompleted precedes mailbox deferral. Wait for its successor.
    wait_for_event(
        &test.codex,
        |event| matches!(event, EventMsg::ItemCompleted(item) if item.item.id() == "after-final"),
    )
    .await;
    let request = TurnInputRequest::new(TurnInput::UserInput {
        client_id: Some("refused-heartbeat".into()),
        content: vec![UserInput::Text {
            text: "refused document: scheduled check".into(),
            text_elements: Vec::new(),
        }],
    })
    .on_start(TurnStartOptions {
        turn_trigger: Some("automation_heartbeat_scheduled".into()),
        ..Default::default()
    });
    let mode = TurnInputMode::Steer {
        expected_turn_id: test.codex.installed_turn_id().await.expect("active turn"),
    };
    let routed = test
        .codex
        .submit_user_input_for_recording(request, mode, None)
        .await
        .expect("route scheduled steer");
    if lite {
        tokio::time::timeout(Duration::from_secs(10), server.wait_for_request(0, 2)).await?;
    }
    submit_queue_only_agent_mail(&test.codex, "deferred update").await;
    release.send(()).expect("release terminal");
    assert_hook_refusal(routed).await?;
    let expected = if interrupted {
        Some("recovered")
    } else {
        (!answer.is_empty()).then_some(answer)
    };
    let turn_id = assert_boundary_stop(&test, expected).await?;
    let frames = assert_requests(&server, lite, interrupted);
    if interrupted {
        assert!(
            frames
                .last()
                .unwrap()
                .to_string()
                .contains("deferred update")
        );
    } else {
        assert_eq!(
            test.codex
                .wait_for_input_activity(&turn_id, Duration::from_secs(10))
                .await,
            InputWaitOutcome::MailboxActivity
        );
    }
    test.codex.shutdown_and_wait().await?;
    server.shutdown().await;
    Ok(())
}

#[test_case(false; "unfinished_item_requires_recovery")]
#[test_case(true; "finished_item_preserves_stop")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_human_steer_on_retryable_failure(finished: bool) -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let mut opening = opening_events("original answer");
    let failure = json!({
        "type": "response.failed",
        "response": {"id": "original", "error": {"code": "server_error", "message": "retryable disconnect"}},
    });
    let boundary = if finished {
        ev_reasoning_item("after-final", &["Done"], &[])
    } else {
        failure.clone()
    };
    opening.push(boundary.clone());
    let mut requests = vec![opening];
    if finished {
        // A waiting human can initiate the Lite drain only after the matching Done.
        requests.push(vec![failure]);
    }
    let server = boundary_server(requests).await;
    let release = server.gate_response_event(&boundary);
    let test = start_boundary_turn(&server, /*lite*/ true).await?;
    wait_for_event(
        &test.codex,
        |event| matches!(event, EventMsg::ItemStarted(item) if item.item.id() == "after-final"),
    )
    .await;
    let routed = route_blocked_document(&test).await?;
    release.send(()).expect("release trailing item boundary");
    assert_hook_refusal(routed).await?;
    assert_boundary_stop(
        &test,
        Some(if finished {
            "original answer"
        } else {
            "recovered"
        }),
    )
    .await?;
    let frames = assert_requests(&server, finished, !finished);
    if !finished {
        assert_eq!(frames.last().unwrap()["previous_response_id"], Value::Null);
    }
    test.codex.shutdown_and_wait().await?;
    server.shutdown().await;
    Ok(())
}
