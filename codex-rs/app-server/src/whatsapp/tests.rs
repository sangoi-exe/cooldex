use super::*;
use codex_protocol::items::AgentMessageItem;
use codex_protocol::items::AsyncUserInputQuestion;
use codex_protocol::items::FunctionCallOutputItem;
use codex_protocol::items::ReasoningItem;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::models::MessagePhase;
use codex_protocol::user_input::MAX_USER_INPUT_TEXT_CHARS;
use codex_protocol::user_input::UserInput;
use codex_wpp_server::QuestionRef;
use pretty_assertions::assert_eq;

fn message(phase: Option<MessagePhase>) -> TurnItem {
    TurnItem::AgentMessage(AgentMessageItem {
        id: "item-a".into(),
        content: vec![AgentMessageContent::Text {
            text: "assistant text".into(),
        }],
        phase,
        memory_citation: None,
        delivery: None,
        questions: None,
    })
}

fn attached_thread_with_source(source: &Source) -> ExtensionData {
    let thread = ExtensionData::new("thread-a");
    thread.insert(ThreadPublication::new(
        source,
        Path::new("/home/me/workspace"),
        true,
    ));
    thread
}

fn attached_thread() -> ExtensionData {
    attached_thread_with_source(&Source::Lead)
}

fn answer() -> Answer {
    Answer {
        publisher_id: "publisher-a".into(),
        thread_id: "thread-a".into(),
        turn_id: "turn-a".into(),
        item_id: "item-a".into(),
        question: None,
        attachment: None,
        text: "  human reply  ".into(),
        whatsapp_id: "wa-reply-id".into(),
    }
}

fn question_reply_payload(text: &str) -> serde_json::Value {
    let json = text
        .strip_prefix("<send_user_message_question_reply>\n")
        .unwrap()
        .strip_suffix("\n</send_user_message_question_reply>")
        .unwrap();
    serde_json::from_str(json).unwrap()
}

#[tokio::test]
async fn configured_channel_remains_available_when_disabled() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.toml"),
        "[whatsapp]\ntarget_number = '+15551234567'\nchromium_path = '/usr/bin/chromium'\nenabled = false\n",
    )?;
    let config = codex_core::config::ConfigBuilder::default()
        .codex_home(home.path().to_path_buf())
        .loader_overrides(codex_config::LoaderOverrides::without_managed_config_for_tests())
        .without_project_context()
        .observe_user_config(true)
        .build()
        .await?;
    let paths = Arg0DispatchPaths {
        codex_self_exe: Some(std::env::current_exe()?.canonicalize()?),
        ..Default::default()
    };
    assert!(prepare(&config, &paths).unwrap().is_some());
    Ok(())
}

#[test]
fn source_filter_uses_spawn_and_thread_classification() {
    let child = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: ThreadId::new(),
        depth: 1,
        agent_path: None,
        agent_nickname: Some("researcher".into()),
        agent_role: Some("scout".into()),
    });
    assert_eq!(
        eligible_source(&SessionSource::Unknown, None),
        Some(Source::Lead)
    );
    assert_eq!(
        eligible_source(&SessionSource::Cli, Some(&ThreadSource::User)),
        Some(Source::Lead)
    );
    let source = eligible_source(&child, Some(&ThreadSource::Subagent)).unwrap();
    assert_eq!(eligible_source(&child, None).as_ref(), Some(&source));
    assert_eq!(
        sender_label(&source, Path::new("/home/me/my-repo")),
        "Agent researcher (scout) · my-repo"
    );
    assert_eq!(
        eligible_source(&SessionSource::SubAgent(SubAgentSource::Compact), None),
        None
    );
    assert_eq!(
        eligible_source(
            &SessionSource::SubAgent(SubAgentSource::Other("internal".into())),
            None,
        ),
        None
    );
    assert_eq!(
        eligible_source(
            &SessionSource::Cli,
            Some(&ThreadSource::Feature("thread_title".into())),
        ),
        None
    );
    assert_eq!(
        eligible_source(&SessionSource::Unknown, Some(&ThreadSource::Subagent)),
        None
    );
    assert_eq!(
        eligible_source(
            &SessionSource::Internal(
                codex_protocol::protocol::InternalSessionSource::MemoryConsolidation
            ),
            None,
        ),
        None
    );
}

#[test]
fn completed_assistant_text_preserves_kind_and_excludes_other_items() {
    let thread = attached_thread();
    let turn = ExtensionData::new("turn-a");
    let publication = thread.get::<ThreadPublication>().unwrap();
    for (phase, delivery, kind) in [
        (None, None, TextKind::Unphased),
        (Some(MessagePhase::Commentary), None, TextKind::Update),
        (Some(MessagePhase::PartialAnswer), None, TextKind::Update),
        (Some(MessagePhase::FinalAnswer), None, TextKind::Final),
        (
            Some(MessagePhase::FinalAnswer),
            Some(AgentMessageDelivery::Async),
            TextKind::Update,
        ),
    ] {
        let mut value = message(phase);
        let TurnItem::AgentMessage(item) = &mut value else {
            unreachable!()
        };
        item.delivery = delivery;
        assert_eq!(
            messages_for_item(&thread, &turn, &value),
            vec![Message {
                publisher_id: publication.publisher_id.clone(),
                thread_id: "thread-a".into(),
                turn_id: "turn-a".into(),
                item_id: "item-a".into(),
                sender: "Lead · workspace".into(),
                origin: PublicationOrigin::Lead,
                accepts_direct_input: true,
                body: MessageBody::Text {
                    kind,
                    text: "assistant text".into(),
                },
            }]
        );
    }
    let reasoning = TurnItem::Reasoning(ReasoningItem {
        id: "r".into(),
        summary_text: vec!["secret".into()],
        raw_content: vec![],
    });
    assert!(messages_for_item(&thread, &turn, &reasoning).is_empty());
    assert!(messages_for_item(&ExtensionData::new("excluded"), &turn, &message(None)).is_empty());
    let mut empty = message(None);
    let TurnItem::AgentMessage(item) = &mut empty else {
        unreachable!()
    };
    item.content = vec![AgentMessageContent::Text {
        text: String::new(),
    }];
    assert!(messages_for_item(&thread, &turn, &empty).is_empty());
    let TurnItem::AgentMessage(item) = &mut empty else {
        unreachable!()
    };
    item.content = vec![AgentMessageContent::Text {
        text: " ".to_string(),
    }];
    assert_eq!(
        messages_for_item(&thread, &turn, &empty)[0].body,
        MessageBody::Text {
            kind: TextKind::Unphased,
            text: " ".into(),
        }
    );
}

#[test]
fn question_items_publish_one_quote_each_without_flattened_message() {
    let thread = attached_thread();
    let turn = ExtensionData::new("turn-a");
    let mut value = message(Some(MessagePhase::FinalAnswer));
    let TurnItem::AgentMessage(item) = &mut value else {
        unreachable!()
    };
    item.delivery = Some(AgentMessageDelivery::Async);
    item.questions = Some(vec![
        AsyncUserInputQuestion {
            title: "First?".into(),
            options: Some(vec!["Yes".into(), "No".into()]),
        },
        AsyncUserInputQuestion {
            title: "Second?".into(),
            options: None,
        },
    ]);
    let actual = messages_for_item(&thread, &turn, &value);
    assert_eq!(actual.len(), 2);
    assert_eq!(
        actual[0].body,
        MessageBody::Question {
            index: 0,
            title: "First?".into(),
            options: vec!["Yes".into(), "No".into()]
        }
    );
    assert_eq!(
        actual[1].body,
        MessageBody::Question {
            index: 1,
            title: "Second?".into(),
            options: vec![]
        }
    );
    assert!(actual.iter().all(|message| message.item_id == "item-a"
        && message.turn_id == "turn-a"
        && message.origin == PublicationOrigin::Lead));
    let TurnItem::AgentMessage(item) = &mut value else {
        unreachable!()
    };
    item.questions = Some(vec![]);
    assert!(messages_for_item(&thread, &turn, &value).is_empty());
}

#[test]
fn spawned_assistant_text_and_questions_keep_origin_without_publishing_work_logs() {
    let child = SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id: ThreadId::new(),
        depth: 1,
        agent_path: None,
        agent_nickname: Some("researcher".into()),
        agent_role: Some("scout".into()),
    });
    let source = eligible_source(&child, Some(&ThreadSource::Subagent)).unwrap();
    let thread = attached_thread_with_source(&source);
    let turn = ExtensionData::new("turn-a");
    let text = messages_for_item(&thread, &turn, &message(Some(MessagePhase::Commentary)));
    assert_eq!(text.len(), 1);
    assert_eq!(text[0].sender, "Agent researcher (scout) · workspace");
    assert_eq!(text[0].origin, PublicationOrigin::Subagent);
    assert_eq!(
        text[0].body,
        MessageBody::Text {
            kind: TextKind::Update,
            text: "assistant text".into(),
        }
    );

    let mut question = message(None);
    let TurnItem::AgentMessage(item) = &mut question else {
        unreachable!()
    };
    item.questions = Some(vec![AsyncUserInputQuestion {
        title: "Continue?".into(),
        options: None,
    }]);
    let questions = messages_for_item(&thread, &turn, &question);
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].origin, PublicationOrigin::Subagent);
    assert_eq!(
        questions[0].body,
        MessageBody::Question {
            index: 0,
            title: "Continue?".into(),
            options: vec![],
        }
    );

    let work_log = TurnItem::FunctionCallOutput(FunctionCallOutputItem {
        id: "tool-output".into(),
        name: "tool".into(),
        namespace: None,
        output: FunctionCallOutputBody::Text("internal work log".into()),
    });
    assert!(messages_for_item(&thread, &turn, &work_log).is_empty());
}

#[test]
fn quoted_question_uses_tui_identity_and_human_input_source() {
    let mut answer = answer();
    answer.question = Some(QuestionRef {
        index: 1,
        title: "Choose?".into(),
    });
    let request = answer_request(&answer, None).unwrap();
    assert_eq!(
        request.input_source,
        Some(TurnInputSource::AsyncQuestionAnswer)
    );
    let TurnInput::UserInput { content, client_id } = request.input else {
        panic!("expected user input")
    };
    assert_eq!(client_id.as_deref(), Some("wa-reply-id"));
    let [UserInput::Text { text, .. }] = content.as_slice() else {
        panic!("expected text")
    };
    assert_eq!(
        question_reply_payload(text),
        serde_json::json!([{
            "answer": "human reply", "question": "Choose?",
            "questionItemId": "[\"request_user_input_async\",\"item-a\",1]",
        }])
    );
}

#[test]
fn plain_quote_is_ordinary_input_and_rendered_input_limit_is_enforced() {
    let mut answer = answer();
    let request = answer_request(&answer, None).unwrap();
    assert_eq!(request.input_source, None);
    let TurnInput::UserInput { content, .. } = request.input else {
        panic!("expected user input")
    };
    assert!(matches!(&content[..], [UserInput::Text { text, .. }] if text == "  human reply  "));
    answer.text = "a".repeat(MAX_USER_INPUT_TEXT_CHARS + 1);
    assert!(answer_request(&answer, None).is_err());
    answer.text = "a".repeat(MAX_USER_INPUT_TEXT_CHARS);
    answer.question = Some(QuestionRef {
        index: 0,
        title: "Question?".into(),
    });
    assert!(
        answer_request(&answer, None).is_err(),
        "rendered envelope counts toward the native limit"
    );
    answer.text = " \n ".into();
    assert!(answer_request(&answer, None).is_err());
}

pub(super) fn install_publisher(thread: &codex_core::CodexThread) -> String {
    let publication = ThreadPublication::new(&Source::Lead, Path::new("/workspace"), true);
    let id = publication.publisher_id.clone();
    thread.thread_extension_data().insert(publication);
    id
}

// Let the actual bridge finish routing while the turn is gated, without waiting for recording.
pub(super) async fn route_while_gated(
    manager: Weak<ThreadManager>,
    config_manager: ConfigManager,
    admission: TurnAdmission,
    answer: Answer,
) -> anyhow::Result<impl Future<Output = anyhow::Result<()>>> {
    let mut active = admission.subscribe_active();
    let mut reply = Box::pin(admit_answer(manager, config_manager, admission, answer));
    tokio::select! {
        result = &mut reply => anyhow::bail!("reply settled before recording: {result:?}"),
        result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            active.changed().await?;
            active.wait_for(|count| *count == 0).await?;
            anyhow::Ok(())
        }) => result??,
    }
    Ok(reply)
}

#[derive(Default)]
pub(super) struct StartupGate {
    pub(super) entered: tokio::sync::Notify,
    pub(super) release: tokio::sync::Notify,
}

impl TurnLifecycleContributor for StartupGate {
    fn turn_start_phase(&self, _: &ExtensionData) -> codex_extension_api::TurnStartPhase {
        codex_extension_api::TurnStartPhase::RegularTaskStart
    }

    fn on_turn_start<'a>(
        &'a self,
        _: codex_extension_api::TurnStartInput<'a>,
    ) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            self.entered.notify_one();
            self.release.notified().await;
        })
    }
}

#[tokio::test]
async fn question_replies_from_one_turn_start_then_steer_the_newer_turn() -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let startup = Arc::new(StartupGate::default());
    let mut registry = codex_extension_api::ExtensionRegistryBuilder::new();
    registry.turn_lifecycle_contributor(startup.clone());
    let server = app_test_support::create_mock_responses_server_repeating_assistant("Done").await;
    let test = core_test_support::test_codex::test_codex()
        .with_extensions(Arc::new(registry.build()))
        .build_with_environment(
            &server,
            core_test_support::test_codex::TestEnv::local().await?,
        )
        .await?;
    test.codex
        .thread_extension_data()
        .get_or_init(Documents::default);
    let manager = Arc::downgrade(&test.thread_manager);
    let config_manager =
        ConfigManager::without_managed_config_for_tests(test.config.codex_home.to_path_buf());
    let admission = TurnAdmission::default();
    let publisher_id = install_publisher(&test.codex);
    let question_answer = |index, title: &str, text: &str, whatsapp_id: &str| Answer {
        publisher_id: publisher_id.clone(),
        thread_id: test.session_configured.thread_id.to_string(),
        turn_id: "already-finished-turn".into(),
        item_id: "item-a".into(),
        question: Some(QuestionRef {
            index,
            title: title.into(),
        }),
        text: text.into(),
        attachment: None,
        whatsapp_id: whatsapp_id.into(),
    };
    let mut first = question_answer(0, "First?", "", "wa-first");
    first.attachment = Some(codex_wpp_server::Attachment {
        kind: codex_wpp_server::AttachmentKind::Document,
        filename: Some("notes.txt".into()),
        data_base64: "bm90ZXM=".into(),
    });
    let first_receipt = route_while_gated(
        manager.clone(),
        config_manager.clone(),
        admission.clone(),
        first,
    )
    .await?;
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        startup.entered.notified(),
    )
    .await?;
    let active_turn = test.codex.installed_turn_id().await.expect("active turn");
    assert_ne!(active_turn, "already-finished-turn");

    let mut second = question_answer(1, "Second?", "second answer", "wa-second");
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
    second.attachment = Some(codex_wpp_server::Attachment {
        kind: codex_wpp_server::AttachmentKind::Image,
        filename: None,
        data_base64: png.into(),
    });
    let second_receipt = route_while_gated(manager, config_manager, admission, second).await?;
    assert_eq!(
        test.codex.installed_turn_id().await.as_deref(),
        Some(active_turn.as_str())
    );

    startup.release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::try_join!(first_receipt, second_receipt)
    })
    .await??;
    let messages = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut messages = Vec::new();
        loop {
            let event = test.codex.next_event().await?;
            if let codex_protocol::protocol::EventMsg::UserMessage(message) = event.msg {
                assert_eq!(event.id, active_turn);
                messages.push(message);
                if messages.len() == 2 {
                    return anyhow::Ok(messages);
                }
            }
        }
    })
    .await??;
    assert_eq!(
        messages
            .iter()
            .map(|message| message.client_id.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("wa-first"), Some("wa-second")]
    );
    assert_eq!(
        messages[1].images,
        Some(vec![format!("data:image/png;base64,{png}")])
    );
    let first = question_reply_payload(&messages[0].message);
    let document = first[0]["answer"]
        .as_str()
        .and_then(|text| text.strip_prefix("Attached document: "))
        .expect("captionless answer must identify the staged document");
    assert_eq!(std::fs::read_to_string(document)?, "notes");
    assert_eq!(
        messages
            .iter()
            .map(|message| question_reply_payload(&message.message))
            .collect::<Vec<_>>(),
        vec![
            serde_json::json!([{
                "answer": format!("Attached document: {document}"), "question": "First?",
                "questionItemId": "[\"request_user_input_async\",\"item-a\",0]",
            }]),
            serde_json::json!([{
                "answer": "Attached image\nsecond answer", "question": "Second?",
                "questionItemId": "[\"request_user_input_async\",\"item-a\",1]",
            }]),
        ]
    );
    core_test_support::wait_for_successful_turn(&test.codex).await;
    let requests = core_test_support::responses::received_responses_requests(&server).await;
    let request = requests.last().expect("model input");
    assert_eq!(
        request.message_input_image_urls("user"),
        vec![format!("data:image/png;base64,{png}")]
    );
    assert!(request.body_contains_text(document));
    test.codex.shutdown_and_wait().await?;
    Ok(())
}

#[tokio::test]
async fn reply_admission_starts_only_when_idle_and_rejects_a_different_active_turn()
-> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let gate = Arc::new(StartupGate::default());
    let mut registry = codex_extension_api::ExtensionRegistryBuilder::new();
    registry.turn_lifecycle_contributor(gate.clone());
    let server = app_test_support::create_mock_responses_server_repeating_assistant("Done").await;
    let test = core_test_support::test_codex::test_codex()
        .with_extensions(Arc::new(registry.build()))
        .with_config(|config| config.ephemeral = true)
        .build_with_auto_env(&server)
        .await?;
    let manager = Arc::downgrade(&test.thread_manager);
    let config_manager =
        ConfigManager::without_managed_config_for_tests(test.config.codex_home.to_path_buf());
    let admission = TurnAdmission::default();
    let mut first = answer();
    first.thread_id = test.session_configured.thread_id.to_string();
    first.turn_id = "already-finished-turn".into();
    first.text = "idle reply".into();
    first.publisher_id = install_publisher(&test.codex);
    let replacement = install_publisher(&test.codex);
    let stale = admit_answer(
        manager.clone(),
        config_manager.clone(),
        admission.clone(),
        first.clone(),
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(10), stale)
            .await?
            .is_err()
    );
    first.publisher_id = replacement.clone();
    let first_receipt = route_while_gated(
        manager.clone(),
        config_manager.clone(),
        admission.clone(),
        first.clone(),
    )
    .await?;
    tokio::time::timeout(std::time::Duration::from_secs(10), gate.entered.notified()).await?;
    let active_turn = test.codex.installed_turn_id().await.expect("active turn");
    let mut mismatch = first.clone();
    mismatch.text = "wrong turn".into();
    assert!(
        admit_answer(
            manager.clone(),
            config_manager.clone(),
            admission.clone(),
            mismatch
        )
        .await
        .is_err()
    );
    let mut steer = first;
    steer.turn_id = active_turn.clone();
    steer.text = "matched turn".into();
    steer.whatsapp_id = "wa-second".into();
    let steer_receipt = route_while_gated(
        manager.clone(),
        config_manager.clone(),
        admission.clone(),
        steer,
    )
    .await?;
    assert_eq!(
        test.codex.installed_turn_id().await.as_deref(),
        Some(active_turn.as_str())
    );
    admission.begin_drain();
    let mut drained = answer();
    drained.publisher_id = replacement;
    drained.thread_id = test.session_configured.thread_id.to_string();
    drained.turn_id = active_turn;
    assert!(
        admit_answer(manager, config_manager, admission, drained)
            .await
            .is_err()
    );
    gate.release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::try_join!(first_receipt, steer_receipt)
    })
    .await??;
    let messages = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut messages = Vec::new();
        loop {
            let event = test.codex.next_event().await?;
            if let codex_protocol::protocol::EventMsg::UserMessage(message) = event.msg {
                messages.push(message.message);
                if messages.iter().any(|text| text == "idle reply")
                    && messages.iter().any(|text| text == "matched turn")
                {
                    return anyhow::Ok(messages);
                }
            }
        }
    })
    .await??;
    assert!(!messages.iter().any(|text| text == "wrong turn"));
    test.codex.shutdown_and_wait().await?;
    Ok(())
}
