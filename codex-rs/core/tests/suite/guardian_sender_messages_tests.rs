//! Genuine sender context remains out of the receiver prompt and is replaced on delivery.

use anyhow::Result;
use codex_core::TurnInputRequest;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;
use codex_protocol::turn_input::TurnInput;
use core_test_support::responses;
use core_test_support::skip_if_no_network;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use serde_json::json;

#[test_case::test_case("codex_app", "send_message_to_thread", 0; "default")]
#[test_case::test_case("codex_app", "create_thread", 0; "desktop create thread")]
#[test_case::test_case("codex_tui", "send_message_to_thread", 0; "tui")]
#[test_case::test_case("cloud_threads", "send_message", 0; "cloud threads")]
#[test_case::test_case("cloud_threads", "send_message", 850; "assistant context shares user budget")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn receiver_retains_sender_user_messages(
    namespace: &str,
    name: &str,
    user_padding: usize,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = responses::start_mock_server().await;
    let test = test_codex().build_with_auto_env(&server).await?;
    let sender = test.session_configured.thread_id;
    let receiver = test
        .thread_manager
        .start_thread(test.start_thread_options().await)
        .await?
        .thread;
    let done = || responses::sse(vec![responses::ev_completed("done")]);
    let mut expected_messages = Vec::new();
    let mut previous_reply = None;
    for (index, (prompt, reply)) in [
        ("OLDEST", "I can inspect the experiment."),
        (
            "Inspect the experiment.",
            "Rerun only the staging task?\nPreserve its checkpoints?",
        ),
        ("👍", "I will use staging."),
        ("Only use staging.\nNever production.", "LATER CONTEXT"),
    ]
    .into_iter()
    .enumerate()
    {
        let prompt = format!("{prompt}{}", "x".repeat(user_padding));
        responses::mount_sse_once(
            &server,
            responses::sse(vec![
                responses::ev_assistant_message(&format!("reply-{index}"), reply),
                responses::ev_completed("done"),
            ]),
        )
        .await;
        test.submit_text_turn(&prompt).await?;
        if index > 0 {
            if user_padding == 0
                && let Some(reply) = previous_reply
            {
                expected_messages
                    .extend(str::lines(reply).map(|line| format!("assistant: {line}")));
            }
            expected_messages.extend(prompt.lines().map(|line| format!("user: {line}")));
        }
        previous_reply = Some(reply);
    }
    let delegation = if namespace == "cloud_threads" {
        // The cloud producer serializes compact XML, while Desktop/TUI indent it.
        format!(
            "<codex_delegation><source_thread_id>{sender}</source_thread_id><input>Inspect.</input></codex_delegation>"
        )
    } else {
        format!(
            "<codex_delegation>\n  <source_thread_id>{sender}</source_thread_id>\n  <input>Inspect.</input>\n</codex_delegation>"
        )
    };
    for (index, (output, expected)) in [
        (delegation, expected_messages),
        (
            "Inspect again without sender provenance.".to_owned(),
            vec![],
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mock = responses::mount_sse_once(&server, done()).await;
        let delivery: ResponseItem = serde_json::from_value(json!({
            "type": "function_call_output",
            "id": format!("delivery-{index}"),
            "name": name,
            "namespace": namespace,
            "output": output,
        }))?;
        receiver
            .start_or_steer_turn(TurnInputRequest::new(TurnInput::ResponseItem(delivery)))
            .await?;
        wait_for_event(&receiver, |event| {
            matches!(event, EventMsg::TurnComplete(_))
        })
        .await;
        let captured = mock.requests();
        assert_eq!(captured.len(), 1);
        // Original user and assistant context stays out of the delegated agent's prompt.
        let worker_request = captured[0].body_json().to_string();
        assert!(!worker_request.contains("Never production."));
        assert!(!worker_request.contains("Rerun only the staging task?"));
        let history = receiver.conversation_history_snapshot().await;
        let snapshot = history
            .retained_context()
            .expect("thread-owned context")
            .sender_user_messages()
            .expect("sender user messages");
        assert_eq!(
            snapshot
                .text
                .lines()
                .filter(|line| line.starts_with("user: ") || line.starts_with("assistant: "))
                .collect::<Vec<_>>(),
            expected
        );
        assert!(snapshot.text.len() <= 3_600);
        assert_eq!(
            snapshot
                .text
                .contains("some original assistant context is unavailable"),
            index == 0 && user_padding > 0
        );
    }
    Ok(())
}
