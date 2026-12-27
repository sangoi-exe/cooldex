use anyhow::Context;
use anyhow::Result;
use app_test_support::TestAppServer;
use codex_app_server_protocol::ConfigWarningNotification;
use codex_app_server_protocol::ThreadStartParams;
use codex_app_server_protocol::TurnStartParams;
use codex_app_server_protocol::TurnStatus;
use codex_app_server_protocol::UserInput;
use codex_login::default_client::RESIDENCY_HEADER_NAME;
use core_test_support::responses;
use core_test_support::skip_if_no_network;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use std::path::Path;
use std::time::Duration;
use tempfile::TempDir;
use test_case::test_case;
use tokio::time::timeout;

use super::account::ISOLATED_AUTH_ENV;
use super::connection_handling_websocket::WsClient;
use super::connection_handling_websocket::connect_websocket;
use super::connection_handling_websocket::create_config_toml;
use super::connection_handling_websocket::read_notification_for_method;
use super::connection_handling_websocket::read_response_for_id;
use super::connection_handling_websocket::send_initialize_request;
use super::connection_handling_websocket::send_request;
use super::connection_handling_websocket::spawn_websocket_server_with_setup;
use super::connection_handling_websocket::start_thread;

const READ_TIMEOUT: Duration = Duration::from_secs(60);
const PROVIDER_RESIDENCY_ENV_VAR: &str = "CODEX_TEST_RESIDENCY_HEADER";

#[tokio::test]
async fn second_connection_preserves_residency_selected_after_startup() -> Result<()> {
    skip_if_no_network!(Ok(()));
    let backend = responses::start_mock_server().await;
    let requests = responses::mount_sse_sequence(
        &backend,
        ["first", "second"]
            .into_iter()
            .map(|id| {
                responses::sse(vec![
                    responses::ev_response_created(id),
                    responses::ev_assistant_message(id, "done"),
                    responses::ev_completed(id),
                ])
            })
            .collect(),
    )
    .await;
    let home = TempDir::new()?;
    create_config_toml(home.path(), &backend.uri(), "never")?;
    let (mut process, address) =
        spawn_websocket_server_with_setup(home.path(), "ws://127.0.0.1:0", &[], |cmd| {
            cmd.current_dir(home.path())
                .env_remove("CODEX_SQLITE_HOME")
                .env_remove("CODEX_APP_SERVER_DISABLE_MANAGED_CONFIG")
                .env(
                    "CODEX_APP_SERVER_MANAGED_CONFIG_PATH",
                    home.path().join("managed_config.toml"),
                );
            for (name, _) in ISOLATED_AUTH_ENV {
                cmd.env_remove(name);
            }
        })
        .await?;
    let mut first = connect_websocket(address).await?;
    send_initialize_request(&mut first, 1, "first_client").await?;
    read_response_for_id(&mut first, 1).await?;
    // Login picks up the new requirement, but the immutable startup config still has none.
    std::fs::write(
        home.path().join("requirements.toml"),
        "enforce_residency = 'us'\n",
    )?;
    send_request(
        &mut first,
        "account/login/start",
        2,
        Some(json!({"type": "apiKey", "apiKey": "synthetic-key"})),
    )
    .await?;
    read_response_for_id(&mut first, 2).await?;
    async fn run_turn(client: &mut WsClient) -> Result<()> {
        let thread_id = start_thread(client, 3).await?;
        send_request(
            client,
            "turn/start",
            4,
            Some(json!({"threadId": thread_id, "input": [{"type": "text", "text": "hello"}]})),
        )
        .await?;
        read_response_for_id(client, 4).await?;
        read_notification_for_method(client, "turn/completed").await?;
        Ok(())
    }
    run_turn(&mut first).await?;
    let mut second = connect_websocket(address).await?;
    send_initialize_request(&mut second, 1, "second_client").await?;
    read_response_for_id(&mut second, 1).await?;
    run_turn(&mut second).await?;
    process.kill().await?;
    assert_eq!(
        requests
            .requests()
            .iter()
            .map(|request| request.header(RESIDENCY_HEADER_NAME))
            .collect::<Vec<_>>(),
        vec![Some("us".to_string()), Some("us".to_string())]
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum ModelTransport {
    Http,
    Websocket,
}

// Merge-safety anchor: seeding a model cache here would select the parent's credentials before child isolation.
fn write_provider_config(
    codex_home: &Path,
    model_base_url: &str,
    transport: ModelTransport,
) -> Result<()> {
    let supports_websockets = matches!(transport, ModelTransport::Websocket);
    let config = format!(
        r#"model = "gpt-5.4"
approval_policy = "never"
sandbox_mode = "danger-full-access"
model_provider = "custom-openai"

[features]
shell_snapshot = false

[model_providers.custom-openai]
name = "OpenAI"
base_url = "{model_base_url}/v1"
wire_api = "responses"
request_max_retries = 0
stream_max_retries = 0
requires_openai_auth = true
supports_websockets = {supports_websockets}

[model_providers.custom-openai.http_headers]
"X-OpenAI-Internal-Codex-Residency" = "eu-static"
"x-provider-header" = "preserved"

[model_providers.custom-openai.env_http_headers]
"x-openai-internal-codex-residency" = "{PROVIDER_RESIDENCY_ENV_VAR}"
"#
    );
    std::fs::write(codex_home.join("config.toml"), config)?;
    Ok(())
}

#[test_case(ModelTransport::Http; "http")]
#[test_case(ModelTransport::Websocket; "websocket")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn managed_residency_overrides_provider_headers(transport: ModelTransport) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let http_server = responses::start_mock_server().await;
    let http_responses = responses::mount_sse_once(
        &http_server,
        responses::sse(vec![
            responses::ev_response_created("http-response"),
            responses::ev_assistant_message("http-message", "done"),
            responses::ev_completed("http-response"),
        ]),
    )
    .await;
    let websocket_server = responses::start_websocket_server(vec![vec![
        vec![
            responses::ev_response_created("prewarm-response"),
            responses::ev_completed("prewarm-response"),
        ],
        vec![
            responses::ev_response_created("websocket-response"),
            responses::ev_assistant_message("websocket-message", "done"),
            responses::ev_completed("websocket-response"),
        ],
    ]])
    .await;
    let model_base_url = match transport {
        ModelTransport::Http => http_server.uri(),
        ModelTransport::Websocket => websocket_server.uri().to_string(),
    };

    let codex_home = TempDir::new()?;
    write_provider_config(codex_home.path(), &model_base_url, transport)?;
    std::fs::write(
        codex_home.path().join("requirements.toml"),
        "enforce_residency = \"us\"\n",
    )?;

    let mut app_server = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .with_env_overrides(ISOLATED_AUTH_ENV)
        .with_env_overrides(&[
            ("OPENAI_API_KEY", Some("sk-test")),
            ("CODEX_APP_SERVER_DISABLE_MANAGED_CONFIG", None),
            ("CODEX_SQLITE_HOME", None),
            (PROVIDER_RESIDENCY_ENV_VAR, Some("eu-environment")),
        ])
        .build_initialized_with_timeout(READ_TIMEOUT)
        .await?;

    let expected_summary = format!(
        "Ignoring `{RESIDENCY_HEADER_NAME}` in `model_providers.custom-openai` because managed residency is required."
    );
    let notification = timeout(
        READ_TIMEOUT,
        app_server.read_stream_until_matching_notification(
            "managed residency configWarning",
            |notification| {
                notification.method == "configWarning"
                    && notification
                        .params
                        .as_ref()
                        .and_then(|params| params.get("summary"))
                        .and_then(Value::as_str)
                        == Some(expected_summary.as_str())
            },
        ),
    )
    .await??;
    let warning: ConfigWarningNotification = serde_json::from_value(
        notification
            .params
            .context("managed residency warning should have parameters")?,
    )?;
    assert_eq!(
        warning,
        ConfigWarningNotification {
            summary: expected_summary,
            details: None,
            path: None,
            range: None,
        }
    );

    let thread = app_server
        .start_thread(ThreadStartParams::default())
        .await?;
    let completed = timeout(
        READ_TIMEOUT,
        app_server.start_turn_and_wait_for_completion(TurnStartParams {
            thread_id: thread.thread.id,
            input: vec![UserInput::Text {
                text: "hello".to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        }),
    )
    .await??;
    assert_eq!(completed.turn.status, TurnStatus::Completed);

    let (residency_header, provider_header) = match transport {
        ModelTransport::Http => {
            let request = http_responses.single_request();
            (
                request.header(RESIDENCY_HEADER_NAME),
                request.header("x-provider-header"),
            )
        }
        ModelTransport::Websocket => {
            let handshake = websocket_server.single_handshake();
            (
                handshake.header(RESIDENCY_HEADER_NAME),
                handshake.header("x-provider-header"),
            )
        }
    };
    assert_eq!(residency_header, Some("us".to_string()));
    assert_eq!(provider_header, Some("preserved".to_string()));

    websocket_server.shutdown().await;
    Ok(())
}
