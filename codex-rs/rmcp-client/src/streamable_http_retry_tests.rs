use std::any::TypeId;

use codex_config::types::AuthKeyringBackendKind;
use codex_config::types::OAuthCredentialsStoreMode;
use codex_exec_server::Environment;
use codex_exec_server::ExecServerError;
use pretty_assertions::assert_eq;
use rmcp::model::ClientCapabilities;
use rmcp::model::Implementation;
use rmcp::model::InitializeRequestParams;
use rmcp::service::ClientInitializeError;
use rmcp::transport::DynamicTransportError;
use rmcp::transport::streamable_http_client::AuthRequiredError;
use rmcp::transport::streamable_http_client::StreamableHttpError;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::method;

use crate::McpProtocolMode;
use crate::http_client_adapter::StreamableHttpClientAdapterError;
use crate::rmcp_client::ClientOperationError;

use super::*;

#[tokio::test]
async fn later_turn_retry_uses_only_the_final_handshake_post() -> anyhow::Result<()> {
    for (mode, final_status, expected) in [
        (McpProtocolMode::V20260728, 503, true),
        (McpProtocolMode::Legacy, 403, false),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(502))
            .up_to_n_times(2)
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(final_status).set_body_string("final rejection"))
            .expect(1)
            .mount(&server)
            .await;
        let client = RmcpClient::new_streamable_http_client_with_protocol_mode(
            "handshake-retry-test",
            &server.uri(),
            Some("test-token".to_string()),
            /*http_headers*/ None,
            /*env_http_headers*/ None,
            OAuthCredentialsStoreMode::File,
            AuthKeyringBackendKind::default(),
            Environment::default_for_tests().get_http_client(),
            /*auth_provider*/ None,
            mode,
        )
        .await?;
        let error = client
            .initialize(
                InitializeRequestParams::new(
                    ClientCapabilities::default(),
                    Implementation::new("handshake-retry-test", "0.0.0"),
                ),
                Some(Duration::from_secs(10)),
                Box::new(|_, _| panic!("unexpected elicitation")),
            )
            .await
            .expect_err("the final POST was rejected")
            .context("starting MCP server");
        assert!(format!("{error:#}").contains(&format!("HTTP {final_status}: final rejection")));
        assert_eq!(
            RmcpClient::is_transient_http_initialize_error(&error),
            expected
        );
    }
    Ok(())
}

#[test]
fn later_turn_retry_requires_a_transient_rejection_in_the_final_handshake_phase() {
    let rejected = |context, status| {
        handshake_transport_error(
            context,
            StreamableHttpError::Client(StreamableHttpClientAdapterError::HandshakeRejected {
                status,
                body: String::new(),
            }),
        )
    };
    let eligible = |source| {
        RmcpClient::is_transient_http_initialize_error(&anyhow::Error::new(HandshakeError {
            source,
        }))
    };
    for status in [408, 429, 500, 502, 503, 504] {
        assert!(eligible(rejected("send initialize request", status)));
        assert!(eligible(rejected("send discover request", status)));
    }
    assert!(!eligible(rejected("send initialized notification", 503)));
    assert!(!eligible(rejected("send initialize request", 501)));
    assert!(!eligible(handshake_transport_error(
        "send initialize request",
        StreamableHttpError::UnexpectedServerResponse("HTTP 503: not a typed rejection".into()),
    )));
    assert!(!eligible(retryable_initialize_error(
        "send initialize request"
    )));
    assert!(!eligible(ClientInitializeError::LegacyFallbackFailed {
        discover: Box::new(rejected("send discover request", 503)),
        fallback: Box::new(ClientInitializeError::Cancelled),
    }));
    assert!(eligible(ClientInitializeError::LegacyFallbackFailed {
        discover: Box::new(rejected("send discover request", 404)),
        fallback: Box::new(rejected("send initialize request", 429)),
    }));
    assert!(!RmcpClient::is_transient_http_initialize_error(&anyhow!(
        "timed out handshaking with MCP server after 5s"
    )));
}

#[test]
fn retryable_initialize_error_includes_discovery_and_initialized_notification_context() {
    let contexts = [
        "send discover request",
        "send initialize request",
        "send initialized notification",
        "receive initialize response",
    ];

    assert_eq!(
        contexts.map(|context| {
            RmcpClient::is_retryable_client_initialize_error(&retryable_initialize_error(context))
        }),
        [true, true, true, false],
    );
}

#[test]
fn streamable_http_retry_classifies_transport_and_auth_errors() {
    let errors = [
        StreamableHttpError::Client(StreamableHttpClientAdapterError::HttpRequest(
            ExecServerError::RequestNotSent("enterprise policy is updating".to_string()),
        )),
        StreamableHttpError::Client(StreamableHttpClientAdapterError::HttpRequest(
            ExecServerError::HttpRequest("error sending request for url".to_string()),
        )),
        StreamableHttpError::Client(StreamableHttpClientAdapterError::HttpRequest(
            ExecServerError::Server {
                code: JSON_RPC_INTERNAL_ERROR_CODE,
                message: "http/request failed: error sending request for url".to_string(),
            },
        )),
        StreamableHttpError::Client(StreamableHttpClientAdapterError::HttpRequest(
            ExecServerError::Protocol(
                "http response stream `http-1` failed: exec-server transport disconnected"
                    .to_string(),
            ),
        )),
        StreamableHttpError::Client(StreamableHttpClientAdapterError::HttpRequest(
            ExecServerError::Protocol(
                "http response stream `http-1` received seq 2, expected 1".to_string(),
            ),
        )),
        StreamableHttpError::UnexpectedServerResponse("HTTP 502: upstream failure".into()),
        StreamableHttpError::UnexpectedServerResponse("HTTP 503: service unavailable".into()),
        StreamableHttpError::UnexpectedServerResponse("HTTP 403: forbidden".into()),
        StreamableHttpError::UnexpectedServerResponse("HTTP 400: bad request".into()),
        StreamableHttpError::Client(StreamableHttpClientAdapterError::Auth(
            codex_api::AuthError::Transient("credential refresh unavailable".to_string()),
        )),
        StreamableHttpError::Client(StreamableHttpClientAdapterError::Auth(
            codex_api::AuthError::Build("invalid authentication".to_string()),
        )),
        StreamableHttpError::Client(StreamableHttpClientAdapterError::Auth(
            codex_api::AuthError::Policy(codex_http_client::NetworkPolicyDenied::Revoked),
        )),
    ];

    assert_eq!(
        errors.map(|error| {
            let transport = DynamicTransportError::from_parts(
                "streamable_http",
                TypeId::of::<()>(),
                Box::new(error),
            );
            let error =
                ClientOperationError::from(rmcp::service::ServiceError::TransportSend(transport));
            crate::is_retryable_transport_error(&anyhow::Error::new(error).context("listing tools"))
        }),
        [
            false, true, true, true, false, true, true, false, false, true, false, false
        ],
    );
}

#[test]
fn startup_http_authentication_challenges_require_reauthorization() {
    let transport_error = || {
        DynamicTransportError::from_parts(
            "streamable_http",
            TypeId::of::<()>(),
            Box::new(
                StreamableHttpError::<StreamableHttpClientAdapterError>::AuthRequired(
                    AuthRequiredError::new("Bearer error=\"invalid_token\"".to_string()),
                ),
            ),
        )
    };
    let errors = [
        anyhow::Error::new(rmcp::service::ClientInitializeError::TransportError {
            error: transport_error(),
            context: "send initialize request".into(),
        }),
        anyhow::Error::new(ClientOperationError::from(
            rmcp::service::ServiceError::TransportSend(transport_error()),
        )),
    ];

    for error in errors {
        assert!(crate::startup_error::is_authentication_required_error(
            &error
        ));
    }
}

fn retryable_initialize_error(context: &'static str) -> rmcp::service::ClientInitializeError {
    handshake_transport_error(
        context,
        StreamableHttpError::Client(StreamableHttpClientAdapterError::HttpRequest(
            ExecServerError::HttpRequest("error sending request for url".to_string()),
        )),
    )
}

fn handshake_transport_error(
    context: &'static str,
    error: StreamableHttpError<StreamableHttpClientAdapterError>,
) -> ClientInitializeError {
    ClientInitializeError::TransportError {
        error: DynamicTransportError::from_parts(
            "streamable_http",
            TypeId::of::<()>(),
            Box::new(error),
        ),
        context: context.into(),
    }
}
