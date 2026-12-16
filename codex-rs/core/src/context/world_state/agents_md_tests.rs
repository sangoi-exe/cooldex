use super::super::PreviousSectionState;
use super::super::test_support::render_section_cases;
use super::*;

#[test]
fn compact_removal_preserves_other_suffix_parts_and_live_sections() {
    use super::super::WorldState;
    use super::super::WorldStateSnapshot;
    use codex_context_fragments::AnnotatedContent;
    use codex_context_fragments::message_from_parts;
    use codex_protocol::models::ContentItemKind;
    use codex_protocol::models::ContentItemMetadata;
    use serde_json::json;

    let old = LoadedAgentsMd::from_text_for_testing("retired");
    let mut cutoff = WorldState::default();
    cutoff.add_section(AgentsMdState::new(Some(&old)));
    let (rendered, updates) = cutoff.render_compacted(&AgentsMdState::default());
    assert!(updates.is_empty());
    let live = json!({"agents_md": {"text": "later"}, "other": {"live": true}});
    let baseline =
        WorldStateSnapshot::from(live.as_object().unwrap()).with_rendered_agents_md(rendered);
    assert_eq!(
        serde_json::Value::Object(baseline.into_object()),
        json!({"agents_md": {}, "other": {"live": true}})
    );

    let (_, instructions) = old
        .contextual_user_fragment()
        .render_fragment()
        .into_parts();
    let human = AnnotatedContent::from_parts(
        instructions.content().clone(),
        ContentItemKind("user.text".to_string()),
        ContentItemMetadata::user(),
    );
    let environment = AnnotatedContent::text(
        "live environment",
        ContentItemKind("environments.environment_context".to_string()),
        ContentItemMetadata::harness(),
    );
    let mut mixed = message_from_parts(
        "user",
        vec![human.clone(), instructions.clone(), environment.clone()],
    );
    assert!(UserInstructions::retain_other_parts(&mut mixed));
    assert_eq!(mixed, message_from_parts("user", vec![human, environment]));
    let mut only = message_from_parts("user", vec![instructions]);
    assert!(!UserInstructions::retain_other_parts(&mut only));
}

#[test]
fn snapshots() {
    use PreviousSectionState::Absent;
    use PreviousSectionState::Known;
    use PreviousSectionState::Unknown;

    let empty = AgentsMdState::default();
    let project_formatter = LoadedAgentsMd::from_text_for_testing("use the project formatter");
    let project_formatter = AgentsMdState::new(Some(&project_formatter));
    let old = LoadedAgentsMd::from_text_for_testing("old instructions");
    let old = AgentsMdState::new(Some(&old));
    let new = LoadedAgentsMd::from_text_for_testing("new instructions");
    let new = AgentsMdState::new(Some(&new));

    insta::assert_snapshot!(render_section_cases(&[
        (Absent, Absent),
        (Absent, Known(&empty)),
        (Absent, Known(&project_formatter)),
        (Known(&project_formatter), Known(&project_formatter)),
        (Known(&old), Known(&new)),
        (Known(&new), Known(&empty)),
        (Unknown, Known(&new)),
        (Unknown, Known(&empty)),
    ]));
}
