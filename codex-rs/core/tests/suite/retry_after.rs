use anyhow::Result;
use codex_api::ApiError;
use codex_api::map_api_error;
use codex_client::RetryOn;
use codex_client::RetryPolicy;
use codex_client::run_with_retry;
use codex_history::RolloutItem;
use codex_http_client::Request;
use codex_http_client::RetryAfter;
use codex_http_client::TransportError;
use codex_login::CodexAuth;
use codex_models_manager::bundled_models_response;
use codex_protocol::protocol::CodexErrorInfo;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::Op;
use codex_protocol::turn_input::TurnInputRequest;
use codex_protocol::turn_input::TurnStartOptions;
use codex_protocol::user_input::UserInput;
use core_test_support::responses;
use core_test_support::skip_if_no_network;
use core_test_support::streaming_sse::StreamingSseChunk;
use core_test_support::test_codex::TestCodex;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use http::Method;
use http::StatusCode;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;
use tokio::net::TcpSocket;
use tokio::sync::Notify;
use tokio::sync::mpsc;
use tracing::Event;
use tracing::Subscriber;
use tracing::dispatcher::DefaultGuard;
use tracing::field::Field;
use tracing::field::Visit;
use tracing::span::Attributes;
use tracing::span::Id;
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::method;
use wiremock::matchers::path;

const FIRST_RETRY_MIN_DELAY: Duration = Duration::from_millis(180);
const FIRST_RETRY_MAX_DELAY: Duration = Duration::from_millis(220);
const SECOND_RETRY_MIN_DELAY: Duration = Duration::from_millis(360);
const SECOND_RETRY_MAX_DELAY: Duration = Duration::from_millis(440);

#[derive(Debug, PartialEq, Eq)]
pub(super) struct RetryTelemetryEvent {
    attempt: u64,
    pub(super) delay: Duration,
    pub(super) layer: String,
    pub(super) operation: String,
}

#[derive(Default)]
struct RetryTelemetryVisitor {
    name: Option<String>,
    kind: Option<String>,
    attempt: Option<u64>,
    delay_ms: Option<u64>,
    layer: Option<String>,
    operation: Option<String>,
    is_responses_request: bool,
    is_error: bool,
    has_duration: bool,
    total_tokens: Option<i64>,
}

impl Visit for RetryTelemetryVisitor {
    fn record_u64(&mut self, field: &Field, value: u64) {
        match field.name() {
            "retry.attempt" => self.attempt = Some(value),
            "retry.delay_ms" => self.delay_ms = Some(value),
            "duration_ms" => self.has_duration = true,
            "tool_token_count" => self.total_tokens = i64::try_from(value).ok(),
            _ => {}
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        if field.name() == "tool_token_count" {
            self.total_tokens = Some(value);
            return;
        }
        if let Ok(value) = u64::try_from(value) {
            self.record_u64(field, value);
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "event.name" => self.name = Some(value.to_string()),
            "event.kind" => self.kind = Some(value.to_string()),
            "retry.layer" => self.layer = Some(value.to_string()),
            "retry.operation" => self.operation = Some(value.to_string()),
            "error.message" => self.is_error = true,
            "duration_ms" => self.has_duration = true,
            "tool_token_count" => self.total_tokens = value.parse().ok(),
            "message" => {
                self.is_responses_request = value
                    .split_once(": ")
                    .and_then(|(request, _)| request.split_whitespace().nth(2))
                    .is_some_and(|url| url.ends_with("/responses"));
            }
            _ => {}
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let value = format!("{value:?}");
        self.record_str(field, value.trim_matches('"'));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MappedTerminal {
    Failed,
    CompletedWithUsage(i64),
}

struct RetryTelemetryLayer {
    events: mpsc::UnboundedSender<RetryTelemetryEvent>,
    resumptions: mpsc::UnboundedSender<(Instant, Instant)>,
    mapped_terminals: mpsc::UnboundedSender<(MappedTerminal, Instant)>,
    last_request: Mutex<Option<Instant>>,
    pending_retry: Mutex<Option<Instant>>,
}

impl RetryTelemetryLayer {
    fn record_request_after_retry(&self) {
        let now = Instant::now();
        let mut last_request = self
            .last_request
            .lock()
            .expect("last request should not be poisoned");
        let started = self
            .pending_retry
            .lock()
            .expect("pending retry should not be poisoned")
            .take();
        if let Some(started) = started {
            let _ = self.resumptions.send((started, now));
        }
        *last_request = Some(now);
    }
}

impl<S> Layer<S> for RetryTelemetryLayer
where
    S: Subscriber,
{
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        if event.metadata().target() == "codex_http_client::transport" {
            let mut visitor = RetryTelemetryVisitor::default();
            event.record(&mut visitor);
            if visitor.is_responses_request {
                self.record_request_after_retry();
            }
            return;
        }

        if event.metadata().target() != "codex_otel.trace_safe" {
            return;
        }

        let mut visitor = RetryTelemetryVisitor::default();
        event.record(&mut visitor);
        if visitor.name.as_deref() == Some("codex.sse_event") {
            if visitor.kind.as_deref() == Some("response.completed") && !visitor.has_duration {
                let terminal = if visitor.is_error {
                    Some(MappedTerminal::Failed)
                } else {
                    visitor.total_tokens.map(MappedTerminal::CompletedWithUsage)
                };
                if let Some(terminal) = terminal {
                    let _ = self.mapped_terminals.send((terminal, Instant::now()));
                }
            }
            return;
        }
        if visitor.name.as_deref() != Some("codex.retry") {
            return;
        }

        let retry = RetryTelemetryEvent {
            attempt: visitor
                .attempt
                .expect("retry event should include an attempt"),
            delay: Duration::from_millis(
                visitor
                    .delay_ms
                    .expect("retry event should include its selected delay"),
            ),
            layer: visitor
                .layer
                .expect("retry event should identify its layer"),
            operation: visitor
                .operation
                .expect("retry event should identify its operation"),
        };
        // The deadline is captured before retry telemetry. Starting at the failed request
        // gives a lower bound that still holds if the test is descheduled before telemetry.
        let started = *self
            .last_request
            .lock()
            .expect("last request should not be poisoned");
        *self
            .pending_retry
            .lock()
            .expect("pending retry should not be poisoned") = started;
        let _ = self.events.send(retry);
    }

    fn on_new_span(&self, attributes: &Attributes<'_>, _id: &Id, _context: Context<'_, S>) {
        if matches!(
            attributes.metadata().name(),
            "responses_websocket.connect" | "responses_websocket.stream_request"
        ) {
            self.record_request_after_retry();
        }
    }
}

pub(super) struct RetryTelemetryCapture {
    events: mpsc::UnboundedReceiver<RetryTelemetryEvent>,
    resumptions: mpsc::UnboundedReceiver<(Instant, Instant)>,
    mapped_terminals: mpsc::UnboundedReceiver<(MappedTerminal, Instant)>,
    _subscriber: DefaultGuard,
    _interest_cache_guard: tracing::Dispatch,
}

impl RetryTelemetryCapture {
    pub(super) fn install() -> Self {
        let (sender, events) = mpsc::unbounded_channel();
        let (resumptions_sender, resumptions) = mpsc::unbounded_channel();
        let (mapped_terminals_sender, mapped_terminals) = mpsc::unbounded_channel();
        // Avoid caching no interest when another test first reaches a shared callsite.
        let interest_cache_guard =
            tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let subscriber = tracing_subscriber::registry()
            .with(RetryTelemetryLayer {
                events: sender,
                resumptions: resumptions_sender,
                mapped_terminals: mapped_terminals_sender,
                last_request: Mutex::new(None),
                pending_retry: Mutex::new(None),
            })
            .set_default();
        tracing::callsite::rebuild_interest_cache();

        Self {
            events,
            resumptions,
            mapped_terminals,
            _subscriber: subscriber,
            _interest_cache_guard: interest_cache_guard,
        }
    }

    pub(super) async fn next_retry(&mut self) -> RetryTelemetryEvent {
        tokio::time::timeout(Duration::from_secs(10), self.events.recv())
            .await
            .expect("timed out waiting for retry telemetry")
            .expect("retry telemetry subscriber should remain installed")
    }

    async fn wait_for_mapped_terminal(&mut self, expected: MappedTerminal) -> Result<Instant> {
        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some((terminal, observed_at)) = self.mapped_terminals.recv().await {
                if terminal == expected {
                    return Ok(observed_at);
                }
            }
            Err(anyhow::anyhow!(
                "mapped terminal telemetry subscriber closed"
            ))
        })
        .await?
    }

    async fn retry_window(&mut self, retry: &RetryTelemetryEvent) -> (Instant, Instant) {
        tokio::time::timeout(
            retry.delay + Duration::from_secs(10),
            self.resumptions.recv(),
        )
        .await
        .expect("timed out waiting for the request after a retry")
        .expect("retry should start another request after its sleep")
    }

    async fn assert_advised_stream_retry(
        &mut self,
        failed_at: Instant,
        retry: &RetryTelemetryEvent,
    ) {
        assert_eq!(
            (retry.layer.as_str(), retry.operation.as_str()),
            ("stream", "sampling")
        );
        let (started, resumed) = self.retry_window(retry).await;
        // The one-second deadline starts before mapping. Only the remaining delay
        // applies after mapping, independently of time spent setting up the request.
        let elapsed = resumed.duration_since(started);
        assert!(
            elapsed >= Duration::from_secs(1),
            "requests only {elapsed:?} apart"
        );
        let waited = resumed.duration_since(failed_at);
        assert!(
            waited >= retry.delay,
            "resumed {waited:?} after failure, expected at least {:?}",
            retry.delay
        );
    }
}

async fn wait_for_retry(
    telemetry: &mut RetryTelemetryCapture,
    retry: &RetryTelemetryEvent,
) -> Duration {
    let (started, resumed) = telemetry.retry_window(retry).await;
    let elapsed = resumed.duration_since(started);
    assert!(
        elapsed >= retry.delay,
        "{} {} retry waited {elapsed:?}, less than its selected {:?} delay",
        retry.layer,
        retry.operation,
        retry.delay
    );
    elapsed
}

async fn submit_user_input(test: &TestCodex, text: &str) -> Result<()> {
    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: text.to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;
    Ok(())
}

async fn wait_for_turn_completion(test: &TestCodex) {
    let EventMsg::TurnComplete(completed) = wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await
    else {
        unreachable!("predicate guarantees a turn complete event");
    };
    assert_eq!(completed.error, None, "turn should complete successfully");
}

#[derive(Default)]
struct HeldTurnItem {
    entered: Notify,
    release: Notify,
}

impl codex_extension_api::TurnItemContributor for HeldTurnItem {
    fn contribute<'a>(
        &'a self,
        _thread_store: &'a codex_extension_api::ExtensionData,
        _turn_store: &'a codex_extension_api::ExtensionData,
        item: &'a mut codex_protocol::items::TurnItem,
    ) -> codex_extension_api::ExtensionFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if item.id() == "held-reasoning" {
                self.entered.notify_one();
                self.release.notified().await;
            }
            Ok(())
        })
    }
}

#[tokio::test(flavor = "current_thread")]
async fn lite_close_observed_before_human_drain_yields_after_the_admitted_item() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let gate = Arc::new(HeldTurnItem::default());
    let mut extensions =
        codex_extension_api::ExtensionRegistryBuilder::<codex_core::config::Config>::new();
    extensions.turn_item_contributor(gate.clone());
    let server = responses::start_websocket_server(vec![
        vec![
            vec![
                responses::ev_response_created("warm"),
                responses::ev_completed("warm"),
            ],
            vec![
                responses::ev_response_created("old"),
                responses::ev_reasoning_item_added("held-reasoning", &["thinking"]),
                responses::ev_reasoning_item("held-reasoning", &["thinking"], &[]),
            ],
        ],
        vec![vec![
            responses::ev_response_created("new"),
            responses::ev_completed("new"),
        ]],
    ])
    .await;
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_model_info_override("gpt-5.4", |model| model.use_responses_lite = true)
        .with_extensions(Arc::new(extensions.build()))
        .with_config(|config| {
            config
                .features
                .enable(codex_features::Feature::InstantInterrupt)
                .unwrap();
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_websocket_server(&server)
        .await?;
    submit_user_input(&test, "first prompt").await?;
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified()).await?;
    telemetry
        .wait_for_mapped_terminal(MappedTerminal::Failed)
        .await?;
    let submission = test
        .codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "queued steer".into(),
            text_elements: Vec::new(),
        }]))
        .await?;
    assert!(matches!(
        submission,
        codex_core::TurnInputSubmission::Steered { .. }
    ));
    gate.release.notify_one();
    let follow_up = tokio::time::timeout(Duration::from_secs(10), server.wait_for_request(1, 0))
        .await?
        .body_json();
    assert!(follow_up.to_string().contains("queued steer"));
    tokio::time::timeout(Duration::from_secs(10), wait_for_turn_completion(&test)).await?;
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );
    test.codex.shutdown_and_wait().await?;
    server.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn stopped_backpressured_completion_persists_usage_and_charges_budget() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let gate = Arc::new(HeldTurnItem::default());
    let mut extensions =
        codex_extension_api::ExtensionRegistryBuilder::<codex_core::config::Config>::new();
    extensions.turn_item_contributor(gate.clone());
    let (release_tail, tail_gate) = tokio::sync::oneshot::channel();
    let mut tail = vec![responses::ev_function_call(
        "stale-plan",
        "update_plan",
        r#"{"plan":[{"step":"must not run","status":"in_progress"}]}"#,
    )];
    // Match the mapped stream's 1,600-event channel capacity; the observed completion is the blocked next send.
    tail.extend((1..1600).map(|_| responses::ev_response_created("buffered")));
    tail.push(responses::ev_completed_with_tokens("charged", 42));
    let (server, _) = core_test_support::streaming_sse::start_streaming_sse_server(vec![
        vec![
            core_test_support::streaming_sse::StreamingSseChunk {
                gate: None,
                body: responses::sse(vec![
                    responses::ev_response_created("charged"),
                    responses::ev_reasoning_item_added("held-reasoning", &["thinking"]),
                    responses::ev_reasoning_item("held-reasoning", &["thinking"], &[]),
                ]),
            },
            core_test_support::streaming_sse::StreamingSseChunk {
                gate: Some(tail_gate),
                body: responses::sse(tail),
            },
        ],
        vec![core_test_support::streaming_sse::StreamingSseChunk {
            gate: None,
            body: responses::sse(vec![
                responses::ev_response_created("follow-up"),
                responses::ev_completed("follow-up"),
            ]),
        }],
    ])
    .await;
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_extensions(Arc::new(extensions.build()))
        .with_config(|config| {
            config.model_provider.supports_websockets = false;
            config.update_plan_enabled = true;
            config.rollout_budget = Some(super::rollout_budget::rollout_budget());
            config
                .features
                .enable(codex_features::Feature::InstantInterrupt)
                .unwrap();
            config
                .features
                .disable(codex_features::Feature::EnableRequestCompression)
                .unwrap();
        })
        .build_with_streaming_server(&server)
        .await?;
    submit_user_input(&test, "first prompt").await?;
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified()).await?;
    release_tail.send(()).expect("release response tail");
    telemetry
        .wait_for_mapped_terminal(MappedTerminal::CompletedWithUsage(42))
        .await?;
    let submission = test
        .codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "queued steer".into(),
            text_elements: Vec::new(),
        }]))
        .await?;
    assert!(matches!(
        submission,
        codex_core::TurnInputSubmission::Steered { .. }
    ));
    gate.release.notify_one();
    let mut saw_completion = false;
    let mut saw_token_count = false;
    tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_event(&test.codex, |event| {
            match event {
                EventMsg::RawResponseCompleted(completed) if completed.response_id == "charged" => {
                    assert_eq!(
                        completed
                            .token_usage
                            .as_ref()
                            .map(|usage| usage.total_tokens),
                        Some(42)
                    );
                    saw_completion = true;
                }
                EventMsg::TokenCount(count)
                    if count
                        .info
                        .as_ref()
                        .is_some_and(|info| info.last_token_usage.total_tokens == 42) =>
                {
                    saw_token_count = true
                }
                EventMsg::PlanUpdate(_) => panic!("the stale buffered call must not execute"),
                EventMsg::TurnComplete(completed) => {
                    assert!(completed.error.is_none());
                    return true;
                }
                _ => {}
            }
            false
        }),
    )
    .await?;
    assert!(saw_completion && saw_token_count);
    test.codex.flush_rollout().await?;
    let history = test.codex.load_history(/*include_archived*/ false).await?;
    let records = history
        .items
        .iter()
        .filter_map(|item| match item {
            RolloutItem::TokenUsageRecord(record) if record.response_id == "charged" => {
                Some(record)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].usage.total_tokens, 42);
    let requests = server.requests().await;
    assert_eq!(requests.len(), 2);
    let follow_up: serde_json::Value = serde_json::from_slice(&requests[1])?;
    assert!(follow_up.to_string().contains("queued steer"));
    assert!(follow_up.to_string().contains("58 weighted tokens left"));
    assert!(!follow_up.to_string().contains("stale-plan"));
    test.codex.shutdown_and_wait().await?;
    server.shutdown().await;
    Ok(())
}

/// HTTP overloads recover within independent request and stream retry budgets.
#[test_case::test_case(None; "local_backoff")]
#[test_case::test_case(Some("1"); "server_advice")]
#[tokio::test(flavor = "current_thread")]
async fn responses_http_overload_recovers_after_retry(retry_after: Option<&str>) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_mock_server().await;
    let mut overload = ResponseTemplate::new(503)
        .set_body_json(json!({ "error": { "code": "server_is_overloaded" } }));
    if let Some(retry_after) = retry_after {
        overload = overload.insert_header("Retry-After", retry_after);
    }
    let response_mock = responses::mount_response_sequence(
        &server,
        vec![
            overload.clone(),
            overload,
            responses::sse_response(responses::sse(vec![
                responses::ev_response_created("recovered"),
                responses::ev_completed("recovered"),
            ])),
        ],
    )
    .await;
    let test = test_codex()
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(1);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_auto_env(&server)
        .await?;

    submit_user_input(&test, "retry the upstream overload").await?;
    let retry = telemetry.next_retry().await;
    if retry_after.is_some() {
        assert!(retry.delay <= Duration::from_secs(1));
    } else {
        assert!((FIRST_RETRY_MIN_DELAY..FIRST_RETRY_MAX_DELAY).contains(&retry.delay));
    }
    assert_eq!(
        retry,
        RetryTelemetryEvent {
            attempt: 1,
            delay: retry.delay,
            layer: "http".into(),
            operation: "request".into(),
        }
    );
    let waited = wait_for_retry(&mut telemetry, &retry).await;
    if retry_after.is_some() {
        assert!(waited >= Duration::from_secs(1));
    }
    let retry = telemetry.next_retry().await;
    if retry_after.is_some() {
        assert!(retry.delay <= Duration::from_secs(1));
    } else {
        assert!((FIRST_RETRY_MIN_DELAY..FIRST_RETRY_MAX_DELAY).contains(&retry.delay));
    }
    assert_eq!(
        retry,
        RetryTelemetryEvent {
            attempt: 1,
            delay: retry.delay,
            layer: "stream".into(),
            operation: "sampling".into(),
        }
    );
    let waited = wait_for_retry(&mut telemetry, &retry).await;
    if retry_after.is_some() {
        assert!(waited >= Duration::from_secs(1));
    }
    wait_for_turn_completion(&test).await;

    assert_eq!(response_mock.requests().len(), 3);
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn steer_during_http_retry_after_waits_for_the_endpoint_deadline() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_mock_server().await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&requests);
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(move |request: &wiremock::Request| {
            let mut requests = observed.lock().expect("request observation");
            requests.push((Instant::now(), request.body.clone()));
            if requests.len() == 1 {
                ResponseTemplate::new(503)
                    .insert_header("Retry-After", "1")
                    .set_body_json(json!({ "error": { "code": "server_is_overloaded" } }))
            } else {
                responses::sse_response(responses::sse(vec![
                    responses::ev_response_created("recovered"),
                    responses::ev_completed("recovered"),
                ]))
            }
        })
        .mount(&server)
        .await;
    let test = test_codex()
        .with_config(|config| {
            config.model_provider.supports_websockets = false;
            config.model_provider.request_max_retries = Some(1);
            config.model_provider.stream_max_retries = Some(0);
            config
                .features
                .disable(codex_features::Feature::EnableRequestCompression)
                .unwrap();
        })
        .build_with_auto_env(&server)
        .await?;

    submit_user_input(&test, "original prompt").await?;
    let retry = telemetry.next_retry().await;
    assert_eq!(
        (retry.layer.as_str(), retry.operation.as_str()),
        ("http", "request")
    );
    let submission = test
        .codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "queued steer".into(),
            text_elements: Vec::new(),
        }]))
        .await?;
    assert!(matches!(
        submission,
        codex_core::TurnInputSubmission::Steered { .. }
    ));
    assert!(wait_for_retry(&mut telemetry, &retry).await >= Duration::from_secs(1));
    tokio::time::timeout(Duration::from_secs(10), wait_for_turn_completion(&test)).await?;

    let requests = requests.lock().expect("request observation");
    assert_eq!(requests.len(), 3);
    assert!(requests[1].0.duration_since(requests[0].0) >= Duration::from_secs(1));
    let replacement: serde_json::Value = serde_json::from_slice(&requests[2].1)?;
    assert!(replacement.to_string().contains("queued steer"));
    Ok(())
}

async fn steer_with_heartbeat(test: &TestCodex) -> Result<()> {
    let submission = test
        .codex
        .start_or_steer_turn(
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: "scheduled check".into(),
                text_elements: Vec::new(),
            }])
            .on_start(TurnStartOptions {
                turn_trigger: Some("automation_heartbeat_scheduled".into()),
                ..Default::default()
            }),
        )
        .await?;
    assert!(matches!(
        submission,
        codex_core::TurnInputSubmission::Steered { .. }
    ));
    Ok(())
}

// Merge-safety anchor: hold the sampler, not the mapper. The heartbeat must not
// turn a failure already observed on the SSE stream into a successful follow-up.
#[test_case::test_case(true; "terminal_error")]
#[test_case::test_case(false; "server_deadline")]
#[tokio::test(flavor = "current_thread")]
async fn heartbeat_preserves_mapped_sse_failure(terminal: bool) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let gate = Arc::new(HeldTurnItem::default());
    let mut extensions =
        codex_extension_api::ExtensionRegistryBuilder::<codex_core::config::Config>::new();
    extensions.turn_item_contributor(gate.clone());
    let code = if terminal {
        "model_not_found"
    } else {
        "server_is_overloaded"
    };
    let (server, _) = core_test_support::streaming_sse::start_streaming_sse_server(vec![
        vec![StreamingSseChunk {
            gate: None,
            body: responses::sse(vec![
                responses::ev_response_created("old"),
                responses::ev_reasoning_item_added("held-reasoning", &["thinking"]),
                responses::ev_reasoning_item("held-reasoning", &["thinking"], &[]),
                responses::ev_function_call(
                    "stale-plan",
                    "update_plan",
                    r#"{"plan":[{"step":"must not run","status":"in_progress"}]}"#,
                ),
                json!({"type": "response.failed", "response": {"id": "old", "error": {
                    "code": code, "message": "provider failure", "headers": {"Retry-After": "1"}
                }}}),
            ]),
        }],
        vec![StreamingSseChunk {
            gate: None,
            body: responses::sse_completed("follow-up"),
        }],
    ])
    .await;
    let test = test_codex()
        .with_extensions(Arc::new(extensions.build()))
        .with_config(|config| {
            config.model_provider.supports_websockets = false;
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
            config.update_plan_enabled = true;
            config
                .features
                .enable(codex_features::Feature::InstantInterrupt)
                .unwrap();
            config
                .features
                .disable(codex_features::Feature::EnableRequestCompression)
                .unwrap();
        })
        .build_with_streaming_server(&server)
        .await?;
    submit_user_input(&test, "first prompt").await?;
    tokio::time::timeout(Duration::from_secs(10), gate.entered.notified()).await?;
    let failed_at = telemetry
        .wait_for_mapped_terminal(MappedTerminal::Failed)
        .await?;
    steer_with_heartbeat(&test).await?;
    gate.release.notify_one();

    if terminal {
        assert_terminal_failure(&test, CodexErrorInfo::ModelNotFound, 0).await?;
        assert_eq!(server.requests().await.len(), 1);
    } else {
        tokio::time::timeout(Duration::from_secs(10), server.wait_for_request_count(2)).await?;
        let retry = telemetry.events.try_recv().unwrap_or_else(|error| {
            panic!(
                "follow-up {:?} after failure without a retry decision: {error}",
                failed_at.elapsed()
            )
        });
        telemetry
            .assert_advised_stream_retry(failed_at, &retry)
            .await;
        wait_for_turn_completion(&test).await;
        let requests = server.requests().await;
        assert_eq!(requests.len(), 2);
        let follow_up: serde_json::Value = serde_json::from_slice(&requests[1])?;
        assert!(follow_up["input"].to_string().contains("scheduled check"));
        assert!(!follow_up["input"].to_string().contains("stale-plan"));
        test.codex.shutdown_and_wait().await?;
    }
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );
    server.shutdown().await;
    Ok(())
}

#[derive(Clone, Copy)]
enum DrainInput {
    Human,
    Heartbeat,
    HumanThenHeartbeat,
}

#[derive(Clone, Copy)]
enum DrainEnd {
    Close,
    CloseAfterStart,
    AdvisedFailure,
    TerminalFailure,
}

// Merge-safety anchor: a heartbeat can initiate a Lite drain or arrive during a human drain's advised wait.
#[test_case::test_case(DrainInput::Human, DrainEnd::Close; "human_plain_close")]
#[test_case::test_case(DrainInput::Human, DrainEnd::AdvisedFailure; "human_advised_failure")]
#[test_case::test_case(DrainInput::Heartbeat, DrainEnd::Close; "heartbeat_plain_close")]
#[test_case::test_case(DrainInput::Heartbeat, DrainEnd::CloseAfterStart; "heartbeat_close_with_unfinished_reasoning")]
#[test_case::test_case(DrainInput::Heartbeat, DrainEnd::AdvisedFailure; "heartbeat_advised_failure")]
#[test_case::test_case(DrainInput::Heartbeat, DrainEnd::TerminalFailure; "heartbeat_terminal_failure")]
#[test_case::test_case(DrainInput::HumanThenHeartbeat, DrainEnd::AdvisedFailure; "heartbeat_during_human_retry")]
#[tokio::test(flavor = "current_thread")]
async fn lite_drain_distinguishes_close_from_provider_failure(
    input: DrainInput,
    end: DrainEnd,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let reasoning = responses::ev_reasoning_item("held-reasoning", &["thinking"], &[]);
    let drain_events = match end {
        DrainEnd::Close => vec![],
        DrainEnd::CloseAfterStart => vec![responses::ev_reasoning_item_added(
            "unfinished",
            &["Still working"],
        )],
        DrainEnd::AdvisedFailure => vec![json!({
            "type": "response.failed",
            "response": {"id": "old", "error": {
                "code": "temporary_failure", "message": "try later", "headers": {"retry-after": "1"}
            }}
        })],
        DrainEnd::TerminalFailure => vec![json!({
            "type": "response.failed",
            "response": {"id": "old", "error": {
                "code": "model_not_found", "message": "Access to this deployment ended."
            }}
        })],
    };
    let server = responses::start_websocket_server(vec![
        vec![
            vec![
                responses::ev_response_created("warm"),
                responses::ev_completed("warm"),
            ],
            vec![
                responses::ev_response_created("old"),
                responses::ev_reasoning_item_added("held-reasoning", &["thinking"]),
                reasoning.clone(),
            ],
            drain_events,
        ],
        vec![vec![
            responses::ev_response_created("new"),
            responses::ev_completed("new"),
        ]],
    ])
    .await;
    let mut gate = server.observe_response_event(&reasoning);
    let test = test_codex()
        .with_model("gpt-5.4")
        .with_model_info_override("gpt-5.4", |model| model.use_responses_lite = true)
        .with_config(|config| {
            config
                .features
                .enable(codex_features::Feature::InstantInterrupt)
                .unwrap();
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_websocket_server(&server)
        .await?;
    submit_user_input(&test, "first prompt").await?;
    tokio::time::timeout(
        Duration::from_secs(10),
        wait_for_event(&test.codex, |event| {
            matches!(event, EventMsg::ItemStarted(started)
            if matches!(&started.item, codex_protocol::items::TurnItem::Reasoning(_)))
        }),
    )
    .await?;
    gate.wait_until_reached().await?;
    if matches!(input, DrainInput::Heartbeat) {
        steer_with_heartbeat(&test).await?;
    } else {
        let submission = test
            .codex
            .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
                text: "queued steer".into(),
                text_elements: Vec::new(),
            }]))
            .await?;
        assert!(matches!(
            submission,
            codex_core::TurnInputSubmission::Steered { .. }
        ));
    }
    gate.release().await?;
    let interrupt = tokio::time::timeout(Duration::from_secs(10), server.wait_for_request(0, 2))
        .await?
        .body_json();
    assert_eq!(interrupt["type"], "response.interrupt");
    if matches!(end, DrainEnd::TerminalFailure) {
        assert_terminal_failure(&test, CodexErrorInfo::ModelNotFound, 0).await?;
        assert_eq!(server.single_connection().len(), 3);
        assert_eq!(
            telemetry.events.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        );
        server.shutdown().await;
        return Ok(());
    }
    if matches!(end, DrainEnd::AdvisedFailure) {
        let failed_at = telemetry
            .wait_for_mapped_terminal(MappedTerminal::Failed)
            .await?;
        let retry = telemetry.next_retry().await;
        if matches!(input, DrainInput::HumanThenHeartbeat) {
            steer_with_heartbeat(&test).await?;
        }
        telemetry
            .assert_advised_stream_retry(failed_at, &retry)
            .await;
    } else if matches!(end, DrainEnd::CloseAfterStart) {
        let retry = telemetry.next_retry().await;
        assert_eq!(retry.attempt, 1);
        assert_eq!(retry.layer, "stream");
        assert_eq!(retry.operation, "sampling");
    }
    let follow_up = tokio::time::timeout(Duration::from_secs(10), server.wait_for_request(1, 0))
        .await?
        .body_json();
    if matches!(end, DrainEnd::CloseAfterStart) {
        assert_eq!(follow_up["previous_response_id"], serde_json::Value::Null);
    }
    let follow_up = follow_up["input"].to_string();
    if !matches!(input, DrainInput::Heartbeat) {
        assert!(follow_up.contains("queued steer"));
    }
    if !matches!(input, DrainInput::Human) {
        assert!(follow_up.contains("scheduled check"));
    }
    tokio::time::timeout(Duration::from_secs(10), wait_for_turn_completion(&test)).await?;
    if matches!(end, DrainEnd::Close | DrainEnd::CloseAfterStart) {
        assert_eq!(
            telemetry.events.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        );
    }
    test.codex.shutdown_and_wait().await?;
    server.shutdown().await;
    Ok(())
}

/// A 429 with server advice retries in the sampling loop and completes without a terminal error.
#[test_case::test_case(false; "ordinary_retry")]
#[test_case::test_case(true; "heartbeat_during_retry")]
#[tokio::test(flavor = "current_thread")]
async fn responses_http_429_uses_retry_after(heartbeat: bool) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_response_sequence(
        &server,
        vec![
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "1")
                .set_body_json(json!({ "error": { "code": "rate_limit_exceeded" } })),
            responses::sse_response(responses::sse(vec![
                responses::ev_response_created("recovered"),
                responses::ev_completed("recovered"),
            ])),
        ],
    )
    .await;
    let test = test_codex()
        .with_config(|config| {
            config
                .features
                .enable(codex_features::Feature::InstantInterrupt)
                .unwrap();
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_auto_env(&server)
        .await?;

    submit_user_input(&test, "retry the rate-limited request").await?;
    let retry = telemetry.next_retry().await;
    assert!(retry.delay <= Duration::from_secs(1));
    assert_eq!(
        retry,
        RetryTelemetryEvent {
            attempt: 1,
            delay: retry.delay,
            layer: "stream".into(),
            operation: "sampling".into(),
        }
    );
    if heartbeat {
        steer_with_heartbeat(&test).await?;
    }
    assert!(wait_for_retry(&mut telemetry, &retry).await >= Duration::from_secs(1));
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::Error(error) => panic!("unexpected terminal error: {error:?}"),
            EventMsg::TurnComplete(completed) => {
                assert_eq!(completed.error, None);
                break;
            }
            _ => {}
        }
    }
    assert_eq!(response_mock.requests().len(), 2);
    if heartbeat {
        assert!(
            response_mock.requests()[1]
                .message_input_texts("user")
                .iter()
                .any(|text| text == "scheduled check")
        );
    }
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );
    Ok(())
}

/// Check backoff without a live server or tracing events coordinating the retry loop.
#[tokio::test(start_paused = true)]
async fn http_retry_backoff_exhausts_attempts() {
    let attempts = Mutex::new(Vec::new());
    let result = run_with_retry(
        RetryPolicy {
            max_attempts: 2,
            base_delay: Duration::from_millis(200),
            retry_on: RetryOn {
                retry_429: false,
                retry_5xx: true,
                retry_transport: false,
            },
        },
        || Request::new(Method::POST, "http://localhost/v1/responses".into()),
        |_, attempt| {
            attempts
                .lock()
                .expect("retry attempts should not be poisoned")
                .push((attempt, tokio::time::Instant::now()));
            std::future::ready(Err::<(), _>(TransportError::Http {
                retry_after: None,
                status: StatusCode::SERVICE_UNAVAILABLE,
                url: None,
                headers: None,
                body: None,
            }))
        },
    )
    .await;

    assert!(
        matches!(result, Err(TransportError::Http { status, .. }) if status == StatusCode::SERVICE_UNAVAILABLE)
    );
    let attempts = attempts
        .into_inner()
        .expect("retry attempts should not be poisoned");
    assert_eq!(
        attempts
            .iter()
            .map(|(attempt, _)| *attempt)
            .collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    assert!(
        (FIRST_RETRY_MIN_DELAY..=FIRST_RETRY_MAX_DELAY).contains(&(attempts[1].1 - attempts[0].1))
    );
    assert!(
        (SECOND_RETRY_MIN_DELAY..=SECOND_RETRY_MAX_DELAY)
            .contains(&(attempts[2].1 - attempts[1].1))
    );
}

/// Exhausting HTTP retries and mapping the error preserve the last server deadline.
#[tokio::test(start_paused = true)]
async fn exhausted_http_retries_preserve_deadline_through_error_mapping() {
    use tokio::time::Instant;

    let started = Instant::now();
    let transport_error = run_with_retry(
        RetryPolicy {
            max_attempts: 1,
            base_delay: Duration::from_millis(200),
            retry_on: RetryOn {
                retry_429: false,
                retry_5xx: true,
                retry_transport: false,
            },
        },
        || Request::new(Method::POST, "http://localhost/v1/responses".into()),
        |_, attempt| {
            let elapsed = Instant::now() - started;
            assert_eq!(elapsed.as_secs(), attempt * 3);
            let seconds = if attempt == 0 { 3 } else { 10 };
            std::future::ready(Err::<(), _>(TransportError::Http {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                url: None,
                headers: None,
                body: None,
                retry_after: RetryAfter::from_delay(Duration::from_secs(seconds)),
            }))
        },
    )
    .await
    .unwrap_err();
    assert_eq!(Instant::now() - started, Duration::from_secs(3));
    tokio::time::advance(Duration::from_secs(4)).await;
    let outer_error = map_api_error(ApiError::Transport(transport_error));
    let retry_after = outer_error.retry_after().expect("retry advice");
    assert_eq!(retry_after.deadline(), started + Duration::from_secs(13));
    assert_eq!(
        outer_error.server_retry_delay(),
        Some(Duration::from_secs(6))
    );
    tokio::time::advance(Duration::from_secs(6)).await;
    assert_eq!(outer_error.retry_after(), Some(retry_after));
    assert_eq!(outer_error.server_retry_delay(), Some(Duration::ZERO));
}

/// Retry advice changes delays but never extends either retry budget or its displayed count.
#[test_case::test_case(None, 0, 3; "without_advice_without_stream_retries")]
#[test_case::test_case(None, 2, 9; "without_advice_with_stream_retries")]
#[test_case::test_case(Some("0"), 0, 3; "advice_without_stream_retries")]
#[test_case::test_case(Some("0"), 2, 9; "advice_with_stream_retries")]
#[tokio::test(flavor = "current_thread")]
async fn responses_http_overload_respects_retry_limits(
    retry_after: Option<&str>,
    stream_max_retries: u64,
    expected_requests: usize,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = responses::start_mock_server().await;
    let mut overload = ResponseTemplate::new(503)
        .set_body_json(json!({ "error": { "code": "server_is_overloaded" } }));
    if let Some(retry_after) = retry_after {
        overload = overload.insert_header("Retry-After", retry_after);
    }
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(overload)
        .mount(&server)
        .await;
    let test = test_codex()
        .with_config(move |config| {
            config.model_provider.request_max_retries = Some(2);
            config.model_provider.stream_max_retries = Some(stream_max_retries);
        })
        .build_with_auto_env(&server)
        .await?;

    submit_user_input(&test, "reject the disabled model").await?;
    let mut error_events = 0;
    let mut reconnect_messages = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match wait_for_event(&test.codex, |_| true).await {
                EventMsg::Error(error) => {
                    error_events += 1;
                    assert_eq!(
                        error.codex_error_info,
                        Some(CodexErrorInfo::ServerOverloaded)
                    );
                    assert_eq!(
                        error.message,
                        "Selected model is at capacity. Please try a different model."
                    );
                }
                EventMsg::StreamError(error) => reconnect_messages.push(error.message),
                EventMsg::TurnComplete(event) => {
                    assert_eq!(
                        event.error.and_then(|error| error.codex_error_info),
                        Some(CodexErrorInfo::ServerOverloaded)
                    );
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("overload retries should finish the turn within 10 seconds");

    assert_eq!(error_events, 1);
    let expected_messages = (1..=stream_max_retries)
        .map(|retry| format!("Reconnecting... {retry}/{stream_max_retries}"))
        .collect::<Vec<_>>();
    assert_eq!(reconnect_messages, expected_messages);
    let request_count = server
        .received_requests()
        .await
        .expect("mock server should record requests")
        .into_iter()
        .filter(|request| request.url.path() == "/v1/responses")
        .count();
    assert_eq!(
        request_count, expected_requests,
        "overload should exhaust the configured retry budgets"
    );

    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn responses_http_504_preserves_status_after_stream_retry() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = responses::start_mock_server().await;
    let response_mock =
        responses::mount_response_sequence(&server, vec![ResponseTemplate::new(504); 2]).await;
    let test = test_codex()
        .with_config(|config| {
            config.service_tier = Some("flex".to_string());
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_auto_env(&server)
        .await?;

    submit_user_input(&test, "surface the timeout after one retry").await?;
    assert_terminal_failure(
        &test,
        CodexErrorInfo::HttpConnectionFailed {
            http_status_code: Some(504),
        },
        /*expected_retries*/ 1,
    )
    .await?;
    assert_eq!(response_mock.requests().len(), 2);
    Ok(())
}

/// Remote compaction v2 uses the upstream header before another HTTP request.
#[tokio::test(flavor = "current_thread")]
async fn compact_v2_uses_retry_after() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_response_sequence(
        &server,
        vec![
            responses::sse_response(responses::sse(vec![
                responses::ev_response_created("seed"),
                responses::ev_completed("seed"),
            ])),
            ResponseTemplate::new(503)
                .insert_header("Retry-After", "1")
                .set_body_json(json!({ "error": { "code": "server_is_overloaded" } })),
            responses::sse_response(responses::sse(vec![
                json!({
                    "type": "response.output_item.done",
                    "item": {
                        "type": "compaction",
                        "encrypted_content": "RETRIED_COMPACTION_SUMMARY",
                    }
                }),
                responses::ev_completed("compacted"),
            ])),
        ],
    )
    .await;
    let test = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(1);
            config.model_provider.stream_max_retries = Some(0);
        })
        .build_with_auto_env(&server)
        .await?;
    test.submit_turn("seed history for compaction").await?;

    test.codex.submit(Op::Compact).await?;
    let retry = telemetry.next_retry().await;
    assert!(retry.delay <= Duration::from_secs(1));
    assert_eq!(
        retry,
        RetryTelemetryEvent {
            attempt: 1,
            delay: retry.delay,
            layer: "http".into(),
            operation: "request".into(),
        }
    );
    assert!(wait_for_retry(&mut telemetry, &retry).await >= Duration::from_secs(1));
    wait_for_turn_completion(&test).await;

    let requests = response_mock.requests();
    assert_eq!(requests.len(), 3);
    for request in &requests[1..] {
        assert_eq!(request.path(), "/v1/responses");
        assert!(
            !request.inputs_of_type("compaction_trigger").is_empty(),
            "expected a remote compaction v2 request"
        );
    }
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );
    Ok(())
}

/// Remote compaction v2 stream failures retry without using the enclosing response header.
#[tokio::test(flavor = "current_thread")]
async fn compact_v2_stream_failure_uses_local_backoff_despite_retry_after() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_response_sequence(
        &server,
        vec![
            responses::sse_response(responses::sse(vec![
                responses::ev_response_created("seed"),
                responses::ev_completed("seed"),
            ])),
            responses::sse_response(responses::sse_failed(
                "rate-limited",
                "rate_limit_exceeded",
                "Rate limit exceeded.",
            ))
            .insert_header("Retry-After", "1"),
            responses::sse_response(responses::sse(vec![
                json!({
                    "type": "response.output_item.done",
                    "item": {
                        "type": "compaction",
                        "encrypted_content": "RETRIED_COMPACTION_SUMMARY",
                    }
                }),
                responses::ev_completed("compacted"),
            ])),
        ],
    )
    .await;
    let test = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_auto_env(&server)
        .await?;
    test.submit_turn("seed history for compaction").await?;

    test.codex.submit(Op::Compact).await?;
    let retry = telemetry.next_retry().await;
    assert!((FIRST_RETRY_MIN_DELAY..FIRST_RETRY_MAX_DELAY).contains(&retry.delay));
    assert_eq!(
        retry,
        RetryTelemetryEvent {
            attempt: 1,
            delay: retry.delay,
            layer: "stream".into(),
            operation: "remote_compaction_v2".into(),
        }
    );
    wait_for_retry(&mut telemetry, &retry).await;
    wait_for_turn_completion(&test).await;

    let requests = response_mock.requests();
    assert_eq!(requests.len(), 3);
    for request in &requests[1..] {
        assert_eq!(request.path(), "/v1/responses");
        assert!(
            !request.inputs_of_type("compaction_trigger").is_empty(),
            "expected a remote compaction v2 request"
        );
    }
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );

    Ok(())
}

/// Headerless remote compaction stream rate limits exhaust retries before one terminal error.
#[tokio::test(flavor = "current_thread")]
async fn compact_v2_stream_failure_without_retry_after_exhausts_stream_retries() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_response_sequence(
        &server,
        vec![
            responses::sse_response(responses::sse(vec![
                responses::ev_response_created("seed"),
                responses::ev_completed("seed"),
            ])),
            responses::sse_response(responses::sse_failed(
                "rate-limited",
                "rate_limit_exceeded",
                "Rate limit exceeded.",
            )),
            responses::sse_response(responses::sse_failed(
                "still-rate-limited",
                "rate_limit_exceeded",
                "Rate limit exceeded.",
            )),
        ],
    )
    .await;
    let test = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_auto_env(&server)
        .await?;
    test.submit_turn("seed history for compaction").await?;

    test.codex.submit(Op::Compact).await?;
    let retry = telemetry.next_retry().await;
    assert!((FIRST_RETRY_MIN_DELAY..FIRST_RETRY_MAX_DELAY).contains(&retry.delay));
    assert_eq!(
        retry,
        RetryTelemetryEvent {
            attempt: 1,
            delay: retry.delay,
            layer: "stream".into(),
            operation: "remote_compaction_v2".into(),
        }
    );
    wait_for_retry(&mut telemetry, &retry).await;

    let mut error_events = 0;
    let mut stream_error_events = 0;
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::Error(error) => {
                error_events += 1;
                assert_eq!(
                    error.codex_error_info,
                    Some(CodexErrorInfo::RateLimitExceeded)
                );
                assert!(error.message.contains("Rate limit exceeded."));
            }
            EventMsg::StreamError(_) => stream_error_events += 1,
            EventMsg::TurnComplete(event) => {
                assert_eq!(
                    event.error.and_then(|error| error.codex_error_info),
                    Some(CodexErrorInfo::RateLimitExceeded)
                );
                break;
            }
            _ => {}
        }
    }

    assert_eq!(error_events, 1);
    assert_eq!(stream_error_events, 1);
    let requests = response_mock.requests();
    assert_eq!(requests.len(), 3);
    for request in &requests[1..] {
        assert_eq!(request.path(), "/v1/responses");
        assert!(
            !request.inputs_of_type("compaction_trigger").is_empty(),
            "expected a remote compaction v2 request"
        );
    }
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );

    Ok(())
}

/// Remote compaction honors message-only advice within its budget, with headers taking precedence.
#[test_case::test_case(Some("1"), "Try again in 4 seconds."; "nested_header")]
#[test_case::test_case(None, "Try again in 1 second."; "plaintext")]
#[tokio::test(flavor = "current_thread")]
async fn compact_v2_rate_limit_uses_server_advice(
    error_header: Option<&str>,
    message: &str,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_mock_server().await;
    let failed = responses::sse_response(responses::sse(vec![json!({
        "type": "response.failed",
        "response": {"error": {
            "code": "rate_limit_exceeded",
            "message": message,
            "headers": {"Retry-After": error_header}
        }}
    })]));
    let response_mock = responses::mount_response_sequence(
        &server,
        vec![
            responses::sse_response(responses::sse(vec![
                responses::ev_response_created("seed"),
                responses::ev_completed("seed"),
            ])),
            failed,
            responses::sse_response(responses::sse(vec![
                json!({
                    "type": "response.output_item.done",
                    "item": {
                        "type": "compaction",
                        "encrypted_content": "RETRIED_COMPACTION_SUMMARY",
                    }
                }),
                responses::ev_completed("compacted"),
            ])),
        ],
    )
    .await;
    let test = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_auto_env(&server)
        .await?;
    test.submit_turn("seed history for compaction").await?;

    test.codex.submit(Op::Compact).await?;
    let retry = telemetry.next_retry().await;
    assert!(retry.delay <= Duration::from_secs(1));
    assert_eq!(
        retry,
        RetryTelemetryEvent {
            attempt: 1,
            delay: retry.delay,
            layer: "stream".into(),
            operation: "remote_compaction_v2".into(),
        }
    );
    assert!(wait_for_retry(&mut telemetry, &retry).await >= Duration::from_secs(1));
    wait_for_turn_completion(&test).await;

    let requests = response_mock.requests();
    assert_eq!(requests.len(), 3);
    for request in &requests[1..] {
        assert_eq!(request.path(), "/v1/responses");
        assert!(
            !request.inputs_of_type("compaction_trigger").is_empty(),
            "expected a remote compaction v2 request"
        );
    }
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );

    Ok(())
}

/// Headerless remote compaction v2 overloads retain independent HTTP retries and the stream cap.
#[tokio::test(flavor = "current_thread")]
async fn compact_v2_overload_without_retry_after_exhausts_both_retry_budgets() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_mock_server().await;
    let seed = responses::sse_response(responses::sse(vec![
        responses::ev_response_created("seed"),
        responses::ev_completed("seed"),
    ]));
    let overload = ResponseTemplate::new(503)
        .set_body_json(json!({ "error": { "code": "server_is_overloaded" } }));
    let response_mock = responses::mount_response_sequence(
        &server,
        std::iter::once(seed)
            .chain(std::iter::repeat_n(overload, 9))
            .collect(),
    )
    .await;
    let test = test_codex()
        .with_auth(CodexAuth::create_dummy_chatgpt_auth_for_testing())
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(2);
            config.model_provider.stream_max_retries = Some(5);
        })
        .build_with_auto_env(&server)
        .await?;
    test.submit_turn("seed history for compaction").await?;

    test.codex.submit(Op::Compact).await?;
    for stream_attempt in 0..=2 {
        if stream_attempt > 0 {
            let retry = telemetry.next_retry().await;
            let expected_delay = if stream_attempt == 1 {
                FIRST_RETRY_MIN_DELAY..FIRST_RETRY_MAX_DELAY
            } else {
                SECOND_RETRY_MIN_DELAY..SECOND_RETRY_MAX_DELAY
            };
            assert!(expected_delay.contains(&retry.delay));
            assert_eq!(
                retry,
                RetryTelemetryEvent {
                    attempt: stream_attempt,
                    delay: retry.delay,
                    layer: "stream".into(),
                    operation: "remote_compaction_v2".into(),
                }
            );
            wait_for_retry(&mut telemetry, &retry).await;
        }
        for (attempt, expected_delay) in [
            (1, FIRST_RETRY_MIN_DELAY..FIRST_RETRY_MAX_DELAY),
            (2, SECOND_RETRY_MIN_DELAY..SECOND_RETRY_MAX_DELAY),
        ] {
            let retry = telemetry.next_retry().await;
            assert!(expected_delay.contains(&retry.delay));
            assert_eq!(
                retry,
                RetryTelemetryEvent {
                    attempt,
                    delay: retry.delay,
                    layer: "http".into(),
                    operation: "request".into(),
                }
            );
            wait_for_retry(&mut telemetry, &retry).await;
        }
    }
    let mut error_events = 0;
    let mut stream_error_events = 0;
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::Error(error) => {
                error_events += 1;
                assert_eq!(
                    error.codex_error_info,
                    Some(CodexErrorInfo::ServerOverloaded)
                );
                assert!(
                    error
                        .message
                        .contains("Selected model is at capacity. Please try a different model.")
                );
            }
            EventMsg::StreamError(_) => stream_error_events += 1,
            EventMsg::TurnComplete(event) => {
                assert_eq!(
                    event.error.and_then(|error| error.codex_error_info),
                    Some(CodexErrorInfo::ServerOverloaded)
                );
                break;
            }
            _ => {}
        }
    }

    assert_eq!(error_events, 1);
    assert_eq!(stream_error_events, 2);
    let requests = response_mock.requests();
    assert_eq!(
        requests.len(),
        10,
        "expected a seed request and nine attempts under the remote compaction v2 stream cap"
    );
    for request in &requests[1..] {
        assert_eq!(request.path(), "/v1/responses");
        assert!(
            !request.inputs_of_type("compaction_trigger").is_empty(),
            "expected a remote compaction v2 request"
        );
    }
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );

    Ok(())
}

/// SSE failures currently retry with local backoff instead of the enclosing response header.
#[tokio::test(flavor = "current_thread")]
async fn sse_failure_uses_local_backoff_despite_retry_after() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_response_sequence(
        &server,
        vec![
            responses::sse_response(responses::sse(vec![
                json!({
                    "type": "error",
                    "error": {
                        "type": "tokens",
                        "code": "rate_limit_exceeded",
                        "message": "Rate limit exceeded."
                    }
                }),
                json!({
                    "type": "response.failed",
                    "response": {
                        "id": "rate-limited",
                        "status": "failed",
                        "error": {
                            "code": "rate_limit_exceeded",
                            "message": "Rate limit exceeded."
                        }
                    }
                }),
            ]))
            .insert_header("Retry-After", "1"),
            responses::sse_response(responses::sse(vec![
                responses::ev_response_created("recovered"),
                responses::ev_completed("recovered"),
            ])),
        ],
    )
    .await;
    let test = test_codex()
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_auto_env(&server)
        .await?;

    submit_user_input(&test, "retry the rate-limited stream").await?;
    let retry = telemetry.next_retry().await;
    assert!((FIRST_RETRY_MIN_DELAY..FIRST_RETRY_MAX_DELAY).contains(&retry.delay));
    assert_eq!(
        retry,
        RetryTelemetryEvent {
            attempt: 1,
            delay: retry.delay,
            layer: "stream".into(),
            operation: "sampling".into(),
        }
    );
    wait_for_retry(&mut telemetry, &retry).await;
    wait_for_turn_completion(&test).await;

    assert_eq!(response_mock.requests().len(), 2);
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );
    Ok(())
}

/// Headerless sampled stream rate limits exhaust retries before one terminal error.
#[test_case::test_case("rate_limit_exceeded"; "rate_limit")]
#[test_case::test_case("slow_down"; "slow_down")]
#[tokio::test(flavor = "current_thread")]
async fn sse_failure_without_retry_after_exhausts_stream_retries(code: &str) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_response_sequence(
        &server,
        vec![
            responses::sse_response(responses::sse_failed(
                "rate-limited",
                code,
                "Rate limit exceeded.",
            )),
            responses::sse_response(responses::sse_failed(
                "still-rate-limited",
                code,
                "Rate limit exceeded.",
            )),
        ],
    )
    .await;
    let test = test_codex()
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_auto_env(&server)
        .await?;

    submit_user_input(&test, "exhaust the headerless rate-limited stream").await?;
    let retry = telemetry.next_retry().await;
    assert!(
        (FIRST_RETRY_MIN_DELAY..FIRST_RETRY_MAX_DELAY).contains(&retry.delay),
        "{retry:?}",
    );
    assert_eq!(
        retry,
        RetryTelemetryEvent {
            attempt: 1,
            delay: retry.delay,
            layer: "stream".into(),
            operation: "sampling".into(),
        }
    );
    wait_for_retry(&mut telemetry, &retry).await;

    let mut error_events = 0;
    let mut stream_error_events = 0;
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::Error(error) => {
                error_events += 1;
                assert_eq!(
                    error.codex_error_info,
                    Some(CodexErrorInfo::RateLimitExceeded)
                );
                assert!(error.message.contains("Rate limit exceeded."));
            }
            EventMsg::StreamError(_) => stream_error_events += 1,
            EventMsg::TurnComplete(event) => {
                assert_eq!(
                    event.error.and_then(|error| error.codex_error_info),
                    Some(CodexErrorInfo::RateLimitExceeded)
                );
                break;
            }
            _ => {}
        }
    }

    assert_eq!(error_events, 1);
    assert_eq!(stream_error_events, 1);
    assert_eq!(response_mock.requests().len(), 2);
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );

    Ok(())
}

/// Both sources survive to the agent's retry loop, and valid headers always beat message advice.
#[test_case::test_case("rate_limit_exceeded", Some("1"), "Rate limit exceeded. Try again in 4 seconds."; "azure_style_header")]
#[test_case::test_case("rate_limit_exceeded", None, "Rate limit exceeded. Try again in 1 second."; "azure_style_plaintext")]
#[test_case::test_case("slow_down", Some("1"), "Please try again in 4.000s."; "slow_down_fractional_header")]
#[test_case::test_case("slow_down", None, "Please try again in 1.000s."; "slow_down_fractional_plaintext")]
#[test_case::test_case("rate_limit_exceeded", Some("bad"), "Try again in 1 second."; "malformed_header")]
#[test_case::test_case("server_is_overloaded", Some("1"), "This model is overloaded."; "overload_header")]
#[tokio::test(flavor = "current_thread")]
async fn sse_failure_uses_server_advice(
    code: &str,
    error_header: Option<&str>,
    message: &str,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_mock_server().await;
    let failed = responses::sse_response(responses::sse(vec![json!({
        "type": "response.failed",
        "response": {"error": {
            "code": code,
            "message": message,
            "headers": {"Retry-After": error_header}
        }}
    })]));
    let response_mock = responses::mount_response_sequence(
        &server,
        vec![
            failed,
            responses::sse_response(responses::sse(vec![
                responses::ev_response_created("recovered"),
                responses::ev_completed("recovered"),
            ])),
        ],
    )
    .await;
    let test = test_codex()
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_auto_env(&server)
        .await?;

    submit_user_input(&test, "retry after the server's advice").await?;
    let retry = telemetry.next_retry().await;
    assert!(retry.delay <= Duration::from_secs(1));
    assert_eq!(
        retry,
        RetryTelemetryEvent {
            attempt: 1,
            delay: retry.delay,
            layer: "stream".into(),
            operation: "sampling".into(),
        }
    );
    assert!(wait_for_retry(&mut telemetry, &retry).await >= Duration::from_secs(1));
    wait_for_turn_completion(&test).await;

    assert_eq!(response_mock.requests().len(), 2);
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );

    Ok(())
}

/// Enclosing HTTP advice is not mapped for SSE failures; both cases use local backoff.
#[test_case::test_case(None; "without_advice")]
#[test_case::test_case(Some("1"); "unmapped_outer_header")]
#[tokio::test(flavor = "current_thread")]
async fn sse_overload_exhausts_stream_retries(retry_after: Option<&str>) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_mock_server().await;
    let mut overload = responses::sse_response(responses::sse_failed(
        "disabled-model",
        "server_is_overloaded",
        "This model is disabled.",
    ));
    if let Some(retry_after) = retry_after {
        overload = overload.insert_header("Retry-After", retry_after);
    }
    let response_mock = responses::mount_response_sequence(&server, vec![overload; 3]).await;
    let test = test_codex()
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(2);
            config.model_provider.stream_max_retries = Some(2);
        })
        .build_with_auto_env(&server)
        .await?;

    submit_user_input(&test, "retry the streamed overload within its budget").await?;
    for (attempt, expected_delay) in [
        (1, FIRST_RETRY_MIN_DELAY..FIRST_RETRY_MAX_DELAY),
        (2, SECOND_RETRY_MIN_DELAY..SECOND_RETRY_MAX_DELAY),
    ] {
        let retry = telemetry.next_retry().await;
        assert!(expected_delay.contains(&retry.delay));
        assert_eq!(
            retry,
            RetryTelemetryEvent {
                attempt,
                delay: retry.delay,
                layer: "stream".into(),
                operation: "sampling".into(),
            }
        );
        wait_for_retry(&mut telemetry, &retry).await;
    }

    let mut error_events = 0;
    let mut stream_error_events = 0;
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::Error(error) => {
                error_events += 1;
                assert_eq!(
                    error.codex_error_info,
                    Some(CodexErrorInfo::ServerOverloaded)
                );
                assert_eq!(
                    error.message,
                    "Selected model is at capacity. Please try a different model."
                );
            }
            EventMsg::StreamError(_) => stream_error_events += 1,
            EventMsg::TurnComplete(event) => {
                assert_eq!(
                    event.error.and_then(|error| error.codex_error_info),
                    Some(CodexErrorInfo::ServerOverloaded)
                );
                break;
            }
            _ => {}
        }
    }

    assert_eq!(error_events, 1);
    assert_eq!(stream_error_events, 2);
    assert_eq!(response_mock.requests().len(), 3);
    let request_count = server
        .received_requests()
        .await
        .expect("mock server should record requests")
        .into_iter()
        .filter(|request| request.url.path() == "/v1/responses")
        .count();
    assert_eq!(
        request_count, 3,
        "SSE overload must exhaust only stream retries"
    );
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );

    Ok(())
}

async fn assert_terminal_failure(
    test: &TestCodex,
    expected: CodexErrorInfo,
    expected_retries: usize,
) -> Result<String> {
    let mut messages = Vec::new();
    let mut completions = Vec::new();
    let mut retries = 0;
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::Error(error) => {
                assert_eq!(error.codex_error_info.as_ref(), Some(&expected));
                messages.push(error.message);
            }
            EventMsg::StreamError(_) => retries += 1,
            EventMsg::TurnComplete(event) => {
                completions.push(event.error.and_then(|error| error.codex_error_info));
                test.codex.submit(Op::Shutdown).await?;
            }
            EventMsg::ShutdownComplete => break,
            _ => {}
        }
    }
    assert_eq!(completions, vec![Some(expected)]);
    assert_eq!(retries, expected_retries);
    let [message] = messages.try_into().expect("expected one terminal error");
    Ok(message)
}

#[test_case::test_case("flex_unavailable", 429, CodexErrorInfo::FlexUnavailable, "Flex capacity unavailable."; "flex")]
#[test_case::test_case("model_not_found", 404, CodexErrorInfo::ModelNotFound, "Access to this deployment ended."; "model")]
#[tokio::test(flavor = "current_thread")]
async fn http_and_sse_provider_errors_are_terminal(
    code: &str,
    status: u16,
    expected: CodexErrorInfo,
    message: &str,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let error = json!({
        "code": code, "message": message
    });
    for response in [
        ResponseTemplate::new(status)
            .insert_header("Retry-After", "300")
            .set_body_json(json!({"error": error})),
        responses::sse_response(responses::sse(vec![
            json!({"type": "error", "error": error}),
        ])),
        responses::sse_response(responses::sse_failed("failed", code, message)),
    ] {
        let server = responses::start_mock_server().await;
        let response_mock = responses::mount_response_once(&server, response).await;
        let test = test_codex()
            .with_config(|config| {
                config.service_tier = Some("flex".to_string());
                config.model_provider.request_max_retries = Some(2);
                config.model_provider.stream_max_retries = Some(2);
            })
            .build_with_auto_env(&server)
            .await?;

        submit_user_input(&test, "surface the provider error").await?;
        assert_eq!(
            assert_terminal_failure(&test, expected.clone(), /*expected_retries*/ 0).await?,
            message
        );
        assert_eq!(
            response_mock.single_request().body_json()["service_tier"],
            json!("flex")
        );
        assert_eq!(
            server
                .received_requests()
                .await
                .expect("mock server should record requests")
                .iter()
                .filter(|request| request.url.path() == "/v1/responses")
                .count(),
            1
        );
    }
    Ok(())
}

#[test_case::test_case("flex_unavailable", 429, CodexErrorInfo::FlexUnavailable, "Flex capacity unavailable."; "flex")]
#[test_case::test_case("model_not_found", 404, CodexErrorInfo::ModelNotFound, "Access to this deployment ended."; "model")]
#[tokio::test(flavor = "current_thread")]
async fn websocket_provider_errors_are_terminal(
    code: &str,
    status: u16,
    expected: CodexErrorInfo,
    message: &str,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let error = json!({
        "code": code, "message": message
    });
    for event in [
        json!({"type": "error", "status": status, "headers": {"retry-after": "300"}, "error": error}),
        json!({"type": "error", "error": {"code": code, "message": message, "headers": {"retry-after": "300"}}}),
        json!({"type": "response.failed", "response": {"error": error}}),
    ] {
        let server = responses::start_websocket_server(vec![vec![
            vec![
                responses::ev_response_created("prewarm"),
                responses::ev_completed("prewarm"),
            ],
            vec![event],
        ]])
        .await;
        let test = test_codex()
            .with_config(|config| {
                config.service_tier = Some("flex".to_string());
                config.model_catalog =
                    Some(bundled_models_response().expect("bundled models.json should parse"));
                config.model_provider.request_max_retries = Some(2);
                config.model_provider.stream_max_retries = Some(2);
            })
            .build_with_websocket_server(&server)
            .await?;

        submit_user_input(&test, "surface the provider error").await?;
        assert_eq!(
            assert_terminal_failure(&test, expected.clone(), /*expected_retries*/ 0).await?,
            message
        );
        let requests = server.single_connection();
        assert_eq!(requests.len(), 2, "prewarm and failed turn");
        assert_eq!(requests[1].body_json()["service_tier"], json!("flex"));
        server.shutdown().await;
    }
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn websocket_usage_limit_with_malformed_nested_headers_is_terminal() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let error = json!({
        "type": "error",
        "status": 429,
        "headers": {"retry-after": "300"},
        "error": {"type": "usage_limit_reached", "headers": "invalid"}
    });
    let server = responses::start_websocket_server(vec![vec![
        vec![
            responses::ev_response_created("prewarm"),
            responses::ev_completed("prewarm"),
        ],
        vec![error],
    ]])
    .await;
    let test = test_codex()
        .with_config(|config| {
            config.model_catalog = Some(bundled_models_response().expect("bundled models"));
            config.model_provider.request_max_retries = Some(2);
            config.model_provider.stream_max_retries = Some(2);
        })
        .build_with_websocket_server(&server)
        .await?;

    submit_user_input(&test, "surface the usage limit").await?;
    assert_terminal_failure(
        &test,
        CodexErrorInfo::UsageLimitExceeded,
        /*expected_retries*/ 0,
    )
    .await?;
    assert_eq!(server.single_connection().len(), 2);
    server.shutdown().await;
    Ok(())
}

/// Network reconnects keep their own attempt count without consuming stream retry budget.
#[tokio::test(flavor = "current_thread")]
async fn connection_failures_increment_retry_telemetry_without_consuming_retry_budget() -> Result<()>
{
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let bootstrap_server = responses::start_mock_server().await;
    let unavailable_socket = TcpSocket::new_v4()?;
    unavailable_socket.bind("127.0.0.1:0".parse()?)?;
    let unavailable_address = unavailable_socket.local_addr()?;

    let test = test_codex()
        .with_config(move |config| {
            config.model_provider.base_url = Some(format!("http://{unavailable_address}/v1"));
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(0);
            config.model_provider.supports_websockets = false;
        })
        .build_with_auto_env(&bootstrap_server)
        .await?;

    submit_user_input(&test, "recover after repeated network failures").await?;

    let first_retry = telemetry.next_retry().await;
    assert_eq!(
        first_retry,
        RetryTelemetryEvent {
            attempt: 1,
            delay: Duration::from_secs(5),
            layer: "stream".into(),
            operation: "sampling".into(),
        }
    );
    wait_for_retry(&mut telemetry, &first_retry).await;

    let second_retry = telemetry.next_retry().await;
    assert_eq!(
        second_retry,
        RetryTelemetryEvent {
            attempt: 2,
            delay: Duration::from_secs(10),
            layer: "stream".into(),
            operation: "sampling".into(),
        }
    );

    let recovered_server = MockServer::builder()
        .listener(unavailable_socket.listen(/*backlog*/ 128)?.into_std()?)
        .start()
        .await;
    let response_mock = responses::mount_sse_once(
        &recovered_server,
        responses::sse(vec![
            responses::ev_response_created("recovered"),
            responses::ev_completed("recovered"),
        ]),
    )
    .await;

    wait_for_retry(&mut telemetry, &second_retry).await;
    wait_for_turn_completion(&test).await;

    assert_eq!(response_mock.requests().len(), 1);
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );

    Ok(())
}

/// Retryable websocket errors reconnect after the delay reported by retry telemetry.
#[tokio::test(flavor = "current_thread")]
async fn websocket_connection_limit_retries_with_local_backoff() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_websocket_server(vec![
        vec![
            vec![
                responses::ev_response_created("prewarm"),
                responses::ev_completed("prewarm"),
            ],
            vec![json!({
                "type": "error",
                "status": 400,
                "error": {
                    "type": "invalid_request_error",
                    "code": "websocket_connection_limit_reached",
                    "message": "Responses websocket connection limit reached (60 minutes). Create a new websocket connection to continue."
                }
            })],
        ],
        vec![vec![
            responses::ev_response_created("recovered"),
            responses::ev_completed("recovered"),
        ]],
    ])
    .await;
    let test = test_codex()
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_websocket_server(&server)
        .await?;

    let warmup = server
        .wait_for_request(/*connection_index*/ 0, /*request_index*/ 0)
        .await;
    assert_eq!(warmup.body_json()["generate"].as_bool(), Some(false));
    submit_user_input(&test, "retry after reaching the websocket connection limit").await?;
    let retry = telemetry.next_retry().await;
    assert!((FIRST_RETRY_MIN_DELAY..FIRST_RETRY_MAX_DELAY).contains(&retry.delay));
    assert_eq!(
        retry,
        RetryTelemetryEvent {
            attempt: 1,
            delay: retry.delay,
            layer: "stream".into(),
            operation: "sampling".into(),
        }
    );
    wait_for_retry(&mut telemetry, &retry).await;
    wait_for_turn_completion(&test).await;

    let connections = server.connections();
    assert_eq!(connections.len(), 2);
    let request_count: usize = connections.iter().map(Vec::len).sum();
    assert_eq!(request_count, 3);
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );
    server.shutdown().await;

    Ok(())
}

/// WebSocket failed-event headers take precedence over plaintext during an allowed retry.
#[tokio::test(flavor = "current_thread")]
async fn websocket_failed_event_uses_header_over_plaintext_retry_after() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_websocket_server(vec![
        vec![
            vec![
                responses::ev_response_created("prewarm"),
                responses::ev_completed("prewarm"),
            ],
            vec![json!({
                "type": "response.failed",
                "response": {
                    "error": {
                        "code": "rate_limit_exceeded",
                        "message": "Rate limit exceeded. Try again in 4 seconds.",
                        "headers": {"Retry-After": "1"}
                    }
                }
            })],
        ],
        vec![vec![
            responses::ev_response_created("recovered"),
            responses::ev_completed("recovered"),
        ]],
    ])
    .await;
    let test = test_codex()
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_websocket_server(&server)
        .await?;

    let warmup = server
        .wait_for_request(/*connection_index*/ 0, /*request_index*/ 0)
        .await;
    assert_eq!(warmup.body_json()["generate"].as_bool(), Some(false));
    submit_user_input(&test, "retry the rate-limited websocket stream").await?;

    let retry = telemetry.next_retry().await;
    assert!(retry.delay <= Duration::from_secs(1));
    assert_eq!(
        retry,
        RetryTelemetryEvent {
            attempt: 1,
            delay: retry.delay,
            layer: "stream".into(),
            operation: "sampling".into(),
        }
    );
    assert!(wait_for_retry(&mut telemetry, &retry).await >= Duration::from_secs(1));
    wait_for_turn_completion(&test).await;

    let connections = server.connections();
    assert_eq!(
        connections.iter().map(Vec::len).collect::<Vec<_>>(),
        vec![2, 1]
    );
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );
    server.shutdown().await;

    Ok(())
}

// Merge-safety anchor: losing overload advice at the stream limit still permits the existing HTTP fallback; that transport resets the same retry budget and uses local backoff without advice.
/// WebSocket upgrade overloads reach HTTP after the retry budget; the HTTP budget resets.
#[test_case::test_case(None; "local_backoff")]
#[test_case::test_case(Some("1"); "server_advice")]
#[tokio::test(flavor = "current_thread")]
async fn websocket_upgrade_overload_retries_then_falls_back(
    retry_after: Option<&str>,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let max_retries = if retry_after.is_some() { 3 } else { 1 };
    let server = responses::start_mock_server().await;
    let prewarm_rejection = Mock::given(method("GET"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(/*s*/ 503))
        .with_priority(/*p*/ 1)
        .up_to_n_times(/*n*/ 1)
        .expect(/*r*/ 1)
        .mount_as_scoped(&server)
        .await;
    let websocket_overload = ResponseTemplate::new(/*s*/ 503)
        .set_body_json(json!({ "error": { "code": "server_is_overloaded" } }));
    let advised_overloads = if let Some(retry_after) = retry_after {
        Some(
            Mock::given(method("GET"))
                .and(path("/v1/responses"))
                .respond_with(
                    websocket_overload
                        .clone()
                        .insert_header("Retry-After", retry_after),
                )
                .with_priority(/*p*/ 6)
                .up_to_n_times(max_retries)
                .expect(max_retries)
                .mount_as_scoped(&server)
                .await,
        )
    } else {
        None
    };
    Mock::given(method("GET"))
        .and(path("/v1/responses"))
        .respond_with(websocket_overload)
        .with_priority(/*p*/ 7)
        .mount(&server)
        .await;
    let http_overload = ResponseTemplate::new(/*s*/ 503)
        .set_body_json(json!({ "error": { "code": "server_is_overloaded" } }));
    let response_mock = responses::mount_response_sequence(
        &server,
        vec![
            http_overload,
            ResponseTemplate::new(/*s*/ 200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(responses::sse(vec![
                    responses::ev_response_created("recovered"),
                    responses::ev_completed("recovered"),
                ])),
        ],
    )
    .await;
    let test = test_codex()
        .with_config(move |config| {
            config.model_catalog = Some(bundled_models_response().expect("bundled models"));
            config.model_provider.supports_websockets = true;
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(max_retries);
        })
        .build_with_auto_env(&server)
        .await?;

    // Prewarm is best effort; start overload failures in the sampling retry loop.
    tokio::time::timeout(
        Duration::from_secs(10),
        prewarm_rejection.wait_until_satisfied(),
    )
    .await?;
    drop(prewarm_rejection);
    submit_user_input(&test, "retry the rejected websocket upgrade").await?;
    for attempt in 1..=max_retries {
        let retry = telemetry.next_retry().await;
        assert_eq!(retry.attempt, attempt);
        assert_eq!(retry.layer, "stream");
        assert_eq!(retry.operation, "sampling");
        if retry_after.is_some() {
            assert!(retry.delay <= Duration::from_secs(1));
            assert!(wait_for_retry(&mut telemetry, &retry).await >= Duration::from_secs(1));
        } else {
            assert!((FIRST_RETRY_MIN_DELAY..FIRST_RETRY_MAX_DELAY).contains(&retry.delay));
            wait_for_retry(&mut telemetry, &retry).await;
        }
    }
    // The next headerless upgrade overload arrives at the limit and switches transport.
    // The first HTTP overload then uses the reset stream budget with local backoff.
    let retry = telemetry.next_retry().await;
    assert_eq!(retry.attempt, 1);
    assert_eq!(retry.layer, "stream");
    assert_eq!(retry.operation, "sampling");
    assert!((FIRST_RETRY_MIN_DELAY..FIRST_RETRY_MAX_DELAY).contains(&retry.delay));
    wait_for_retry(&mut telemetry, &retry).await;

    let mut fallback_warning_events = 0;
    let mut stream_error_events = 0;
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::Error(error) => panic!("fallback should recover: {error:?}"),
            EventMsg::StreamError(_) => stream_error_events += 1,
            EventMsg::Warning(warning)
                if warning.message.contains("Falling back from WebSockets") =>
            {
                fallback_warning_events += 1;
            }
            EventMsg::TurnComplete(event) => {
                assert!(
                    event.error.is_none(),
                    "fallback should complete successfully"
                );
                break;
            }
            _ => {}
        }
    }
    assert_eq!(fallback_warning_events, 1);
    assert_eq!(
        stream_error_events,
        max_retries as usize + usize::from(cfg!(debug_assertions))
    );
    let requests = server.received_requests().await.unwrap_or_default();
    let methods = requests
        .iter()
        .filter(|request| request.url.path() == "/v1/responses")
        .map(|request| request.method.as_str())
        .collect::<Vec<_>>();
    let mut expected_methods = vec!["GET"; max_retries as usize + 2];
    expected_methods.extend(["POST", "POST"]);
    assert_eq!(methods, expected_methods);
    assert_eq!(response_mock.requests().len(), 2);
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );
    drop(advised_overloads);
    Ok(())
}

/// Wrapped websocket rate limits honor nested advice.
#[tokio::test(flavor = "current_thread")]
async fn websocket_error_uses_nested_retry_after() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let error = json!({
        "type": "error",
        "status": 429,
        "headers": {"Retry-After": "5"},
        "error": {
            "type": "rate_limit_error",
            "code": "rate_limit_exceeded",
            "message": "Please wait.",
            "headers": {"retry-after": 1}
        }
    });
    let server = responses::start_websocket_server(vec![
        vec![
            vec![
                responses::ev_response_created("prewarm"),
                responses::ev_completed("prewarm"),
            ],
            vec![error],
        ],
        vec![vec![
            responses::ev_response_created("recovered"),
            responses::ev_completed("recovered"),
        ]],
    ])
    .await;
    let test = test_codex()
        .with_config(|config| {
            config.model_catalog = Some(bundled_models_response().expect("bundled models"));
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_websocket_server(&server)
        .await?;

    let warmup = server
        .wait_for_request(/*connection_index*/ 0, /*request_index*/ 0)
        .await;
    assert_eq!(warmup.body_json()["generate"].as_bool(), Some(false));
    submit_user_input(&test, "recover from the websocket error").await?;
    let retry = telemetry.next_retry().await;
    assert!(retry.delay <= Duration::from_secs(1));
    assert_eq!(
        (
            retry.attempt,
            retry.layer.as_str(),
            retry.operation.as_str()
        ),
        (1, "stream", "sampling")
    );
    assert!(wait_for_retry(&mut telemetry, &retry).await >= Duration::from_secs(1));
    wait_for_turn_completion(&test).await;
    assert_eq!(
        server
            .connections()
            .iter()
            .map(Vec::len)
            .collect::<Vec<_>>(),
        vec![2, 1]
    );
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );
    server.shutdown().await;

    Ok(())
}

/// Headerless websocket rate limits remain terminal.
#[tokio::test(flavor = "current_thread")]
async fn websocket_rate_limit_without_retry_after_is_terminal() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_websocket_server(vec![vec![
        vec![
            responses::ev_response_created("prewarm"),
            responses::ev_completed("prewarm"),
        ],
        vec![json!({
            "type": "error",
            "status": 429,
            "error": {
                "type": "rate_limit_error",
                "code": "rate_limit_exceeded",
                "message": "Rate limit exceeded."
            }
        })],
    ]])
    .await;
    let test = test_codex()
        .with_config(|config| {
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(1);
        })
        .build_with_websocket_server(&server)
        .await?;

    let warmup = server
        .wait_for_request(/*connection_index*/ 0, /*request_index*/ 0)
        .await;
    assert_eq!(warmup.body_json()["generate"].as_bool(), Some(false));
    submit_user_input(&test, "surface the headerless websocket rate limit").await?;

    let mut error_events = 0;
    let mut stream_error_events = 0;
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::Error(error) => {
                error_events += 1;
                assert_eq!(
                    error.codex_error_info,
                    Some(CodexErrorInfo::ResponseTooManyFailedAttempts {
                        http_status_code: Some(429),
                    })
                );
            }
            EventMsg::StreamError(_) => stream_error_events += 1,
            EventMsg::TurnComplete(event) => {
                assert_eq!(
                    event.error.and_then(|error| error.codex_error_info),
                    Some(CodexErrorInfo::ResponseTooManyFailedAttempts {
                        http_status_code: Some(429),
                    })
                );
                break;
            }
            _ => {}
        }
    }

    assert_eq!(error_events, 1);
    assert_eq!(stream_error_events, 0);
    let request_count: usize = server.connections().iter().map(Vec::len).sum();
    assert_eq!(request_count, 2, "expected only prewarm and terminal error");
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );
    server.shutdown().await;

    Ok(())
}

/// A long first overload or rate-limit wait is visible before the retry and can be interrupted.
#[test_case::test_case(503, "server_is_overloaded", CodexErrorInfo::ServerOverloaded; "overload")]
#[test_case::test_case(429, "rate_limit_exceeded", CodexErrorInfo::ResponseStreamDisconnected { http_status_code: Some(429) }; "rate_limit")]
#[tokio::test(flavor = "current_thread")]
async fn websocket_reports_first_long_retry(
    status: u16,
    code: &str,
    expected: CodexErrorInfo,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = responses::start_websocket_server(vec![vec![
        vec![
            responses::ev_response_created("prewarm"),
            responses::ev_completed("prewarm"),
        ],
        vec![json!({
            "type": "error",
            "status": status,
            "error": {"code": code, "headers": {"Retry-After": "360"}}
        })],
    ]])
    .await;
    let test = test_codex()
        .with_config(|config| {
            config.model_catalog = Some(bundled_models_response().expect("bundled models"));
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(5);
        })
        .build_with_websocket_server(&server)
        .await?;
    let warmup = server
        .wait_for_request(/*connection_index*/ 0, /*request_index*/ 0)
        .await;
    assert_eq!(warmup.body_json()["generate"].as_bool(), Some(false));
    submit_user_input(&test, "wait for capacity").await?;

    let EventMsg::StreamError(error) =
        wait_for_event(&test.codex, |ev| matches!(ev, EventMsg::StreamError(_))).await
    else {
        unreachable!()
    };
    assert_eq!(error.message, "Reconnecting... 1/5");
    assert_eq!(error.codex_error_info, Some(expected));

    test.codex.submit(Op::Interrupt).await?;
    wait_for_event(&test.codex, |ev| matches!(ev, EventMsg::TurnAborted(_))).await;
    assert_eq!(
        server
            .connections()
            .iter()
            .map(Vec::len)
            .collect::<Vec<_>>(),
        vec![2],
        "only prewarm and the initial sampling request should be sent"
    );
    server.shutdown().await;
    Ok(())
}

/// Upgrade overloads use the same first-retry notice without starting another request.
#[tokio::test(flavor = "current_thread")]
async fn websocket_upgrade_reports_first_long_overload_retry() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = responses::start_mock_server().await;
    let prewarm_rejection = Mock::given(method("GET"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(/*s*/ 503))
        .with_priority(/*p*/ 1)
        .up_to_n_times(/*n*/ 1)
        .expect(/*r*/ 1)
        .mount_as_scoped(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/responses"))
        .respond_with(
            ResponseTemplate::new(/*s*/ 503)
                .insert_header("Retry-After", "360")
                .set_body_json(json!({"error": {"code": "server_is_overloaded"}})),
        )
        .with_priority(/*p*/ 7)
        .expect(/*r*/ 1)
        .mount(&server)
        .await;
    let test = test_codex()
        .with_config(|config| {
            config.model_catalog = Some(bundled_models_response().expect("bundled models"));
            config.model_provider.supports_websockets = true;
            config.model_provider.request_max_retries = Some(0);
            config.model_provider.stream_max_retries = Some(5);
        })
        .build_with_auto_env(&server)
        .await?;

    tokio::time::timeout(
        Duration::from_secs(10),
        prewarm_rejection.wait_until_satisfied(),
    )
    .await?;
    drop(prewarm_rejection);
    submit_user_input(&test, "wait for capacity during upgrade").await?;
    let EventMsg::StreamError(error) =
        wait_for_event(&test.codex, |ev| matches!(ev, EventMsg::StreamError(_))).await
    else {
        unreachable!()
    };
    assert_eq!(error.message, "Reconnecting... 1/5");
    assert_eq!(
        error.codex_error_info,
        Some(CodexErrorInfo::ServerOverloaded)
    );

    test.codex.submit(Op::Interrupt).await?;
    wait_for_event(&test.codex, |ev| matches!(ev, EventMsg::TurnAborted(_))).await;
    let requests = server.received_requests().await.expect("recorded requests");
    let methods = requests
        .iter()
        .filter(|request| request.url.path() == "/v1/responses")
        .map(|request| request.method.as_str())
        .collect::<Vec<_>>();
    assert_eq!(methods, vec!["GET", "GET"]);
    Ok(())
}

// Merge-safety anchor: wrapped overloads retry within the existing stream budget; nested server advice remains authoritative and headerless overloads use local backoff.
/// Wrapped WebSocket overloads recover with server advice or local backoff.
#[test_case::test_case(None; "without_advice")]
#[test_case::test_case(Some("1"); "nested_server_advice")]
#[tokio::test(flavor = "current_thread")]
async fn websocket_overload_recovers_after_retry(retry_after: Option<&str>) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let mut error = json!({
        "code": "server_is_overloaded",
        "message": "This model is disabled."
    });
    if let Some(retry_after) = retry_after {
        error["headers"] = json!({ "Retry-After": retry_after });
    }
    let server = responses::start_websocket_server(vec![
        vec![
            vec![
                responses::ev_response_created("prewarm"),
                responses::ev_completed("prewarm"),
            ],
            vec![json!({
                "type": "error",
                "status": 503,
                "error": error
            })],
        ],
        vec![vec![
            responses::ev_response_created("recovered"),
            responses::ev_completed("recovered"),
        ]],
    ])
    .await;
    let test = test_codex()
        .with_config(|config| {
            // Capture inference retries without unrelated startup model-discovery retries.
            config.model_catalog =
                Some(bundled_models_response().expect("bundled models.json should parse"));
            config.model_provider.request_max_retries = Some(2);
            config.model_provider.stream_max_retries = Some(3);
        })
        .build_with_websocket_server(&server)
        .await?;

    let warmup = server
        .wait_for_request(/*connection_index*/ 0, /*request_index*/ 0)
        .await;
    assert_eq!(warmup.body_json()["generate"].as_bool(), Some(false));
    submit_user_input(&test, "retry the websocket overload").await?;

    let retry = telemetry.next_retry().await;
    if retry_after.is_some() {
        assert!(retry.delay <= Duration::from_secs(1));
    } else {
        assert!((FIRST_RETRY_MIN_DELAY..FIRST_RETRY_MAX_DELAY).contains(&retry.delay));
    }
    assert_eq!(
        retry,
        RetryTelemetryEvent {
            attempt: 1,
            delay: retry.delay,
            layer: "stream".into(),
            operation: "sampling".into(),
        }
    );
    let elapsed = wait_for_retry(&mut telemetry, &retry).await;
    if retry_after.is_some() {
        assert!(elapsed >= Duration::from_secs(1));
    }
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::Error(error) => panic!("retry should recover: {error:?}"),
            EventMsg::Warning(warning) => assert!(
                !warning.message.contains("Falling back from WebSockets"),
                "successful retry should not fall back to HTTP"
            ),
            EventMsg::TurnComplete(event) => {
                assert!(event.error.is_none(), "retry should complete successfully");
                break;
            }
            _ => {}
        }
    }

    assert_eq!(
        server
            .connections()
            .iter()
            .map(Vec::len)
            .collect::<Vec<_>>(),
        vec![2, 1]
    );
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );
    server.shutdown().await;

    Ok(())
}

/// A final headerless policy-capacity failure stays terminal after mixed advised errors.
#[test_case::test_case("policy_capacity_unavailable"; "prior_policy_and_overload")]
#[test_case::test_case("server_is_overloaded"; "prior_overload")]
#[tokio::test(flavor = "current_thread")]
async fn websocket_terminal_policy_capacity_preserves_last_error(first_code: &str) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_websocket_server(vec![
        vec![
            vec![
                responses::ev_response_created("prewarm"),
                responses::ev_completed("prewarm"),
            ],
            vec![json!({
                "type": "error",
                "status": 503,
                "error": {"code": first_code, "headers": {"Retry-After": "1"}}
            })],
        ],
        vec![vec![json!({
            "type": "error",
            "status": 503,
            "error": {"code": "server_is_overloaded", "headers": {"Retry-After": "1"}}
        })]],
        vec![vec![json!({
            "type": "error",
            "status": 503,
            "error": {"code": "server_is_overloaded", "headers": {"Retry-After": "1"}}
        })]],
        vec![vec![json!({
            "type": "error",
            "status": 503,
            "error": {"code": "policy_capacity_unavailable", "message": "This model is disabled."}
        })]],
    ])
    .await;
    let test = test_codex()
        .with_config(|config| {
            config.model_catalog =
                Some(bundled_models_response().expect("bundled models.json should parse"));
            config.model_provider.request_max_retries = Some(2);
            config.model_provider.stream_max_retries = Some(3);
        })
        .build_with_websocket_server(&server)
        .await?;

    let warmup = server
        .wait_for_request(/*connection_index*/ 0, /*request_index*/ 0)
        .await;
    assert_eq!(warmup.body_json()["generate"].as_bool(), Some(false));
    submit_user_input(&test, "surface the terminal policy-capacity error").await?;
    for attempt in 1..=3 {
        let retry = telemetry.next_retry().await;
        assert_eq!(retry.attempt, attempt);
        assert!(retry.delay <= Duration::from_secs(1));
        assert!(wait_for_retry(&mut telemetry, &retry).await >= Duration::from_secs(1));
    }

    let mut error_events = 0;
    let mut stream_error_events = 0;
    let mut fallback_warning_events = 0;
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::Error(error) => {
                error_events += 1;
                assert_eq!(
                    error.codex_error_info,
                    Some(CodexErrorInfo::PolicyCapacityUnavailable)
                );
                assert_eq!(
                    error.message,
                    "Policy-restricted capacity is unavailable. Please try again later."
                );
            }
            EventMsg::StreamError(_) => stream_error_events += 1,
            EventMsg::Warning(warning)
                if warning.message.contains("Falling back from WebSockets") =>
            {
                fallback_warning_events += 1;
            }
            EventMsg::TurnComplete(event) => {
                assert_eq!(
                    event.error.and_then(|error| error.codex_error_info),
                    Some(CodexErrorInfo::PolicyCapacityUnavailable)
                );
                break;
            }
            _ => {}
        }
    }

    assert_eq!(error_events, 1);
    assert_eq!(stream_error_events, 2 + usize::from(cfg!(debug_assertions)));
    assert_eq!(
        fallback_warning_events, 0,
        "terminal policy error must not fall back to HTTP"
    );
    let request_count: usize = server.connections().iter().map(Vec::len).sum();
    assert_eq!(
        request_count, 5,
        "expected prewarm, three advised errors, and a terminal error"
    );
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );
    server.shutdown().await;

    Ok(())
}

/// Headerless policy-capacity failures neither reconnect nor fall back to HTTP.
#[tokio::test(flavor = "current_thread")]
async fn websocket_policy_capacity_without_retry_after_is_terminal() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut telemetry = RetryTelemetryCapture::install();
    let server = responses::start_websocket_server(vec![vec![
        vec![
            responses::ev_response_created("prewarm"),
            responses::ev_completed("prewarm"),
        ],
        vec![json!({
            "type": "error",
            "status": 503,
            "error": {"code": "policy_capacity_unavailable", "message": "This model is disabled."}
        })],
    ]])
    .await;
    let test = test_codex()
        .with_config(|config| {
            config.model_catalog =
                Some(bundled_models_response().expect("bundled models.json should parse"));
            config.model_provider.request_max_retries = Some(2);
            config.model_provider.stream_max_retries = Some(2);
        })
        .build_with_websocket_server(&server)
        .await?;

    let warmup = server
        .wait_for_request(/*connection_index*/ 0, /*request_index*/ 0)
        .await;
    assert_eq!(warmup.body_json()["generate"].as_bool(), Some(false));
    submit_user_input(&test, "reject the headerless policy-capacity error").await?;

    let mut error_events = 0;
    let mut stream_error_events = 0;
    let mut fallback_warning_events = 0;
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::Error(error) => {
                error_events += 1;
                assert_eq!(
                    error.codex_error_info,
                    Some(CodexErrorInfo::PolicyCapacityUnavailable)
                );
                assert_eq!(
                    error.message,
                    "Policy-restricted capacity is unavailable. Please try again later."
                );
            }
            EventMsg::StreamError(_) => stream_error_events += 1,
            EventMsg::Warning(warning)
                if warning.message.contains("Falling back from WebSockets") =>
            {
                fallback_warning_events += 1;
            }
            EventMsg::TurnComplete(event) => {
                assert_eq!(
                    event.error.and_then(|error| error.codex_error_info),
                    Some(CodexErrorInfo::PolicyCapacityUnavailable)
                );
                break;
            }
            _ => {}
        }
    }

    assert_eq!(error_events, 1);
    assert_eq!(stream_error_events, 0);
    assert_eq!(
        fallback_warning_events, 0,
        "terminal policy error must not fall back to HTTP"
    );
    let request_count: usize = server.connections().iter().map(Vec::len).sum();
    assert_eq!(request_count, 2, "expected only prewarm and terminal error");
    assert_eq!(
        telemetry.events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    );
    server.shutdown().await;

    Ok(())
}
