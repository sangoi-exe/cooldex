use super::super::answer_request;
use super::*;
use codex_extension_api::ExtensionData;
use codex_protocol::models::ImageReference;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_protocol::turn_input::TurnInput;
use codex_protocol::turn_input::TurnInputSource;
use codex_protocol::user_input::UserInput;
use codex_wpp_server::Answer;
use codex_wpp_server::QuestionRef;
use pretty_assertions::assert_eq;

fn question(caption: &str) -> Answer {
    Answer {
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
        data_base64: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==".into(),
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
                ..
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
    let cwd = std::env::current_dir()?;
    let readable =
        |path: &Path| FileSystemSandboxPolicy::read_only().can_read_local_path_with_cwd(path, &cwd);
    let bytes = b"\0\xffarbitrary document";
    let document = documents.stage(bytes, Some("../../untrusted.pdf"), readable)?;
    let path = document.path().to_owned();
    assert_eq!(path.extension().unwrap(), "pdf");
    assert!(!path.to_string_lossy().contains("untrusted"));
    let second = documents.stage(b"second", Some("bad.invalid\nname"), readable)?;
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
    let cwd = std::env::current_dir()?;
    let deny = FileSystemSandboxPolicy::restricted(Vec::new());
    assert!(
        documents
            .stage(b"private", None, |path| deny
                .can_read_local_path_with_cwd(path, &cwd))
            .is_err()
    );
    documents.0.lock().unwrap().bytes = 64 * 1024 * 1024 - 1;
    let last = documents.stage(b"x", None, |_| true)?;
    let path = last.path().to_owned();
    assert!(documents.stage(b"y", None, |_| true).is_err());
    drop(last);
    assert!(!path.exists());
    documents.stage(b"y", None, |_| true)?;
    Ok(())
}
