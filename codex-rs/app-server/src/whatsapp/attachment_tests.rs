use super::super::ConfigManager;
use super::super::Source;
use super::super::ThreadPublication;
use super::super::TurnAdmission;
use super::super::admit_answer;
use super::super::answer_request;
use super::*;
use codex_extension_api::ExtensionData;
use codex_protocol::models::ImageReference;
use codex_protocol::turn_input::TurnInput;
use codex_protocol::turn_input::TurnInputSource;
use codex_protocol::user_input::UserInput;
use codex_wpp_server::Answer;
use codex_wpp_server::QuestionRef;
use pretty_assertions::assert_eq;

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
    let publication = ThreadPublication::new(&Source::Lead, test.cwd.path(), true);
    let mut reply = question("");
    reply.question = None;
    reply.thread_id = test.session_configured.thread_id.to_string();
    reply.publisher_id = publication.publisher_id.clone();
    store.insert(publication);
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
