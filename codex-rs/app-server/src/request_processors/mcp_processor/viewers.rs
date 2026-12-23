//! Read the subscribed session's live desktops without waking a thread or an MCP client.

use super::McpRequestProcessor;
use crate::error_code::internal_error;
use crate::error_code::invalid_request;
use crate::outgoing_message::ConnectionRequestId;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::McpResourceContent;
use codex_app_server_protocol::McpResourceReadParams;
use codex_app_server_protocol::McpResourceReadResponse;
use codex_computer_use_extension::read_thread_viewer;
use codex_core::ThreadManager;
use codex_core::ThreadRegistration;
use codex_protocol::AgentPath;
use codex_protocol::SessionId;
use codex_protocol::ThreadId;
use codex_protocol::computer_use::SESSION_VIEWERS_URI;
use codex_protocol::computer_use::SessionViewer;
use codex_protocol::computer_use::SessionViewers;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use futures::StreamExt;
use futures::stream;
use std::time::Duration;
use tokio::time::timeout;

impl McpRequestProcessor {
    pub(super) async fn read_session_viewers(
        &self,
        request: &ConnectionRequestId,
        params: McpResourceReadParams,
    ) -> Result<(), JSONRPCErrorError> {
        if params.origin_call_id.is_some()
            || params.connector_id.is_some()
            || params.target.is_some()
        {
            return Err(invalid_request(
                "viewer discovery does not accept app targets",
            ));
        }
        let id = params
            .thread_id
            .as_deref()
            .ok_or_else(|| invalid_request("viewer discovery requires a thread"))?;
        let (anchor_id, anchor) = self.load_thread(id).await?;
        if !self
            .thread_state_manager
            .subscribed_connection_ids(anchor_id)
            .await
            .contains(&request.connection_id)
        {
            return Err(invalid_request(
                "connection is not subscribed to this thread",
            ));
        }

        // Like ordinary resource reads, release the thread's request queue before waiting for MCP.
        let processor = self.clone();
        let request = request.clone();
        tokio::spawn(async move {
            let snapshot = session_viewers(
                &processor.thread_manager,
                anchor.startup_metadata().session_id,
            )
            .await;
            let result = if matches!(
                processor
                    .thread_manager
                    .thread_registration(anchor_id, &anchor)
                    .await,
                ThreadRegistration::Current
            ) && processor
                .thread_state_manager
                .subscribed_connection_ids(anchor_id)
                .await
                .contains(&request.connection_id)
            {
                encode_snapshot(snapshot)
            } else {
                Err(invalid_request("the viewer session is no longer attached"))
            };
            processor.outgoing.send_result(request, result).await;
        });
        Ok(())
    }
}

fn encode_snapshot(snapshot: SessionViewers) -> Result<McpResourceReadResponse, JSONRPCErrorError> {
    let text = serde_json::to_string(&snapshot)
        .map_err(|_| internal_error("cannot encode viewer list"))?;
    Ok(McpResourceReadResponse {
        contents: vec![McpResourceContent::Text {
            uri: SESSION_VIEWERS_URI.to_string(),
            mime_type: Some("application/json".to_string()),
            text,
            meta: None,
        }],
        origin_call_id: None,
    })
}

async fn session_viewers(manager: &ThreadManager, family: SessionId) -> SessionViewers {
    // A loaded child can outlive an intermediate parent. Use the live session ID, not a
    // cached agent list, a stored transcript, or a chain of loaded parent references.
    let mut reads = stream::iter(manager.list_thread_ids().await)
        .map(|id| read_owner(manager, family, id))
        .buffer_unordered(8);
    let mut snapshot = SessionViewers::default();
    while let Some(result) = reads.next().await {
        match result {
            Ok(Some(viewer)) => snapshot.viewers.push(viewer),
            Ok(None) => {}
            Err(_) => snapshot.unavailable += 1,
        }
    }
    snapshot.viewers.sort_by(|a, b| {
        a.agent
            .cmp(&b.agent)
            .then_with(|| a.desktop.display.cmp(&b.desktop.display))
    });
    snapshot
}

async fn read_owner(
    manager: &ThreadManager,
    family: SessionId,
    id: ThreadId,
) -> anyhow::Result<Option<SessionViewer>> {
    let Ok(thread) = manager.get_thread(id).await else {
        return Ok(None);
    };
    if thread.startup_metadata().session_id != family {
        return Ok(None);
    }
    let source = thread.session_source();
    if id != ThreadId::from(family)
        && !matches!(
            source,
            SessionSource::SubAgent(SubAgentSource::ThreadSpawn { .. })
        )
    {
        return Ok(None);
    }
    // A desktop can be busy with a Sky operation. Report an incomplete list rather
    // than block the picker for the full tool timeout or pretend that it stopped.
    let Some(desktop) = timeout(
        Duration::from_secs(2),
        read_thread_viewer(thread.thread_extension_data()),
    )
    .await??
    else {
        return Ok(None);
    };
    if !matches!(
        manager.thread_registration(id, &thread).await,
        ThreadRegistration::Current
    ) {
        return Ok(None);
    }
    let agent = if id == ThreadId::from(family) {
        AgentPath::ROOT.to_string()
    } else {
        source
            .get_agent_path()
            .map(|path| path.to_string())
            .or_else(|| source.get_nickname())
            .or_else(|| source.get_agent_role())
            .unwrap_or_else(|| id.to_string())
    };
    Ok(Some(SessionViewer {
        thread_id: id,
        agent,
        desktop,
    }))
}
