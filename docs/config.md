# Configuration

For basic configuration instructions, see [this documentation](https://developers.openai.com/codex/config-basic).

For advanced configuration instructions, see [this documentation](https://developers.openai.com/codex/config-advanced).

For a full configuration reference, see [this documentation](https://developers.openai.com/codex/config-reference).

<!-- Merge-safety anchor: Cooldex configuration composition, opt-in controls, and the fixed resume view extend the upstream configuration reference. -->
## Cooldex configuration controls

The examples below are independent partial snippets, not a complete configuration file. Replace example names and paths with your own, and merge entries into existing tables when applying more than one snippet.

### Responses request format

Set `responses_format` at the top level of `config.toml` to select the format for native Responses requests in the main session and its subagents:

```toml
responses_format = "catalog"
```

`catalog` is the default when the key is absent. It keeps the model's effective catalog setting, or its normal default if the model is not in the catalog. `lite` always sends Responses Lite; `full` always sends full Responses. Provider, thread, and external authentication header maps cannot override the format. Credentials and unrelated headers are preserved. These choices do not select HTTP versus WebSocket. A forced format also applies to providers such as Vertex that normally select Full. If the provider rejects the selected format, Cooldex does not retry with a different one.

### Skills, plugins, and synchronization

Skills are disabled by default. An ordered `[[skills.config]]` rule with an explicit `enabled = true` opts in a matching skill by name or path; later matching rules take precedence. A rule selects the logical skill only through sources already allowed to expose it, and cannot enable a denied source.

With a custom base, Cooldex keeps the skill catalog but omits generic skill and plugin instructions on all models. Leave `[skills].include_instructions` enabled to receive the catalog. Explicit selections and plugin recommendations use local wording. Set the top-level `include_apps_instructions = false` to omit the separate app guide without disabling app tools. See [instruction resolution](cooldex-runtime.md#root-instructions-effective-configuration-and-profiles).

Individual plugins are also disabled by default. After normal operational initialization creates the appendix described below, you can add rules like these to `$CODEX_HOME/config-extensions.toml`:

```toml
[[skills.config]]
name = "review-notes"
enabled = true

[[skills.config]]
path = "/absolute/path/to/another-skill/SKILL.md"
enabled = true

[plugins."example@marketplace"]
enabled = true
```

An individual plugin entry overrides the plugin default, but cannot enable an installation denied by its source. To deliberately opt in all source-allowed plugins by default, use `[plugins._default]` in the main `$CODEX_HOME/config.toml`; individual entries can still override it:

```toml
[plugins._default]
enabled = true
```

Plugin infrastructure availability and plugin activation are separate: `features.plugins` is enabled by default, but that does not activate installed plugins. Automatic plugin and bundle acquisition and reconciliation, including skills delivered in bundles, are controlled separately by `features.plugin_auto_sync`, which defaults to `false`:

```toml
[features]
plugin_auto_sync = false
```

Set `plugin_auto_sync = true` to opt into those automatic operations. Manual installation remains available when automatic sync is off, but installation or local skill materialization does not by itself activate a plugin or skill.

### Base user configuration files

The fixed `$CODEX_HOME/config-extensions.toml` appendix owns only base-user `skills.config` rules and individual plugin entries. Global skill controls and `[plugins._default]` remain in the main `$CODEX_HOME/config.toml`; do not move them into the appendix.

During normal operational initialization, if the appendix does not exist, Cooldex copies those owned collections from the main file once, retaining their comments, order, and rules without modifying the main copies or overwriting an existing appendix. Once the appendix exists, even if it is empty, it is authoritative for those base-user collections: the new binary does not merge the old main-file copies back or keep the copies synchronized. Older binaries can still use the main-file copies during the transition, and the copies remain until you deliberately remove them. Higher native configuration layers retain their usual precedence.

For base-user edits, the `config/value/write` and `config/batchWrite` RPCs select one physical owner and return the file written. A mixed main/appendix batch or an explicit target that is not the owner fails before a write; there is no multi-file transaction. Version comparison uses the composed logical user configuration.

<!-- Merge-safety anchor: the personal WhatsApp channel selects its recipient only from base-user configuration and uses a native lane-owned service. -->
### WhatsApp channel

On the supported WSL `codex` or `cdx` lane, the optional WhatsApp channel sends assistant text from your secondary WhatsApp account to your primary account. It is disabled when the `[whatsapp]` table is absent. To enable it, add the following to the base `$CODEX_HOME/config.toml`, replacing the fictional example number with your primary account's direct international number and the placeholder path with an absolute path to your Chromium executable:

```toml
[whatsapp]
target_number = "+12025550123" # Fictional example; use your own primary number.
chromium_path = "/absolute/path/to/chromium"
enabled = true
include_subagent_messages = false
```

Both `target_number` and `chromium_path` are required. Within a configured table, `enabled` defaults to `true` and `include_subagent_messages` defaults to `false`. Project, profile, and command-line overrides cannot activate or redirect the channel or select its browser or mirroring policy. An incomplete table is invalid.

Before changing `target_number` or `chromium_path`, close **all** participating TUIs and backends and wait for their shared `wpp-server` and its Chromium process to exit. Then edit the base configuration and reopen Cooldex. Restarting windows one at a time can keep the old service alive and send messages to the previous number. Use `/wpp` instead for live changes to the two switches.

Before upgrading the channel, close all participating TUIs and backends in the lane and wait for the old service to exit. The upgraded clients and service must use the same private message format.

Use **`/wpp`** in a local Cooldex TUI to inspect the linked device or change the two switches. The menu itself does not open a QR. The shared service applies a successful switch change to all participating windows in the active lane and saves the choice in the base file for later runs. Open menus connected to the same running service update automatically when the device links or unlinks or either switch changes. Closed menus stay closed. Turning the channel off stops new sends and incoming quoted input without logging the secondary account out. Re-enabling it does not replay messages or answers from the disabled period. The subagent switch applies to eligible active and future child threads; it does not enable tool logs or change the ordinary TUI transcript.

Select **Doctor** in `/wpp` to check the channel without starting a repair. A pending scan, an unlinked account, a missing browser and a page that repeatedly fails to respond are different conditions. A single slow check is not proof that the browser stopped. If Cooldex cannot confirm exclusive access to the profile, do not start another instance. Check for other users of the same profile first.

For an abandoned service socket, Doctor offers **Liberar socket e reconectar**. It rechecks the original socket before removal and leaves a live or replaced socket alone. For a missing or persistently unresponsive dedicated browser, Doctor can restart only that browser, not the running service. Both actions default to **Cancelar**. Confirm only after checking the effect on all windows in that lane: pending sends and replies to older messages can be lost. Neither action signs out the device, opens a QR or resends messages. The resulting link state is not a delivery confirmation.

If the device is unlinked, select **Vincular**. Cooldex asks your default browser to open a temporary localhost page with the QR code. In WhatsApp on your **secondary** account, open **Linked devices → Link a device** and scan it. A message, configuration or startup does not open the QR. Anyone with the local link on that computer can view the code until it expires; do not share it. Closing the tab does not stop the channel. If the ten-minute link expires, use the menu again. If the device is linked, **Desvincular** asks for confirmation before signing out this linked device only. A failed status check or closed page is not proof of logout.

While you scan, the menu that started pairing shows **Aguardando a leitura do QR no navegador...**. Other open menus show **Vínculo em andamento...** and then the linked state once the service confirms the link. Only the initiating menu, if still open, shows **Vínculo efetuado com sucesso!**. Press the indicated confirmation key (**Enter** by default) to close it.

The service uses headless Chromium and its dedicated profile under `$CODEX_HOME/whatsapp/chromium`; no WSLg service window or separate Node server is needed. An existing session can be restored headlessly. Sending requires both synchronization and a ready **primary** direct chat. When the device is known to be unlinked, messages are not sent or stored for a future login.

Each lane owns its service namespace, and participating windows in the same lane reuse that service. Run `codex` and `cdx` sequentially, not concurrently: they share the dedicated Chromium profile. The TUI that opened `/wpp` keeps its control connection while you scan, even if no thread has published a message. When the last controller and publishing backend disconnect, the service and its browser close.

The channel sends each completed, nonempty human-facing text item without waiting for the turn to end. The first line identifies the type before the sender and workspace: `❓ PERGUNTA N` for a structured question, `💬 ANDAMENTO` for commentary, a partial answer or an explicit mid-turn update, `🏁 RESPOSTA FINAL` for a public final answer, and `MENSAGEM` when the phase is unknown. For example, `❓ PERGUNTA 1 · Lead · codex` is followed by the original question and its numbered options. Each question is sent once. The channel does not send the internal compaction note, reasoning, tool calls, tool outputs or internal logs. The TUI is unchanged.

From the configured primary account, reply by quoting the specific channel message. For a question, reply with a displayed option number or free text. The answer goes to the original question in the same live thread, even if another turn has started. Quoting other assistant text submits ordinary human input to its originating thread; if a different turn is already active, the reply is refused. When a thread stops, the running service continues sends it already accepted but immediately retires the thread's reply routes. Even messages sent after the stop cannot receive replies. Reopening the same conversation does not restore those routes. This is not a generic command channel, does not intercept native permission approvals, and does not permit direct input to V2 children.

You can also quote a channel message and send a photo or document from the primary phone, with or without a caption. Each attachment can contain up to 8 MiB. A photo becomes an image in ordinary conversation history. A document becomes a file reference the agent can read under the existing local permissions. Cooldex neither opens nor extracts documents automatically. Each live thread can keep up to 64 MiB of documents in its own private temporary directory. The files expire when that thread runtime stops, so paths in resumed history can be obsolete. Save any document you need later separately.

An attachment that quotes a question answers that question, even without a caption. A numeric caption does not select a numbered option or grant approval. The receiving step must support the image or have permission to read the document. An unsupported attachment cannot interrupt an active response. A rejected prompt releases the staged file and its quota. The channel does not forward a caption alone if attachment delivery fails. The service handles one incoming attachment at a time until the receiving thread records or rejects it. If another attachment arrives before the first request is sent, it must work with the model and local access already selected for that request. If Core must compact before sending, it keeps the original attachment and caption together, after any earlier unsent input. If the result still exceeds the model’s available context, the request fails instead of dropping the attachment. A busy turn or a prompt hook can delay attachments in other windows. Unquoted, view-once and other media types are not accepted. The channel does not send files back to the phone.

If the WhatsApp page fails during a send, delivery is uncertain. Check the primary chat before sending the message yourself. Use **Doctor** to check the channel; the service does not retry the send.

The channel uses unofficial WhatsApp Web interfaces. They can change, and the [reference client](https://github.com/wwebjs/whatsapp-web.js#disclaimer) warns that WhatsApp can block accounts that use them. The channel does not guarantee delivery or replay history. Offline checks do not establish that a real message reached a phone.

### Cached stdio MCP servers

By default, a new regular session can advertise a configured stdio MCP server's tools from a matching local catalog without starting its process. The first targeted tool or resource request starts the server. If the catalog is missing, incompatible or contains no usable tools, startup must obtain a live catalog. A server that requires a live connection at startup also starts immediately. Set `[features].mcp_lazy_stdio_startup = false` to disable this optimization for regular sessions. This setting does not enable MCP connection sharing.

When the model lists resources or templates across servers, the result distinguishes deferred server names from resources available now. To query a deferred server, specify its name. The operator's explicit `/mcp` status inspection requests live information; it is not a passive count of running servers.

### Project trust and permissions

`[projects].trust_level` supplies a default when no applicable project has an explicit trust decision. Per-project settings use direct keys under the absolute project path:

```toml
[projects]
trust_level = "untrusted"

[projects."/absolute/project"]
trust_level = "trusted"
sandbox_mode = "workspace-write"
network_access = false
inherit_global_writable_roots = false
```

Disabling inherited global writable roots does not remove the working directory, native roots, or explicit session grants. Explicit CLI overrides retain their existing precedence, and managed constraints still apply. An explicitly selected named permission profile stays unchanged: project sandbox or network settings are accepted only when they are redundant and compatible with that profile; incompatible settings produce an error rather than narrowing the profile. `danger-full-access` with `network_access = false` also produces an error.

When project-layer admission and effective trust differ, the TUI distinguishes them and uses the server's authoritative trust decision. An untrusted decision is not silently upgraded to trusted.

<!-- Merge-safety anchor: Guardian and native code review are independently retired while human approval remains distinct. -->
Cooldex does not offer automatic Guardian approval review or local `[auto_review]` evaluator tuning. If the effective `approvals_reviewer` selects it, or review is required, Cooldex refuses new or live work or the affected action rather than silently substituting human approval. Existing human approvals, managed prefix rules, and sandbox and permission settings remain in place. Managed `auto_review.required_on_models` and `auto_review.ignore_rules` requirements are distinct from the removed local tuning.

Native Plan and Review modes are unavailable: the TUI `/plan` and `/review` commands are absent, and the app server does not recognize `review/start`. The `plan_mode_reasoning_effort` and `review_model` settings are no longer supported. Ordinary planning remains available, as do `update_plan` checklist updates when enabled, subagent reviews, and approval and safety review metadata.

<!-- Merge-safety anchor: delegation policy belongs to V2 configuration, not reasoning effort or the app-server mode. -->
### V2 delegation policy

To let the agent choose between working directly and delegating, set the policy in the existing V2 table:

```toml
[features.multi_agent_v2]
enabled = true
policy = "adaptive"
```

The default, `explicit_request_only`, requires an explicit delegation request from the user or applicable project or skill instructions. `proactive` encourages useful parallel delegation. `adaptive` permits delegation without a request, but splitting a task is not a goal. The agent weighs parallelism, specialization, independent evidence and context savings against coordination and lost continuity.

The policy changes [model guidance](cooldex-runtime.md#multiagentv2-child-identity-and-role-configuration), not tool availability, role permissions or concurrency. Load the updated configuration in a new session or a cold resume. The model catalog cannot replace the V2 policy, role guidance or native delegation and channel declarations. A cold resume preserves earlier conversation content. Start a new session for a clean prefix.

<!-- Merge-safety anchor: fresh V2 child instructions select role content without replacing the inherited global default or full-history identity. -->
### V2 child instruction files

With MultiAgentV2 enabled, `subagent_instructions_file` supplies base instructions for a fresh child. You can set a global child default in `$CODEX_HOME/config.toml` and register a role with its own configuration file:

```toml
[features.multi_agent_v2]
enabled = true
subagent_instructions_file = "instructions/default-child.md"

[agents.documentation_example]
description = "Example role with its own child instructions."
config_file = "agents/documentation-example.toml"
```

The separate role file, `$CODEX_HOME/agents/documentation-example.toml` in this example, can override the child default for fresh V2 children selecting that role:

```toml
[features.multi_agent_v2]
subagent_instructions_file = "instructions/example-role-child.md"
```

The registered `config_file` is resolved relative to the `config.toml` that declares it. Both instruction-file paths above are resolved relative to the effective `CODEX_HOME`, not the role file's directory; absolute paths are also accepted. Each instruction file must be a nonempty UTF-8 file of at most 32 KiB and 10,000 estimated tokens. V2 must already be enabled in the parent configuration; a role file cannot enable it.

For `spawn_agent` with `agent_type = "documentation_example"` and `fork_turns = "none"`, the role-selected instruction file's contents are the fresh child's base. Without a role-specific setting, a fresh child uses the global snapshot if configured, otherwise its selected model's default. Omitting `agent_type` on a fresh spawn still resolves the configured `default` role. The role override does not change the parent, siblings, or the global default inherited by fresh descendants; a descendant can select a role with its own override independently.

The global instruction file is snapshotted when configuration is loaded; the role's instruction file is read when a fresh child selects that role. The born child's selected base and provenance remain fixed on follow-up turns and parent-owned unloaded-child reload, even if the file is rewritten or removed. A newly created child selecting that role reads the then-current role instruction file; an invalid configured role instruction file makes the role unavailable instead of falling back to the global default.

With `fork_turns = "all"`, or with `fork_turns` omitted, a full-history V2 fork retains the invoking parent's captured identity instead of selecting a fresh child base; it cannot specify `agent_type`. These instruction-file settings do not change V1 behavior.

### Local resume picker account scope

By default, the local interactive resume picker requests sessions without limiting the list to the current ChatGPT account. To request only sessions visible to that account, enable:

```toml
[features]
cli_resume_account_check = true
```

Setting it to `false` restores the default local resume listing request, including for the picker opened from an existing session. Visibility does not grant permission to open a session: the app server can apply its separate resume account check using its own effective configuration. Remote and Cloud resume sources and the fork picker continue to request current-account-only lists. `codex resume --all` controls directory scope, not account scope.

### Compaction progress and continuation notes

During compaction, the TUI can show whether Cooldex is waiting for background compaction, writing the continuation note, compacting the conversation, or installing the new window. Not every operation needs every stage. If the backend has not reported a stage, the TUI does not guess. The experimental `item/contextCompaction/progress` notification contains the stage and its identifiers, not the note or an estimated completion time.

On a persistent thread, the `compacted` checkpoint records `payload.post_compact_recovery.handoff_preparation`. If preparation succeeds, `handoff_text` contains the exact generated note. Anyone who can read the rollout can read this note. It summarizes the work from your perspective, but it is not a message you sent or a new permission. Your original messages remain in the session history.

The note stays in the active model context across tool calls and restarts. Cooldex omits earlier human text covered by the note from ordinary requests, not from the saved conversation. New input follows the reminder. The next installed window replaces the note. If preparation was unavailable, Cooldex does not reuse a stale reminder.

Before the first accepted response, Cooldex marks the boundary between retained history and new input, even after you resume. The boundary contains identifiers and structured context, not an extra prose instruction. It works with or without a saved note. To check whether recovery was applied, match the checkpoint’s `window_id` and `boundary_item_id` to `compaction_window_id` and `boundary_item_id` in `post_compact_recovery_applied`. Its `payload_kind` distinguishes `handoff_and_recovery` from `recovery_only`. The record confirms an accepted response, not that the model followed the note.

### Resume history and rollout compression

The TUI retains its current resume view by default. Set the following preference to start a resumed transcript at the latest persisted compaction checkpoint:

```toml
[tui]
resume_from_last_compaction = true
```

The default is `false`. A deliberate resume resolves the latest checkpoint once, or fixes the beginning of history when none exists. Associated history pages and automatic reattachments reuse that resolved window; a new deliberate resume can select a newer checkpoint. After a successful explicit prompt edit, a checkpoint-based view resolves the latest compaction remaining in the rewritten history, or the beginning if none remains. A view already fixed at the beginning, or an unwindowed view, keeps its choice. Active content after the checkpoint remains visible. This display choice does not change the stored rollout, model context, or future live notifications. Read-only viewing cannot resolve the latest checkpoint and reports an error when this preference is selected.

When only part of a conversation is loaded, editing a prompt rewinds to the selected occurrence, even if an earlier turn contains the same text. After the edit, the TUI refreshes the surviving items before another prompt can be edited against that view.

Cooldex records the latest compaction position in SQLite. When that position covers the requested window, finding the checkpoint does not scan the rollout body. A cold index, an older frozen window, compressed data or a rollout with no compaction can require more reading. The initial load for an active thread can exceed later page budgets. This preference does not guarantee a resume time. See [segmented session history](cooldex-runtime.md#segmented-session-history) for how Cooldex reads existing paginated files and converts them on first writable resume.

`features.local_thread_store_compression` is a separate existing setting for physical rollout compression and defaults to `false`. It is not a new context-compaction control.

### Generate or update global settings

For a fresh non-daemon Cooldex installation through the installer, when no main config entry exists, the installer invokes the installed release's `config update` before selection. An existing entry, including a symlink, is left untouched. To create or update the main configuration explicitly, run:

```sh
codex config update
```

The optional `--strict-config` flag rejects unrecognized configuration fields. The command adds missing global settings and organizes sections without replacing existing effective values or comments. It writes only the main file and does not initialize the appendix. It rejects profile, remote, session, and temporary configuration overrides; `codex doctor` remains diagnostic.

Representable unconditional defaults are active when they do not replace existing effective settings. Absence-sensitive, context-dependent, or defaultless settings such as `log_dir` remain comments. The inventory includes unstable and in-development options and effective deprecated options without replacements. It does not generate replaced or no-effect deprecated options, skill selectors, individual plugins, or individual project, server, or profile entries. Existing differently named deprecated entries remain; for a proven same-name move, an old-only value moves to the current section, and the current value wins if both exist.

The source-backed global inventory is in [`codex-rs/core/src/config/global_config.rs`](../codex-rs/core/src/config/global_config.rs). The repository command `just write-config-schema` regenerates the configuration schema from its native types; it does not update user settings.

<!-- Merge-safety anchor: Cooldex client preferences and capacity retry budgets extend the upstream configuration reference. -->
## Safety-buffering preferences

Codex remembers a deliberately selected **Dismiss and keep waiting** action or a confirmed **Retry with a faster model** in the active user configuration file, including a selected profile file. `Learn more` and Esc do not change the remembered choice.

```toml
[tui]
safety_buffering_last_choice = "dismiss-and-keep-waiting"
safety_buffering_auto_apply = false
```

`safety_buffering_last_choice` is optional; its other accepted value is `"retry-with-faster-model"`. With `safety_buffering_auto_apply = false` (the default), the remembered action is only preselected and retry still requires confirmation. With `true`, an available remembered action runs without either menu or retry confirmation: waiting keeps the current request and model; retry stops the attempt, forks a new thread, and resubmits with the server-selected faster model and Low reasoning effort. Already-made file changes remain. If there is no saved choice, or a saved retry is unavailable, the normal menu appears without replacing the preference.

## Model-capacity retries

For the typed capacity outcomes, `ServerOverloaded` uses mapped server retry advice or local backoff; `PolicyCapacityUnavailable` and `RetryLimit` require mapped advice, and `FlexUnavailable` is terminal. The provider's `stream_max_retries` defaults to 5; this is a stream-stage retry budget, not a global five-request limit. HTTP request retries retain their independent budget, and remote V2 compaction retains its cap of 2 per transport.

## Lifecycle hooks

Admins can set top-level `allow_managed_hooks_only = true` in
`requirements.toml` to ignore user, project, and session hook configs while
still allowing managed hooks from requirements and managed config layers. This
setting is only supported in `requirements.toml`; putting it in `config.toml`
does not enable managed-hooks-only mode.
