use super::*;
use crate::config::AgentRoleConfig;
use codex_protocol::openai_models::ModelServiceTier;
use codex_utils_absolute_path::AbsolutePathBuf;
use pretty_assertions::assert_eq;
use std::fs;
use tempfile::TempDir;

fn model_preset(model: &str, multi_agent_version: MultiAgentVersion) -> ModelPreset {
    ModelPreset {
        id: model.to_string(),
        model: model.to_string(),
        display_name: model.to_string(),
        description: format!("{model} description"),
        model_specialty: None,
        default_reasoning_effort: ReasoningEffort::Medium,
        supported_reasoning_efforts: vec![ReasoningEffortPreset {
            effort: ReasoningEffort::Medium,
            description: "Balanced".to_string(),
        }],
        supports_personality: false,
        additional_speed_tiers: Vec::new(),
        service_tiers: vec![ModelServiceTier {
            id: "priority".to_string(),
            name: "Fast".to_string(),
            description: "1.5x speed, increased usage".to_string(),
        }],
        default_service_tier: None,
        available_access_programs: None,
        is_default: false,
        upgrade: None,
        show_in_picker: true,
        multi_agent_version: Some(multi_agent_version),
        availability_nux: None,
        supported_in_api: true,
        input_modalities: Vec::new(),
    }
}

fn available_models() -> Vec<ModelPreset> {
    vec![
        model_preset("visible-model", MultiAgentVersion::V2),
        model_preset("legacy-model", MultiAgentVersion::V1),
        model_preset("disabled-model", MultiAgentVersion::Disabled),
    ]
}

fn unavailable_model_error(requested_model: &str) -> String {
    format!(
        "Unknown model `{requested_model}` for spawn_agent. Available models: visible-model, legacy-model"
    )
}

#[test]
fn spawn_agent_model_selection_rejects_unknown_model() {
    assert_eq!(
        find_spawn_agent_model_name(&available_models(), "unknown-model", MultiAgentVersion::V2),
        Err(unavailable_model_error("unknown-model"))
    );
}

#[test]
fn spawn_agent_model_selection_rejects_disabled_model() {
    assert_eq!(
        find_spawn_agent_model_name(&available_models(), "disabled-model", MultiAgentVersion::V2),
        Err(unavailable_model_error("disabled-model"))
    );
}

#[tokio::test]
async fn fresh_spawn_clears_sender_role_daybreak_policy_but_full_history_retains_it() {
    for policy in [Some(false), Some(true)] {
        let (session, mut turn) = crate::session::tests::make_session_and_context().await;
        std::sync::Arc::make_mut(&mut turn.config).agent_role_daybreak = policy;
        let step_context =
            crate::session::step_context::StepContext::for_test(std::sync::Arc::new(turn));
        for full_history_fork in [false, true] {
            let prepared = prepare_agent_spawn_config(
                &session,
                &step_context,
                SpawnConfigOptions {
                    version: SpawnConfigVersion::V1,
                    full_history_fork,
                    role_name: None,
                    model: None,
                    reasoning_effort: None,
                },
            )
            .await
            .expect("prepare child config");
            assert_eq!(
                prepared.config.agent_role_daybreak,
                if full_history_fork { policy } else { None }
            );
        }
    }
}

fn spawn_options(
    version: SpawnConfigVersion,
    full_history_fork: bool,
    role_name: Option<&str>,
) -> SpawnConfigOptions<'_> {
    SpawnConfigOptions {
        version,
        full_history_fork,
        role_name,
        model: None,
        reasoning_effort: None,
    }
}

#[tokio::test]
async fn fresh_v2_uses_default_role_then_global_without_leaking_to_descendants() {
    let home = TempDir::new().expect("create temp dir");
    fs::write(home.path().join("role.md"), "Role child instructions")
        .expect("write role instructions");
    let role_path = home.path().join("default-role.toml");
    fs::write(
        &role_path,
        "[features.multi_agent_v2]\nsubagent_instructions_file = \"role.md\"",
    )
    .expect("write default role");
    let (session, mut turn) = crate::session::tests::make_session_and_context().await;
    let parent_base = session.get_base_instructions().await;
    let config = Arc::make_mut(&mut turn.config);
    config.codex_home = AbsolutePathBuf::from_absolute_path(home.path()).expect("absolute home");
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("enable V2");
    config.multi_agent_v2.subagent_instructions = Some(Arc::from("Global child instructions"));
    config.agent_roles.insert(
        DEFAULT_ROLE_NAME.to_string(),
        AgentRoleConfig {
            config_file: Some(role_path),
            ..Default::default()
        },
    );
    let step = crate::session::step_context::StepContext::for_test(Arc::new(turn));

    let role_child = prepare_agent_spawn_config(
        &session,
        &step,
        spawn_options(SpawnConfigVersion::V2, false, None),
    )
    .await
    .expect("prepare default-role child");
    assert_eq!(role_child.role_name.as_deref(), Some(DEFAULT_ROLE_NAME));
    assert_eq!(
        role_child.config.base_instructions.as_deref(),
        Some("Role child instructions")
    );
    assert_eq!(
        role_child.config.base_instructions_provenance,
        Some(BaseInstructionsProvenance::Custom)
    );
    assert_eq!(
        role_child
            .config
            .multi_agent_v2
            .subagent_instructions
            .as_deref(),
        Some("Global child instructions")
    );

    let sibling = prepare_agent_spawn_config(
        &session,
        &step,
        spawn_options(SpawnConfigVersion::V2, false, Some("worker")),
    )
    .await
    .expect("prepare sibling without role instructions");
    assert_eq!(
        sibling.config.base_instructions.as_deref(),
        Some("Global child instructions")
    );
    assert_eq!(
        step.turn
            .config
            .multi_agent_v2
            .subagent_instructions
            .as_deref(),
        Some("Global child instructions")
    );
    assert_eq!(session.get_base_instructions().await, parent_base);

    let (child_session, mut child_turn) = crate::session::tests::make_session_and_context().await;
    child_turn.config = Arc::new(role_child.config);
    let child_step = crate::session::step_context::StepContext::for_test(Arc::new(child_turn));
    let descendant = prepare_agent_spawn_config(
        &child_session,
        &child_step,
        spawn_options(SpawnConfigVersion::V2, false, Some("worker")),
    )
    .await
    .expect("prepare descendant without role instructions");
    assert_eq!(
        descendant.config.base_instructions.as_deref(),
        Some("Global child instructions")
    );

    for (version, full_history_fork) in [
        (SpawnConfigVersion::V1, false),
        (SpawnConfigVersion::V2, true),
    ] {
        let inherited = prepare_agent_spawn_config(
            &session,
            &step,
            spawn_options(version, full_history_fork, None),
        )
        .await
        .expect("prepare inherited-base child");
        assert_eq!(
            inherited.config.base_instructions.as_deref(),
            Some(parent_base.text.as_str())
        );
        assert_eq!(
            inherited.config.base_instructions_provenance,
            parent_base.provenance
        );
    }
}

#[tokio::test]
async fn fresh_v2_without_role_or_global_snapshot_uses_selected_model_base() {
    let (session, mut turn) = crate::session::tests::make_session_and_context().await;
    Arc::make_mut(&mut turn.config)
        .multi_agent_v2
        .subagent_instructions = None;
    let step = crate::session::step_context::StepContext::for_test(Arc::new(turn));

    let child = prepare_agent_spawn_config(
        &session,
        &step,
        spawn_options(SpawnConfigVersion::V2, false, None),
    )
    .await
    .expect("prepare model-default child");

    assert!(
        child
            .config
            .base_instructions
            .as_ref()
            .is_some_and(|base| !base.is_empty())
    );
    assert_eq!(
        child.config.base_instructions_provenance,
        Some(BaseInstructionsProvenance::Model {
            model: child.config.model.expect("selected child model"),
        })
    );
}

#[tokio::test]
async fn role_snapshot_survives_reasoning_validation_early_returns() {
    let home = TempDir::new().expect("create temp dir");
    fs::write(home.path().join("role.md"), "Role child instructions")
        .expect("write role instructions");
    let (session, turn) = crate::session::tests::make_session_and_context().await;
    for (role_model, reasoning_effort) in [
        (None, Some(ReasoningEffort::High)),
        (Some("uncatalogued-role-test-model"), None),
        (
            Some("uncatalogued-role-test-model"),
            Some(ReasoningEffort::High),
        ),
    ] {
        let role_path = home.path().join("role.toml");
        let model_line = role_model.map_or(String::new(), |model| format!("model = \"{model}\"\n"));
        fs::write(
            &role_path,
            format!(
                "{model_line}[features.multi_agent_v2]\nsubagent_instructions_file = \"role.md\""
            ),
        )
        .expect("write role");
        let mut config = (*turn.config).clone();
        config.codex_home =
            AbsolutePathBuf::from_absolute_path(home.path()).expect("absolute home");
        config
            .features
            .enable(Feature::MultiAgentV2)
            .expect("enable V2");
        config.model = Some("parent-model".to_string());
        config.model_reasoning_effort = reasoning_effort;
        config.multi_agent_v2.subagent_instructions = Some(Arc::from("Global child instructions"));
        config.agent_roles.insert(
            "custom".to_string(),
            AgentRoleConfig {
                config_file: Some(role_path),
                ..Default::default()
            },
        );

        let snapshot = apply_spawn_agent_role(&session, &mut config, Some("custom"))
            .await
            .expect("role should apply");

        assert_eq!(snapshot.as_deref(), Some("Role child instructions"));
        assert_eq!(
            config.multi_agent_v2.subagent_instructions.as_deref(),
            Some("Global child instructions")
        );
        if role_model.is_some() && config.model_reasoning_effort.is_some() {
            let model_info = session
                .services
                .models_manager
                .get_model_info(
                    "uncatalogued-role-test-model",
                    &config.to_models_manager_config(),
                )
                .await;
            assert_eq!(model_info.origin, ModelOrigin::Synthetic);
        }
    }
}
