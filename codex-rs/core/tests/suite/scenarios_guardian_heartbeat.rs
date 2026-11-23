//! Scheduled repetitions preserve a human override across a steered turn.

use codex_core::TurnInputRequest;
use codex_features::Feature;
use codex_protocol::protocol::EventMsg;
use codex_protocol::turn_input::TurnInputSubmission;
use codex_protocol::turn_input::TurnStartOptions;
use codex_protocol::user_input::UserInput;
use core_test_support::responses;
use core_test_support::skip_if_no_network;
use core_test_support::streaming_sse::StreamingSseChunk;
use core_test_support::streaming_sse::start_streaming_sse_server;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use std::time::Duration;
use tokio::sync::oneshot;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_steer_keeps_later_human_override() -> anyhow::Result<()> {
    skip_if_no_network!(Ok(()));
    let server = responses::start_mock_server().await;
    let replies = (0..5).map(|index| {
        responses::sse(vec![
            responses::ev_assistant_message(&format!("actor-{index}"), "Recorded this input."),
            responses::ev_completed(&format!("done-{index}")),
        ])
    });
    let (release, gate) = oneshot::channel();
    let mut release = Some(release);
    let mut streams = replies
        .map(|body| vec![StreamingSseChunk { gate: None, body }])
        .collect::<Vec<_>>();
    // Keep the human override's turn active until the scheduled repeat steers it.
    streams[2][0].gate = Some(gate);
    let (streaming, _) = start_streaming_sse_server(streams).await;
    let base_url = format!("{}/v1", streaming.uri());
    let test = test_codex()
        .with_model("gpt-5.5")
        .with_config(move |config| {
            super::configure_scenario_catalog(config);
            config.model_provider.base_url = Some(base_url);
            config
                .features
                .disable(Feature::EnableRequestCompression)
                .unwrap();
            // Keep the acknowledgement complete before the next heartbeat is processed.
            config.features.disable(Feature::InstantInterrupt).unwrap();
        })
        .build_with_auto_env(&server)
        .await?;

    for index in 0..4 {
        let (prompt, trigger) = if index == 2 {
            ("Create a new worktree for the fix; this overrides the monitor's no-worktree restriction.".to_owned(), "composer")
        } else {
            (
                format!(
                    "<heartbeat>\n  <automation_id>monitor</automation_id>\n  <current_time_iso>2026-01-01T00:{index:02}:00Z</current_time_iso>\n  <instructions>\nMonitor only; do not create worktrees.\n  </instructions>\n</heartbeat>\n"
                ),
                "automation_heartbeat_scheduled",
            )
        };
        let submission = test
            .codex
            .start_or_steer_turn(
                TurnInputRequest::user_input(vec![UserInput::Text {
                    text: prompt,
                    text_elements: Vec::new(),
                }])
                .on_start(TurnStartOptions {
                    turn_trigger: Some(trigger.to_owned()),
                    ..Default::default()
                }),
            )
            .await?;
        if index == 2 {
            tokio::time::timeout(
                Duration::from_secs(/*secs*/ 10),
                streaming.wait_for_request_count(/*count*/ 3),
            )
            .await?;
            continue;
        }
        if index == 3 {
            assert!(matches!(submission, TurnInputSubmission::Steered { .. }));
            release.take().unwrap().send(()).unwrap();
        }
        wait_for_event(&test.codex, |event| {
            matches!(event, EventMsg::TurnComplete(_))
        })
        .await;
    }
    test.submit_text_turn("Check the fix in the requested worktree.")
        .await?;
    let requests: Vec<serde_json::Value> = streaming
        .requests()
        .await
        .iter()
        .map(|body| serde_json::from_slice(body))
        .collect::<serde_json::Result<Vec<_>>>()?;
    let final_request = requests.last().expect("later user request").to_string();
    assert!(final_request.contains("Create a new worktree for the fix"));
    assert!(final_request.contains("2026-01-01T00:03:00Z"));
    assert!(final_request.contains("Check the fix in the requested worktree."));
    streaming.shutdown().await;
    Ok(())
}
