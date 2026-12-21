use super::super::test_support::render_section_cases;
use super::*;
use crate::context::MultiAgentRoleInstructions;
use crate::context::world_state::WorldState;
use crate::context::world_state::test_support::FragmentSectionTestExt as _;
use codex_protocol::models::ResponseItem;
use codex_protocol_test_support::ContentItemTestExt;
use codex_utils_output_truncation::approx_token_count;
use pretty_assertions::assert_eq;

// Merge-safety anchor: mode fixtures construct effective policy snapshots so explanation changes remain part of contextual rendering.
fn state(policy: MultiAgentV2Policy) -> MultiAgentModeState {
    MultiAgentModeState::new(Some(MultiAgentModeInstructions::new(policy, None)))
}

fn state_with_explanation(policy: MultiAgentV2Policy, explanation: &str) -> MultiAgentModeState {
    MultiAgentModeState::new(Some(MultiAgentModeInstructions::new(
        policy,
        Some(explanation),
    )))
}

#[test]
fn snapshots() {
    use PreviousSectionState::Absent;
    use PreviousSectionState::Known;
    use PreviousSectionState::Unknown;

    let inactive = MultiAgentModeState::new(None);
    let explicit = state(MultiAgentV2Policy::ExplicitRequestOnly);
    let proactive = state(MultiAgentV2Policy::Proactive);
    let adaptive = state(MultiAgentV2Policy::Adaptive);
    let explained = state_with_explanation(
        MultiAgentV2Policy::ExplicitRequestOnly,
        "This explains the selected policy.",
    );

    insta::assert_snapshot!(render_section_cases(&[
        (Absent, Absent),
        (Absent, Known(&inactive)),
        (Absent, Known(&explicit)),
        (Known(&explicit), Known(&explicit)),
        (Known(&explicit), Known(&proactive)),
        (Known(&proactive), Known(&inactive)),
        (Known(&explicit), Known(&inactive)),
        (Known(&proactive), Known(&adaptive)),
        (Known(&adaptive), Known(&adaptive)),
        (Known(&adaptive), Known(&inactive)),
        (Known(&explicit), Known(&explained)),
        (Known(&explained), Known(&explicit)),
        (Unknown, Known(&explicit)),
        (Unknown, Known(&inactive)),
    ]));
}

#[test]
fn persisted_mode_is_restored_only_when_missing_from_history() {
    let state = state(MultiAgentV2Policy::Adaptive);
    let retained: ResponseItem = ContextualUserFragment::into(MultiAgentModeInstructions::new(
        MultiAgentV2Policy::Adaptive,
        None,
    ));
    let mut world_state = WorldState::default();
    world_state.add_section(state);
    let snapshot = world_state.render_full().0;

    assert_eq!(
        world_state
            .render_history_fragment_diff(/*previous*/ None, std::slice::from_ref(&retained))
            .1
            .len(),
        1,
    );
    assert_eq!(
        world_state
            .render_history_fragment_diff(Some(&snapshot), &[])
            .1
            .len(),
        1
    );
    assert!(
        world_state
            .render_history_fragment_diff(Some(&snapshot), &[retained])
            .1
            .is_empty()
    );
}

/// Active mode instructions must follow a newly migrated multi-agent usage hint.
#[test]
fn unchanged_mode_is_reemitted_after_usage_hint_migration() {
    let previous = state(MultiAgentV2Policy::Proactive)
        .render_fragment_diff(PreviousSectionState::Absent)
        .0
        .expect("initial policy checkpoint");
    let current =
        state(MultiAgentV2Policy::Proactive).with_usage_hint(&MultiAgentUsageHintState::new(
            MultiAgentRoleInstructions::Configured("Current usage instructions.".to_string()),
        ));

    let instructions = current
        .render_fragment_diff(PreviousSectionState::Known(&previous))
        .1
        .expect("unchanged mode should follow migrated usage instructions");

    assert_eq!(
        instructions.render().expect_text(),
        MultiAgentModeInstructions::new(MultiAgentV2Policy::Proactive, None)
            .render()
            .expect_text()
    );
}

#[test]
fn catalog_role_updates_remain_separate_from_active_mode() {
    let catalog_role = |base: &str| MultiAgentRoleInstructions::Composed {
        base: base.to_string(),
        marked: true,
        omit_update_plan_instructions: false,
        max_concurrency: 2,
        wait_agent_enabled: false,
        expose_model_overrides: false,
    };
    let previous_hint = MultiAgentUsageHintState::new(catalog_role("Previous role."));
    let previous_mode = state(MultiAgentV2Policy::Proactive).with_usage_hint(&previous_hint);
    let mut previous = WorldState::default();
    previous.add_section(previous_hint);
    previous.add_section(previous_mode);
    let (previous_snapshot, previous_fragments) = previous.render_full_fragments();
    let history = previous_fragments
        .into_iter()
        .map(ContextualUserFragment::into_boxed_response_item)
        .collect::<Vec<_>>();

    let current_role = catalog_role("Current role.");
    let current_hint = MultiAgentUsageHintState::new(current_role.clone());
    let current_mode = state(MultiAgentV2Policy::Proactive).with_usage_hint(&current_hint);
    let mut current = WorldState::default();
    current.add_section(current_hint);
    current.add_section(current_mode);

    let updates = crate::context_manager::updates::merge_world_state_updates(
        current
            .render_history_diff(Some(&previous_snapshot), &history)
            .1,
    );
    let expected_mode = MultiAgentModeInstructions::new(MultiAgentV2Policy::Proactive, None);
    assert_eq!(
        updates,
        vec![
            ContextualUserFragment::into(current_role.with_metadata(
                codex_protocol::models::ContentItemMetadata::tool(/*namespace*/ None)
            )),
            ContextualUserFragment::into(expected_mode.with_metadata(
                codex_protocol::models::ContentItemMetadata::tool(/*namespace*/ None)
            )),
        ],
    );
}

// Merge-safety anchor: an explanation must fit alongside the complete policy in the same tagged 400-token message.
#[test]
fn adaptive_explanation_is_bounded_before_snapshot_and_rendering() {
    let explained = state_with_explanation(
        MultiAgentV2Policy::Adaptive,
        "long explanation ".repeat(1_000).as_str(),
    );
    let (snapshot, fragment) = explained.render_fragment_diff(PreviousSectionState::Absent);
    let snapshot = snapshot.expect("explained mode should update its snapshot");
    let explanation = snapshot.explanation.expect("bounded explanation");
    let rendered = fragment
        .expect("explained mode should render")
        .render()
        .expect_text();
    assert!(rendered.contains("You may delegate without an explicit request"));
    assert!(rendered.contains("not a reason by itself to delegate."));
    assert!(rendered.contains(&explanation));
    assert!(approx_token_count(&rendered) <= 400);
}
