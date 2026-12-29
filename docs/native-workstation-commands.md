# Workstation PRD · Commands and entry points

[Product decisions and exact references](native-workstation-prd.md#reference-frame) · [Interactions without commands](native-workstation-interactions.md) · [Settings](native-workstation-settings.md) · [Runtime](native-workstation-runtime.md)

**Recommendation:** make an action searchable by its job and familiar command name. Offer the same operation through its natural view. Do not forward an unrecognized command to a model or shell as a workaround. Preserve intentional literal input, including a restored message starting with `/` or `!`. An unavailable action must explain the missing state without consuming the draft.

## Built-in slash commands

F declares **62**, M **68**: 60 common, two F-only, eight M-only, **70 distinct**. Each cell describes independent source predicates from `tui/src/slash_command.rs`. **R** permits running during a task, **Q** submits to the task queue, **–** disallows during a task, **·** has no variant. Suffixes: **i** accepts inline arguments, **s** is allowed in a side conversation, **v** does not require a writable thread while connected. Example: `–iv` means disabled during work, accepts arguments, and can be used without a writable thread. A missing suffix means the corresponding predicate is false. Predicates do not bypass dispatch, platform, policy or visibility checks.

| Canonical names | F | M | Treatment | Operator outcome and reason |
|---|---|---|---|---|
| `/model` | Ri | Ri | Native | Choose model and reasoning effort. Show the effective selection only after confirmation, including any restriction. |
| `/presets` | R | R | Adapt | Preview a saved prompt or action before use. Preserve its kind; do not execute a command on selection alone. |
| `/daybreak` | R | R | Delegate | Show the backend's eligibility and state. A missing entitlement is not a local toggle. |
| `/permissions` | Ri | Ri | Native | Inspect the effective permission profile. Explain the changed scope before applying an allowed switch. |
| `/setup-default-sandbox` | – | – | Delegate | Use the platform setup owner. Show pending, refused or complete; do not claim elevation on request. |
| `/experimental` | – | R | Delegate | List eligible experiments with stage and effective setting, not removed flags as switches. |
| `/approve` | · | R | Out | M's one retry after an automatic review denial is not ordinary human approval. Do not revive this retired path. |
| `/config` | – | R | Native | Open the scoped preferences view and distinguish the saved value from the effective one. |
| `/debug-config` | Rv | Rv | Adapt | Inspect layers, requirements and overrides without exposing secrets. |
| `/keymap` | –i | Ri | Adapt | Offer contextual remapping with conflicts and reset; do not import terminal escape encodings. |
| `/vim` | – | R | Later | Offer a clearly indicated optional editing mode only after mode-specific undo and focus are verifiable. |
| `/theme` | – | R | Adapt | Retain syntax contrast and text size controls. Keep diffs intelligible without color. |
| `/title`, `/statusline` | Ri | Ri | Adapt | Move selectable context to window title and status strip. Hide private fields on request. |
| `/pets` | –i | Ri | Out | Decoration does not help locate the next action. Keep the transcript stable. |
| `/tui` | · | R | Out | M selects a terminal mode for a later launch. F intentionally uses inline conversation. Neither controls this window. |
| `/new`, `/clear` | –iv | Riv | Adapt | Start another conversation. Distinguish clearing presentation from deleting history; warn about stranded input. |
| `/rename` | Ri | Ris | Native | Edit the displayed title of the identified thread. A refusal leaves the previous title. |
| `/resume` | Riv | Riv | Native | Find, preview and open a saved conversation. Resolve directory and ownership before replacing the current view. |
| `/fork` | –i | Ri | Native | Create a distinct child from the chosen history. Never transfer pending authority. Keep the original open on failure. |
| `/archive` | R | Rs | Native | Move to the archive and provide a restore path. Do not confuse removal from a list with deletion. |
| `/delete` | – | R | Later | F's confirmation includes subagents. M also names saved side chats. Before any native deletion, identify the parent and all affected children, disclose active work that would stop, and require separate confirmation. No single-key deletion. |
| `/worktree` | – | – | Later | Create or continue in a checkout only through the existing owner. Report any directory retained after a failed switch. |
| `/cd` | –i | –i | Adapt | Request a verified directory change. Keep the original directory on refusal. |
| `/pwd` | Risv | Risv | Adapt | Read only. Both dispatchers reject arguments despite the inline predicate. Distinguish saved, launch and effective directories without requesting a change. |
| `/init` | – | Q | Later | Explain the proposed project-instructions file and target root. Use the normal change and permission flow. |
| `/compact` | – | Q | Delegate | Request context reduction from the runtime and show progress or failure; do not delete local display history. |
| `/recap` | – | R | Adapt | Request an immediate summary without treating it as a checkpoint, reset or full transcript. |
| `/goal` | Ri | Ri | Out | F routes to the goal feature when enabled. M can instead change reasoning effort or send literal input; see below. The native window has no goal entry point, including alternate spellings. |
| `/persistent` | · | R | Open | M can toggle persistent reasoning effort. This is not goal management or a daemon. Whether to expose it in the window remains open. |
| `/plan`, `/review` | · | Qi | Out | Retired native modes in F. Retain checklist display and ordinary review requests without restoring mode entry. |
| `/agents` | Rsv | Rsv | Adapt | Open the task overview for supported targets. F's private instance child cannot provide the ordinary Command Center. |
| `/subagents` | Rv | Rv | Native | Inspect and switch among this session's children. Show their parent, state and pending requests. |
| `/side`, `/btw` | Ri | Ri | Adapt | F uses temporary storage. M can also attach a saved chat to its parent. Propose temporary side discussions only, with parent attention and explicit return. See [storage and reopening](native-workstation-interactions.md#a-day-at-the-keyboard). |
| `/dot` | · | Rsv | Out | M's signed-in room conversation has a different recipient model. Do not route coding input to a room. |
| `/ide` | Ris | Ris | Later | Preview the actual editor selection, files and context before attaching. A missing bridge adds nothing. |
| `/mention` | Rs | Rs | Native | Find and insert a file reference. Show the resolved path and a remove action. |
| `/diff` | Rs | Rs | Native | Inspect the repository diff, including untracked work where supported, independently of a proposed tool patch. |
| `/copy` | Rsv | Rsv | Native | Copy the selected answer, excerpt or code exactly, including text beyond the preview. |
| `/export` | Ris | Ris | Adapt | Offer Markdown with explicit loaded-only vs durable coverage. Never present an incomplete page as a full export. |
| `/raw` | Risv | Risv | Adapt | Offer a plain-text reading and copy view without repainting the underlying conversation. |
| `/status` | Rsv | Rsv | Native | Summarize target, selected model, effective policy, context and usage. Mark unavailable fields. |
| `/usage` | Ris | Ris | Adapt | Inspect account usage. Keep any limit reset separate, explicit and capability-gated. M's seasonal recap replay is excluded; it is not the `/recap` conversation summary. |
| `/warnings` | Rsv | Rsv | Native | Keep diagnostics inspectable and copyable after dismissal. Do not send warning keys to the composer. |
| `/rollout` | Rv | Rv | Delegate | Expose a verified local history location in diagnostics only where available, not a portable thread ID. |
| `/feedback` | R | R | Later | Preview the exact report and destination before submission. M also describes saving a ZIP; saving is not sending. |
| `/test-approval` | R | R | Out | A debug request is not a live permission workflow. Use fixtures, not a production menu item. |
| `/ps` | R | R | Native | Inspect background terminals with status and owner. Do not merge them with agent rows. |
| `/stop` | R | R | Adapt | Identify the affected background terminals before stopping all. This is not the focused turn's Esc action. |
| `/memories` | – | R | Delegate | Expose memory use and generation policy. Do not infer access to private stores. |
| `/debug-m-drop`, `/debug-m-update` | – | – | Out | Memory debugging operations have no workstation action. Their source warns against use. |
| `/skills` | R | R | Adapt | Inspect available skills and insert a selected reference. Installation and activation are distinct. |
| `/hooks` | R | R | Delegate | Inspect configured lifecycle hooks, trust and failures. Do not execute an untrusted hook to preview it. |
| `/mcp` | Ri | Ri | Adapt | Separate connection health, verbose capabilities and server login. A configured name is not a connected server. |
| `/apps`, `/plugins` | R | R | Adapt | Browse available integrations separately from plugin installation and configuration. Explain missing permissions and prerequisites. |
| `/import` | · | – | Out | M's external-agent import is retired in F. Do not discover or copy other products' histories. |
| `/app` | R | R | Out | A handoff to the commercial Desktop app is not this native window. No automatic download or launch. |
| `/daemon` | Rs | Rs | Delegate | Show live service identity and status. Keep start, stop, update and ownership changes with the service owner. |
| `/rc` | · | Risv | Delegate | M offers remote control here. F keeps a separate CLI surface; do not infer a connected remote session. |
| `/wpp` | Rsv | · | Later | F's private WhatsApp channel needs its own status, quote routing and confirmed recovery. Never equate pairing with permission. |
| `/viewers` | R | · | Later | F lists session-family Computer Use desktops without a model turn. Separate watching from control. |
| `/voice` | Ri | Ri | Out | Source appears in both snapshots. Cooldex does not support the voice host or enable it for validation. |
| `/logout` | – | R | Delegate | Identify the affected account and session consequences. Only report success after the owner confirms it. |
| `/quit`, `/exit` | Rv | Rv | Adapt | Use one window-close interaction with outstanding-work and loss information. Disconnecting is not stopping. |

### Names and availability outside the table

- Both recognize `/cwd` → `/pwd`, `/pet` → `/pets`, `/clean` → `/stop` and `/goal` with additional o's. M also recognizes `/remote` → `/rc`. Treat aliases as reference vocabulary, not additional actions. A native destructive action always names the actual consequence.
- **Goals are comparison only.** In F, bare `/goal` opens the goal menu when enabled and an objective can set a goal. In M's persistent-capable catalog, bare `/goal` can enable persistent effort or open an eligible-model picker, but only `/persistent` can turn it off. Typed or queued `/goal <objective>` can reach the model as literal text. The controls `clear`, `edit`, `pause` and `resume` remain gated; a preset containing an objective can be refused. Do not replicate this ambiguity. No goal action in the window, no redirect to persistent mode and no automatic conversion of an unavailable command into a message. Intentional literal text stays literal. See M `tui/src/chatwidget/{model_command,slash_dispatch}.rs`, `tui/src/bottom_pane/slash_commands.rs` and `tui/src/chatwidget/tests/slash_commands.rs`.
- Service-tier commands, for example `/fast` when supplied, depend on the active model and configuration. They are not enum entries. **Adapt:** show the supported tiers under Model, their current scope and confirmation. Changing models must remove stale choices. Distinguish preset payloads and skill/app mentions from built-ins.
- A discovered list and a typed command are not the same path. F can hide `/agents` on a private child yet still route an exact typed name to an explanation. Both filter by connector, plugin, usage, Daybreak, goal, worktree, sandbox, voice and side context. M adds collaboration-mode, room and pet gating. The debug memory commands' warnings are not proof that a build hides them.
- Both limit `/app` to macOS or Windows and hide `/copy` on Android. `/rollout` and `/test-approval` are debug-only. F limits `/wpp` to Linux and `/viewers` to Linux x86-64. Source membership never enables voice in Cooldex.
- In F, a fork needs dispatch validation before consuming input. M checks session switches and queueable actions; leaving active work requires a resumable source. M's explicit disconnected list is `/warnings`, `/config`, `/rc`, `/feedback`, `/quit`, `/exit`. Do not equate a missing writable thread with disconnection. In particular, M's queued `/init` and `/compact` do not justify auto-queueing in F.
- Sources: `tui/src/bottom_pane/slash_commands.rs` (visibility, lookup, service tiers), `tui/src/chatwidget/slash_dispatch.rs` (execution), `tui/src/slash_command.rs` (canonical spellings and predicates), F root `AGENTS.md` (intentional retirements and voice exclusion).

## CLI entry points

Both declare **29** top-level variants: 25 common, four unique to each, **33 distinct**. This is not the output of `--help`. Each has 28 top-level variants after the Linux platform conditions, including hidden commands. The no-subcommand launch, generated help/version, aliases and executable personalities are not additional variants. F/M below name declaration sites. A bare service route is distinct from one of its maintenance actions.

| Top-level names | Trees | Treatment | Subcommands, limits and native outcome |
|---|---|---|---|
| `agents` | F M | Adapt | Start at Command Center with no prompt or image. Explain unsupported targets before opening. |
| `resume` | F M | Native | Picker, session ID or name, latest, all directories and noninteractive filter. In F and M a writable resume can submit the supplied prompt automatically; a blocked prompt can return to editing. **Native proposal:** show an unsent draft and require deliberate submission to the displayed target. |
| `fork` | F M | Native | Picker, explicit ID, latest or all. Resolve the parent and selected directory before opening a distinct child. |
| `queue` | F M | Delegate | Thread and message required. Optional resume can fail after enqueue succeeds. Show these as two results; never duplicate it in the local queue. |
| `archive`, `unarchive` | F M | Native | Verify the selected session moves out of and back into the active list. Restore does not prove fresh attachment. |
| `delete` | F M | Later | Permanent removal; forced CLI deletion requires a UUID. Do not expose a silent force switch. |
| `login`, `logout` | F M | Delegate | Include login status and device or stdin-based flows supported by the owner. Never collect credentials in the conversation. Old inline API-key syntax is not a working input route. |
| `mcp` | F M | Delegate | `list`, `get`, `add`, `remove`, `login`, `logout`. Separate definition, authentication and live connection. |
| `plugin` | F M | Delegate | `add`, `list`, `remove`; `marketplace add/list/upgrade/remove`. Separate plugin state from source trust and activation. |
| `app-server` | F M | Open | Bare service, `proxy`, `daemon` operations below, `generate-ts`, `generate-json-schema`, hidden `generate-internal-json-schema`. Evaluate as backend; generators stay developer tools. |
| `remote-control` | F M | Delegate | Bare service, `start`, `stop`, `pair`. Pairing is an explicit external action. F lacks the slash route, not this CLI. |
| `exec-server` | F M | Delegate | Bare execution service or `forward --connect`; also a separate executable. Show the actual execution environment, not a new shell proxy. |
| `app` | F M | Out | macOS/Windows open or install flow with optional path. Not needed for a standalone native client. |
| `completion` | F M | Out | Generate shell completion, default Bash. Palette completion follows actual runtime capabilities instead. |
| `update` | F M | Delegate | Root update rejects debug builds. M can also update a managed server. Distinguish package and service identity. |
| `doctor` | F M | Adapt | Show current health, cause and last probe independently of a corrective action. Not the private WhatsApp Doctor. |
| `features` | F M | Delegate | `list`, `enable`, `disable` change or report persistent features. A one-process override is not a saved preference. |
| `sandbox` | F M | Delegate | Host-command route, `uninstall` and platform-specific Windows setup. Report the effective boundary, not just the parsed command. |
| `debug` | F M | Delegate | `models`, `app-server send-message-v2`, `prompt-input`, hidden `trace-reduce` and `clear-memories`. Do not treat test sends or memory deletion as passive diagnostics. |
| `migrate-nfs-db` | F M | Out | Unix in-place SQLite maintenance. A client cannot silently move shared state. |
| `execpolicy` | F M | Delegate | Hidden `check` evaluates policy; a diagnostic result is not execution permission. |
| `tcp-tunnel`, `responses-api-proxy` | F M | Out | Hidden helpers. M's tunnel also handles SSH stdio. Do not make either a workstation command. |
| `config` | F | Delegate | `update` adds missing global settings and preserves values and comments. Optional strict parsing does not authorize rewriting user configuration. |
| `apply` | F | Later | Alias `a`. Retrieve and apply a task diff only after explicit target selection. Retained even though the Cloud Tasks CLI is retired. |
| `stdio-to-uds` | F | Out | Hidden Unix-socket relay, not a new backend candidate. |
| `wpp-server` | F | Delegate | Hidden Linux service launched outside normal TUI setup. Inspect only through an authorized channel owner. |
| `exec` | M | Out | Alias `e`. Headless prompt, `resume`, `fork` or `review`. F intentionally retired the headless product, not the model's terminal tool. |
| `review` | M | Out | Standalone review and `exec review` target uncommitted changes, a base, commit with optional title, or custom input. No native mode restoration. |
| `migrate-rollouts` | M | Out | Dry run unless `--apply`; thread selector, rate limit, JSON and verbose output. Do not migrate histories on open. |
| `git-credential` | M | Out | Hidden positional operations `get`, `store`, `erase`, `capability`. Credential handling stays outside the window. |

### Startup and operational distinctions

| Family | Compared behavior | Recommendation and completion check |
|---|---|---|
| Interactive launch | Both accept an optional prompt, repeated or comma-separated images (`-i/--image`), model (`-m/--model`), `--search`, `-C/--cd`, `--add-dir`, `--worktree`. Worktree targets new sessions or explicit-ID forks, not latest/picker forks. M also supports certain headless starts and forks. | **Adapt.** Preview target, attachments and directory grants before submission. Unsupported combinations keep the input. |
| Selection | `--last` plus a prompt is not `--last` plus ID plus prompt. `--all` changes picker scope. Resume also offers `--include-non-interactive`. `queue --thread … --message … [--resume]` restricts inherited options. | **Native.** A filtered result must still resolve the intended ID. Queue outcome must survive a failed resume. |
| Configuration | `-p/--profile`, repeatable `-c/--config`, `--strict-config`, `--enable` and `--disable`. M marks config overrides deprecated and checks a restricted vocabulary. F has hidden process-only `--psp`. | **Delegate.** Show source and effective scope. Neither process overrides nor hidden switches become saved defaults. |
| Permissions | `-s/--sandbox`: read-only, workspace-write, danger-full-access. `-a/--ask-for-approval`: on-request or never. `--dangerously-bypass-approvals-and-sandbox` (alias `--yolo`) and `--dangerously-bypass-hook-trust` are distinct. M adds `--approve-for-me` (alias `--not-so-yolo`). | **Delegate.** Report combinations accurately; no one-key bypass. A permission profile (`-P/--permission-profile`, alias `--permissions-profile` in sandbox tooling) is not a configuration profile. |
| Backend | Both expose `--remote` (WebSocket or Unix targets), `--remote-auth-token-env`, `--no-daemon` and `--no-alt-screen`. F's latter affects overlays, not ordinary inline conversation. M adds `--cloud` with dependent `--env`, and `--oss` with `--local-provider`. | **Open.** Choose the connection model separately. Do not copy terminal flags into desktop settings or revive F's retired provider bootstrap. |
| Managed service | `app-server daemon`: `bootstrap`, `start`, `restart`, `update`, `enable-remote-control`, `disable-remote-control`, `stop`, `version` and hidden `pid-update-loop`. `update --from-cli` can take `-y/--yes`. F's hidden `--instance-child` is distinct. | **Delegate.** Show who owns the process and whether it can outlive the window. Closing the inspector cannot stop it. |
| Platform helpers | `sandbox` accepts host arguments directly, not OS subcommands. Windows setup matches trailing `setup --elevated` with current or named user and home. Uninstall parses more widely than it runs. Both also dispatch executable names `apply_patch`, `applypatch`, `codex-linux-sandbox` and private patch, filesystem, Unix exec and Windows helper personalities before normal CLI parsing. | **Out.** These are process contracts, not commands for an operator palette. |
| M-only headless families | Thread source, access program, repository checks, trust, ephemeral runs, ignoring settings or rules, output schema, color, JSON, last-message path, effort, reasoning summary, verbosity, tier, memory reads, web search, reviewer and subagent options vary by route. | **Out.** Preserve their distinction from interactive policy, export and model controls. No compatibility parser. |

Neither tree declares a top-level `cloud` or `cloud-tasks`. M explicitly rejects those and `apply`/`a` in command position before `--`. F can treat unregistered words as prompt text; it separately rejects `exec`/`e` as a prompt before a live subcommand. A typed command in the proposed palette is not a prompt. No top-level `responses` is implied by a proxy or settings field.

Evidence: `cli/src/main.rs` (F:125–248; M:124–239 and parser tests), `tui/src/cli.rs`, `cli/src/{config_override_args,config_cmd,mcp_cmd,plugin_cmd,marketplace_cmd,queue_cmd,remote_control_cmd,sandbox_setup,sandbox_uninstall,doctor}.rs` as present, `utils/cli/src/`, `exec-server-cli/src/command.rs`, `arg0/src/lib.rs`, F `chatgpt/src/apply_command.rs` and M `exec/src/{cli,launch_flags,conversation_options}.rs`, `cli/src/{git_credential,migrate_rollouts}.rs`. This inventory covers commands, nested actions and launch option families. It is not a promise of every leaf option, shell completion value, build combination or parser error string.
