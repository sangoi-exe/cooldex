use super::*;
use pretty_assertions::assert_eq;

pub(super) async fn assert_budget_recovery(test: &TestCodex) -> Result<()> {
    const FOLLOW_UP: &str = "continue in the resumed window";
    let path = test.codex.rollout_path().expect("persistent thread");
    test.codex.shutdown_and_wait().await?;
    let (items, _, errors) = codex_rollout::RolloutRecorder::load_rollout_items(&path).await?;
    assert_eq!(errors, 0);
    let (index, checkpoint) = items
        .iter()
        .enumerate()
        .find_map(|(index, item)| match item {
            RolloutItem::Compacted(checkpoint) => Some((index, checkpoint)),
            _ => None,
        })
        .expect("budget checkpoint");
    let photo = items[..index].iter().find_map(|item| {
        let RolloutItem::ResponseItem(envelope) = item else {
            return None;
        };
        let ResponseItem::Message { role, content, .. } = &envelope.item else {
            return None;
        };
        (role == "user"
            && content.iter().any(|part| matches!(part, ContentItem::InputText { text } if text == CAPTION))
            && content.iter().any(|part| matches!(part, ContentItem::InputImage { image: ImageReference::Inline { image_url }, .. } if image_url == PHOTO))
        ).then_some(envelope)
    }).expect("photo and caption recorded before rollover");
    let photo_id = photo.id().expect("recorded photo ID");
    assert!(!photo_id.is_empty());
    let marker = checkpoint
        .post_compact_recovery
        .as_ref()
        .expect("recovery marker");
    let answer = items[..index].iter().find_map(|item| match item {
        RolloutItem::ResponseItem(entry)
            if matches!(&entry.item, ResponseItem::FunctionCallOutput { call_id: Some(id), output, .. }
                if id == "before-photo" && output.text_content().is_some_and(|text| text.contains(ANSWER))) => Some(entry),
        _ => None,
    }).expect("recorded answer before the steered photo");
    let answer_id = answer.id().expect("recorded answer ID");
    assert_ne!(answer_id, photo_id);
    assert_eq!(marker.first_live_item_id.as_ref(), Some(answer_id));
    let replacement = checkpoint
        .replacement_history
        .as_ref()
        .expect("installed history");
    assert!(replacement.iter().any(|entry| entry.item == answer.item));
    assert!(replacement.iter().any(|entry| entry.item == photo.item));
    let tail = replacement
        .last()
        .and_then(|entry| entry.id())
        .expect("installed tail ID");
    assert!(!tail.is_empty());
    assert_eq!(marker.boundary_item_id, tail.as_str());
    let mut proofs = items
        .iter()
        .enumerate()
        .filter_map(|(position, item)| match item {
            RolloutItem::PostCompactRecoveryApplied(proof) => Some((position, proof)),
            _ => None,
        });
    let (applied, proof) = proofs.next().expect("application proof");
    assert!(proofs.next().is_none());
    // The text skipped the held request, but the turn recorded it only after rollover.
    assert!(
        items[index + 1..applied].iter().any(|item| {
            let RolloutItem::ResponseItem(envelope) = item else {
                return false;
            };
            matches!(&envelope.item, ResponseItem::Message { role, content, .. }
            if role == "user" && content.contains(&codex_protocol::models::input_text(TEXT)))
        }),
        "queued steer recorded before application"
    );
    assert_eq!(
        Some(&proof.compaction_window_id),
        checkpoint.window_id.as_ref()
    );
    assert_eq!(proof.boundary_item_id, marker.boundary_item_id);

    let server = start_mock_server().await;
    let requests = mount_sse_once(&server, sse_completed("resumed")).await;
    let resumed = attachment_test()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| {
            config
                .features
                .enable(Feature::TokenBudget)
                .expect("budget rollover");
            config.token_budget = None;
            config.model_provider.name = "Local compaction test".into();
        })
        .resume(&server, test.home.clone(), path)
        .await?;
    resumed.submit_text_turn(FOLLOW_UP).await?;
    resumed.codex.shutdown_and_wait().await?;
    let request = requests.single_request();
    assert!(!request.body_contains_text("<post_compact_recovery>"));
    let note = assert_photo_after_note(&request, [CAPTION, TEXT, FOLLOW_UP])?;
    let input = request.input();
    assert!(
        input[note + 1..]
            .iter()
            .any(|item| item["type"] == "function_call_output"
                && item["call_id"] == "before-photo"
                && item.to_string().contains(ANSWER))
    );
    Ok(())
}
