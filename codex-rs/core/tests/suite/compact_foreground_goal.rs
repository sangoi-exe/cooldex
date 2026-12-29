use super::*;
use codex_core::context::UserGoalUpdate;
use codex_protocol::models::ContentItem;
use pretty_assertions::assert_eq;
use test_case::test_case;

#[test_case(RemoteCompactionSupport::Unsupported; "local")]
#[test_case(RemoteCompactionSupport::V2; "remote_v2")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn foreground_summary_excludes_goal_clear_accepted_during_handoff(
    compaction: RemoteCompactionSupport,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    const OLD_GOAL: &str = "Review the launch plan";
    const CLEAR: &str = "User cleared the goal.";
    let (release, gate) = tokio::sync::oneshot::channel();
    let immediate = |body| vec![StreamingSseChunk { gate: None, body }];
    let (server, _) = start_streaming_sse_server(vec![
        immediate(sse(vec![
            ev_assistant_message("seed", FIRST_REPLY),
            ev_completed("seed"),
        ])),
        vec![StreamingSseChunk {
            gate: Some(gate),
            body: sse(vec![
                ev_assistant_message("handoff", DEFAULT_PRE_COMPACT_HANDOFF),
                ev_completed("handoff"),
            ]),
        }],
        immediate(match compaction {
            RemoteCompactionSupport::V2 => remote_v2_compaction_response(),
            RemoteCompactionSupport::Unsupported => sse(vec![
                ev_assistant_message("summary", SUMMARY_TEXT),
                ev_completed("summary"),
            ]),
        }),
        immediate(sse(vec![
            ev_assistant_message("answer", FINAL_REPLY),
            ev_completed("answer"),
        ])),
    ])
    .await;
    let test = test_codex()
        .with_model("gpt-5.5")
        .with_config(move |config| {
            config.model_provider.name = "OpenAI-compatible test provider".to_string();
            config.model_provider.supports_websockets = false;
            config.model_provider.capabilities = Some(ModelProviderCapabilities {
                remote_compaction: Some(compaction),
                ..Default::default()
            });
            config.features.disable(Feature::AsyncCompaction).unwrap();
            config.features.disable(Feature::TokenBudget).unwrap();
            set_test_compact_prompt(config);
        })
        .build_with_streaming_server(&server)
        .await?;
    test.codex
        .record_user_goal_update(UserGoalUpdate::Set {
            objective: Some(OLD_GOAL.into()),
            status: None,
        })
        .await?;
    test.submit_text_turn("Start the review.").await?;
    test.codex.submit(Op::Compact).await?;
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        server.wait_for_request_count(2),
    )
    .await?;
    test.codex
        .record_user_goal_update(UserGoalUpdate::Clear)
        .await?;
    release.send(()).expect("release captured handoff");
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    assert_eq!(server.requests().await.len(), 3);

    test.codex.flush_rollout().await?;
    let history = test.codex.load_history(/*include_archived*/ false).await?;
    let (clear, clear_text) = history
        .items
        .iter()
        .find_map(|item| {
            let RolloutItem::ResponseItem(entry) = item else {
                return None;
            };
            let ResponseItem::Message { content, .. } = &entry.item else {
                return None;
            };
            let [ContentItem::InputText { text }] = content.as_slice() else {
                return None;
            };
            text.contains(CLEAR).then_some((&entry.item, text.as_str()))
        })
        .expect("accepted goal clear");
    let clear_id = clear.id().expect("stable goal ID");
    let checkpoint = history
        .items
        .iter()
        .find_map(|item| match item {
            RolloutItem::Compacted(checkpoint) => Some(checkpoint),
            _ => None,
        })
        .expect("foreground checkpoint");
    let marker = checkpoint.post_compact_recovery.as_ref().unwrap();
    assert_eq!(marker.first_live_item_id.as_ref(), Some(clear_id));
    let replacement = checkpoint.replacement_history.as_ref().unwrap();
    assert_eq!(&replacement.last().unwrap().item, clear);

    test.submit_text_turn(THIRD_USER_MSG).await?;
    let requests = server.requests().await;
    assert_eq!(requests.len(), 4);
    let handoff = std::str::from_utf8(&requests[1])?;
    let summary = std::str::from_utf8(&requests[2])?;
    assert!(handoff.contains("Write a concise continuation note"));
    assert!(handoff.contains(OLD_GOAL));
    match compaction {
        RemoteCompactionSupport::V2 => assert!(summary.contains("compaction_trigger")),
        RemoteCompactionSupport::Unsupported => {
            assert!(body_contains_text(summary, SUMMARIZATION_PROMPT))
        }
    }
    for maintenance in [handoff, summary] {
        assert!(maintenance.contains(FIRST_REPLY));
        assert!(!maintenance.contains(CLEAR));
    }
    let ordinary: Value = serde_json::from_slice(&requests[3])?;
    let input = ordinary["input"].as_array().unwrap();
    let note = continuation_note_index(input, DEFAULT_PRE_COMPACT_HANDOFF);
    assert!(response_item_text_starts_with(
        &input[note - 1],
        "<post_compact_recovery>"
    ));
    assert_eq!(ordinary["input"].to_string().matches(CLEAR).count(), 1);
    let clear_index = input
        .iter()
        .position(|item| item["role"] == "user" && item["content"][0]["text"] == clear_text)
        .expect("original clear on the ordinary request");
    assert!(note < clear_index);
    assert!(
        input[clear_index + 1..]
            .iter()
            .any(|item| response_item_text_starts_with(item, THIRD_USER_MSG))
    );
    Ok(())
}
