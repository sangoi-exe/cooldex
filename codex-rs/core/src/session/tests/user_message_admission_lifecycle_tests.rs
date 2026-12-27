use super::*;
use crate::user_message_admission::AdmissionTarget;
use crate::user_message_admission::UserMessageAdmission;
use crate::user_message_admission::UserMessageAdmissionError;
use crate::user_message_admission::UserMessageAttachment;
use codex_protocol::openai_models::InputModality;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn recording_checks_the_receiving_environment_including_read_denies() {
    let directory = tempfile::tempdir().unwrap();
    let root = PathUri::from_host_native_path(directory.path()).unwrap();
    let path = directory.path().join("document.pdf");
    std::fs::write(&path, "notes").unwrap();
    for denied in [
        FileSystemPath::Path { path: root.clone() },
        FileSystemPath::GlobPattern {
            pattern: format!("{}/**/*.pdf", directory.path().display()),
        },
        FileSystemPath::GlobPattern {
            pattern: codex_protocol::permissions::project_roots_glob_pattern(std::path::Path::new(
                "**/*.pdf",
            )),
        },
    ] {
        let (session, mut turn, _rx) = make_session_and_context_with_rx().await;
        let mut policy = PermissionProfile::read_only().file_system_sandbox_policy();
        policy.entries.push(FileSystemSandboxEntry::new(
            denied,
            FileSystemAccessMode::Deny,
        ));
        let active = Arc::get_mut(&mut turn).unwrap();
        let mut environment = active.initial_environments.primary().unwrap().clone();
        environment.config_mut().workspace_roots = vec![root.clone()];
        environment.config_mut().permission_profile = PermissionProfileSnapshot::legacy(
            PermissionProfile::from_runtime_permissions(&policy, NetworkSandboxPolicy::Restricted),
        );
        active.initial_environments.environments[0] = TurnEnvironmentState::Ready(environment);
        // An update for the next turn does not grant access to this turn's executor.
        session
            .update_settings(SessionSettingsUpdate {
                permission_profile: Some(PermissionProfile::read_only()),
                ..Default::default()
            })
            .await
            .unwrap();
        let next = session.thread_config_snapshot().await;
        assert_eq!(
            turn.initial_environments.local_environment_cwd().as_ref(),
            Some(next.cwd())
        );
        assert!(
            next.permission_profile
                .file_system_sandbox_policy()
                .can_read_local_path_with_cwd(&path, next.cwd().as_path())
        );
        let input = UserInput::Text {
            text: format!("Attached document: {}", path.display()),
            text_elements: Vec::new(),
        };
        assert_attachment_refused(
            &session,
            &turn,
            &turn.capture_current_model_info(),
            UserMessageAttachment::LocalDocument(path.clone()),
            vec![input],
        )
        .await;
    }
}

#[tokio::test]
async fn recording_rejects_a_photo_and_its_caption_on_a_text_only_step() {
    let (session, turn, _rx) = make_session_and_context_with_rx().await;
    let mut model = turn.capture_current_model_info().model.as_ref().clone();
    model.input_modalities = vec![InputModality::Text];
    let input = vec![
        UserInput::Text { text: "Attached image\ncaption".to_string(), text_elements: Vec::new() },
        UserInput::Image {
            image: ImageReference::Inline {
                image_url: "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==".into(),
            },
            detail: None,
        },
    ];
    assert_attachment_refused(&session, &turn, &model, UserMessageAttachment::Image, input).await;
}

async fn assert_attachment_refused(
    session: &Arc<Session>,
    turn: &Arc<TurnContext>,
    model: &codex_protocol::openai_models::ModelInfo,
    attachment: UserMessageAttachment,
    content: Vec<UserInput>,
) {
    let client_id = "quoted-attachment".to_string();
    let (_guard, mut receipt) = session.pending_user_message_admissions.register(
        turn.sub_id.clone(),
        Some(client_id.clone()),
        AdmissionTarget::Recorded(Some(attachment)),
    );
    let before = raw_history_items(&session.clone_history().await);
    let accepted = session.pending_user_message_admissions.accepts_input(
        &TurnInput::UserInput {
            content,
            client_id: Some(client_id),
            metadata: Default::default(),
        },
        turn,
        model,
        &turn.initial_environments,
    );
    assert!(!accepted);
    assert!(matches!(
        receipt.try_recv(),
        Ok(Err(UserMessageAdmissionError::Admission(_)))
    ));
    assert_eq!(raw_history_items(&session.clone_history().await), before);
}

#[tokio::test]
async fn completing_turn_rejects_pending_persisted_user_message_admission() {
    let (session, turn_context, _rx) = make_session_and_context_with_rx().await;
    let (_guard, admission_rx) = session.pending_user_message_admissions.register(
        turn_context.sub_id.clone(),
        Some("client-message-1".to_string()),
        AdmissionTarget::Persisted,
    );
    session.pending_user_message_admissions.complete(
        &turn_context.sub_id,
        Ok(UserMessageAdmission::Started {
            turn_id: turn_context.sub_id.clone(),
        }),
    );

    session
        .spawn_task(Arc::clone(&turn_context), Vec::new(), CompletingTask)
        .await;

    let error = timeout(Duration::from_secs(2), admission_rx)
        .await
        .expect("task completion should resolve the pending admission")
        .expect("admission waiter should not drop unexpectedly")
        .expect_err("completed turn should reject unpersisted admission");
    assert!(matches!(
        error,
        UserMessageAdmissionError::TaskEndedBeforePersistence
    ));
}

#[tokio::test]
async fn aborting_turn_rejects_pending_persisted_user_message_admission() {
    let (session, turn_context, rx) = make_session_and_context_with_rx().await;
    let client_id = "client-message-1";
    let (_guard, admission_rx) = session.pending_user_message_admissions.register(
        turn_context.sub_id.clone(),
        Some(client_id.to_string()),
        AdmissionTarget::Persisted,
    );
    session.pending_user_message_admissions.complete(
        &turn_context.sub_id,
        Ok(UserMessageAdmission::Started {
            turn_id: turn_context.sub_id.clone(),
        }),
    );

    session
        .spawn_task(
            Arc::clone(&turn_context),
            Vec::new(),
            NeverEndingTask {
                kind: TaskKind::Regular,
                listen_to_cancellation_token: true,
            },
        )
        .await;
    session.abort_all_tasks(TurnAbortReason::Interrupted).await;

    let error = timeout(Duration::from_secs(2), admission_rx)
        .await
        .expect("task abort should resolve the pending admission")
        .expect("admission waiter should not drop unexpectedly")
        .expect_err("aborted turn should reject unpersisted admission");
    assert!(matches!(
        error,
        UserMessageAdmissionError::TaskEndedBeforePersistence
    ));
    assert!(
        session
            .pending_user_message_admissions
            .target(client_id)
            .is_none(),
        "aborted admission should be removed after settling its waiter"
    );

    let successor_turn_id = "successor-after-aborted-admission".to_string();
    let successor_context = session
        .new_turn_with_default_settings(successor_turn_id.clone(), Default::default())
        .await
        .expect("valid work context");
    session
        .spawn_task(successor_context, Vec::new(), CompletingTask)
        .await;
    timeout(Duration::from_secs(2), async {
        loop {
            let event = rx.recv().await.expect("event channel should remain open");
            if matches!(
                event.msg,
                EventMsg::TurnComplete(TurnCompleteEvent { ref turn_id, .. })
                    if turn_id == &successor_turn_id
            ) {
                return;
            }
        }
    })
    .await
    .expect("session should accept and complete later work");
}
