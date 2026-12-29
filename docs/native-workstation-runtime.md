# Workstation PRD · Runtime, agents and integrations

[Product decisions and exact references](native-workstation-prd.md#reference-frame) · [Commands](native-workstation-commands.md) · [Interactions](native-workstation-interactions.md) · [Settings](native-workstation-settings.md)

**Recommendation:** keep execution and policy in an authoritative runtime. The native client owns the operator's view and intent. The [assembly reducer](native-queue.md) owns local queue choices. These are distinct jobs. A method in a protocol enum, a feature flag, an installed extension and an action that this caller can use are four different observations.

## Evaluate the connection first

The first backend candidate is the **local app-server**, not an approved dependency. Compare a dedicated process with attachment to an existing service. Evaluate starting, attaching, reconnecting and leaving independently. Do not assume an in-process Rust helper can be used as a C++20 API or that the older Rust checkout in this repository matches either comparison tree.

| Question | Evidence on F and M | Required decision or observation |
|---|---|---|
| Who is connected? | Both declare initialization, diagnostics, account, model, feature, environment and configuration requests. F also distinguishes local package lanes, managed daemons and an instance-owned child. | **Open.** Identify version, endpoint owner, selected workspace, effective policy and available callbacks. A service that cannot answer a required callback is not ready. Changing endpoint must not silently switch history. |
| Is this history complete? | Both have thread, turn, item and timeline reads. F distinguishes a selected compaction window, loaded messages, full durable history, active output and read-only recovery. | **Native.** Label gaps, earlier pages, loading, read-only and active tail. A resume or fork must preserve source identity. Do not parse a JSONL filename as the authoritative session. |
| Will Start start? | F `app-server/src/request_processors/turn_processor.rs:583–666` and M `:847–932` handle both Started and Steered and return an in-progress turn. Explicit steer carries an expected turn ID. | **Open.** Race a second writer against a start. Verify whether a steer is allowed for that intent. A queued follow-up intended only for idle must not become an unintended steer. Require an enforceable admission contract or revise the feature before enabling it. |
| Was the input recorded? | The user item can carry optional `clientId`. F's `turn/start` and `turn/steer` support `inputSource` for asynchronous answers; M lacks those typed fields at the inspected owners. | **Open.** Correlate a distinct attempt to a recorded item on the correct connection and conversation. If evidence is missing, report uncertainty. Do not infer equivalence on M or silently erase answer provenance. |
| Who releases queued work? | Both declare experimental `thread/queue/*` operations. F's server queue starts only if idle and may refuse a pending turn. N instead orders local occurrences, interruptions and restoration. | **Delegate** unrelated server-queued submissions and show the origin. Never enqueue the same occurrence under both owners. If a server queue replaces local scheduling later, explicitly reconsider the assembly boundary. |
| Did Stop take effect? | A request, an interrupt result, a completed turn, a failed turn and a recorded user item carry different evidence. | **Native.** Reconcile a completed-vs-interrupted race and an expired request after reconnect. A steer is not an immediate stop; it can follow an admitted action. |
| What state survives? | F has backend-scoped visits, retained questions, fixed history windows, segmented rollouts and a shared catalog. Native N has an in-memory book only. | **Open.** Identify storage and retention authority before promising durable drafts. A process crash must not make the next launch replay uncertain work. |

Source checks: `app-server-protocol/src/protocol/v2/{item,turn,thread}.rs`, F `app-server/README.md` (“Asynchronous question answers”), `app-server/src/request_processors/thread_queue_processor.rs:189–232`, `tui/src/chatwidget/{input_submission,protocol,user_messages}.rs` and `thread-store/src/local/layout_import.rs`. The transport used by the Code Mode JavaScript host is not the workstation protocol.

## Decisions and service requests

| Surface | Compare and preserve | Treatment and acceptance |
|---|---|---|
| Execution, network and stdin | A command can have a reason, host, environment, working directory, additional permission or narrower callback. Several callbacks can share one item. | **Native.** Show the precise operation and owner. A data write to a running terminal is not an empty poll. Approving one callback must not approve another under the same item. |
| File changes | A proposed edit and the workspace's current diff are separate. File approval can have a session scope for the same files. | **Native.** Inspect paths and proposed patch before deciding. Show once vs session. A successful decision does not assert the edit was applied. |
| Permission profile | Explicit additional permissions can extend access. Requirements and sandbox policies still apply. | **Native.** Explain added roots, network access and lifetime. Return only the supported grant. No silent privilege change or rewritten configuration. |
| Session and persistent rules | Command choices can include one execution, a session, an execution-policy prefix, or a network policy amendment. Decline and cancel differ. | **Adapt.** Offer only authorized decisions. Show the exact future match set before any lasting change. Refusal does not implicitly cancel the turn. |
| MCP and dynamic tools | An elicitation may ask for information or an action. A server-originated tool call requires a client implementation, not a generic approval. | **Delegate** execution; **Native** forms. Distinguish required fields, refusal and cancellation. Unsupported requests must finish with an explicit outcome, not wait indefinitely or execute a similarly named tool. |
| Human questions | Both have a synchronous user-input callback. An asynchronous question and a one-way notification have different answer and lifecycle rules. | **Native.** Route answers to the correct owner even offscreen. Keep a partially edited async answer separate from the prompt after an unrelated decision, reconnect or turn completion. |
| Identity, verification, attestation and time | Account-token refresh and attestation are not ordinary prompts. F also declares the `currentTime/read` server callback. | **Delegate.** Use the authorized platform or account flow. No credential fields in chat, simulated verification or invented clock response. Show failed or unsupported dependencies. |
| Guardian and review | M installs Guardian V2 and V3 or shadow paths. F does not install the retired evaluator. F still has protocol declarations such as `thread/guardianReview` and `thread/approveGuardianDeniedAction`. | **Out** for reinstating review modes or denial retries. **Delegate** mandatory policy. A missing required evaluator cannot become an implicit human approval or permission to proceed. |

Evidence: `app-server-protocol/src/protocol/v2/item.rs` (decision enums and approval parameters), `tui/src/app/app_server_requests.rs`, `app-server/src/extensions.rs` and F's repository-root `docs/cooldex-runtime.md`, “Interactive replies”. A legacy callback in the registry is not a requirement for a second approval implementation.

## Model tools and live integrations

Assess by job at the time of use. The model may see a tool directly, through a namespace, inside a Code Mode cell, via deferred discovery or not at all. A workstation must not infer the complete catalog by parsing an old transcript. The following are source families, not a simultaneous tool list.

| Function | Evidence and differences | Treatment and decisive result |
|---|---|---|
| Run and observe commands | `exec_command`, `write_stdin`, optional TTY, one-shot or resumable operation, separate input approvals. F can suppress shell use or omit stdin. | **Native** activity and input status; **Delegate** process execution. Display the original terminal, output, status and host. A finished or replaced process cannot receive stale input. |
| Files and environments | `apply_patch`, `view_image`, `request_permissions`, `wait_for_environment`, `multi_env_copy_file` and separate filesystem/process services. M adds deferred `environment_info`. | **Adapt.** Distinguish local/remote path, source/destination and read/write. Show an image preview separately from a file link. Never copy data or broaden grants merely to show status. |
| Planning and communication | `update_plan` is a checklist, not Plan mode. `request_user_input`, `request_user_input_async` and `send_message_to_user_async` depend on configuration, caller and model. | **Native.** Render status, blocking questions, editable asynchronous questions and one-way notices distinctly. A checklist update is not a plan approval. |
| Clock, context and continuation | `clock.curr_time`, `clock.sleep`, `get_context_remaining` and `new_context` depend on availability. M can defer context via `additional_context.get_additional_context` for an active key. | **Delegate.** Show waiting versus stalled, budget and context replacement separately. A new context is not a new conversation. |
| Code Mode | `exec` and `wait` operate JavaScript cells, not shell sessions. F uses a local gRPC host over child pipes or an explicit external host, session catalog revisions, per-cell metadata, incremental declarations and delayed notifications. | **Delegate.** Show the originating cell and its result. A notification after compaction is not another execution. A lost host is not permission to replay effects. Do not confuse this `exec` with the retired headless CLI. |
| Catalog and discovery | `ALL_TOOLS` provides names, descriptions and TypeScript signatures in Code Mode. `tool_search` can expose deferred tools. Static definitions, model capabilities, extension hooks, custom dynamic tools and MCP catalogs have different sources. | **Adapt.** Show advertised, deferred, connecting, denied and unavailable separately. Refresh changed catalogs. Do not resurrect a stale capability from cached descriptions. |
| MCP | `list_mcp_resources`, `list_mcp_resource_templates` and `read_mcp_resource` are not the live server tool list. OAuth, statuses, tool calls and event streams are separate. F can reuse eligible connections and page statuses. | **Delegate** connections; **Native** progress and error display. A failed optional server must not look like an empty successful catalog. Show which server supplied a result. |
| Plugins, apps, connectors | Conditional `request_plugin_install` and `list_available_plugins_to_install`, marketplace sources, installation, sharing, reconciliation, activation, app discovery and service auth. | **Later** for integrated management. Show requested source and effect before a change. Installation must not imply trust, activation or sign-in. Never install from a chat mention alone. |
| Skills | `skills.list`, `skills.read` and conditional `installations`. Host, executor and cloud providers can supply different results. | **Adapt.** Show scope, available provenance and activation state. If the provider or target changes, a stale selection cannot run. |
| Goals | `get_goal`, `create_goal` and `update_goal` require a supporting service and state. M can defer the tools. | **Native** readout; **Delegate** state. A paused, completed or blocked goal is not necessarily a stopped process. Display budget only when supplied. |
| Memories | `memories.add_ad_hoc_note`, `memories.list`, `memories.read` and `memories.search` depend on memory policy and tool eligibility. | **Delegate.** Show availability and contribution boundaries. Memory is not a substitute for exact history or a general local note store. |
| Model history and notes | Conditional `history.list_windows/list_items/read_item/search_contents` and `notes.list_files_by_prefix/read_file/search_contents/append_to_file/write_file`. F requires eligible budget settings, provider and backend authentication. | **Delegate.** Do not present these model tools as unrestricted user browsing or synchronized local files. Failure must not silently switch storage. |
| Web search | The standalone `web.run` extension differs from provider-hosted search. F's Lite path can suppress hosted tools. | **Adapt.** Identify the source, query, returned evidence and any access limits. Disabled or unavailable is not “zero results”. |
| Media | Local image inspection differs from `image_gen.imagegen` generation or editing. F checks provider, auth, image support, account and a separate animation gate. M's extension also accounts for workspace storage. | **Adapt** inputs and outputs; **Delegate** generation. Show actual storage, type and failure. A preview is not proof of a saved original. **Out** for voice and live audio operation. |
| Model settings | M adds conditional `codex_settings.list/update` in eligible Code Mode sessions. Updates can request effort or concurrency changes with elicitation, confirmation and scope. | **Later.** Separate suggested, authorized and effective settings. Never apply a model proposal as if it were user input. |
| Hooks and attribution | Lifecycle hooks, Git attribution, queue-service integration and extension item contributions need not register model tools. | **Delegate.** Show a blocked operation and its reason. Hook refusal must not consume an unrelated draft or claim execution. Attribution is not permission to commit. |
| Browser and Computer Use | Both expose browser-related policy and feature declarations. F installs a separate Computer Use extension and private desktop with session-family viewers. | **Later.** Distinguish launch, observation, evidence capture, human control and termination. A viewer must identify its owning session and must not grant input by opening. |
| WhatsApp | F-only optional Linux bridge uses the private service and live thread/turn lifecycle, not a public WhatsApp RPC. Doctor and confirmed browser recovery differ from sending a message. | **Later.** Show pairing, health, ownership and recovery effect. Inbound photos or documents require an authorized live quote, original caption and receiving capability. No silent text-only fallback, automatic resend or assumption of outbound media. |

F Computer Use source names: `start`, `get_environment`, `get_screenshot`, `save_screenshot`, `click`, `drag`, `move`, `press_key`, `scroll`, `type_text`, `set_human_control`, `stop`. These are capabilities of the selected extension, not proposed global shortcuts.

Sources: `core/src/tools/spec_plan.rs`, `core/src/tools/handlers/` (including `core/src/tools/handlers/new_context_window_spec.rs`), `core/src/unified_exec/process_manager.rs`, `code-mode/src/tool_catalog.rs`, `app-server/src/extensions.rs`, `ext/{goal,skills,memories,history-notes,web-search,image-generation,mcp}/src/`, F `ext/computer-use/src/{extension,protocol}.rs`, `app-server/src/whatsapp.rs` and `wpp-server/`. External servers and providers can add or remove tools; this is not their live catalog.

## Agent operations

| Family | F and M comparison | Treatment and observation |
|---|---|---|
| V1 | `spawn_agent`, `send_input`, `resume_agent`, `wait_agent`, `close_agent` can have their own namespace. The `multi_agent` declaration is stable in F, deprecated in M. | **Delegate.** Recognize historical activity but never translate an unavailable V1 operation to V2 by name. |
| V2 lifecycle | `spawn_agent`, `send_message`, `followup_task`, `wait_agent`, `interrupt_agent`, `list_agents`. Direct delivery and starting another turn differ. F separates fresh role configuration from full-history identity. It rejects numeric history counts; M interprets positive counts as full history in the inspected path. | **Adapt.** Show path, parent, status, role and message destination. Verify delivery to a running worker separately from triggering an idle worker. Do not imply that a message always starts a turn. |
| V2 wait | F supports generic timed activity waits and targeted `any_final` or `all_final` with unique targets and no timeout. M's inspected V2 handler takes a timeout only. F distinguishes pending user input, target error, requested terminal success and actual mail in that priority order. | **Native** status. A mailbox wake is not finality. Show the failing target, allow inspecting the actual handoff, and distinguish a redacted completed status from an empty answer. Do not manufacture a response body from status. |
| V3 | M additionally has `stop_agent` to stop and release a slot, no `followup_task`, messages that can start idle workers and explicit reporting. Optional `list_agent_models` depends on permitted spawning, lookup and overrides. | **Later.** Negotiate a lifecycle before rendering controls. Do not label interruption as permanent stop or show a V2 follow-up action for V3. |
| Mail and boards | Direct mail, waiting and shared boards are distinct. Board functions include channels, subscriptions, threads, search, posting and appending. F's automatic boards require V2 plus eligible configuration and a compatible backend or persistence policy. | **Adapt.** Distinguish posted, delivered, unread, handled and terminal. Show channel and audience before posting. A local notification must not duplicate a shared post. |

Sources: `core/src/tools/handlers/multi_agents_v2/{spawn,wait}.rs`, `core/src/tools/spec_plan.rs` (M's V3 registration), F `app-server/src/agent_message_board.rs`, M's board host registration in `app-server/src/lib.rs` and F repository-root `docs/cooldex-runtime.md`. Never infer a real user's approval from an agent message.

## Library and recovery beyond the queue

- **Native:** library, projects and sections. Keep list, read, name, filters, search occurrences, loaded state, read markers, activity, metadata, attachments and owner information distinct. A rearranged project row must not fork, delete or rewrite a thread. **Later** for project import and mutation. M's streaming search, cancellation, partial matches, metadata listing and image reads require explicit capability detection; do not simulate complete results from loaded pages.
- **Adapt:** show tool input/output, command sessions, process exit, file watches, patch updates, plan updates, usage, model reroutes, moderation or safety notices, warnings and service status with their correct origin. A filesystem watcher is not a remote directory grant. A prediction or sampled text is not a recorded turn. **Later** for live sampling or environment attachment. **Delegate** file mutation, process control and platform sandbox setup.
- **Delegate:** on F, segmented history follows the selected thread, edit and ancestor limits. A first writable conversion can need a catalog even when a read-only preview succeeds. Context compaction, a client-visible fixed window, Recall and export are separate. `recall` is F's non-ephemeral access to closed compaction intervals in chronological order, with assistant messages and visible reasoning; the open tail is not included. Automatic continuity preserves live contributions and refreshes admitted instructions. Neither historical context nor a recalled statement creates new authorization.
- **Delegate:** authentication, workspace restrictions, account switching, provider setup, readiness and quota. Distinguish an empty account list from a failed credential read and a login callback from verified activation. Bedrock, GCP, gateway OAuth, verification, rate limits, usage, messages, credits, feedback storage and external uploads have separate effects. Do not turn a status inspection into a reset, email, account change or upload. **Later** for M-only account additions, security setup and organization-message dismissal.
- **Out:** inferred restoration of F's retired native Plan/Review, Guardian retries, headless execution, Cloud Tasks and exclusive Cloud-client products, external-agent import, built-in Ollama/LM Studio bootstrap, npm CLI/proxy distributions or Python/TypeScript SDK products. F retains generic providers, shared backend and auth facilities, selected command surfaces such as `apply`, and source-only voice boundaries. The product decision is not to rebuild these products; it does not claim every retired package exists in M.

## Protocol cross-check

This is an audit aid for the backend decision, **not a client implementation checklist**. F and M declarations in `app-server-protocol/src/protocol/common.rs` include experimental, internal, deprecated and mock methods. Count each direction separately. Explicit strings and serialization names take precedence over Rust variant names. A common name does not prove a common payload, route or handler. The service's effective capabilities and the evidence above must govern use.

| Direction | F | M | Common | Only F | Only M |
|---|---:|---:|---:|---:|---:|
| Client request → server | 180 | 200 | 180 | 0 | 20 |
| Server request → client | 11 | 10 | 10 | 1 | 0 |
| Server notification → client | 86 | 91 | 85 | 1 | 6 |
| Client notification → server | 1 | 1 | 1 | 0 | 0 |
| **All** | **278** | **302** | **276** | **2** | **26** |

F adds a time callback and compaction progress. M-only entries cluster around search, attachments and environment, filesystem creation, live sampling, plan/review, model/provider updates, account operations, realtime and external migration. A model list invalidation is not supported merely because an initial list can be read. Use legacy methods only as inventory observations, not a proposed fallback. Exclude mock methods from product controls.

<details>
<summary>All 304 direction-qualified names, including the 28 differences</summary>

| Direction | Trees | Method or notification |
|---|---|---|
| Client request | Both | `initialize`, `server/diagnostics`, `memory/status`, `memory/reset`, `rollout/compress`, `threadSection/list`, `threadSection/create`, `threadSection/update`, `threadSection/delete`, `skills/list`, `skills/extraRoots/set`, `hooks/list`, `marketplace/add`, `marketplace/remove`, `marketplace/upgrade`, `app/read`, `app/list`, `app/installed`, `skills/config/write`, `modelProvider/list`, `modelProvider/config/write`, `modelProvider/capabilities/read`, `experimentalFeature/list`, `permissionProfile/list`, `experimentalFeature/enablement/set`, `collaborationMode/list`, `mock/experimentalMethod`, `environment/add`, `environment/info`, `environment/status`, `config/mcpServer/reload`, `mcpServerStatus/list`, `windowsSandbox/setupStart`, `windowsSandbox/readiness`, `accountSession/list`, `accountSession/switch`, `feedback/upload`, `feedback/save`, `command/exec`, `command/exec/write`, `command/exec/terminate`, `command/exec/resize`, `config/read`, `config/value/write`, `config/batchWrite`, `configRequirements/read`, `getConversationSummary`, `gitDiffToRemote`, `getAuthStatus`, `fuzzyFileSearch`, `fuzzyFileSearch/sessionStart`, `fuzzyFileSearch/sessionUpdate`, `fuzzyFileSearch/sessionStop` |
| Client request | Both | `userVerification/status`, `userVerification/enroll`, `userVerification/delete`, `userVerification/verify`, `userVerification/cancel` |
| Client request | Both | `thread/start`, `thread/resume`, `thread/fork`, `thread/sample`, `thread/sample/cancel`, `thread/archive`, `thread/delete`, `thread/unsubscribe`, `thread/increment_elicitation`, `thread/decrement_elicitation`, `thread/name/set`, `thread/prediction/request`, `thread/goal/set`, `thread/goal/get`, `thread/goal/clear`, `thread/settings/update`, `thread/memoryMode/set`, `thread/memory/read`, `thread/unarchive`, `thread/compact/start`, `thread/shellCommand`, `thread/approveGuardianDeniedAction`, `thread/backgroundTerminals/clean`, `thread/backgroundTerminals/list`, `thread/backgroundTerminals/terminate`, `thread/revert`, `thread/list`, `thread/guardianReview`, `thread/inject_items` |
| Client request | Both | `thread/queue/add`, `thread/queue/list`, `thread/queue/update`, `thread/queue/delete`, `thread/queue/reorder`, `thread/queue/start` |
| Client request | Both | `thread/metadata/update`, `thread/attachment/add`, `thread/attachment/list`, `thread/attachmentOwner/list`, `thread/attachment/remove`, `thread/section/move`, `thread/search`, `thread/searchOccurrences`, `thread/loaded/list`, `thread/read`, `thread/readState/update`, `thread/turns/list`, `thread/items/list`, `thread/items/read`, `thread/timeline/list` |
| Client request | Both | `project/list`, `project/read`, `project/create`, `project/import`, `project/update`, `project/move`, `project/delete` |
| Client request | Both | `plugin/list`, `plugin/search`, `plugin/installed`, `plugin/reconcile`, `plugin/read`, `plugin/skill/read`, `plugin/share/save`, `plugin/share/updateTargets`, `plugin/share/list`, `plugin/share/checkout`, `plugin/share/delete`, `plugin/install`, `plugin/uninstall` |
| Client request | Both | `fs/readFile`, `fs/writeFile`, `fs/createDirectory`, `fs/getMetadata`, `fs/readDirectory`, `fs/remove`, `fs/copy`, `fs/watch`, `fs/unwatch` |
| Client request | Both | `turn/start`, `turn/settings/update`, `turn/steer`, `turn/interrupt` |
| Client request | Both | `thread/realtime/start`, `thread/realtime/appendAudio`, `thread/realtime/appendText`, `thread/realtime/appendSpeech`, `thread/realtime/stop`, `thread/realtime/listVoices` |
| Client request | Both | `model/list` |
| Client request | Both | `account/gatewayOAuth/read`, `account/gatewayOAuth/login`, `account/gatewayOAuth/cancel`, `account/login/start`, `account/bedrock/discover`, `account/bedrock/setup`, `account/gcp/setup`, `account/bedrock/checkGovCloudRequirements`, `account/login/cancel`, `account/logout`, `account/rateLimits/read`, `account/rateLimitResetCredit/consume`, `account/usage/read`, `account/workspaceMessages/read`, `account/sendAddCreditsNudgeEmail`, `account/read` |
| Client request | Both | `remoteControl/enable`, `remoteControl/disable`, `remoteControl/status/read`, `remoteControl/pairing/start`, `remoteControl/pairing/status`, `remoteControl/client/list`, `remoteControl/client/revoke` |
| Client request | Both | `mcpServer/oauth/login`, `mcpServer/resource/read`, `mcpServer/event/stream/start`, `mcpServer/event/stream/stop`, `mcpServer/tool/call` |
| Client request | Both | `process/spawn`, `process/writeStdin`, `process/kill`, `process/resizePty` |
| Client request | M | `thread/environment/attach`, `thread/images/read`, `thread/prepareApprovedPlan` |
| Client request | M | `thread/search/stream`, `thread/search/cancel`, `thread/search/stream/cancel`, `thread/metadata/list` |
| Client request | M | `fs/createUniqueDirectory` |
| Client request | M | `thread/realtime/list` |
| Client request | M | `review/start`, `modelProvider/default/set`, `accountSession/add`, `externalAgentConfig/detect`, `externalAgentConfig/import`, `externalAgentConfig/import/recordHistory`, `externalAgentConfig/import/readHistories` |
| Client request | M | `account/securitySetup/read`, `account/voiceSettings/read`, `account/voiceSettings/write`, `account/organizationMessages/dismiss` |
| Server request | Both | `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, `item/tool/requestUserInput`, `item/permissions/requestApproval`, `item/tool/call` |
| Server request | Both | `mcpServer/elicitation/request` |
| Server request | Both | `account/chatgptAuthTokens/refresh` |
| Server request | Both | `attestation/generate`, `applyPatchApproval`, `execCommandApproval` |
| Server request | F | `currentTime/read` |
| Server event | Both | `error`, `skills/changed`, `hook/started`, `hook/completed`, `autoApprovalReview/strictReviewRequired`, `rawResponseItem/completed`, `rawResponse/completed`, `command/exec/outputDelta`, `serverRequest/resolved`, `app/list/updated`, `modelProvider/authRecoveryStarted`, `modelProvider/authRecoveryCompleted`, `warning`, `guardianWarning`, `deprecationNotice`, `configWarning`, `fuzzyFileSearch/sessionUpdated`, `fuzzyFileSearch/sessionCompleted`, `windows/worldWritableWarning`, `windowsSandbox/setupCompleted` |
| Server event | Both | `thread/started`, `thread/status/changed`, `thread/archived`, `thread/deleted`, `thread/unarchived`, `thread/closed`, `thread/reverted`, `thread/name/updated`, `thread/goal/updated`, `thread/prediction/updated`, `thread/goal/cleared`, `thread/environment/connected`, `thread/environment/disconnected`, `thread/settings/updated`, `thread/tokenUsage/updated`, `thread/compacted` |
| Server event | Both | `thread/readState/changed`, `thread/section/changed`, `thread/attachment/updated`, `thread/project/updated` |
| Server event | Both | `thread/queue/changed` |
| Server event | Both | `project/changed` |
| Server event | Both | `turn/started`, `turn/completed`, `turn/diff/updated`, `turn/plan/updated`, `turn/moderationMetadata` |
| Server event | Both | `item/started`, `item/autoApprovalReview/started`, `item/autoApprovalReview/completed`, `item/completed`, `item/agentMessage/delta`, `item/commandExecution/outputDelta`, `item/commandExecution/terminalInteraction`, `item/fileChange/outputDelta`, `item/fileChange/patchUpdated`, `item/mcpToolCall/progress`, `item/reasoning/summaryTextDelta`, `item/reasoning/summaryPartAdded`, `item/reasoning/textDelta` |
| Server event | Both | `process/outputDelta`, `process/exited` |
| Server event | Both | `mcpServer/oauthLogin/completed`, `mcpServer/startupStatus/updated`, `mcpServer/event/stream/notification` |
| Server event | Both | `account/updated`, `account/gatewayOAuth/changed`, `account/rateLimits/updated`, `account/login/completed` |
| Server event | Both | `remoteControl/status/changed` |
| Server event | Both | `fs/changed` |
| Server event | Both | `model/rerouted`, `model/verification`, `model/safetyBuffering/updated` |
| Server event | Both | `thread/realtime/started`, `thread/realtime/itemAdded`, `thread/realtime/item/started`, `thread/realtime/item/transcript/delta`, `thread/realtime/item/completed`, `thread/realtime/transcript/delta`, `thread/realtime/transcript/done`, `thread/realtime/outputAudio/delta`, `thread/realtime/sdp`, `thread/realtime/error`, `thread/realtime/closed` |
| Server event | F | `item/contextCompaction/progress` |
| Server event | M | `thread/sample/textDelta` |
| Server event | M | `item/plan/delta` |
| Server event | M | `thread/search/partial` |
| Server event | M | `model/list/changed` |
| Server event | M | `externalAgentConfig/import/progress`, `externalAgentConfig/import/completed` |
| Client event | Both | `initialized` |

</details>

**Evidence still needed before implementation:** observe the selected version's actual handshake and identity propagation, capability filters, paging and gaps, pending requests, provider failures, profile restrictions, service ownership and termination. Neither source inspection nor a stub response proves live compatibility. This comparison used no accounts, running providers, remote desktops or live messaging.
