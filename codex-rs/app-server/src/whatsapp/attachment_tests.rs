use super::super::ConfigManager;
use super::super::TurnAdmission;
use super::super::admit_answer;
use super::super::answer_request;
use super::super::tests::StartupGate;
use super::super::tests::install_publisher;
use super::super::tests::route_while_gated;
use super::*;
use codex_extension_api::ContextualUserFragment;
use codex_extension_api::ExtensionData;
use codex_extension_api::ExtensionFuture;
use codex_extension_api::ExtensionMetrics;
use codex_extension_api::TurnInputContext;
use codex_extension_api::TurnInputContributor;
use codex_protocol::models::ImageReference;
use codex_protocol::models::PermissionProfile;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemPath;
use codex_protocol::permissions::FileSystemSandboxEntry;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_protocol::protocol::EventMsg;
use codex_protocol::turn_input::TurnInput;
use codex_protocol::turn_input::TurnInputSource;
use codex_protocol::user_input::UserInput;
use codex_wpp_server::Answer;
use codex_wpp_server::QuestionRef;
use core_test_support::responses;
use core_test_support::streaming_sse::StreamingSseChunk;
use core_test_support::streaming_sse::start_streaming_sse_server;
use core_test_support::test_codex::TestCodex;
use core_test_support::test_codex::TestCodexBuilder;
use pretty_assertions::assert_eq;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixListener;
use tokio::time::timeout;

fn question(caption: &str) -> Answer {
    Answer {
        publisher_id: "publisher".into(),
        thread_id: "thread".into(),
        turn_id: "turn".into(),
        item_id: "item".into(),
        question: Some(QuestionRef {
            index: 0,
            title: "Which one?".into(),
        }),
        text: caption.into(),
        attachment: None,
        whatsapp_id: "photo-id".into(),
    }
}

#[test]
fn image_answer_carries_native_pixels_and_one_neutral_envelope() -> anyhow::Result<()> {
    let photo = Attachment {
        kind: AttachmentKind::Image,
        filename: None,
        // A 4096×1 PNG must survive the bridge intact even beyond the high-detail 2048px limit.
        data_base64: "iVBORw0KGgoAAAANSUhEUgAAEAAAAAABCAAAAAB7SjSgAAAAGklEQVR4nO3BAQ0AAADCoPdPbQ8HFAAAAHBvEAEAAWmM9GMAAAAASUVORK5CYII=".into(),
    };
    assert!(image_url(b"not an image".to_vec()).is_err());
    for (caption, expected) in [("", "Attached image"), ("2", "Attached image\n2")] {
        let mut media = PreparedAttachment::Image(image_url(photo.decode()?)?);
        let request = answer_request(&question(caption), Some(&mut media))?;
        assert_eq!(
            request.input_source,
            Some(TurnInputSource::AsyncQuestionAnswer)
        );
        let TurnInput::UserInput { content, client_id } = request.input else {
            panic!("expected human input")
        };
        assert_eq!(client_id.as_deref(), Some("photo-id"));
        let [
            UserInput::Text { text, .. },
            UserInput::Image {
                image: ImageReference::Inline { image_url },
                detail: None,
            },
        ] = content.as_slice()
        else {
            panic!("expected envelope followed by native image")
        };
        assert_eq!(
            image_url,
            &format!("data:image/png;base64,{}", photo.data_base64)
        );
        let payload = text
            .strip_prefix("<send_user_message_question_reply>\n")
            .unwrap()
            .strip_suffix("\n</send_user_message_question_reply>")
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(payload)?,
            serde_json::json!([{
                "answer": expected, "question": "Which one?", "questionItemId": "[\"request_user_input_async\",\"item\",0]"
            }])
        );
    }
    Ok(())
}

#[test]
fn document_is_private_readable_and_removed_with_thread_storage() -> anyhow::Result<()> {
    let thread = ExtensionData::new("thread");
    let documents = thread.get_or_init(Documents::default);
    let bytes = b"\0\xffarbitrary document";
    let document = documents.stage(bytes, Some("../../untrusted.pdf"))?;
    let path = document.path().to_owned();
    assert_eq!(path.extension().unwrap(), "pdf");
    assert!(!path.to_string_lossy().contains("untrusted"));
    let second = documents.stage(b"second", Some("bad.invalid\nname"))?;
    assert_eq!(second.path().parent(), path.parent());
    assert_ne!(second.path(), path);
    assert!(second.path().extension().is_none());
    drop(second);
    assert_eq!(std::fs::read(&path)?, bytes.to_vec());
    assert_eq!(
        std::fs::metadata(&path)?.permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(path.parent().unwrap())?
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let mut media = PreparedAttachment::Document(document);
    let request = answer_request(&question("notes"), Some(&mut media))?;
    let TurnInput::UserInput { content, .. } = request.input else {
        panic!("expected human input")
    };
    let [UserInput::Text { text, .. }] = content.as_slice() else {
        panic!("expected one envelope")
    };
    assert!(text.contains(&format!("Attached document: {}\\nnotes", path.display())));
    let PreparedAttachment::Document(document) = media else {
        unreachable!()
    };
    document.retain();
    drop(documents);
    assert!(path.exists());
    thread.remove::<Documents>();
    assert!(!path.parent().unwrap().exists());
    Ok(())
}

#[test]
fn declined_documents_release_files_and_budget() -> anyhow::Result<()> {
    let documents = Arc::new(Documents::default());
    documents.0.lock().unwrap().bytes = 64 * 1024 * 1024 - 1;
    let last = documents.stage(b"x", None)?;
    let path = last.path().to_owned();
    assert!(documents.stage(b"y", None).is_err());
    drop(last);
    assert!(!path.exists());
    documents.stage(b"y", None)?;
    Ok(())
}

#[tokio::test]
async fn rejected_prompt_hook_releases_staged_document_and_budget() -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let server = app_test_support::create_mock_responses_server_repeating_assistant("Done").await;
    let test = core_test_support::test_codex::test_codex()
        .with_pre_build_hook(|home| {
            let script = home.join("reject.py");
            std::fs::write(
                &script,
                r#"import json, sys
from pathlib import Path
prompt = json.load(sys.stdin)["prompt"]
path = Path(prompt.removeprefix("Attached document: "))
assert path.read_bytes() == b"notes"
Path(__file__).with_name("observed").write_text(str(path))
print(json.dumps({"decision":"block", "reason":"rejected by test"}))
"#,
            )
            .unwrap();
            let hooks = serde_json::json!({
                "hooks": {"UserPromptSubmit": [{"hooks": [{
                    "type": "command", "command": format!("python3 {}", script.display())
                }]}]}
            });
            std::fs::write(home.join("hooks.json"), hooks.to_string()).unwrap();
        })
        .with_config(core_test_support::hooks::trust_discovered_hooks)
        .build_with_environment(
            &server,
            core_test_support::test_codex::TestEnv::local().await?,
        )
        .await?;
    let store = test.codex.thread_extension_data();
    let documents = store.get_or_init(Documents::default);
    let mut reply = question("");
    reply.question = None;
    reply.thread_id = test.session_configured.thread_id.to_string();
    reply.publisher_id = install_publisher(&test.codex);
    reply.attachment = Some(Attachment {
        kind: AttachmentKind::Document,
        filename: Some("notes.txt".into()),
        data_base64: "bm90ZXM=".into(),
    });
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        admit_answer(
            Arc::downgrade(&test.thread_manager),
            ConfigManager::without_managed_config_for_tests(test.config.codex_home.to_path_buf()),
            TurnAdmission::default(),
            reply,
        ),
    )
    .await?;
    assert!(result.is_err());
    let path = std::fs::read_to_string(test.home.path().join("observed"))?;
    assert!(!Path::new(&path).exists());
    assert_eq!(documents.0.lock().unwrap().bytes, 0);
    test.codex.shutdown_and_wait().await?;
    Ok(())
}

#[tokio::test]
async fn blocked_document_during_post_request_preserves_answer_and_stop() -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let server = responses::start_mock_server().await;
    let mut answer = responses::ev_assistant_message("final", "Original answer");
    answer["item"]["phase"] = serde_json::json!("final_answer");
    responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_response_created("response"),
            answer,
            responses::ev_completed("response"),
        ]),
    )
    .await;
    let test = core_test_support::test_codex::test_codex()
        .with_pre_build_hook(|home| {
            let script = home.join("observe.py");
            std::fs::write(&script, r#"import json, socket, sys
from pathlib import Path
home = Path(__file__).parent
event = json.load(sys.stdin)
kind = event["hook_event_name"]
if kind == "PostModelRequest":
    assert event["status"] == "completed"
    with socket.socket(socket.AF_UNIX) as gate:
        gate.settimeout(20)
        gate.connect(str(home / "post.sock"))
        assert gate.recv(1) == b"1"
elif kind == "UserPromptSubmit" and event["prompt"].startswith("Attached document: "):
    first, caption = event["prompt"].split("\n", 1)
    path = Path(first.removeprefix("Attached document: "))
    assert caption == "refused caption" and path.read_bytes() == b"notes"
    (home / "observed").write_text(str(path))
    print(json.dumps({"decision":"block", "reason":"rejected by test"}))
elif kind == "Stop":
    with (home / "stops").open("a") as stops:
        print(event["last_assistant_message"], file=stops)
"#).unwrap();
            let handler = serde_json::json!([{"hooks": [{
                "type": "command", "command": format!("python3 {}", script.display()), "async": false
            }]}]);
            let hooks = serde_json::json!({"hooks": {
                "PostModelRequest": handler, "UserPromptSubmit": handler, "Stop": handler
            }});
            std::fs::write(home.join("hooks.json"), hooks.to_string()).unwrap();
        })
        .with_config(core_test_support::hooks::trust_discovered_hooks)
        .build(&server)
        .await?;
    let home = test.home.path();
    let listener = UnixListener::bind(home.join("post.sock"))?;
    let config =
        ConfigManager::without_managed_config_for_tests(test.config.codex_home.to_path_buf());
    let mut original = question("original request");
    original.question = None;
    original.thread_id = test.session_configured.thread_id.to_string();
    original.publisher_id = install_publisher(&test.codex);
    admit_answer(
        Arc::downgrade(&test.thread_manager),
        config.clone(),
        TurnAdmission::default(),
        original.clone(),
    )
    .await?;
    let (mut post, _) = timeout(Duration::from_secs(10), listener.accept()).await??;
    drop(listener);
    let turn_id = test.codex.installed_turn_id().await.unwrap();
    let mut reply = denied_reply(&original);
    reply.turn_id = turn_id.clone();
    reply.attachment.as_mut().unwrap().filename = Some("notes.txt".into());
    // Admission drops its permit after routing, before awaiting the recording decision.
    let routed = route_while_gated(
        Arc::downgrade(&test.thread_manager),
        config,
        TurnAdmission::default(),
        reply,
    )
    .await;
    post.write_all(b"1").await?;
    let error = timeout(Duration::from_secs(10), routed?)
        .await?
        .expect_err("hook must refuse the pending document");
    assert_eq!(error.to_string(), "reply was not recorded");
    let path = std::fs::read_to_string(home.join("observed"))?;
    assert!(!Path::new(&path).exists());
    let documents = test
        .codex
        .thread_extension_data()
        .get_or_init(Documents::default);
    assert_eq!(documents.0.lock().unwrap().bytes, 0);

    let terminal = core_test_support::wait_for_event(&test.codex, |event| {
        if let EventMsg::UserMessage(message) = event {
            assert_eq!(message.message, original.text);
        }
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    let EventMsg::TurnComplete(completed) = terminal else {
        unreachable!()
    };
    assert_eq!(completed.turn_id, turn_id);
    assert!(completed.error.is_none());
    assert_eq!(
        completed.last_agent_message.as_deref(),
        Some("Original answer")
    );
    assert_eq!(
        std::fs::read_to_string(home.join("stops"))?,
        "Original answer\n"
    );
    let requests = responses::received_responses_requests(&server).await;
    assert_eq!(requests.len(), 1);
    assert!(requests[0].body_contains_text(&original.text));
    assert!(!requests[0].body_contains_text("refused caption"));
    test.codex.shutdown_and_wait().await?;
    Ok(())
}

#[derive(Default)]
struct PreparedPrompts(Mutex<Vec<String>>);

impl TurnInputContributor for PreparedPrompts {
    fn contribute<'a>(
        &'a self,
        input: TurnInputContext<'a>,
        _: Option<Arc<dyn ExtensionMetrics>>,
        _: &'a ExtensionData,
        _: &'a ExtensionData,
        _: &'a ExtensionData,
    ) -> ExtensionFuture<'a, Vec<Box<dyn ContextualUserFragment + Send>>> {
        Box::pin(async move {
            for part in input.user_input {
                if let UserInput::Text { text, .. } = part {
                    self.0.lock().unwrap().push(text);
                }
            }
            Vec::new()
        })
    }
}

fn denied_document_fixture() -> anyhow::Result<(TestCodexBuilder, TempDir)> {
    // A wildcard in the directory name makes the sandbox scan unrelated private directories in /tmp.
    let directory = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()?;
    let pattern = format!("{}/*.denied", directory.path().display());
    let builder = core_test_support::test_codex::test_codex().with_config(move |config| {
        let mut policy = FileSystemSandboxPolicy::default();
        policy.entries.push(FileSystemSandboxEntry {
            path: FileSystemPath::GlobPattern { pattern },
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        });
        config
            .permissions
            .set_permission_profile(PermissionProfile::from_runtime_permissions(
                &policy,
                NetworkSandboxPolicy::Restricted,
            ))
            .unwrap();
    });
    Ok((builder, directory))
}

fn denied_reply(original: &Answer) -> Answer {
    let mut denied = original.clone();
    denied.whatsapp_id = "denied-steer".into();
    denied.text = "refused caption".into();
    denied.attachment = Some(Attachment {
        kind: AttachmentKind::Document,
        filename: Some("notes.denied".into()),
        data_base64: "bm90ZXM=".into(),
    });
    denied
}

async fn assert_steer_refused(
    test: &TestCodex,
    denied: Answer,
    documents: &Documents,
) -> anyhow::Result<()> {
    let error = timeout(
        Duration::from_secs(10),
        admit_answer(
            Arc::downgrade(&test.thread_manager),
            ConfigManager::without_managed_config_for_tests(test.config.codex_home.to_path_buf()),
            TurnAdmission::default(),
            denied,
        ),
    )
    .await?
    .expect_err("denied steer must settle without releasing the active turn");
    assert_eq!(error.to_string(), "reply was not accepted");
    let storage = documents.0.lock().unwrap();
    assert_eq!(storage.bytes, 0);
    assert!(
        std::fs::read_dir(storage.directory.as_ref().unwrap().path())?
            .next()
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn denied_document_neither_starts_sampling_nor_cancels_preempted_input() -> anyhow::Result<()>
{
    core_test_support::skip_if_no_network!(Ok(()));
    let gate = Arc::new(StartupGate::default());
    let prepared = Arc::new(PreparedPrompts::default());
    let mut registry = codex_extension_api::ExtensionRegistryBuilder::new();
    registry.turn_lifecycle_contributor(gate.clone());
    registry.turn_input_contributor(prepared.clone());
    let server = app_test_support::create_mock_responses_server_repeating_assistant("Done").await;
    let (builder, directory) = denied_document_fixture()?;
    let test = builder
        .with_extensions(Arc::new(registry.build()))
        .build_with_environment(
            &server,
            core_test_support::test_codex::TestEnv::local().await?,
        )
        .await?;
    let documents = test
        .codex
        .thread_extension_data()
        .get_or_init(Documents::default);
    documents.0.lock().unwrap().directory = Some(directory);
    let config_manager =
        ConfigManager::without_managed_config_for_tests(test.config.codex_home.to_path_buf());
    let admission = TurnAdmission::default();
    let route = |reply| {
        route_while_gated(
            Arc::downgrade(&test.thread_manager),
            config_manager.clone(),
            admission.clone(),
            reply,
        )
    };
    let mut original = question("ordinary original input");
    original.question = None;
    original.thread_id = test.session_configured.thread_id.to_string();
    original.publisher_id = install_publisher(&test.codex);
    original.whatsapp_id = "original".into();
    // An idle opener waits for the regular task. A steer must be refused before it can wake it.
    for steering in [false, true] {
        let mut denied = denied_reply(&original);
        if steering {
            let receipt = route(original.clone()).await?;
            timeout(Duration::from_secs(10), gate.entered.notified()).await?;
            denied.turn_id = test.codex.installed_turn_id().await.unwrap();
            assert_steer_refused(&test, denied.clone(), &documents).await?;
            gate.release.notify_one();
            timeout(Duration::from_secs(10), receipt).await??;
        } else {
            denied.whatsapp_id = "denied-opener".into();
            let refusal = route(denied.clone()).await?;
            timeout(Duration::from_secs(10), gate.entered.notified()).await?;
            let path = {
                let storage = documents.0.lock().unwrap();
                assert_eq!(storage.bytes, 5);
                std::fs::read_dir(storage.directory.as_ref().unwrap().path())?
                    .next()
                    .expect("pending document")?
                    .path()
            };
            assert_eq!(std::fs::read_to_string(&path)?, "notes");
            gate.release.notify_one();
            assert!(timeout(Duration::from_secs(10), refusal).await?.is_err());
            assert!(!path.exists());
            assert_eq!(documents.0.lock().unwrap().bytes, 0);
        }

        let mut messages = Vec::new();
        let terminal = core_test_support::wait_for_event(&test.codex, |event| {
            if let EventMsg::UserMessage(message) = event {
                messages.push(message.message.clone());
            }
            matches!(event, EventMsg::TurnComplete(_))
        })
        .await;
        let EventMsg::TurnComplete(completed) = terminal else {
            unreachable!()
        };
        let requests = core_test_support::responses::received_responses_requests(&server).await;
        if steering {
            assert_eq!(completed.turn_id, denied.turn_id);
            assert!(completed.error.is_none());
            assert_eq!(completed.last_agent_message.as_deref(), Some("Done"));
            assert_eq!(messages, vec![original.text.clone()]);
            assert_eq!(requests.len(), 1);
            assert!(requests[0].body_contains_text(&original.text));
            assert!(!requests[0].body_contains_text(&denied.text));
            assert!(!requests[0].body_contains_text("Attached document:"));
        } else {
            assert!(messages.is_empty());
            assert!(requests.is_empty());
        }
        assert_eq!(*prepared.0.lock().unwrap(), messages);
    }
    test.codex.shutdown_and_wait().await?;
    Ok(())
}

#[tokio::test]
async fn denied_document_does_not_interrupt_a_streaming_final_answer() -> anyhow::Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let (release, held) = tokio::sync::oneshot::channel();
    let mut added = responses::ev_message_item_added("final", "");
    let mut done = responses::ev_assistant_message("final", "Original answer");
    for event in [&mut added, &mut done] {
        event["item"]["phase"] = serde_json::json!("final_answer");
    }
    let (server, _) = start_streaming_sse_server(vec![vec![
        StreamingSseChunk {
            gate: None,
            body: responses::sse(vec![responses::ev_response_created("response"), added]),
        },
        StreamingSseChunk {
            gate: Some(held),
            body: responses::sse(vec![done, responses::ev_completed("response")]),
        },
    ]])
    .await;
    let (mut builder, directory) = denied_document_fixture()?;
    let test = builder.build_with_streaming_server(&server).await?;
    let documents = test
        .codex
        .thread_extension_data()
        .get_or_init(Documents::default);
    documents.0.lock().unwrap().directory = Some(directory);
    let mut original = question("original request");
    original.question = None;
    original.thread_id = test.session_configured.thread_id.to_string();
    original.publisher_id = install_publisher(&test.codex);
    admit_answer(
        Arc::downgrade(&test.thread_manager),
        ConfigManager::without_managed_config_for_tests(test.config.codex_home.to_path_buf()),
        TurnAdmission::default(),
        original.clone(),
    )
    .await?;
    core_test_support::wait_for_event(
        &test.codex,
        |event| matches!(event, EventMsg::ItemStarted(item) if item.item.id() == "final"),
    )
    .await;
    let turn_id = test.codex.installed_turn_id().await.unwrap();
    let mut denied = denied_reply(&original);
    denied.turn_id = turn_id.clone();
    assert_steer_refused(&test, denied, &documents).await?;
    release
        .send(())
        .expect("original stream must still be open");

    let mut final_completed = false;
    let terminal = core_test_support::wait_for_event(&test.codex, |event| {
        assert!(!matches!(
            event,
            EventMsg::UserMessage(_) | EventMsg::Error(_)
        ));
        if matches!(event, EventMsg::ItemCompleted(item) if item.item.id() == "final") {
            final_completed = true;
        }
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    let EventMsg::TurnComplete(completed) = terminal else {
        unreachable!()
    };
    assert!(final_completed);
    assert_eq!(completed.turn_id, turn_id);
    assert!(completed.error.is_none());
    assert_eq!(
        completed.last_agent_message.as_deref(),
        Some("Original answer")
    );
    assert_eq!(server.requests().await.len(), 1);
    test.codex.shutdown_and_wait().await?;
    server.shutdown().await;
    Ok(())
}
