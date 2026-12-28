//! Exercise the private TUI socket, thread registry and real Computer Use sidecars together.

use super::*;
use codex_app_server_protocol::McpResourceContent;
use codex_app_server_protocol::McpResourceReadParams;
use codex_app_server_protocol::McpResourceReadResponse;
use codex_protocol::computer_use::COMPUTER_USE_SERVER_NAME;
use codex_protocol::computer_use::SESSION_VIEWERS_URI;
use codex_protocol::computer_use::SessionViewers;
use pretty_assertions::assert_eq;

async fn viewers(client: &AppServerClient, thread: &str) -> Result<SessionViewers> {
    let response: McpResourceReadResponse = client
        .request_typed(ClientRequest::McpResourceRead {
            request_id: RequestId::Integer(10),
            params: McpResourceReadParams {
                thread_id: Some(thread.into()),
                server: COMPUTER_USE_SERVER_NAME.into(),
                uri: SESSION_VIEWERS_URI.into(),
                origin_call_id: None,
                connector_id: None,
                target: None,
            },
        })
        .await?;
    let [McpResourceContent::Text { text, .. }] = response.contents.as_slice() else {
        panic!("expected a single session resource");
    };
    Ok(serde_json::from_str(text)?)
}

async fn desktop_tool(
    client: &AppServerClient,
    thread: &str,
    tool: &str,
) -> Result<serde_json::Value> {
    let response: McpServerToolCallResponse = client
        .request_typed(ClientRequest::McpServerToolCall {
            request_id: RequestId::Integer(11),
            params: McpServerToolCallParams {
                thread_id: thread.into(),
                server: COMPUTER_USE_SERVER_NAME.into(),
                tool: tool.into(),
                arguments: Some(json!({})),
                meta: None,
            },
        })
        .await?;
    assert_ne!(response.is_error, Some(true));
    Ok(response.structured_content.expect("desktop status"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial(app_server_instance)]
#[ignore = "requires a freshly built codex-computer-use-mcp binary"]
async fn private_instance_viewers_follow_the_live_family() -> Result<()> {
    let home = TempDir::new()?;
    let model = responses::start_mock_server().await;
    let sessions = home.path().join("desktops");
    // No display or input: the sidecar only needs two living processes to serve status.
    let stub = home.path().join("display-stub");
    codex_utils_cargo_bin::write_executable(&stub, "#!/bin/sh\nexec sleep 60\n")?;
    MockResponsesConfig::new(&model.uri())
        // The scripted child must be allowed to start its fake display without an approval prompt.
        .with_sandbox_mode("danger-full-access")
        .with_provider_config("requires_openai_auth = false\nsupports_websockets = false")
        .with_root_config(&format!("chatgpt_base_url = {:?}", model.uri()))
        .enable_feature(Feature::Collab)
        .enable_feature(Feature::MultiAgentV2)
        .enable_feature(Feature::McpConnectionSharing)
        .with_extra_config(&format!(
            r#"[tui]
app_server_mode = "instance_child"
[features.computer_use]
enabled = true
mcp_bin = {:?}
sky_bin = "/usr/bin/false"
xvfb = {stub:?}
openbox = {stub:?}
temp_root = {sessions:?}
"#,
            cargo_bin("codex-computer-use-mcp")?
        ))
        .write(home.path())?;

    let started = AppServerInstance::start(isolated_instance_launch(
        home.path(),
        /*ignore_project_config*/ true,
    )?)
    .await?;
    let mut client = started.client;
    let mut roots = Vec::new();
    for id in 1..=2 {
        let response: ThreadStartResponse = client
            .request_typed(ClientRequest::ThreadStart {
                request_id: RequestId::Integer(id),
                params: ThreadStartParams {
                    thread_source: Some(ThreadSource::User),
                    ..Default::default()
                },
            })
            .await?;
        roots.push(response.thread.id);
    }
    let root = &roots[0];
    let other = &roots[1];
    assert_eq!(viewers(&client, root).await?, SessionViewers::default());
    assert!(!sessions.exists());
    let first = desktop_tool(&client, root, "start").await?;
    desktop_tool(&client, other, "start").await?;
    let snapshot = viewers(&client, root).await?;
    assert_eq!(snapshot.viewers.len(), 1);
    assert_eq!(snapshot.viewers[0].thread_id.to_string(), *root);
    assert!(snapshot.viewers[0].desktop.url == first["viewer"]["url"]);
    assert!(
        responses::received_responses_requests(&model)
            .await
            .is_empty()
    );

    responses::mount_sse_once(
        &model,
        responses::sse(vec![
            responses::ev_function_call_with_namespace(
                "spawn",
                "collaboration",
                "spawn_agent",
                r#"{"task_name":"observer","fork_turns":"none","message":"Start the desktop."}"#,
            ),
            responses::ev_completed("spawn"),
        ]),
    )
    .await;
    let parent = root.clone();
    responses::mount_sse_once_match(
        &model,
        move |request: &wiremock::Request| {
            request
                .headers
                .get("thread-id")
                .is_some_and(|id| id != parent.as_str())
        },
        responses::sse(vec![
            responses::ev_function_call_with_namespace(
                "launch",
                "mcp__computer_use",
                "start",
                "{}",
            ),
            responses::ev_completed("launch"),
        ]),
    )
    .await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/v1/responses"))
        .respond_with(responses::sse_response(responses::sse(vec![
            responses::ev_assistant_message("done", "Done"),
            responses::ev_completed("done"),
        ])))
        .mount(&model)
        .await;
    complete_fixture_turn(&mut client, root, 3).await?;
    // Parent completion and child startup race. Observe the actual resource, not the
    // format or timing of a later model request carrying the child's tool result.
    let family = timeout(Duration::from_secs(10), async {
        loop {
            let snapshot = viewers(&client, root).await?;
            if snapshot.viewers.len() > 1 {
                break Ok::<_, color_eyre::Report>(snapshot);
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    let requests = responses::received_responses_requests(&model).await;
    let child_id = requests
        .iter()
        .filter_map(|req| req.header("thread-id"))
        .find(|id| id != root)
        .expect("V2 child sent a model request");
    let family = family.wrap_err_with(|| format!(
        "child desktop not visible: {} session directories; {} child requests; launch output: {}",
        std::fs::read_dir(&sessions).map_or(0, Iterator::count),
        requests.iter().filter(|req| req.header("thread-id").as_ref() == Some(&child_id)).count(),
        requests.iter().any(|req| req.inputs_of_type("function_call_output").iter().any(|o| o["call_id"] == "launch")),
    ))??;
    assert_eq!(family.unavailable, 0);
    assert_eq!(family.viewers.len(), 2);
    let child = &family.viewers[1];
    assert_eq!(child.agent, "/root/observer");
    assert_eq!(child.thread_id.to_string(), child_id);
    assert!(child.desktop.url != family.viewers[0].desktop.url);
    desktop_tool(&client, root, "stop").await?;
    assert_eq!(viewers(&client, root).await?.viewers, vec![child.clone()]);
    assert_eq!(viewers(&client, other).await?.viewers.len(), 1);
    client.shutdown().await?;
    started.supervisor.shutdown().await?;
    Ok(())
}
