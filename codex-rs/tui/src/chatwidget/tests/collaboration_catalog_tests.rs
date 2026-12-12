//! Server choices are independent of model refresh and restored task settings.

use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn default_catalog_selection_clears_restored_prompt_and_survives_model_refresh() {
    let (mut chat, _events, _ops) = make_chatwidget_manual(Some("gpt-5.2")).await;
    let restored = CollaborationMode {
        mode: ModeKind::Default,
        settings: Settings {
            model: "gpt-5.2".into(),
            reasoning_effort: Some(ReasoningEffortConfig::Low),
            developer_instructions: Some("stale restored prompt".into()),
        },
    };
    chat.set_effective_collaboration_mode(restored);
    let default = CollaborationModeMask {
        name: "Server default".into(),
        mode: Some(ModeKind::Default),
        model: None,
        reasoning_effort: Some(Some(ReasoningEffortConfig::High)),
        developer_instructions: Some(None),
    };
    Arc::make_mut(&mut chat.model_catalog).collaboration_modes = vec![default.clone()];
    chat.set_collaboration_mask(default.clone());
    let expected = CollaborationMode {
        mode: ModeKind::Default,
        settings: Settings {
            model: "gpt-5.2".into(),
            reasoning_effort: Some(ReasoningEffortConfig::High),
            developer_instructions: None,
        },
    };
    assert_eq!(chat.effective_collaboration_mode(), expected);

    let mut models = chat.model_catalog.try_list_models().unwrap();
    models[0].description = "Refreshed model description".into();
    let request_id = uuid::Uuid::new_v4();
    chat.model_popup_request_id = Some(request_id);
    assert!(chat.on_models_loaded(request_id, Ok(models)));
    assert_eq!(chat.model_catalog.collaboration_modes, vec![default]);
    assert_eq!(chat.effective_collaboration_mode(), expected);
}

#[tokio::test]
async fn unavailable_collaboration_catalog_preserves_restored_default_settings() {
    let (mut chat, _events, mut ops) = make_chatwidget_manual(Some("gpt-5.2")).await;
    Arc::make_mut(&mut chat.model_catalog)
        .collaboration_modes
        .clear();
    let restored = CollaborationMode {
        mode: ModeKind::Default,
        settings: Settings {
            model: "task-model".into(),
            reasoning_effort: Some(ReasoningEffortConfig::Ultra),
            developer_instructions: Some("restored prompt".into()),
        },
    };
    chat.set_effective_collaboration_mode(restored.clone());
    assert_eq!(chat.effective_collaboration_mode(), restored);
    chat.thread_id = Some(ThreadId::new());
    chat.bottom_pane
        .set_composer_text("continue task".into(), Vec::new(), Vec::new());
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    assert_matches!(next_submit_op(&mut ops), Op::UserTurn {
        collaboration_mode: Some(mode), ..
    } if mode == restored);
}

#[tokio::test]
async fn set_model_updates_active_collaboration_mask() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(Some("gpt-5.6-terra")).await;
    let default_mask = collaboration_modes::default_mask(chat.model_catalog.as_ref())
        .expect("expected default collaboration mask");
    chat.set_collaboration_mask(default_mask);

    chat.set_model("gpt-5.6-luna");

    assert_eq!(chat.current_model(), "gpt-5.6-luna");
    assert_eq!(chat.active_collaboration_mode_kind(), ModeKind::Default);
}

#[tokio::test]
async fn set_reasoning_effort_updates_active_collaboration_mask() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(Some("gpt-5.6-terra")).await;
    let default_mask = collaboration_modes::default_mask(chat.model_catalog.as_ref())
        .expect("expected default collaboration mask");
    chat.set_collaboration_mask(default_mask);

    chat.set_reasoning_effort(Some(ReasoningEffortConfig::High));

    assert_eq!(
        chat.current_reasoning_effort(),
        Some(ReasoningEffortConfig::High)
    );
    assert_eq!(chat.active_collaboration_mode_kind(), ModeKind::Default);
}

#[tokio::test]
async fn collab_mode_applies_default_preset() {
    let (mut chat, _rx, mut op_rx) = make_chatwidget_manual(Some("gpt-5.5")).await;
    chat.thread_id = Some(ThreadId::new());

    chat.bottom_pane
        .set_composer_text("hello".to_string(), Vec::new(), Vec::new());
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    match next_submit_op(&mut op_rx) {
        Op::UserTurn {
            collaboration_mode:
                Some(CollaborationMode {
                    mode: ModeKind::Default,
                    ..
                }),
            ..
        } => {}
        other => {
            panic!("expected Op::UserTurn with default collaboration_mode, got {other:?}")
        }
    }

    assert_eq!(chat.active_collaboration_mode_kind(), ModeKind::Default);
    assert_eq!(chat.current_collaboration_mode().mode, ModeKind::Default);
}
