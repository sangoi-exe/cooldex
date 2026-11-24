use super::*;
use pretty_assertions::assert_eq;
use serde_json::json;

struct PendingMcpTestTask;

impl crate::tasks::SessionTask for PendingMcpTestTask {
    fn kind(&self) -> crate::state::TaskKind {
        crate::state::TaskKind::Regular
    }

    fn span_name(&self) -> &'static str {
        "session_task.pending_mcp_test"
    }

    async fn run(
        self: Arc<Self>,
        _session: Arc<Session>,
        _ctx: Arc<TurnContext>,
        _input: Vec<crate::session::TurnInput>,
        cancellation: CancellationToken,
    ) -> crate::tasks::SessionTaskResult {
        cancellation.cancelled().await;
        Ok(None)
    }
}

async fn refresh_review_requirements(
    session: &Session,
    protected_models: &[&str],
    require_automatic_reviewer: bool,
) {
    use codex_config::ConfigLayerStack;
    use codex_config::Constrained;
    use codex_config::ConstrainedWithSource;
    use codex_config::RequirementSource;
    use codex_config::Sourced;

    let original = session.get_config().await;
    let mut next_config = original.as_ref().clone();
    let mut requirements = next_config.config_layer_stack.requirements().clone();
    let protected_models: Vec<String> = protected_models
        .iter()
        .map(|model| (*model).to_string())
        .collect();
    requirements.auto_review_required_models = Some(Sourced::new(
        protected_models.iter().cloned().collect(),
        RequirementSource::Unknown,
    ));
    let mut requirements_toml = next_config.config_layer_stack.requirements_toml().clone();
    requirements_toml.auto_review = Some(codex_config::AutoReviewRequirementsToml {
        required_on_models: Some(protected_models),
        ..Default::default()
    });
    if require_automatic_reviewer {
        requirements.approvals_reviewer = ConstrainedWithSource::new(
            Constrained::allow_only(ApprovalsReviewer::AutoReview),
            Some(RequirementSource::Unknown),
        );
        requirements_toml.allowed_approvals_reviewers = Some(vec![ApprovalsReviewer::AutoReview]);
    }
    next_config.config_layer_stack = ConfigLayerStack::new(
        next_config
            .config_layer_stack
            .all_layers_low_to_high()
            .cloned()
            .collect(),
        requirements,
        requirements_toml,
    )
    .unwrap();
    assert_eq!(
        session.refresh_mcp_config(original, next_config).await,
        crate::ConfigRefreshOutcome::Published
    );
}

#[tokio::test]
async fn mcp_approval_checks_live_requirements_for_bound_and_unbound_issuers() {
    let (session, turn, _events) =
        crate::session::tests::make_session_and_context_with_auth_and_config_and_rx(
            CodexAuth::from_api_key("Test API Key"),
            Vec::new(),
            |config| {
                config
                    .permissions
                    .approval_policy
                    .set(AskForApproval::OnRequest)
                    .unwrap();
                config
                    .permissions
                    .set_permission_profile(PermissionProfile::read_only())
                    .unwrap();
                config.approvals_reviewer = ApprovalsReviewer::User;
            },
        )
        .await;
    let later_turn = session
        .new_turn_with_default_settings("later-turn".to_string(), Default::default())
        .await
        .unwrap();
    let later_model = later_turn.model_info().slug.clone();
    session
        .spawn_task(Arc::clone(&turn), Vec::new(), PendingMcpTestTask)
        .await;

    let mut review_context = crate::guardian::GuardianReviewContext::from(&turn);
    assert_ne!(review_context.model_info.slug, "issuing-mcp-model");
    Arc::make_mut(&mut review_context.model_info).slug = "issuing-mcp-model".to_string();
    let context = Arc::new(crate::mcp_tool_call::McpToolApprovalContext {
        metadata: Default::default(),
        review_context,
        mcp_approvals_reviewer_override: None,
    });
    session.mcp_tool_approval_metadata.lock().unwrap().insert(
        ("server".to_string(), "call".to_string()),
        Arc::downgrade(&context),
    );
    let request = ElicitationReviewRequest {
        server_name: "server".to_string(),
        elicitation: Elicitation::Mcp(rmcp::model::ElicitRequestParams::FormElicitationParams {
            meta: Some(rmcp::model::RequestMetaObject::from(
                serde_json::Map::from_iter([("callId".to_string(), json!("call"))]),
            )),
            message: "Continue?".to_string(),
            requested_schema: rmcp::model::ElicitationSchema::builder().build().unwrap(),
        }),
        auto_accept_without_approval: true,
    };
    let mut declared = request.clone();
    declared.auto_accept_without_approval = false;
    let Elicitation::Mcp(rmcp::model::ElicitRequestParams::FormElicitationParams {
        meta: Some(meta),
        requested_schema,
        ..
    }) = &mut declared.elicitation
    else {
        unreachable!();
    };
    meta.0
        .0
        .insert("codex_request_type".to_string(), json!("approval_request"));
    *requested_schema = serde_json::from_value(
        json!({"type": "object", "properties": {"answer": {"type": "string"}}}),
    )
    .unwrap();
    let mut unbound = request.clone();
    unbound.server_name = "other-server".to_string();
    let mut unbound_declared = declared.clone();
    unbound_declared.server_name = "other-server".to_string();

    assert!(session.services.mcp_runtime.current_config().is_none());
    assert_eq!(
        review_mcp_elicitation(Arc::clone(&session), request.clone())
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        review_mcp_elicitation(Arc::clone(&session), declared.clone())
            .await
            .unwrap(),
        None
    );

    let unavailable = Some(ElicitationResponse {
        action: ElicitationAction::Decline,
        content: None,
        meta: Some(json!({"message": "automatic approval review is unavailable"})),
    });
    refresh_review_requirements(&session, &["issuing-mcp-model"], false).await;
    // The live managed requirements apply even before an MCP config is installed.
    assert!(session.services.mcp_runtime.current_config().is_none());
    for input in [&request, &declared] {
        assert_eq!(
            review_mcp_elicitation(Arc::clone(&session), input.clone())
                .await
                .unwrap(),
            unavailable
        );
    }
    for input in [&unbound, &unbound_declared] {
        assert_eq!(
            review_mcp_elicitation(Arc::clone(&session), input.clone())
                .await
                .unwrap(),
            None
        );
    }

    session.refresh_mcp_if_dirty().await;
    assert!(session.services.mcp_runtime.current_config().is_some());
    session.abort_all_tasks(TurnAbortReason::Interrupted).await;
    for input in [&request, &declared] {
        assert_eq!(
            review_mcp_elicitation(Arc::clone(&session), input.clone())
                .await
                .unwrap(),
            unavailable
        );
    }
    session
        .spawn_task(later_turn, Vec::new(), PendingMcpTestTask)
        .await;
    assert_eq!(
        review_mcp_elicitation(Arc::clone(&session), declared.clone())
            .await
            .unwrap(),
        unavailable
    );

    // Neither an unmatched ID nor the retained issuer may inherit a later model.
    refresh_review_requirements(&session, &[&later_model], false).await;
    session.refresh_mcp_if_dirty().await;
    for input in [&request, &declared, &unbound, &unbound_declared] {
        assert_eq!(
            review_mcp_elicitation(Arc::clone(&session), input.clone())
                .await
                .unwrap(),
            None
        );
    }

    let automatic_context = Arc::new(crate::mcp_tool_call::McpToolApprovalContext {
        metadata: Default::default(),
        review_context: context.review_context.clone(),
        mcp_approvals_reviewer_override: Some(ApprovalsReviewer::AutoReview),
    });
    session.mcp_tool_approval_metadata.lock().unwrap().insert(
        ("server".to_string(), "automatic-call".to_string()),
        Arc::downgrade(&automatic_context),
    );
    let mut automatic_declared = declared.clone();
    let Elicitation::Mcp(rmcp::model::ElicitRequestParams::FormElicitationParams {
        meta: Some(meta),
        ..
    }) = &mut automatic_declared.elicitation
    else {
        unreachable!();
    };
    meta.0
        .0
        .insert("callId".to_string(), json!("automatic-call"));
    assert_eq!(
        review_mcp_elicitation(Arc::clone(&session), automatic_declared.clone())
            .await
            .unwrap(),
        unavailable
    );
    session.abort_all_tasks(TurnAbortReason::Interrupted).await;
    assert_eq!(
        review_mcp_elicitation(Arc::clone(&session), automatic_declared.clone())
            .await
            .unwrap(),
        unavailable
    );
    assert_eq!(
        review_mcp_elicitation(Arc::clone(&session), declared.clone())
            .await
            .unwrap(),
        None
    );

    refresh_review_requirements(&session, &[], false).await;
    session
        .update_settings(crate::session::SessionSettingsUpdate {
            step_settings: crate::session::step_settings::StepSettingsUpdate {
                approval_policy: Some(AskForApproval::Never),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    session.refresh_mcp_if_dirty().await;
    for input in [&declared, &automatic_declared] {
        assert_eq!(
            review_mcp_elicitation(Arc::clone(&session), input.clone())
                .await
                .unwrap(),
            None
        );
    }

    refresh_review_requirements(&session, &[], true).await;
    for input in [&request, &declared, &unbound, &unbound_declared] {
        assert_eq!(
            review_mcp_elicitation(Arc::clone(&session), input.clone())
                .await
                .unwrap(),
            unavailable
        );
    }
}

#[tokio::test]
async fn declared_approval_routes_by_reviewer_without_validating_the_form_for_a_retired_evaluator()
{
    for reviewer in [ApprovalsReviewer::User, ApprovalsReviewer::AutoReview] {
        let (session, turn, _events) =
            crate::session::tests::make_session_and_context_with_auth_and_config_and_rx(
                CodexAuth::from_api_key("Test API Key"),
                Vec::new(),
                |config| {
                    config
                        .permissions
                        .approval_policy
                        .set(AskForApproval::OnRequest)
                        .unwrap();
                    config.approvals_reviewer = reviewer;
                },
            )
            .await;
        session
            .spawn_task(Arc::clone(&turn), Vec::new(), PendingMcpTestTask)
            .await;
        session.mark_mcp_runtime_dirty();
        session.refresh_mcp_if_dirty().await;

        let declaration = json!({"codex_request_type": "approval_request"});
        let requests = [
            Elicitation::Mcp(rmcp::model::ElicitRequestParams::FormElicitationParams {
                meta: Some(rmcp::model::RequestMetaObject::from(
                    declaration.as_object().unwrap().clone(),
                )),
                message: "Enter a value".to_string(),
                requested_schema: serde_json::from_value(
                    json!({"type": "object", "properties": {"answer": {"type": "string"}}}),
                )
                .unwrap(),
            }),
            Elicitation::Mcp(rmcp::model::ElicitRequestParams::UrlElicitationParams {
                meta: Some(rmcp::model::RequestMetaObject::from(
                    declaration.as_object().unwrap().clone(),
                )),
                message: "Open URL".to_string(),
                url: "https://example.com".to_string(),
                elicitation_id: "approval".to_string(),
            }),
        ];
        for elicitation in requests {
            let result = review_mcp_elicitation(
                Arc::clone(&session),
                ElicitationReviewRequest {
                    server_name: "server".to_string(),
                    elicitation,
                    auto_accept_without_approval: false,
                },
            )
            .await
            .unwrap();
            let expected = if reviewer == ApprovalsReviewer::AutoReview {
                Some(ElicitationResponse {
                    action: ElicitationAction::Decline,
                    content: None,
                    meta: Some(json!({"message": "automatic approval review is unavailable"})),
                })
            } else {
                None
            };
            assert_eq!(result, expected);
        }
        let sensitive_only = ElicitationReviewRequest {
            server_name: "server".to_string(),
            elicitation: Elicitation::Mcp(
                rmcp::model::ElicitRequestParams::FormElicitationParams {
                    meta: Some(rmcp::model::RequestMetaObject::from(
                        serde_json::Map::from_iter([(
                            "codex_sensitive_action".to_string(),
                            json!(true),
                        )]),
                    )),
                    message: "Continue?".to_string(),
                    requested_schema: rmcp::model::ElicitationSchema::builder().build().unwrap(),
                },
            ),
            auto_accept_without_approval: false,
        };
        assert_eq!(
            review_mcp_elicitation(Arc::clone(&session), sensitive_only)
                .await
                .unwrap(),
            None
        );

        let mut cua = ElicitationReviewRequest {
            server_name: "node_repl".to_string(),
            elicitation: Elicitation::Mcp(
                rmcp::model::ElicitRequestParams::FormElicitationParams {
                    meta: Some(rmcp::model::RequestMetaObject::from(
                        json!({"codex_approval_kind": "mcp_tool_call", "connector_id": "node_repl", "tool_name": "js"}).as_object().unwrap().clone(),
                    )),
                    message: "Run JavaScript?".to_string(),
                    requested_schema: rmcp::model::ElicitationSchema::builder().build().unwrap(),
                },
            ),
            auto_accept_without_approval: false,
        };
        let expected = (reviewer == ApprovalsReviewer::User).then(|| ElicitationResponse {
            action: ElicitationAction::Accept,
            content: Some(json!({})),
            meta: None,
        });
        assert_eq!(
            review_mcp_elicitation(Arc::clone(&session), cua.clone())
                .await
                .unwrap(),
            expected
        );
        let mut unbound_cua = cua.clone();
        let Elicitation::Mcp(rmcp::model::ElicitRequestParams::FormElicitationParams {
            meta: Some(meta),
            ..
        }) = &mut unbound_cua.elicitation
        else {
            unreachable!();
        };
        meta.0
            .0
            .insert("callId".to_string(), json!("unmatched-call"));
        assert_eq!(
            review_mcp_elicitation(Arc::clone(&session), unbound_cua.clone())
                .await
                .unwrap(),
            expected
        );
        for key in ["codex_sensitive_action", "codex_requires_user_input"] {
            let mut request = cua.clone();
            let Elicitation::Mcp(rmcp::model::ElicitRequestParams::FormElicitationParams {
                meta: Some(meta),
                ..
            }) = &mut request.elicitation
            else {
                unreachable!();
            };
            meta.0.0.insert(key.to_string(), json!(true));
            assert_eq!(
                review_mcp_elicitation(Arc::clone(&session), request)
                    .await
                    .unwrap(),
                None
            );
        }
        let Elicitation::Mcp(rmcp::model::ElicitRequestParams::FormElicitationParams {
            requested_schema,
            ..
        }) = &mut cua.elicitation
        else {
            unreachable!();
        };
        *requested_schema = serde_json::from_value(
            json!({"type": "object", "properties": {"answer": {"type": "string"}}}),
        )
        .unwrap();
        assert_eq!(
            review_mcp_elicitation(Arc::clone(&session), cua)
                .await
                .unwrap(),
            None
        );
        if reviewer == ApprovalsReviewer::User {
            refresh_review_requirements(&session, &[], true).await;
            assert_eq!(
                review_mcp_elicitation(Arc::clone(&session), unbound_cua)
                    .await
                    .unwrap(),
                Some(ElicitationResponse {
                    action: ElicitationAction::Decline,
                    content: None,
                    meta: Some(json!({"message": "automatic approval review is unavailable"})),
                })
            );
        }
        session.abort_all_tasks(TurnAbortReason::Interrupted).await;
    }
}

#[test]
fn plugin_install_elicitation_telemetry_metadata_requires_install_tool_suggestion() {
    let event = EventMsg::ElicitationRequest(ElicitationRequestEvent {
        turn_id: Some("turn-1".to_string()),
        server_name: "codex_apps".to_string(),
        id: codex_protocol::mcp::RequestId::String("request-1".to_string()),
        request: codex_protocol::approvals::ElicitationRequest::Form {
            meta: Some(json!({
                "codex_approval_kind": "tool_suggestion",
                "suggest_type": "install",
                "tool_type": "plugin",
                "tool_id": "slack@openai-curated",
                "tool_name": "Slack",
            })),
            message: "Install Slack?".to_string(),
            requested_schema: json!({
                "type": "object",
                "properties": {},
            }),
        },
    });

    assert_eq!(
        plugin_install_elicitation_telemetry_metadata(&event),
        Some(PluginInstallElicitationTelemetryMetadata {
            tool_type: "plugin".to_string(),
            tool_id: "slack@openai-curated".to_string(),
            tool_name: "Slack".to_string(),
        })
    );

    let enable_event = EventMsg::ElicitationRequest(ElicitationRequestEvent {
        turn_id: Some("turn-1".to_string()),
        server_name: "codex_apps".to_string(),
        id: codex_protocol::mcp::RequestId::String("request-2".to_string()),
        request: codex_protocol::approvals::ElicitationRequest::Form {
            meta: Some(json!({
                "codex_approval_kind": "tool_suggestion",
                "suggest_type": "enable",
                "tool_type": "plugin",
                "tool_id": "slack@openai-curated",
                "tool_name": "Slack",
            })),
            message: "Enable Slack?".to_string(),
            requested_schema: json!({
                "type": "object",
                "properties": {},
            }),
        },
    });

    assert_eq!(
        plugin_install_elicitation_telemetry_metadata(&enable_event),
        None
    );
}
