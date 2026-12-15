use anyhow::Context;
use anyhow::Result;
use app_test_support::MockResponsesConfig;
use app_test_support::TestAppServer;
use app_test_support::create_fake_rollout;
use app_test_support::create_mock_responses_server_repeating_assistant;
use app_test_support::rollout_path;
use codex_app_server_protocol::ApprovalsReviewer::AutoReview;
use codex_app_server_protocol::ApprovalsReviewer::User;
use codex_app_server_protocol::AskForApproval;
use codex_app_server_protocol::AskForApproval::Never;
use codex_app_server_protocol::AskForApproval::OnRequest;
use codex_app_server_protocol::AskForApproval::UnlessTrusted;
use codex_app_server_protocol::JSONRPCError;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::SandboxMode;
use codex_app_server_protocol::ThreadForkParams as ForkParams;
use codex_app_server_protocol::ThreadLoadedListParams;
use codex_app_server_protocol::ThreadLoadedListResponse;
use codex_app_server_protocol::ThreadReadParams;
use codex_app_server_protocol::ThreadReadResponse;
use codex_app_server_protocol::ThreadResumeHistoryWindow;
use codex_app_server_protocol::ThreadResumeParams as ResumeParams;
use codex_app_server_protocol::ThreadResumeResponse as ResumeResponse;
use codex_app_server_protocol::ThreadSettingsUpdateParams as UpdateParams;
use codex_app_server_protocol::ThreadSettingsUpdateResponse as UpdateResponse;
use codex_app_server_protocol::ThreadSettingsUpdatedNotification as SettingsUpdated;
use codex_app_server_protocol::ThreadStartParams as StartParams;
use codex_app_server_protocol::TurnStartParams as TurnParams;
use codex_app_server_protocol::TurnStatus;
use codex_app_server_protocol::UserInput;
use codex_features::Feature;
use codex_models_manager::bundled_models_response;
use codex_protocol::openai_models::ModelsResponse;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::timeout;
use wiremock::MockServer;

const TIMEOUT: Duration = Duration::from_secs(10);
const MODEL: &str = "protected-model";
const MODEL_ALIAS: &str = "provider_1/protected-model";
const ORDINARY_MODEL: &str = "mock-model";
const REQUIREMENTS: &str = "[auto_review]\nrequired_on_models = [\"protected-model\"]\n";
const UNAVAILABLE: &str = "automatic approval review is unavailable";
const APPROVAL_POLICIES: [AskForApproval; 4] = [
    UnlessTrusted,
    OnRequest,
    AskForApproval::Granular {
        sandbox_approval: true,
        rules: false,
        skill_approval: false,
        request_permissions: true,
        mcp_elicitations: false,
    },
    Never,
];

macro_rules! params {
    ($ty:ident, $($field:ident $(= $value:expr)?),* $(,)?) => {
        $ty { $($field $( : $value)?,)* ..Default::default() }
    };
}

async fn app_server(
    config: MockResponsesConfig,
    requirements: &str,
) -> Result<(TempDir, TestAppServer)> {
    let home = TempDir::new()?;
    config
        .disable_feature(Feature::ComputerUse)
        .with_provider_config("supports_websockets = false")
        .write(home.path())?;
    std::fs::write(home.path().join("requirements.toml"), requirements)?;
    let server = TestAppServer::builder()
        .with_codex_home(home.path())
        .build_initialized_with_timeout(TIMEOUT)
        .await?;
    Ok((home, server))
}

async fn managed_server(uri: &str) -> Result<(TempDir, TestAppServer)> {
    app_server(
        MockResponsesConfig::new(uri).with_approval_policy("on-request"),
        REQUIREMENTS,
    )
    .await
}

async fn assert_error(server: &mut TestAppServer, request_id: i64, message: &str) -> Result<()> {
    let error: JSONRPCError = timeout(
        TIMEOUT,
        server.read_stream_until_error_message(RequestId::Integer(request_id)),
    )
    .await??;
    assert_eq!(error.error.code, -32600);
    assert!(error.error.message.contains(message), "{error:?}");
    Ok(())
}

fn protected_error(model: &str) -> String {
    format!("model `{model}` requires automatic approval review, which is unavailable")
}

async fn assert_loaded_threads(server: &mut TestAppServer, expected: &[String]) -> Result<()> {
    let id = server
        .send_thread_loaded_list_request(ThreadLoadedListParams::default())
        .await?;
    let response: ThreadLoadedListResponse = timeout(TIMEOUT, server.read_response(id)).await??;
    assert_eq!(response.data.as_slice(), expected);
    assert_eq!(response.next_cursor, None);
    Ok(())
}

fn assert_no_notifications(server: &TestAppServer, methods: &[&str]) {
    let pending = server.pending_notification_methods();
    for method in methods {
        assert!(
            !pending.iter().any(|pending| pending.as_str() == *method),
            "{pending:?}"
        );
    }
}

async fn response_request_count(server: &MockServer) -> Result<usize> {
    Ok(server
        .received_requests()
        .await
        .context("mock server did not record requests")?
        .iter()
        .filter(|request| request.url.path().ends_with("/responses"))
        .count())
}

async fn request_count(server: &MockServer) -> Result<usize> {
    Ok(server
        .received_requests()
        .await
        .context("mock server did not record requests")?
        .len())
}

fn input(text: &str) -> Vec<UserInput> {
    vec![UserInput::Text {
        text: text.to_string(),
        text_elements: Vec::new(),
    }]
}

#[tokio::test]
async fn thread_start_refuses_protected_models_and_unavailable_review() -> Result<()> {
    let responses = create_mock_responses_server_repeating_assistant("Done").await;
    let (_home, mut server) = managed_server(&responses.uri()).await?;
    for model in [MODEL, MODEL_ALIAS] {
        let id = server
            .send_thread_start_request_with_auto_env(params!(
                StartParams,
                model = Some(model.to_string()),
            ))
            .await?;
        assert_error(&mut server, id, &protected_error(model)).await?;
        for approval_policy in APPROVAL_POLICIES {
            let id = server
                .send_thread_start_request_with_auto_env(params!(
                    StartParams,
                    model = Some(model.to_string()),
                    approval_policy = Some(approval_policy),
                    approvals_reviewer = Some(User),
                ))
                .await?;
            assert_error(&mut server, id, &protected_error(model)).await?;
        }
        let id = server
            .send_thread_start_request_with_auto_env(params!(
                StartParams,
                model = Some(model.to_string()),
                approvals_reviewer = Some(AutoReview),
            ))
            .await?;
        assert_error(&mut server, id, &protected_error(model)).await?;
    }
    let id = server
        .send_thread_start_request_with_auto_env(params!(
            StartParams,
            model = Some(MODEL.to_string()),
            approval_policy = Some(Never),
            approvals_reviewer = Some(User),
            sandbox = Some(SandboxMode::DangerFullAccess),
        ))
        .await?;
    assert_error(&mut server, id, &protected_error(MODEL)).await?;
    assert_loaded_threads(&mut server, &[]).await?;
    assert_no_notifications(&server, &["thread/started"]);

    let (_home, mut selected) = app_server(
        MockResponsesConfig::new(&responses.uri())
            .with_root_config("approvals_reviewer = \"auto_review\""),
        "",
    )
    .await?;
    let id = selected
        .send_thread_start_request_with_auto_env(StartParams::default())
        .await?;
    assert_error(&mut selected, id, UNAVAILABLE).await?;
    let id = selected
        .send_thread_start_request_with_auto_env(params!(
            StartParams,
            approvals_reviewer = Some(AutoReview),
        ))
        .await?;
    assert_error(&mut selected, id, UNAVAILABLE).await?;
    assert_loaded_threads(&mut selected, &[]).await?;
    assert_no_notifications(&selected, &["thread/started"]);
    let human = selected
        .start_thread(params!(StartParams, approvals_reviewer = Some(User)))
        .await?;
    assert_eq!(
        (human.model.as_str(), human.approvals_reviewer),
        (ORDINARY_MODEL, User)
    );
    assert_eq!(response_request_count(&responses).await?, 0);
    Ok(())
}

#[tokio::test]
async fn thread_and_turn_settings_refuse_review_without_publishing_or_running() -> Result<()> {
    let responses = create_mock_responses_server_repeating_assistant("Done").await;
    let (home, mut server) =
        app_server(MockResponsesConfig::new(&responses.uri()), REQUIREMENTS).await?;
    let started = server.start_thread(StartParams::default()).await?;
    assert_eq!(
        (
            started.model.as_str(),
            started.approval_policy,
            started.approvals_reviewer
        ),
        (ORDINARY_MODEL, Never, User)
    );
    let thread_id = started.thread.id;
    server.clear_message_buffer();

    for model in [MODEL, MODEL_ALIAS] {
        let id = server
            .send_thread_settings_update_request(params!(
                UpdateParams,
                thread_id = thread_id.clone(),
                model = Some(model.to_string()),
            ))
            .await?;
        assert_error(&mut server, id, &protected_error(model)).await?;
        let id = server
            .send_turn_start_request(params!(
                TurnParams,
                thread_id = thread_id.clone(),
                model = Some(model.to_string()),
                approvals_reviewer = Some(User),
                input = input("This protected turn must not run"),
            ))
            .await?;
        assert_error(&mut server, id, &protected_error(model)).await?;
        let id = server
            .send_turn_start_request(params!(
                TurnParams,
                thread_id = thread_id.clone(),
                model = Some(model.to_string()),
                input = input("This default-reviewer turn must not run"),
            ))
            .await?;
        assert_error(&mut server, id, &protected_error(model)).await?;
    }
    let id = server
        .send_thread_settings_update_request(params!(
            UpdateParams,
            thread_id = thread_id.clone(),
            approvals_reviewer = Some(AutoReview),
        ))
        .await?;
    assert_error(&mut server, id, UNAVAILABLE).await?;
    let id = server
        .send_turn_start_request(params!(
            TurnParams,
            thread_id = thread_id.clone(),
            approvals_reviewer = Some(AutoReview),
            input = input("This automatic-review turn must not run"),
        ))
        .await?;
    assert_error(&mut server, id, UNAVAILABLE).await?;
    assert_loaded_threads(&mut server, std::slice::from_ref(&thread_id)).await?;
    assert_no_notifications(&server, &["thread/settings/updated", "turn/started"]);
    assert_eq!(response_request_count(&responses).await?, 0);

    let id = server
        .send_thread_settings_update_request(params!(
            UpdateParams,
            thread_id = thread_id.clone(),
            approval_policy = Some(OnRequest),
            approvals_reviewer = Some(User),
        ))
        .await?;
    let _: UpdateResponse = timeout(TIMEOUT, server.read_response(id)).await??;
    let updated: SettingsUpdated =
        timeout(TIMEOUT, server.read_notification("thread/settings/updated")).await??;
    assert_eq!(updated.thread_id, thread_id);
    assert_eq!(
        (
            updated.thread_settings.model.as_str(),
            updated.thread_settings.approval_policy,
            updated.thread_settings.approvals_reviewer,
        ),
        (ORDINARY_MODEL, OnRequest, User)
    );
    assert_no_notifications(&server, &["thread/settings/updated", "turn/started"]);
    let completed = timeout(
        TIMEOUT,
        server.start_turn_and_wait_for_completion(params!(
            TurnParams,
            thread_id = thread_id.clone(),
            input = input("Continue with human approval"),
        )),
    )
    .await??;
    assert_eq!(completed.turn.status, TurnStatus::Completed);
    assert_eq!(completed.turn.error, None);
    let requests = responses
        .received_requests()
        .await
        .context("mock server did not record requests")?;
    let response_requests: Vec<_> = requests
        .iter()
        .filter(|request| request.url.path().ends_with("/responses"))
        .collect();
    assert_eq!(response_requests.len(), 1);
    let body = response_requests[0].body_json::<serde_json::Value>()?;
    assert_eq!(body["model"].as_str(), Some(ORDINARY_MODEL));

    server.shutdown_gracefully().await?;
    let mut resumed_server = TestAppServer::builder()
        .with_codex_home(home.path())
        .build_initialized_with_timeout(TIMEOUT)
        .await?;
    let id = resumed_server
        .send_thread_resume_request(params!(
            ResumeParams,
            thread_id,
            approvals_reviewer = Some(User),
        ))
        .await?;
    let resumed: ResumeResponse = timeout(TIMEOUT, resumed_server.read_response(id)).await??;
    assert_eq!(
        (
            resumed.model.as_str(),
            resumed.approval_policy,
            resumed.approvals_reviewer
        ),
        (ORDINARY_MODEL, OnRequest, User)
    );
    Ok(())
}

#[tokio::test]
async fn fork_refuses_protected_work_but_resume_keeps_legacy_settings() -> Result<()> {
    let responses = create_mock_responses_server_repeating_assistant("Done").await;
    let (home, mut legacy) = app_server(
        MockResponsesConfig::new(&responses.uri()).with_model(MODEL),
        "",
    )
    .await?;
    let started = legacy.start_thread(StartParams::default()).await?;
    assert_eq!(
        (started.approval_policy, started.approvals_reviewer),
        (Never, User)
    );
    let thread_id = started.thread.id;
    let completed = timeout(
        TIMEOUT,
        legacy.start_turn_and_wait_for_completion(params!(
            TurnParams,
            thread_id = thread_id.clone(),
            input = input("Save legacy settings"),
        )),
    )
    .await??;
    assert_eq!(completed.turn.status, TurnStatus::Completed);
    legacy.shutdown_gracefully().await?;
    assert_eq!(response_request_count(&responses).await?, 1);

    MockResponsesConfig::new(&responses.uri())
        .with_approval_policy("on-request")
        .disable_feature(Feature::ComputerUse)
        .with_provider_config("supports_websockets = false")
        .write(home.path())?;
    std::fs::write(home.path().join("requirements.toml"), REQUIREMENTS)?;
    let mut server = TestAppServer::builder()
        .with_codex_home(home.path())
        .build_initialized_with_timeout(TIMEOUT)
        .await?;

    let id = server
        .send_thread_fork_request(params!(
            ForkParams,
            thread_id = thread_id.clone(),
            model = Some(MODEL.to_string()),
            approval_policy = Some(Never),
            approvals_reviewer = Some(User),
            sandbox = Some(SandboxMode::DangerFullAccess),
        ))
        .await?;
    assert_error(&mut server, id, &protected_error(MODEL)).await?;
    let id = server
        .send_thread_fork_request(params!(
            ForkParams,
            thread_id = thread_id.clone(),
            model = Some(MODEL_ALIAS.to_string()),
        ))
        .await?;
    assert_error(&mut server, id, &protected_error(MODEL_ALIAS)).await?;
    let id = server
        .send_thread_fork_request(params!(
            ForkParams,
            thread_id = thread_id.clone(),
            model = Some(ORDINARY_MODEL.to_string()),
            approvals_reviewer = Some(AutoReview),
        ))
        .await?;
    assert_error(&mut server, id, UNAVAILABLE).await?;
    assert_loaded_threads(&mut server, &[]).await?;
    assert_no_notifications(&server, &["thread/started"]);
    assert_eq!(response_request_count(&responses).await?, 1);

    let protected_resume_requests = || {
        [
            (
                params!(
                    ResumeParams,
                    thread_id = thread_id.clone(),
                    model = Some(MODEL.to_string())
                ),
                MODEL,
            ),
            (
                params!(
                    ResumeParams,
                    thread_id = thread_id.clone(),
                    config = Some(
                        [("model".to_string(), json!(MODEL_ALIAS))]
                            .into_iter()
                            .collect()
                    )
                ),
                MODEL_ALIAS,
            ),
            (
                params!(
                    ResumeParams,
                    thread_id = thread_id.clone(),
                    approvals_reviewer = Some(User)
                ),
                MODEL,
            ),
            (
                params!(
                    ResumeParams,
                    thread_id = thread_id.clone(),
                    config = Some(
                        [("approvals_reviewer".to_string(), json!("user"))]
                            .into_iter()
                            .collect()
                    )
                ),
                MODEL,
            ),
        ]
    };
    let requests_before_refusals = request_count(&responses).await?;
    for (params, model) in protected_resume_requests() {
        let id = server.send_thread_resume_request(params).await?;
        assert_error(&mut server, id, &protected_error(model)).await?;
    }
    assert_eq!(request_count(&responses).await?, requests_before_refusals);
    for params in [
        params!(
            ResumeParams,
            thread_id = thread_id.clone(),
            approvals_reviewer = Some(AutoReview)
        ),
        params!(
            ResumeParams,
            thread_id = thread_id.clone(),
            config = Some(
                [("approvals_reviewer".to_string(), json!("auto_review"))]
                    .into_iter()
                    .collect()
            )
        ),
    ] {
        let id = server.send_thread_resume_request(params).await?;
        assert_error(&mut server, id, UNAVAILABLE).await?;
    }
    assert_loaded_threads(&mut server, &[]).await?;
    let id = server
        .send_thread_resume_request(params!(
            ResumeParams,
            thread_id = thread_id.clone(),
            history_window = Some(ThreadResumeHistoryWindow::LatestCompaction)
        ))
        .await?;
    let resumed: ResumeResponse = timeout(TIMEOUT, server.read_response(id)).await??;
    assert!(resumed.history_window.is_some());
    assert_eq!(
        (
            resumed.model.as_str(),
            resumed.approval_policy,
            resumed.approvals_reviewer
        ),
        (MODEL, Never, User)
    );
    server.clear_message_buffer();
    let id = server
        .send_turn_start_request(params!(
            TurnParams,
            thread_id = thread_id.clone(),
            input = input("This restored protected turn must not run"),
        ))
        .await?;
    assert_error(&mut server, id, &protected_error(MODEL)).await?;
    let requests_before_refusals = request_count(&responses).await?;
    for (params, model) in protected_resume_requests() {
        let id = server.send_thread_resume_request(params).await?;
        assert_error(&mut server, id, &protected_error(model)).await?;
    }
    for approvals_reviewer in [None, Some(User)] {
        let id = server
            .send_thread_resume_request(params!(
                ResumeParams,
                thread_id = thread_id.clone(),
                approvals_reviewer,
                config = Some([("model".to_string(), json!(null))].into_iter().collect())
            ))
            .await?;
        assert_error(&mut server, id, &protected_error(MODEL)).await?;
    }
    assert_eq!(request_count(&responses).await?, requests_before_refusals);
    assert_loaded_threads(&mut server, std::slice::from_ref(&thread_id)).await?;
    assert_no_notifications(
        &server,
        &["thread/started", "thread/settings/updated", "turn/started"],
    );
    for params in [
        params!(
            ResumeParams,
            thread_id = thread_id.clone(),
            approvals_reviewer = Some(AutoReview)
        ),
        params!(
            ResumeParams,
            thread_id = thread_id.clone(),
            config = Some(
                [("approvals_reviewer".to_string(), json!("auto_review"))]
                    .into_iter()
                    .collect()
            )
        ),
    ] {
        let id = server.send_thread_resume_request(params).await?;
        assert_error(&mut server, id, UNAVAILABLE).await?;
    }
    let id = server
        .send_thread_resume_request(params!(ResumeParams, thread_id = thread_id.clone()))
        .await?;
    let resumed: ResumeResponse = timeout(TIMEOUT, server.read_response(id)).await??;
    assert_eq!(
        (
            resumed.model.as_str(),
            resumed.approval_policy,
            resumed.approvals_reviewer
        ),
        (MODEL, Never, User)
    );
    let id = server
        .send_thread_resume_request(params!(
            ResumeParams,
            thread_id = thread_id.clone(),
            model = Some(ORDINARY_MODEL.to_string()),
            approvals_reviewer = Some(User),
            config = Some(
                [
                    ("model".to_string(), json!(MODEL)),
                    ("approvals_reviewer".to_string(), json!("auto_review")),
                ]
                .into_iter()
                .collect()
            )
        ))
        .await?;
    let rejoined: ResumeResponse = timeout(TIMEOUT, server.read_response(id)).await??;
    assert_eq!(rejoined.model, MODEL);
    let id = server
        .send_thread_resume_request(params!(
            ResumeParams,
            thread_id = thread_id.clone(),
            model = Some(ORDINARY_MODEL.to_string()),
            approvals_reviewer = Some(User),
            config = Some([("model".to_string(), json!(null))].into_iter().collect())
        ))
        .await?;
    let rejoined: ResumeResponse = timeout(TIMEOUT, server.read_response(id)).await??;
    assert_eq!(rejoined.model, MODEL);
    let id = server
        .send_thread_resume_request(params!(
            ResumeParams,
            thread_id = thread_id.clone(),
            model_provider = Some("mock_provider".to_string()),
            config = Some(
                [("model_reasoning_effort".to_string(), json!("high"))]
                    .into_iter()
                    .collect()
            )
        ))
        .await?;
    let rejoined: ResumeResponse = timeout(TIMEOUT, server.read_response(id)).await??;
    assert_eq!(rejoined.model, MODEL);
    assert_no_notifications(&server, &["thread/settings/updated", "turn/started"]);
    assert_eq!(response_request_count(&responses).await?, 1);

    server.shutdown_gracefully().await?;
    std::fs::write(
        home.path().join("requirements.toml"),
        "allowed_approvals_reviewers = [\"auto_review\"]\n",
    )?;
    let mut reviewer_managed_server = TestAppServer::builder()
        .with_codex_home(home.path())
        .build_initialized_with_timeout(TIMEOUT)
        .await?;
    let requests_before_refusal = request_count(&responses).await?;
    let id = reviewer_managed_server
        .send_thread_resume_request(params!(
            ResumeParams,
            thread_id = thread_id.clone(),
            approvals_reviewer = Some(User),
        ))
        .await?;
    assert_error(&mut reviewer_managed_server, id, UNAVAILABLE).await?;
    assert_loaded_threads(&mut reviewer_managed_server, &[]).await?;
    assert_eq!(request_count(&responses).await?, requests_before_refusal);
    let id = reviewer_managed_server
        .send_thread_resume_request(params!(ResumeParams, thread_id = thread_id.clone()))
        .await?;
    let resumed: ResumeResponse =
        timeout(TIMEOUT, reviewer_managed_server.read_response(id)).await??;
    assert_eq!(resumed.model, MODEL);
    let requests_before_refusal = request_count(&responses).await?;
    let id = reviewer_managed_server
        .send_thread_resume_request(params!(
            ResumeParams,
            thread_id = thread_id.clone(),
            config = Some([("model".to_string(), json!(null))].into_iter().collect())
        ))
        .await?;
    assert_error(&mut reviewer_managed_server, id, UNAVAILABLE).await?;
    assert_eq!(request_count(&responses).await?, requests_before_refusal);
    Ok(())
}

#[tokio::test]
async fn explicit_cold_resume_validates_the_selected_catalog_default() -> Result<()> {
    let responses = create_mock_responses_server_repeating_assistant("Done").await;
    let home = TempDir::new()?;
    let mut model = bundled_models_response()?
        .models
        .into_iter()
        .find(|model| model.slug == "gpt-5.5")
        .context("bundled catalog should include gpt-5.5")?;
    model.slug = MODEL.to_string();
    model.supported_in_api = true;
    let catalog_path = home.path().join("models.json");
    std::fs::write(
        &catalog_path,
        serde_json::to_vec(&ModelsResponse {
            models: vec![model],
        })?,
    )?;
    MockResponsesConfig::new(&responses.uri())
        .disable_feature(Feature::ComputerUse)
        .with_provider_config("supports_websockets = false")
        .with_root_config(&format!(
            "model_catalog_json = {}",
            serde_json::to_string(&catalog_path)?
        ))
        .write(home.path())?;
    let config_path = home.path().join("config.toml");
    let config = std::fs::read_to_string(&config_path)?;
    let (before, after) = config
        .split_once("model = \"mock-model\"\n")
        .context("mock configuration should contain its default model")?;
    std::fs::write(&config_path, format!("{before}{after}"))?;
    let config: toml::Value = toml::from_str(&std::fs::read_to_string(&config_path)?)?;
    assert_eq!(config.get("model"), None);
    std::fs::write(home.path().join("requirements.toml"), REQUIREMENTS)?;

    let timestamp = "2025-01-05T12-00-00";
    let mut thread_ids = Vec::new();
    for _ in 0..3 {
        let thread_id = create_fake_rollout(
            home.path(),
            timestamp,
            "2025-01-05T12:00:00Z",
            "Saved history without model metadata",
            Some("mock_provider"),
            /*git_info*/ None,
        )?;
        let path = rollout_path(home.path(), timestamp, &thread_id);
        let lines: Vec<serde_json::Value> = std::fs::read_to_string(&path)?
            .lines()
            .map(serde_json::from_str)
            .collect::<std::result::Result<_, _>>()?;
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0]["type"], "session_meta");
        assert_eq!(lines[0]["payload"]["history_mode"], "paginated");
        assert_eq!(lines[0]["payload"].get("model"), None);
        assert_eq!(lines[1]["payload"]["type"], "task_started");
        assert_eq!(lines[2]["type"], "response_item");
        assert_eq!(lines[3]["payload"]["type"], "item_completed");
        assert_eq!(lines[3]["payload"]["item"]["type"], "UserMessage");
        assert_eq!(lines[4]["payload"]["type"], "task_complete");
        thread_ids.push(thread_id);
    }

    let rejected_path = rollout_path(home.path(), timestamp, &thread_ids[0]);
    let rejected_history = std::fs::read(&rejected_path)?;
    let mut server = TestAppServer::builder()
        .with_codex_home(home.path())
        .build_initialized_with_timeout(TIMEOUT)
        .await?;
    let id = server
        .send_thread_read_request(ThreadReadParams {
            thread_id: thread_ids[0].clone(),
            include_turns: false,
        })
        .await?;
    let saved: ThreadReadResponse = timeout(TIMEOUT, server.read_response(id)).await??;
    assert_eq!(saved.thread.model, None);
    assert_loaded_threads(&mut server, &[]).await?;
    let requests_before_refusal = request_count(&responses).await?;
    let id = server
        .send_thread_resume_request(params!(
            ResumeParams,
            thread_id = thread_ids[0].clone(),
            approvals_reviewer = Some(User)
        ))
        .await?;
    assert_error(&mut server, id, &protected_error(MODEL)).await?;
    assert_loaded_threads(&mut server, &[]).await?;
    assert_no_notifications(&server, &["thread/started"]);
    assert_eq!(std::fs::read(&rejected_path)?, rejected_history);
    assert_eq!(request_count(&responses).await?, requests_before_refusal);

    let id = server
        .send_thread_resume_request(params!(ResumeParams, thread_id = thread_ids[1].clone()))
        .await?;
    let resumed: ResumeResponse = timeout(TIMEOUT, server.read_response(id)).await??;
    assert_eq!(
        (resumed.model.as_str(), resumed.approvals_reviewer),
        (MODEL, User)
    );

    let id = server
        .send_thread_resume_request(params!(
            ResumeParams,
            thread_id = thread_ids[2].clone(),
            model = Some(ORDINARY_MODEL.to_string()),
            approvals_reviewer = Some(User)
        ))
        .await?;
    let ordinary: ResumeResponse = timeout(TIMEOUT, server.read_response(id)).await??;
    assert_eq!(
        (ordinary.model.as_str(), ordinary.approvals_reviewer),
        (ORDINARY_MODEL, User)
    );
    assert_eq!(response_request_count(&responses).await?, 0);
    Ok(())
}

#[tokio::test]
async fn thread_start_refuses_managed_automatic_reviewer_requirement() -> Result<()> {
    let responses = create_mock_responses_server_repeating_assistant("Done").await;
    let (_home, mut server) = app_server(
        MockResponsesConfig::new(&responses.uri()).with_approval_policy("on-request"),
        "allowed_approvals_reviewers = [\"auto_review\"]\n",
    )
    .await?;
    for approvals_reviewer in [None, Some(User), Some(AutoReview)] {
        let id = server
            .send_thread_start_request_with_auto_env(params!(StartParams, approvals_reviewer))
            .await?;
        assert_error(&mut server, id, UNAVAILABLE).await?;
    }
    assert_loaded_threads(&mut server, &[]).await?;
    assert_no_notifications(&server, &["thread/started"]);
    assert_eq!(response_request_count(&responses).await?, 0);
    Ok(())
}
