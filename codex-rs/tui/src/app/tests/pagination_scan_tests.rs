//! Exercise both scan ceilings at the point where a page owns an itemless turn's notice.

use super::*;
use crate::app::tests::prompt_edit_regression_tests::user_item;
use crate::app::tests::prompt_edit_tests::append_turn_complete;
use codex_protocol::items::ReasoningItem;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn last_initial_scan_keeps_the_answer_unless_its_notice_needs_another_read() -> Result<()> {
    // The first 399 items occupy no rows. Both prompts fit in the last eligible batch.
    for notices in [0, 1] {
        Box::pin(check_scan_boundary(0, notices, 399)).await?;
    }
    Ok(())
}

#[tokio::test]
async fn older_page_continues_after_a_full_batch_of_empty_turns() -> Result<()> {
    // The older page contains 100 items and still has a continuation, so all 101
    // neighboring headers need a check before any of their notices can be placed.
    Box::pin(check_scan_boundary(99, 101, 0)).await
}

async fn check_scan_boundary(before: usize, notices: usize, after: usize) -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let (thread_id, path) = create_prompt_edit_rollout(
        &app.config,
        &[("oldest", "first prompt", false, false, None, &[])],
        None,
    )
    .await?;
    for (id, padding) in [("before gap", before), ("after gap", after)] {
        append_turn_start(&path, id).await?;
        append_item(&path, thread_id, id, user_item(id, id)).await?;
        for index in 0..padding {
            let item = TurnItem::Reasoning(ReasoningItem {
                id: format!("hidden-{index}"),
                summary_text: Vec::new(),
                raw_content: Vec::new(),
            });
            append_item(&path, thread_id, id, item).await?;
        }
        append_turn_complete(&path, id).await?;
        if id == "before gap" {
            for index in 0..notices {
                let turn_id = format!("gap-{index}");
                append_turn_start(&path, &turn_id).await?;
                let error = ErrorEvent {
                    message: format!("failure [{index}]"),
                    codex_error_info: None,
                    misalignment: None,
                };
                codex_rollout::append_rollout_item_to_path(
                    &path,
                    &RolloutItem::EventMsg(completed_turn(&turn_id, Some(error))),
                )
                .await?;
            }
        }
    }

    let (mut server, requests, proxy) = start_recording_app_server(&app.config, None, None).await?;
    replay_fixed_page(&mut app, &mut server, thread_id, 1).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let first = drain_history(&mut app, &mut tui, &mut server, &mut events).await?;
    let initial = recorded_params(&requests, "thread/items/list");
    let scans = initial
        .iter()
        .map(|params| params["limit"].as_u64().unwrap())
        .sum::<u64>();
    assert!(scans <= 401, "{scans} initial scans");
    assert_eq!(first.contains("before gap"), notices == 0, "{first}");

    tokio::time::timeout(Duration::from_secs(15), async {
        while server.has_older_history(thread_id) {
            if server.pending_older_history_cursor(thread_id).is_none() {
                assert!(app.request_older_history_page(&mut server, thread_id));
            }
            loop {
                let event = events.recv().await.expect("older page");
                if matches!(event, AppEvent::OlderThreadHistoryLoaded { .. }) {
                    Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
                    break;
                }
            }
        }
        Ok::<_, color_eyre::Report>(())
    })
    .await??;
    let all = drain_history(&mut app, &mut tui, &mut server, &mut events).await?;
    let (_, remaining) = all.split_once("first prompt").expect("loaded oldest item");
    let (_, remaining) = remaining.split_once("before gap").expect("preceding item");
    let (gap, _) = remaining.split_once("after gap").expect("following item");
    assert_eq!(all.matches("failure [").count(), notices, "{all}");
    let mut remaining = gap;
    for index in 0..notices {
        let marker = format!("failure [{index}]");
        remaining = remaining.split_once(&marker).expect("ordered notice").1;
    }
    let reads = recorded_params(&requests, "thread/items/list");
    let mut checks = 0;
    for batch in reads.split(|params| params["turnId"].is_null()) {
        assert!(batch.len() <= 100, "too many checks for one page");
        checks += batch.len();
    }
    assert_eq!(checks, notices, "do not recheck confirmed empty turns");
    server.shutdown().await?;
    proxy.await??;
    Ok(())
}
