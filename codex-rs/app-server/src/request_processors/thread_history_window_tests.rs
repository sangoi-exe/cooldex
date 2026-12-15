use super::*;
use codex_app_server_protocol::ThreadHistoryBuilder;
use codex_protocol::protocol::AgentMessageEvent;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::TurnCompleteEvent;
use codex_protocol::protocol::TurnStartedEvent;
use codex_protocol::protocol::UserMessageEvent;
use codex_protocol::protocol::WebSearchBeginEvent;
use pretty_assertions::assert_eq;

fn position(offset: u64) -> Option<RolloutBytePosition> {
    Some(RolloutBytePosition {
        rollout_id: ThreadId::from_u128(1),
        byte_offset: offset,
    })
}

fn start(id: &str) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::TurnStarted(TurnStartedEvent {
        turn_attribution: None,
        turn_id: id.into(),
        root_turn_id: None,
        trace_id: None,
        started_at: None,
        model_context_window: None,
        collaboration_mode_kind: Default::default(),
    }))
}

fn complete(id: &str) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::TurnComplete(TurnCompleteEvent {
        root_turn_id: None,
        turn_id: id.into(),
        started_at: None,
        last_agent_message: None,
        error: None,
        completed_at: None,
        duration_ms: None,
        time_to_first_token_ms: None,
    }))
}

fn user(message: &str) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::UserMessage(UserMessageEvent {
        message: message.into(),
        ..Default::default()
    }))
}

fn agent(message: &str) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::AgentMessage(AgentMessageEvent {
        message: message.into(),
        phase: None,
        memory_citation: None,
        delivery: None,
        questions: None,
    }))
}

#[test]
fn active_cut_excludes_source_slots_and_keeps_post_cut_generated_ids() {
    let mut builder = ThreadHistoryBuilder::new();
    for (event, birth) in [
        (start("turn"), position(1)),
        (user("before"), position(10)),
        (
            RolloutItem::EventMsg(EventMsg::WebSearchBegin(WebSearchBeginEvent {
                call_id: "search".into(),
            })),
            position(20),
        ),
        (agent("after"), position(70)),
    ] {
        builder.handle_rollout_item(&event, birth);
    }
    let snapshot = builder.active_turn_snapshot_with_births().unwrap();
    let rollout_id = ThreadId::from_u128(1);
    let checkpoint = ThreadHistoryCheckpoint {
        rollout_id,
        byte_offset: 50,
        ordinal: None,
    };
    let exclusions =
        active_exclusions(Some(&snapshot), Some(checkpoint), Some(rollout_id)).unwrap();
    assert_eq!(
        exclusions,
        [ThreadHistoryExcludedItem {
            rollout_id,
            turn_id: "turn".into(),
            item_id: "search".into()
        }]
    );
    let mut window = ThreadHistoryWindow {
        checkpoint: Some(checkpoint),
        excluded_items: exclusions,
    };
    window.excluded_items.push(ThreadHistoryExcludedItem {
        rollout_id,
        turn_id: "turn".into(),
        item_id: "item-2".into(),
    });
    let filtered = filter_snapshot(snapshot.clone(), &window, Some(rollout_id)).unwrap();
    assert_eq!(
        filtered
            .items
            .iter()
            .map(|item| item.id())
            .collect::<Vec<_>>(),
        ["item-2"]
    );
    let beginning = filter_snapshot(
        snapshot.clone(),
        &ThreadHistoryWindow::default(),
        Some(rollout_id),
    )
    .unwrap();
    assert_eq!(beginning, snapshot.turn);
}

#[test]
fn live_births_are_compared_only_within_their_source() {
    let current = ThreadId::from_u128(1);
    let ancestor = ThreadId::from_u128(2);
    let checkpoint = ThreadHistoryCheckpoint {
        rollout_id: ancestor,
        byte_offset: 999,
        ordinal: Some(5),
    };
    assert!(!born_before_checkpoint(position(1), checkpoint, Some(current)).unwrap());
    assert!(born_before_checkpoint(position(1), checkpoint, Some(ancestor)).is_err());
    assert!(born_before_checkpoint(None, checkpoint, Some(current)).is_err());
}

#[test]
fn filtered_in_progress_turn_keeps_its_empty_shell() {
    let mut builder = ThreadHistoryBuilder::new();
    builder.handle_rollout_item(&start("turn"), position(1));
    builder.handle_rollout_item(&user("before"), position(10));
    let snapshot = builder.active_turn_snapshot_with_births().unwrap();
    let rollout_id = ThreadId::from_u128(1);
    let window = ThreadHistoryWindow {
        checkpoint: Some(ThreadHistoryCheckpoint {
            rollout_id,
            byte_offset: 50,
            ordinal: None,
        }),
        excluded_items: Vec::new(),
    };
    let turn = filter_active_snapshot(Some(snapshot), &window, Some(rollout_id))
        .unwrap()
        .expect("in-progress shell");
    assert!(turn.items.is_empty());
    assert_eq!(turn.status, TurnStatus::InProgress);
}

#[test]
fn fixed_beginning_keeps_an_empty_completed_live_turn() {
    let mut builder = ThreadHistoryBuilder::new();
    builder.handle_rollout_item(&start("turn"), position(1));
    builder.handle_rollout_item(&complete("turn"), position(2));
    let snapshot = builder.active_turn_snapshot_with_births().unwrap();
    let beginning = filter_active_snapshot(
        Some(snapshot.clone()),
        &ThreadHistoryWindow::default(),
        Some(ThreadId::from_u128(1)),
    )
    .unwrap();
    assert_eq!(beginning, Some(snapshot.turn));
}
