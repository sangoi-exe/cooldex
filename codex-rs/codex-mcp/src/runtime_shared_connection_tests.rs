use super::*;
use crate::connection_manager::tests::create_ready_async_managed_client;
use crate::connection_pool::ConnectionSharing;
use crate::connection_pool::ConnectionSlot;
use crate::connection_pool::McpConnectionPool;
use crate::connection_pool::tests as fixture;
use codex_protocol::computer_use::COMPUTER_USE_SERVER_NAME;
use codex_protocol::computer_use::VIEWER_URI;
use codex_protocol::mcp::ResourceContent;
use futures::FutureExt;
use pretty_assertions::assert_eq;
use std::sync::atomic::AtomicUsize;
use tokio::sync::Notify;

#[tokio::test]
async fn forced_refresh_replaces_pending_connection_without_interrupting_other_chats() {
    let pool = McpConnectionPool::default();
    let key = fixture::key(&fixture::context(), &fixture::config());
    let starts = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let launch = Arc::new(fixture::startup(
        ConnectionSharing::Negotiated,
        Arc::clone(&starts),
        Arc::clone(&started),
        Arc::clone(&release),
        fixture::TestServer::default(),
    ));
    let slot = Arc::new(ConnectionSlot::default());
    let first = {
        let pool = pool.clone();
        let key = key.clone();
        let slot = Arc::clone(&slot);
        let launch = Arc::clone(&launch);
        async move {
            pool.connect(
                slot,
                key,
                Arc::default(),
                /*tool_catalog_cache_context*/ None,
                CancellationToken::new(),
                &*launch,
            )
            .await
        }
        .boxed()
        .shared()
    };
    let mut poll_first = first.clone();
    assert!(futures::poll!(&mut poll_first).is_pending());
    let other = pool.connect(
        Arc::default(),
        key.clone(),
        Arc::default(),
        /*tool_catalog_cache_context*/ None,
        CancellationToken::new(),
        &*launch,
    );
    tokio::pin!(other);
    assert!(futures::poll!(&mut other).is_pending());
    started.notified().await;
    let mut owner = create_ready_async_managed_client(Vec::new()).await;
    owner.client = first;
    owner.connection_slot = Some(slot);
    let mut connections = McpConnectionSet::empty(/*prefix_mcp_tool_names*/ true);
    connections.insert_test_client("test_server", owner);
    let connections = Arc::new(connections);
    let config = Arc::new(crate::mcp::tests::test_mcp_config(std::env::temp_dir()));
    let runtime = runtime_with_connections(Arc::clone(&connections), Arc::clone(&config));
    let input = McpRuntimeInput {
        network_policy_metadata: None,
        startup_policy: McpStartupPolicy::Eager,
        config,
        plugins_available: false,
        ready_selected_capability_roots: Vec::new(),
        mcp_servers: HashMap::new(),
        submit_id: "refresh".to_string(),
        tx_event: None,
        startup_cancellation_token: CancellationToken::new(),
        runtime_context: fixture::context(),
        codex_apps_tools_cache: ConnectorRuntimeManager::default(),
        tool_catalog_cache: McpToolCatalogCache::default(),
        codex_apps_tools_cache_key: ConnectorRuntimeContextKey::personal(
            /*account_id*/ None, /*chatgpt_user_id*/ None,
        ),
        client_mcp_extensions: ClientMcpExtensions::default(),
        auth: None,
        auth_manager: None,
        elicitation_reviewer: None,
        elicitation_lifecycle: None,
    };
    let binding = runtime.current_binding_for_call("test_server");
    tokio::pin!(binding);
    assert!(futures::poll!(&mut binding).is_pending());
    runtime.reconnect_on_next_refresh();
    runtime.replace(input).await;
    let _replacement = tokio::time::timeout(
        Duration::from_secs(1),
        pool.connect(
            Arc::default(),
            key.clone(),
            Arc::default(),
            /*tool_catalog_cache_context*/ None,
            CancellationToken::new(),
            &*launch,
        ),
    )
    .await
    .expect("forced refresh must not wait for the old startup")
    .unwrap();
    release.notify_one();
    let other = other.await.unwrap();
    other
        .call_tool(
            "test".to_string(),
            /*arguments*/ None,
            |_| Ok(None),
            /*timeout*/ None,
        )
        .await
        .unwrap();

    // A second refresh of the old owner must not evict the newer replacement.
    connections.retire_shared_connections();
    let _joined = pool
        .connect(
            Arc::default(),
            key,
            Arc::default(),
            /*tool_catalog_cache_context*/ None,
            CancellationToken::new(),
            &*launch,
        )
        .await
        .unwrap();
    assert_eq!(starts.load(Ordering::SeqCst), 2);

    let binding = binding.await.expect("binding from the old publication");
    runtime.shutdown().await;
    assert!(
        binding
            .list_resources("test_server", /*params*/ None)
            .await
            .is_err()
    );
    other
        .call_tool(
            "test".to_string(),
            /*arguments*/ None,
            |_| Ok(None),
            /*timeout*/ None,
        )
        .await
        .unwrap();
    let transport = Arc::clone(&other.client);
    let mut other_owner = create_ready_async_managed_client(Vec::new()).await;
    other_owner.client = futures::future::ready(Ok(other)).boxed().shared();
    other_owner.shutdown().await;
    assert!(transport.is_closed().await);
    drop(binding);
}

fn runtime_with_connections(
    connections: Arc<McpConnectionSet>,
    config: Arc<McpConfig>,
) -> McpRuntime {
    let runtime = McpRuntime::empty(/*prefix_mcp_tool_names*/ true);
    runtime.current.store(Arc::new(PublishedMcpRuntime {
        startup_input: None,
        connections,
        config: Some(config),
        auth: None,
        auth_manager: None,
        auth_token: None,
        auth_owner: None,
        auth_generation: Arc::new(()),
        plugins_available: false,
        ready_selected_capability_roots: Vec::new(),
        environment_selections: Arc::default(),
        ready_environments: HashMap::new(),
        cached_binding: Mutex::new(None),
    }));
    runtime
}

#[tokio::test]
async fn passive_extension_reads_require_a_matching_ready_client() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let mut config = crate::mcp::tests::test_mcp_config(home.path().into());
    let mut catalog = crate::ResolvedMcpCatalog::builder();
    let id = COMPUTER_USE_SERVER_NAME;
    for name in [id, "dormant"] {
        catalog.register(crate::McpServerRegistration::from_extension(
            name.to_string(),
            id,
            0,
            fixture::config(),
        ));
    }
    config.mcp_server_catalog = catalog.build();
    let config = Arc::new(config);
    let connections =
        crate::connection_manager::tests::viewer_test_connections(Arc::clone(&config)).await?;
    let runtime = Arc::new(runtime_with_connections(Arc::clone(&connections), config));
    let client = crate::McpResourceClient::new(Arc::clone(&runtime));
    assert_eq!(
        client
            .read_ready_extension_resource("other", id, VIEWER_URI)
            .await?,
        None
    );
    let dormant = client.read_ready_extension_resource(id, "dormant", VIEWER_URI);
    tokio::pin!(dormant);
    assert!(matches!(
        futures::poll!(&mut dormant),
        std::task::Poll::Ready(Ok(None))
    ));
    assert_eq!(
        connections.deferred_server_names(),
        vec!["dormant".to_string()]
    );
    // The in-process server cannot reply until this task yields to its handler.
    let retained = client.read_ready_extension_resource(id, id, VIEWER_URI);
    tokio::pin!(retained);
    assert!(futures::poll!(&mut retained).is_pending());
    runtime.invalidate_resource_caches();
    let result = retained.await?.expect("the live transport is unchanged");
    assert_eq!(
        result.contents,
        vec![ResourceContent::Text {
            uri: VIEWER_URI.to_string(),
            mime_type: None,
            text: "ready".to_string(),
            meta: None,
        }]
    );
    let stale = client.read_ready_extension_resource(id, id, VIEWER_URI);
    tokio::pin!(stale);
    assert!(futures::poll!(&mut stale).is_pending());
    let published = runtime
        .current
        .swap(McpRuntime::empty(true).current.load_full());
    assert_eq!(stale.await?, None);
    runtime.current.store(published);
    runtime.shutdown().await;
    assert_eq!(
        client
            .read_ready_extension_resource(id, id, VIEWER_URI)
            .await?,
        None
    );
    Ok(())
}
