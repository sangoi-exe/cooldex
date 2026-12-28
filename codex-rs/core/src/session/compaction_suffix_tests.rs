use super::*;
use crate::context::ContextualUserFragment;
use crate::context::DeveloperInstructions;
use codex_protocol::models::ContentItemMetadata;
use pretty_assertions::assert_eq;
use std::sync::Arc;

#[test]
fn repeated_provider_id_preserves_each_native_exec_across_rollover() {
    use crate::context_manager::ContextManager;
    use crate::tool_batch::pending_exec_origins;
    use crate::tool_batch::pending_exec_pairs;
    use codex_utils_output_truncation::TruncationPolicy;
    use serde_json::json;

    let call = |id: &str| -> ResponseItem {
        serde_json::from_value(json!({
            "type":"custom_tool_call", "id":id, "call_id":"reused ","name":"exec",
            "input":format!("await {id}()")
        }))
        .unwrap()
    };
    let output = |id: &str| {
        ResponseItemEnvelope::new(serde_json::from_value(json!({
        "type":"custom_tool_call_output", "id":id, "call_id":"reused ", "name":"exec","output":id
    })).unwrap())
    };
    let mut history = ContextManager::new();
    let mut pending = Vec::new();
    let policy = TruncationPolicy::Tokens(128);
    for id in ["first", "second"] {
        let source = call(id);
        let mut yielded = output(&format!("{id}_yield"));
        yielded.metadata.get_or_insert_default().exec_source_item_id = source.id().cloned();
        history.record_annotated_items(
            &mut [ResponseItemEnvelope::new(source.clone()), yielded],
            policy,
        );
        let mut notify = output(&format!("{id}_later"));
        notify
            .metadata
            .get_or_insert_default()
            .exec_notification_origin = Some(Arc::new(source));
        pending.push(notify);
    }
    pending.reverse();
    let baseline = history.annotated_items().to_vec();
    let mut other = call("other");
    let ResponseItem::CustomToolCall { namespace, .. } = &mut other else {
        unreachable!()
    };
    *namespace = Some("other".into());
    let raw = [ResponseItemEnvelope::new(other), output("raw")];
    assert!(pending_exec_origins(raw.iter()).is_empty());
    let needed = pending_exec_origins(raw.iter().chain(&pending));
    assert_eq!(needed.len(), 2);
    assert_eq!(
        pending_exec_pairs(&[], &baseline, needed).unwrap(),
        baseline
    );
    for (index, notification) in pending.iter().enumerate() {
        let start = if index == 0 { 2 } else { 0 };
        let pair = pending_exec_pairs(
            &[],
            &baseline,
            pending_exec_origins(std::iter::once(notification)),
        )
        .unwrap();
        assert_eq!(pair, baseline[start..start + 2]);
    }
    history.record_annotated_items(&mut pending, policy);
    assert!(pending.iter().all(|item| {
        item.metadata
            .as_ref()
            .unwrap()
            .exec_notification_origin
            .is_none()
    }));
    let mut installed = Vec::new();
    append_live_suffix(
        &mut installed,
        history.annotated_items(),
        baseline.len(),
        true,
    );
    assert_eq!(
        installed,
        [
            baseline[2].clone(),
            pending[0].clone(),
            baseline[0].clone(),
            pending[1].clone()
        ]
    );

    let orphan = output("unknown");
    let unresolved = pending_exec_origins(std::iter::once(&orphan));
    assert!(pending_exec_pairs(&[], &[], unresolved).is_err());
}

#[test]
fn both_replacements_refresh_only_runtime_project_instructions() {
    let project = ContextualUserFragment::into(UserInstructions {
        directory: Some("/project".into()),
        text: "project guidance".into(),
    });
    let mut injected = project.clone();
    injected.set_id(Some(ResponseItemId::new("injected")));
    let client = ResponseItemEnvelope::new(injected);
    let history = [client.clone(), world_state_entry(project)];
    for rebuilt_model_context in [false, true] {
        let mut replacement = Vec::new();
        append_live_suffix(&mut replacement, &history, 0, rebuilt_model_context);
        assert_eq!(replacement.as_slice(), std::slice::from_ref(&client));
    }
}

#[test]
fn complete_rebuilds_only_generated_model_and_catalog_parts_while_prefix_keeps_diffs() {
    let guidance = DeveloperInstructions::new("other tool guidance")
        .with_metadata(ContentItemMetadata::tool(None));
    let namespace = IncrementalToolsHint("namespace guidance".into()).with_metadata(
        ContentItemMetadata::tool(Some("functions".to_string().into())),
    );
    let mixed = codex_context_fragments::message_from_parts(
        "developer",
        vec![
            namespace.render_fragment().into_parts().1,
            guidance.render_fragment().into_parts().1,
        ],
    );
    let catalog = ResponseItem::AdditionalTools {
        id: None,
        role: "developer".into(),
        tools: Arc::from([serde_json::json!({"name":"lookup","type":"function"})]),
    };
    let switch = ContextualUserFragment::into(ModelSwitchInstructions::new("model switch"));
    let injected = [
        ResponseItemEnvelope::new(switch.clone()),
        ResponseItemEnvelope::new(catalog.clone()),
        ResponseItemEnvelope::new(mixed.clone()),
    ];
    let generated = world_state_entry;
    let mut history = vec![
        generated(switch),
        generated(ContextualUserFragment::into(BaseInstructionsFragment(
            "base".into(),
        ))),
        generated(ContextualUserFragment::into(ModelInstructions {
            model: Some("next".into()),
            instructions: Some("new instructions".into()),
        })),
        generated(catalog),
        generated(ContextualUserFragment::into(IncrementalToolsHint(
            "changed entry".into(),
        ))),
        generated(ContextualUserFragment::into(RemovedTools::exec(vec![
            "gone".into(),
        ]))),
        generated(mixed),
    ];
    history.extend(injected.clone());
    let mut prefix = Vec::new();
    append_live_suffix(&mut prefix, &history, 0, false);
    assert_eq!(prefix, history);
    let mut complete = Vec::new();
    append_live_suffix(&mut complete, &history, 0, true);
    assert_eq!(complete[0].item, ContextualUserFragment::into(guidance));
    assert_eq!(&complete[1..], &injected);
}
