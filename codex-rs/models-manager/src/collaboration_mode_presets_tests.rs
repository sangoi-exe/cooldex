use super::*;
use pretty_assertions::assert_eq;

#[test]
fn only_default_preset_is_available() {
    let presets = builtin_collaboration_mode_presets();
    let [default] = presets.as_slice() else {
        panic!("expected only the Default preset");
    };
    assert_eq!(default.name, ModeKind::Default.display_name());
    assert_eq!(default.mode, Some(ModeKind::Default));
    assert_eq!(default.model, None);
    assert_eq!(default.reasoning_effort, None);
}

#[test]
fn default_mode_instructions_follow_user_input_tool_availability() {
    let presets = builtin_collaboration_mode_presets();
    let default_instructions = presets[0]
        .developer_instructions
        .as_ref()
        .expect("default preset should include instructions")
        .as_ref()
        .expect("default instructions should be set");

    assert!(default_instructions.contains(
        "Use the `request_user_input` tool only when it is listed in the available tools"
    ));
    assert!(
        default_instructions.contains("Ask the user directly with one concise plain-text question")
    );
    assert!(!default_instructions.contains("Plan mode"));
}
