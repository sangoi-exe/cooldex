# Cooldex Workspace Rules

## Instruction Scope

- This file contains fork-local durable Cooldex workspace rules and stable navigation, not an upstream instruction mirror. `.sangoi/local/subagents/**` also contains only durable workspace guidance. Task-, session-, machine-, review-, and history-specific values belong in the current thread, canonical plan, review bundle, receipt, or task log rather than in prompt-resident workspace instructions.
- Stable owner paths and normative contracts may remain here. Do not record a
  particular plan path or status, branch or Git object, review state, live
  alias/symlink/binary identity, temporary path, validation receipt or hash, or
  last-reviewed timestamp.
- `/home/lucas/.codex/.base_instructions/sangoi_base_instructions.md` and `/home/lucas/.codex/.base_instructions/sangoi_subagent_instructions.md` own shared lead and child behavior. `/home/lucas/.codex/config.toml` is the canonical default resident runtime config and references `/home/lucas/.codex/.profile_instructions/sangoi_orchestrator_instructions.md`, which owns the Orchestrator workflow, route registry, and resident harness contract; registered `/home/lucas/.codex/agents/*.toml` files own role-specific behavior and verdict semantics. Use narrow pointers instead of copying those rule bodies into this workspace.

## Local Baseline

- When the operator says `main`, use the local branch named `main`.
- The supported operator path is WSL with ChatGPT Pro authentication through ordinary `codex` or `cdx-dev` TUI or exec sessions.
- The two supported independent local package lanes are `codex` and `cdx-dev`, selected by the stable paths `/home/lucas/.cargo/bin/codex` and `/home/lucas/.local/bin/cdx-dev`, respectively. Each lane owns its selected complete package, source-built helpers and sidecars, daemon namespace, and pinned subordinate managed daemon package; user authentication, sessions, general configuration, SQLite, and history remain shared under one `CODEX_HOME`.
- The supported topology has no interactive Bash `codex` alias. `cdx-pro` is retired and must not be recreated as an alias, wrapper, or compatibility path.
- Before installing, promoting, removing, or publishing command surfaces, inspect the
  live resolution, aliases, symlink targets, executable identities, and hashes with
  `type -a`, `alias -p`, `readlink -f`, and `sha256sum` as applicable. This file defines
  supported topology; it does not attest current machine state.
- Current upstream structure and behavior are a reference for retained functionality, not a parity obligation. Preserve approved fork-owned behavior and retirements when incorporating selected upstream changes.
- `Merge-safety anchor:` markers are mandatory only at real upstream/base conflict seams. By default, all of the following must be true: the path is tracked by this root Git repository, exists in the selected upstream/base tree, carries a fork-local divergence, and contains a concrete invariant or seam that an upstream edit could overwrite or make ambiguous during conflict resolution. Use the file's native comment syntax (`//`, `///`, `#`, `<!-- -->`, etc.); the required marker text is `Merge-safety anchor:`, not literal `//` everywhere. If a file cannot carry inline comments, add the nearest durable technical note that names the invariant being preserved. Missing required anchors are STOP-SHIP.
- Do not add an anchor merely because a file was touched. New or fork-only files, generated or mechanical artifacts, lockfiles, snapshots, receipts, plans, task logs, caches, root-ignored paths, and separate repositories including `.sangoi/**` need no anchor by default. Do not remove existing anchors solely because they fall outside this default.
- Existing `Merge anchor:` comments are legacy debt. Normalize one to `Merge-safety anchor:` only when its eligible seam is touched for customization-preserving work.
- Keep `.github/**` and upstream API/wire behavior upstream-owned unless the current user
  explicitly changes that scope.
- Resolve semantic source conflicts manually from the canonical owner outward. Do not use whole-side selection for semantic source or preserve obsolete local paths through aliases, wrappers, dual reads, or fallback adapters. Generated snapshots, generated schemas, and generated schema export bundles follow the provisional checkpoint rule below.

### Upstream assessment and selective adoption

<!-- Merge-safety anchor: the examined upstream frontier is not the fork implementation baseline or product version. -->
<!-- Merge-safety anchor: semantic integration retains registered resident read-only Recon evidence and direct-follower propagation even without textual conflicts. -->
<!-- Merge-safety anchor: adoption, merge, and correction tests use clean committed candidates; a real merge checkpoint does not authorize publication. -->

- `upstream/main` is the fetched upstream observation, local `main` is the recorded examined frontier, and `dev` is the actual fork implementation. Local `main` need not equal the merge-base of `dev` and upstream and is not an incorporation or test baseline. Product version identifies a build or release, not an examination cursor.
- Use existing task logs and `.sangoi/CHANGELOG.md` to record the immutable start-exclusive/end-inclusive upstream range, actual fork base, assessment coverage, behavioral families and source commits, evaluated/incorporated/discarded/pending dispositions, and destination fork commits and actual validation. Evaluated means examined to the recorded depth, not semantically approved or shipped. Different families or hunks in one upstream commit may have different dispositions; already-equivalent behavior needs no manufactured patch.
- Advance local `main` only when the range inventory is accounted for and deeper semantic gaps and pending work are explicit. The next assessment scans `main..newtip` and carries older pending families forward. For an authorized cursor update, verify the exact target, ancestry, and expected old ref; preserve `main`'s `upstream/main` tracking relationship and read back the result. Assessment and cursor advancement do not implicitly check out or merge a branch, change product version, or push to `origin`.
- The user selects useful behavioral families for incorporation, not blind filenames or all assessed commits. Reconcile selected behavior at surviving canonical fork owners and map current producers and consumers, new upstream consumers, callers, and causally related automatically applied followers. Carry affected direct and integration tests, fixtures, schemas, generated outputs, documentation, and validation mapping in the same coherent closure; inspect expectations against the intended contract. Absence of textual conflicts is not evidence that the integrated behavior survives.
- For actual semantic integration and uncertain-owner seams, obtain read-only Recon through the registered resident `orchestrator_recon` lane. Compare the actual fork base and selected upstream changes, account for reviewed, unreviewed, and blocked related surfaces, and identify changed contracts and direct followers. Related hunks may share one Recon; incomplete evidence is not complete coverage, and Recon does not choose material behavior.
- Preserve approved Cooldex customizations and retirements. Do not restore retired owners through dependencies, aliases, wrappers, optional compatibility, or whole-file replacement; do not retain obsolete local structure through dual reads, fallbacks, or whole-side semantic source selection.
- Once source and manifests reconcile, use the existing guarded `prep-plan` and `plan` actions against the selected fork changes before expensive preparation and validation to expose routing or mapping gaps. `scripts/cargo-validation.toml` and `scripts/cargo-validate.py` remain the selection owners; close a demonstrated mapping class coherently without changing full-versus-affected runtime behavior.
- Inspect the selected committed fork candidate and its changed owners and direct followers, then select directly related cases/contracts for the first focused validation batch. Use the actual fork implementation or correction range for selection, not the examined upstream interval. Test clean committed adoption, merge, and correction source with index and worktree equal to the commit, not an open merge or staged-only candidate. Let each batch reach terminal completion and attribute failures under Guarded Rust Validation before choosing corrections. Start each correction batch from a clean committed source; edits may temporarily dirty the worktree, but the root commits the completed coherent batch and verifies clean index/worktree equality with that commit before revalidation. Preserve required contract coverage without automatically running every test in affected packages. Reuse unchanged evidence under Evidence-Efficient Execution and rerun invalidated coverage when changed inputs, tooling, contracts, or evidence require it.
- Resolve generating source first, regenerate affected outputs through existing native generator or harness owners, semantically review the diffs, and commit accepted outputs before final validation. Selective adoption must not copy generated outputs for discarded features. Keep required full staged diff checks and do not substitute task-only checks for mandatory commit checks; attribute whitespace to local-resolution bytes or the relevant upstream blob before correcting it, and do not normalize unrelated imported snapshots or licenses merely to silence checks.
- Diagnose materialization, compilation, and runtime-test failures at their own owners after the current batch reaches terminal completion. Git pack or checksum failures require source-object integrity diagnosis rather than repeated test execution. Bazel external-materialization failures require inspection of output, repository, and content-cache ownership; `.bazelrc` and `.github/scripts/run_bazel_with_buildbuddy.py` are live owner anchors, not a recovery recipe. Do not authorize automatic repair, cleanup, bypass, or new wrappers.
- A whole-upstream merge, branch promotion, and publication each require separate explicit user selection; none follows from assessment or selective adoption. If promotion to local `master` is selected, fast-forward it from the reviewed `dev` candidate without rewriting history. If publication to `origin/master` is separately selected, fast-forward it from the reviewed `dev` candidate without rewriting history. Do not mirror local `main` to `origin/main` without separate authorization.
- If a real whole-upstream merge is explicitly selected, preserve Cooldex as the first-parent lineage in a normal two-parent merge. After resolving semantic source conflicts and every unmerged Git index entry and completing necessary existing non-test preparation, the root commits the merge and verifies that `MERGE_HEAD` is absent before test execution. This pre-test commit is an unvalidated checkpoint, not approval or authority to push.
- Only for that real merge, resolve Git conflicts in generated snapshots, generated schemas, and generated schema export bundles provisionally with the selected upstream generated bytes solely to close the merge and create the checkpoint. Those bytes remain unaccepted outputs, not semantic source selection, correctness proof, or publication authority. After the checkpoint, regenerate from reconciled source through existing native generator or harness owners, semantically review the diffs, and commit accepted outputs before final validation and publication. This exception applies only to those generated conflict classes, not hand-maintained source, lockfiles, or other generated artifacts, and does not waive committed-source testing, focused validation, terminal-batch-before-diagnosis/correction, or clean committed correction/revalidation rules.
- When a product version change is selected, update `[workspace.package].version` and its Cargo-generated or mechanical followers through guarded repository routes, and validate the resulting build and version identity. Do not infer upstream release parity from partial adoption.
- Commit task-owned assessment and adoption documentation from the separate `.sangoi` repository, excluding unrelated dirty inner-repository work; publish only when separately selected.

- When the current thread explicitly attaches a plan, verify its root branch and Git object, separate `.sangoi` branch and Git object, selected upstream instruction sources or their evidenced removal, the plan's instruction disposition, and review anchors before mutation. Do not infer plan attachment from workspace files, completed plans, task logs, rollout markers, or recency.

<!-- Merge-safety anchor: local source promotion selects one complete package generation for one explicit stable local lane, preserving package-local helpers and the lane-bound daemon lifecycle without runtime Git-branch awareness. -->
### Branch-scoped local complete-package promotion

- This agent-operated procedure applies only to one WSL/Linux local source-promotion invocation for one explicit destination: `codex` or `cdx-dev`. Windows/macOS product promotion, release publication, and remote mutation remain separate and excluded.
- Before building, verify one clean source checkout by its explicit branch and immutable HEAD, plus one explicit destination. Reject ambiguity, never infer the destination from the branch name, and never make runtime code inspect Git branches.
- Before any operation, record the live command, alias, symlink, package, and executable identities and pre-operation hashes for both the selected and excluded destinations with `type -a`, `alias -p`, `readlink -f`, and `sha256sum` as applicable.
- Rebuild every applicable source-owned package input only through root `just build-local-codex-package-inputs`, which delegates guarded Cargo work. Raw Cargo, prior-generation compiled inputs, partial helper or sidecar replacement, and cross-lane reuse are not promotion routes.
- Assemble exactly one complete package from those exact guarded inputs through `scripts/build_codex_package.py` and `scripts/codex_package/`; do not assemble, select, or reuse a second lane package in the invocation.
- Before selection, validate the package manifest and layout; CLI, Code Mode host, `codex-exec-server`, bwrap, Computer Use MCP and Sky, and rg; target, modes, and hashes; and bounded CLI `--version`, `--help`, `exec --help`, and `app-server --help` smoke behavior.
- Stage the complete package only beneath the selected lane package root, then atomically select that lane's `current` generation and stable command selector. Never overwrite an executable, helper, sidecar, package, or selector in place.
- Before an action that could stop or restart the selected lane's managed daemon or updater, inspect those processes and relevant users of the actual old principal and managed package files and resources. If the action would stop or restart a running process, or an old generation is in use, stop, identify the affected processes without exposing command-line secrets, and ask the user to close them; never signal or stop them automatically. Check actual executable paths and open or mapped package files and resources rather than process names alone, and include the operating agent's own process. Disclose inability to inspect unrelated system processes as an evidence limit, not proof of use; stop and escalate any concrete unresolved candidate-related process.
- Invoke the exact newly selected principal executable to use the existing app-server-daemon owner to create or select only the selected lane's validated, pinned subordinate managed copy. Respect the native lifecycle and confirmation semantics; do not blindly approve a restart. The managed copy derives from the selected complete package; it is neither another promotion nor an independent update authority.
- Observe the excluded lane itself only for required read-only identity and non-mutation proof. Build, select, and mutate only the selected lane. When observed, report each use of an excluded-lane general-purpose tool such as `rg` solely for incidental read-only source or log lookup as a non-blocking warning. Other use of excluded-lane packages, selectors, helpers, sidecars, daemons, sockets, state, or generation-bound resources outside the required checks blocks promotion, including their use as build or assembly inputs, package components, selected-lane operating or runtime resources, or substitutes for required selected-lane validation, even if the same resource was also used for an incidental lookup.
- After both selections succeed, prove selected command resolution; package and resource identity; lane identity; daemon socket, state, and managed selection; pinned status; Computer Use availability; selected candidate-to-package hash linkage; excluded-lane non-mutation; and temporary staging absence. Assembly alone does not authorize retirement. Failed validation, failed selection, or an unresolved selector also blocks retirement.
- Identify obsolete complete package generations only in the selected lane's two release roots under the effective `CODEX_HOME`: `packages/<lane>/releases` and `packages/app-server-daemon/<lane>/releases`, where `<lane>` is `local-codex` for `codex` and `local-cdx-dev` for `cdx-dev`. Resolve both current selections and verify that each still points to its validated new generation and that every retirement target is a complete, obsolete direct child of its matching root, distinct from the selected generation. Stop rather than delete when a target or selection is partial, ambiguous, or unresolvable; do not follow unexpected links or mounts.
- Immediately before retiring each identified generation, recheck both selections against the validated generations and inspect processes using that generation's actual executable, files, and resources under the process rule above. Retire only an identified generation that is not in use; stop and escalate a concrete unresolved candidate-related process. Retirement must not touch shared authentication, configuration or history, stable lane settings, daemon state, sockets or recovery data, arbitrary runtime temporary files, or the excluded lane.
- Retain no backup, rollback copy, or partial temporary staging directory or sibling, and perform no unrelated cleanup. If any proof or retirement fails, stop and report the actual selected state and exact remaining retirement without silently restoring or altering either lane. If selection succeeded but retirement is blocked, do not claim completion, reselect an old package, or generate another package to bypass the pending retirement.
- Complete promotion only after verifying that both selections still resolve to the validated generations, no obsolete complete generation remains in the selected lane's two release roots, and the excluded lane remains unchanged.

## Computer Use Operator Contract

- The canonical local config owner for Computer Use runtime knobs is `[features.computer_use]`.
- The supported keys are `mcp_bin`, `sky_bin`, `xvfb`, `openbox`, `temp_root`, `screenshot_dir`, `display_ready_timeout`, and `shutdown_grace_period`; `display_ready_timeout` and `shutdown_grace_period` are millisecond values.
- `save_screenshot` explicitly saves to the configured `screenshot_dir`. Relative values resolve against the effective Codex home; if unset, the directory defaults to `screenshots` under that home.
- MCP/Sky resolution requires a complete pair and uses this exact precedence: a complete explicit process override pair; otherwise a complete package-local pair for a recognized local package; otherwise a complete shared `config.toml` pair only for unbundled, source, or legacy execution. A missing or one-sided package pair fails loud without mixing sources or falling back to shared config.
- Xvfb, Openbox, and temporary-root paths use their matching environment override when supplied, then the shared configuration; the timeout values remain configuration-owned.
- The supported path override environment variables are `CODEX_COMPUTER_USE_MCP_BIN`, `CODEX_COMPUTER_USE_SKY_BIN`, `CODEX_COMPUTER_USE_XVFB_BIN`, `CODEX_COMPUTER_USE_OPENBOX_BIN`, and `CODEX_COMPUTER_USE_TEMP_ROOT`.
- Missing `mcp_bin` and `sky_bin` leaves unbundled/source/legacy Computer Use unavailable. Do not invent a fallback runtime pair.
- `codex-rs/ext/computer-use/AGENTS.md` is the Computer Use extension owner. Its live worktree reserves Xvfb starting at `FIRST_DISPLAY = 90` and scans a high display range rather than relying on the default allocation path; retain that high-range invariant unless current evidence changes it.

## Upstream Defect Policy

<!-- Merge-safety anchor: confirmed upstream reports require environment-aware independent reproduction; fork-related repair stays at current upstream owners and material decisions remain user-owned. -->
- Do not fix an upstream bug or suspected upstream bug in this fork unless direct causal evidence shows that it affects the local harness, an approved island or its minimal seam, agent runtime performance, or token/context consumption.
- Classify any failure as a confirmed isolated upstream bug only after reproducing it independently of fork-owned behavior on the exact selected upstream baseline, establishing that expected behavior is violated, and ruling out relevant local setup effects. Reproduction in the same faulty environment is not sufficient. If upstream does not reproduce it, reassess the attribution before further action; an uncertain defect remains uncertain and is not reported as confirmed.
- For a confirmed isolated upstream bug, search the upstream issue tracker. React to an adequate existing report, or file a new issue using the current repository template, a redacted minimal reproduction, the exact upstream commit or version, environment evidence, and the demonstrated impact on the current task. Explicitly disclose that an agent is executing a task in a fork. The current user gives standing authorization to use authenticated `gh` for this bounded reporting disposition without new per-case permission; it does not authorize speculative reports or other remote actions. Apply `/home/lucas/.codex/skills/external-mutation-safety/SKILL.md` before the external mutation.
- The issue or reaction URL is admissible disposition evidence, not proof of causality. Filing or reacting does not authorize a local workaround, backport, compatibility path, regression-test owner, dependency change, or Scope expansion. Do not wait for an upstream response when ownership and the required local disposition are already proven.
- If authentication or reporting transport is unavailable, prepare the complete issue body and record the exact blocker instead of weakening the ownership proof or inventing a local fix. Resolve an ambiguous write outcome by readback before any retry; never repeat an ambiguous write blindly.
- For a fork-related failure, explain the causal fork change and assess optimization, improvement, simplification, or adaptation of the admitted feature to current upstream contracts and canonical owners before considering or proposing a patch or workaround. The current user retains material architecture, Scope, and remediation decisions. Do not preserve obsolete fork structure through fallbacks, aliases, wrappers, or dual reads.
- Meeting an exception makes a local fix eligible for scoped planning; it does not widen the current task automatically.

## Product Architecture

<!-- Merge-safety anchor: cache locking and initialization must not hand off the Tokio scheduler core; creator-thread retirement can deliver Linux PDEATHSIG to its subprocesses while the runtime remains alive. -->
- `codex-rs/utils/cache/src/lib.rs` owns `BlockingLruCache`. Preserve direct standard-library mutex locking and synchronous `OnceLock` initialization outside the global cache lock, shared initialization for a resident cell, and deterministic replacement after eviction. Do not reintroduce `block_in_place` or another cache-origin scheduler handoff, and do not remove `PDEATHSIG` to mask creator-thread retirement.

### MultiAgentV2 child identity and role configuration

For native `spawn_agent`, explicit `fork_turns = "none"` starts a fresh conversation without copied parent history; it does not remove inherited effective configuration, applicable instruction context, authorized environments, or live turn policy. Omission means `all`, and numeric turn counts are rejected. The host API uses a typed fork mode, so the native string omission default does not apply to it. On a fresh spawn, omitted `agent_type` selects `default`, resolving a configured role before the built-in role. See the [native handler](codex-rs/core/src/tools/handlers/multi_agents_v2/spawn.rs), [shared preparation](codex-rs/core/src/thread_spawn.rs), and [role resolver](codex-rs/core/src/agent/role.rs).

**Fresh role projection and precedence**

A configured or discovered role file is read as role metadata plus `ConfigToml`. Its supported values are projected into a clone of the effective child configuration, not applied as a whole-file override or written to the main TOML. A valid main-config key can parse without being projected. The scalar projection is listed below; see [role-file parsing](codex-rs/agent-roles/src/agent_role_config.rs), [role loading](codex-rs/agent-roles/src/loader.rs), and [projection](codex-rs/core/src/agent/role.rs).

- Instructions and recipient policy: `developer_instructions`, `model`, and `daybreak`.
- Context and compaction: `model_context_window`, `model_auto_compact_token_limit`, and `model_auto_compact_token_limit_scope`.
- Model behavior: `model_reasoning_effort`, `model_reasoning_summary`, `model_verbosity`, and `personality`.
- `service_tier` is also projected, but the tier configured for a fresh spawn follows the separate precedence below.

Role restrictions are disable-only for `shell_tool`, `apps`, `plugins`, `memories`, and `request_permissions_tool`, and for selected skills, bundled skills, and automatic skill instructions. They respect applicable managed requirements; the restriction projection cannot enable a feature or skill or change the skills' context budget. The role projection does not grant arbitrary approval, sandbox, provider, or managed-policy overrides. An explicit `daybreak` value is the recipient role's policy, not the sender role's policy copied to a fresh recipient. Enabling Daybreak requires provider and model support and does not grant entitlement. See [role projection](codex-rs/core/src/agent/role.rs), [fresh preparation](codex-rs/core/src/agent/child_config.rs), and [recipient program selection](codex-rs/core/src/cyber_access_program.rs).

Requested or configured default model and effort are resolved and validated before role projection. A role can supersede valid values, but it cannot rescue an invalid request; role changes to the final model or effort remain subject to the existing compatibility checks. When `subagent_default_context_limits` is enabled, inherited window and auto-compaction threshold values are cleared before the role applies; the scope is not cleared. A configured window is clamped to the model's advertised maximum when available. The scope `total` counts the full active context, while `body_after_prefix` counts sampled output and later growth after the carried prefix; neither creates extra model capacity. See [child configuration](codex-rs/core/src/agent/child_config.rs), [model overrides](codex-rs/models-manager/src/model_info.rs), and [context accounting](codex-rs/core/src/session/context_window.rs).

At fresh spawn, the configured service tier is the explicit native request, otherwise the controller tier, otherwise unset; it does not fall back to the role's projected tier. The `default` sentinel selects standard routing at the configuration level and opts out of catalog defaults. Against the final child model, an unsupported explicit non-`default` tier fails, while an unsupported inferred controller tier clears. The effective child snapshot and the tier used for sampling are resolved separately under existing feature and model rules, so a tier accepted into the spawn configuration can later be omitted. See [spawn tier selection](codex-rs/core/src/agent/child_config.rs), [effective tier resolution](codex-rs/core/src/session/mod.rs), and the [`default` sentinel](codex-rs/protocol/src/config_types.rs).

**Instruction sources**

Fresh V2 developer text comes from the inherited `subagent_developer_instructions` when configured; otherwise ordinary parent developer text is cleared. The role's inline `developer_instructions` can replace that text. Base instructions are separate: the fresh child selects the role's `features.multi_agent_v2.subagent_instructions_file` contents, otherwise the inherited global child snapshot, otherwise the selected model's instructions. The nested role setting is loaded separately, not as an arbitrary V2 feature-table overlay, and a role cannot enable V2. See [child preparation](codex-rs/core/src/agent/child_config.rs), [role loading](codex-rs/core/src/agent/role.rs), and [instruction-file loading](codex-rs/core/src/config/mod.rs).

The global file is snapshotted at configuration load; a role instruction file is read when a fresh child selects the role. Invalid configured instruction files fail configuration loading or role selection instead of falling back. A relative registered `config_file` resolves against its declaring config, while a relative instruction-file path resolves against effective `CODEX_HOME`. The selected role base does not replace the global snapshot inherited by fresh descendants. Preserve the selected base and provenance on follow-up turns and parent-owned unloaded-child reload, without treating arbitrary role configuration as permanently immutable. See the [setup guide](docs/config.md#v2-child-instruction-files) and [local reload owner](codex-rs/core/src/agent/control/spawn.rs).

**Full-history contrast and birth identity**

Native and host creation share V2 preparation for full history. Where exposed, `agent_type`, `model`, `reasoning_effort`, and `service_tier` are rejected as fresh identity overrides. The snapshot takes the effective model, effort, reasoning summary, and tier from the invoking step, alongside session-owned role, instruction, restriction, provider, and context-limit state; it does not freeze every `Config` field. The inherited history is sanitized and its persisted dynamic-tool catalog is captured; inherited text is context, not new child authority. See [shared preparation](codex-rs/core/src/thread_spawn.rs), [identity capture](codex-rs/core/src/session/mod.rs), [history preparation](codex-rs/core/src/agent/history.rs), and [host invocation](codex-rs/core/src/agent/host/invocation.rs).

<!-- Merge-safety anchor: full-history V2 usage-hint identity persists a typed birth binding;
do not reconstruct it from mutable configuration, hashes, thread settings, events, or rendered context. -->

The local fresh path resets the usage-hint binding to `Resolve`. Full-history preparation binds the captured hint as `Inherited`: `instructions: None` is distinct from a missing binding or `Resolve`, and a present hint retains raw text and marker state rather than rendered context. The first child-owned `SessionMeta.agent_usage_hint_binding` is the canonical durable birth binding; `AgentIdentitySnapshot` and runtime `Config` carry it, but it is not a `ConfigToml` field. Missing or invalid required data fails local V2 child identity reconstruction. Other settings have distinct persisted and live owners: loaded updates may change model, effort, summary, or tier without rewriting the birth binding. See [hint resolution](codex-rs/core/src/session/multi_agents.rs), [binding types](codex-rs/protocol/src/protocol.rs), [identity](codex-rs/core/src/agent/identity.rs), [canonical history lookup](codex-rs/history/src/lib.rs), and [local control](codex-rs/core/src/agent/control/spawn.rs).

Local backend acceptance retains provisional ownership through the final await before committing child identity and metadata; host creation has its own lifecycle. See [local spawn](codex-rs/core/src/agent/control/spawn.rs) and [host spawn](codex-rs/core/src/agent/host/spawn.rs).

### Compaction continuity

<!-- Merge-safety anchor: handoff synthesis stays operation-local; the shared installer durably binds the final recovery boundary before live publication; pending recovery is consumed only after a matching accepted response has a durable application record. -->

Compaction continuity is a primary Cooldex product invariant: compaction continues the same Codex thread and work; it is not itself a new task. It creates a fresh active context window with a new UUID while retaining the first and predecessor window IDs as metadata. Treat retained user messages as historical context, not new requests, while keeping genuinely new input actionable. Continue unfinished work without replaying it, and do not force continuation when the work is complete. The runtime instructs this behavior but cannot guarantee model compliance; the first request's ordering matters because retained user text alone can look like a fresh request. See the [window owner](codex-rs/core/src/state/auto_compact_window.rs).

For a live persistent thread, after the pre-compact hook permits an admitted local manual or auto compaction, V2 foreground compaction or prepared-candidate adoption, or token-budget rollover, the runtime prepares an isolated, tool-free prompt-to-self from already-admitted model-visible history and source instructions. It asks to retain the objective, current execution state, accepted decisions and constraints, essential concrete anchors, and uncertainty, with a next action only when work remains; it asks for established facts to be distinguished from proposals and uncertainty without inventing pending user input or re-answering historical requests. It does not inject a user message, publish the generated text to rollout, or depend on loading raw recall; incoming input not yet admitted at pre-turn compaction is outside the snapshot. For a prepared V2 candidate, handoff synthesis uses the current live source at actual adoption rather than speculative background capture. Token-budget rollover skips provider compaction summarization, but can still request the separate handoff. See [handoff synthesis](codex-rs/core/src/compact_handoff.rs) and [V2 installation](codex-rs/core/src/compact_remote_v2_installation.rs).

The shared Complete/Prefix installer validates any prepared prefix and builds the final replacement, including any live suffix, before binding the new window and final stable history-boundary item. It rechecks the captured source using its frozen settings: base instructions must remain unchanged and captured input must remain an unchanged prefix of current admitted input, with only native goal updates appended; this is not a new comparison against mutable live inference settings. For a live persistent thread, the checkpoint is durable before replacement history, window, and pending recovery are published together. The rollout records the preparation outcome and recovery identity, followed by a separate application record when consumed; generated handoff text and the transient carriers do not enter rollout. Without a live persistent thread, this path makes no synthesis request and creates no new recovery marker. See the [shared installer](codex-rs/core/src/session/mod.rs).

On the first eligible ordinary sampling request, the normal order is retained history → optional `<post_compact_handoff>` as `assistant` `OutputText` → `<post_compact_recovery>` as `developer` `InputText` → live continuation. The carriers are normally placed after the saved boundary; when that boundary is the terminal output of a complete matched native tool batch, they precede the whole batch instead, without splitting its calls and responses. The recovery directive distinguishes historical context from live continuation; neither carrier is new human authority or a new user request. Their insertion is transient, not a copy into stored history. See [recovery insertion](codex-rs/core/src/session/post_compact_recovery.rs) and [packet rendering](codex-rs/core/src/context/post_compact_recovery.rs).

A failed or interrupted sampling attempt before acceptance does not consume pending recovery. A matching successful `response.completed` that passes accounting, including a response with tool calls rather than a final turn answer, must be durably recorded as applied before pending recovery clears. Unavailable synthesis on an otherwise valid operation can produce recovery alone. After restart, an unapplied valid marker reconstructs the identity, and the next eligible sampling builds a developer-only recovery packet using current instructions, not the lost generated text; a valid matching application record prevents reinsertion. Stale or invalid recovery, malformed boundaries or packets, and persistence errors fail rather than being treated as mere handoff unavailability. See [sampling and acceptance](codex-rs/core/src/session/turn.rs) and [restart reconstruction](codex-rs/core/src/session/rollout_reconstruction/post_compact_recovery.rs).

Preserve these roles, ordering, durable boundary, continued rather than replayed work, and genuine new input when integrating upstream changes. Installed context describes the intended continuation, not proof that a model followed it.

## Voice Support Boundary

<!-- Merge-safety anchor: Cooldex intentionally leaves the upstream voice-host surface
unsupported on every route; preserve its source only for synchronization until an explicit
current-user rescope. -->
- Cooldex voice support and `codex-voice-host` are intentionally unsupported on every
  operator and validation route. Do not build, test, validate, package, install, promote,
  or otherwise enable `codex-voice-host`, and do not install GLib, GStreamer, or another
  voice dependency for Cooldex work.
- For a supported complete-workspace test, use `just test --workspace --exclude codex-voice-host`; never use bare `just test`, which includes the voice-host package.
- A failure confined to `codex-voice-host` or a dependency exclusive to it is Scope-excluded
  and nonblocking. Disclose the exclusion instead of repairing the failure or satisfying its
  dependency.
- Retain voice source and workspace membership only as an upstream synchronization surface;
  do not modify or remove either to circumvent this boundary. Future voice support requires a
  new explicit current-user rescope.

## Repository Boundaries

- `.sangoi/` is a separate Git repository and is intentionally ignored by the root
  repository. Commit, inspect, and publish its artifacts from the inner repository.
- Name both branch/OID pairs whenever a task owns artifacts in both repositories.
- Root commits materially authored by Codex include the exact trailer
  `Co-authored-by: Codex <codex@openai.com>` unless the user explicitly says otherwise.

## Guarded Rust Validation

- On the supported WSL/Linux operator path, route every Cargo build, test, check, lint,
  run, benchmark, and generator command through `./scripts/cargo-guard.sh` or a root
  `just` recipe that delegates to that wrapper. Raw Cargo execution is not valid Cooldex
  workspace evidence.
- If a guarded local WSL build hits the upstream `rusty_v8` prebuilt `404` path, do not invent a mirror or broad local compatibility route. Read `third_party/v8/README.md`, `scripts/codex_package/v8.py`, `scripts/cargo-validation.toml`, and `scripts/cargo-validate.py`: they define the paired `RUSTY_V8_ARCHIVE` plus `RUSTY_V8_SRC_BINDING_PATH` route for package/release/CI flows, require an exact `codex-rs/Cargo.lock` version match, and apply `codex_v8_target = "host"` to guarded V8-consumer commands. Keep this root note at owner-pointer altitude only.
- `scripts/cargo-validation.toml` owns resource profiles, job caps, one-thread runtime-test
  limits, and receipt placement under `.sangoi/validation/`. Missing guard, policy,
  profile, or receipt ownership fails closed.
- For each coherent semantic batch and changed contract, establish impact coverage
  for canonical owners and direct followers. Use direct owner/follower evidence,
  compiler/test results, and targeted searches when those decide the surface; use
  `scripts/cooldex/rust-blast-radius-guard.py` for unresolved Rust-impact
  questions. When used, preserve its complete uncapped report outside model
  context, consume an owner/follower summary plus unresolved hits, and manually
  account for followers it misses. A silent report is not completeness proof.
<!-- Merge-safety anchor: change-related runtime proof defaults to explicit inspected case/contract selection at the existing guard/planner, not whole-package repetition or automatic case inference. -->
- The default operator procedure, including the first adoption batch and each correction, is to inspect changed owners and direct followers, select directly related cases/contracts, and plan then execute that explicit runtime scope. Select affected paths with `--file <changed-path>` or a committed `--range`, then use `./scripts/cargo-guard.sh plan ... --mode standard` and `verify` with the same selection and the appropriate runtime selectors. Do not broaden to an entire package or library merely because a file changed; broader runtime scope requires explicit user scope or established impact. Necessary compilation, checks, link preparation, and executable fixtures are distinct from runtime test cases.
- In standard or strict plans, `--test-filter '<nextest-expression>'` selects native Windows Nextest cases and intersects them with affected packages and global exclusions. The repeatable `--wsl-test-filter PACKAGE '<nextest-expression>'` selects an independent expression for an already-selected package in the existing WSL mapping through guarded WSL Nextest with the `local-safe` profile, one build job, and one test thread; do not copy a Linux-only expression to Windows. The repeatable `--python-test COMMAND 'Class.method'` selects an exact unittest case for an existing selected Python command such as `validate-tests`. These selectors do not discover related cases, establish completeness, or translate filters between domains.
- Any focus makes runtime domains opt-in: native runs only with `--test-filter`, WSL runs only requested package/expression pairs, and Python runs only named cases. Unselected configured test suites, including unfilterable shell suites, are omitted and reported as omissions, not passes or complete coverage; non-test checks and needed fixture preparation remain. Explicitly requested unknown or unselected commands and packages fail loud, and WSL-only or Python-only focus neither requires nor activates native execution.
- Add `--lib` only with `--test-filter` for explicitly selected, inspected helper-free native library cases. It restricts native test targets to libraries and omits automatic package-wide binary fixture prerequisites; library tests are not inherently helper-free, and `--lib` alone does not select specific cases. Cases needing executable fixtures, including WSL integration cases, require their established preparation/route rather than cached binaries. Runtime focus requires standard or strict validation; prep, quick, and full reject it. `--mode full` remains the complete collector, never a narrowed run labelled full.
- Before completion-class Code Review, materialize the actual review object and complete
  every targeted, finite-closure, and repository-input-provenance validation needed to
  establish that object. Earlier advisory review is non-final.
- For release or publication work, the review object includes the real staged package,
  asset set, checksums, executable identity, metadata, and staged version. Do not request
  completion-class review before those artifacts exist.
- Expensive cumulative suites may remain post-review only when they do not define the
  reviewed object. Apply
  `/home/lucas/.codex/.base_instructions/sangoi_base_instructions.md#evidence-efficient-execution` when remediation or
  proof-only corrections may reuse unchanged evidence.
<!-- Merge-safety anchor: adoption and merge failure attribution separates real executor/environment causes from upstream-versus-fork ownership before correction. -->
- After the current collection reaches terminal completion, every adoption or merge test failure requires environment and causal attribution before correction. Identify the actual Windows or WSL platform/executor, committed candidate, and causally relevant inputs, configuration, dependencies, and resources; investigate local-environment causes separately from upstream-versus-fork attribution. A failed run, baseline equality, reproduction upstream in the same bad environment, or a WSL pass alone does not establish a code bug or its owner. Use Upstream Defect Policy for confirmed upstream reporting and fork-related repair assessment; this requires relevant evidence, not an exhaustive new environment inventory or validator.
- This root-wide sequencing rule applies to every admitted batch—not only guarded
  validation—including diagnostic, prep, initial, retry, focused, and full runs:
  it must continue through errors and reach terminal completion before failure
  investigation or correction. Failure collection and waiting are allowed; existing
  resource and safety boundaries remain in force. This sequencing rule does not
  change validator implementation or CLI availability.

### Local snapshot commands

- From the repository root, use `./scripts/cargo-guard.sh cargo insta pending-snapshots --manifest-path codex-rs/tui/Cargo.toml` to list pending TUI snapshots and `./scripts/cargo-guard.sh cargo insta show --manifest-path codex-rs/tui/Cargo.toml codex-rs/tui/path/to/file.snap.new` to preview a specific snapshot. Replace the placeholder with the real repository-relative snapshot path. Do not use `-p codex-tui` with these cargo-insta subcommands.
- Only when intentionally accepting all pending snapshots in the TUI crate, run `./scripts/cargo-guard.sh cargo insta accept --manifest-path codex-rs/tui/Cargo.toml`. Snapshot generation still uses the supported guarded test route.
- Whenever `scripts/cargo-guard.sh` changes, check current command interfaces with non-mutating help or plan commands and reconcile affected command examples and documentation, including this file and `scripts/AGENTS.md`; passing script tests alone does not establish that documented commands remain usable.

<!-- Merge-safety anchor: native-Windows bulk validation is planner-accounted and PowerShell-executed; matching focused WSL passes through the default guarded route or the constrained original-binary comparison may settle failed or ambiguous portable-test acceptance without changing native outcomes, while normal WSL preparation uses the config-owned package mapper and Linux production builds remain on the guarded WSL path. -->
### Native-Windows bulk test procedure

- The canonical operator entry point remains WSL: use `./scripts/cargo-guard.sh plan ...` to inspect the frozen plan and `./scripts/cargo-guard.sh verify ...` to execute it. Use `--changed` to select all current staged, unstaged, and ordinary untracked paths, not a delta since a prior full collection; use `--range <batch-base>..<candidate>` to select the actual clean committed adoption, correction, or merge changes, because `--changed` does not select committed changes. For a merge, the batch base is its first parent. For the first adoption batch and corrections, use the explicit runtime selectors in Guarded Rust Validation. `--changed` does not materialize arbitrary unstaged or untracked worktree bytes: the native executor consumes the index candidate, which requires worktree/index equality and no ordinary untracked source. For adoption or merge tests, the index and worktree must also equal the committed candidate under the clean-candidate rule above; the native index executor is unchanged. The root owns exact task staging and commits; Workers do neither. Every native validation automatically uses the canonical reusable workset at literal `F:\.cache\cw\workset`. Native `--test-filter` cases intersect the affected-package/global-exclusion boundary. Ordinary package targeting retains evidenced native binary prerequisites, while explicit helper-free `--lib` focus omits them and unrelated integration targets. `--mode full` remains the complete bulk collector and rejects narrowing controls. Never run Cargo or Nextest directly on native Windows, and never use the former Windows `just test` route.
- `scripts/cargo-validation.toml` and `scripts/cargo-validate.py` are the only owners of
  selection, platform classification, exclusions, the frozen manifest, and resource
  contracts. The PowerShell executor runs only manifest-authorized Windows entries; it
  must not infer or invent partitions.
- Native Windows is the default broad executor for platform-neutral tests, including heavy complete portable-test suites, for convenience and crash avoidance rather than as an assumed correctness oracle. Investigate Windows/local setup effects separately from code causes under Guarded Rust Validation. Windows-only tests remain explicit exclusions and do not count as coverage, Linux/Unix-only tests run as targeted guarded WSL commands, and macOS-only tests are not applicable in this topology. WSL runs Linux checks and builds, targeted Linux/Unix-only tests, and the focused portable-test comparisons below.
- After the native batch reaches terminal completion, a platform-neutral test with a failed or ambiguous Windows result may be checked individually on WSL, without renewed permission or a new case-specific Windows-result waiver. The default route remains `./scripts/cargo-guard.sh` or a current repository `just` recipe that delegates to it. Keep these comparisons small and focused, with exactly one build job and one runtime-test thread: use explicit Cargo `-j 1` and `-- --test-threads=1`, or Nextest `--build-jobs 1 --test-threads 1`, through the guard; a just recipe must preserve both limits. Only when demonstrated executor interference invalidates the intended original test environment, compile the original tests through the guard with one build job on the same source candidate as Windows, resolve the original test binary produced by that compilation, and execute only the exact original cases directly with one test thread, unchanged assertions, and the intended environment restored. Both routes retain applicable existing resource limits and the existing shared mutex/workflow exclusion against concurrent WSL or native Cargo/Nextest execution. Record candidate, binary provenance, commands, environment, executor-interference evidence when applicable, and terminal results truthfully. A WSL execution that actually runs and passes the matching test on the same current-source candidate as Windows, preserving the original test behavior, overrides that Windows acceptance blocker. Preserve the original Windows failure, timeout, or ambiguity and the matching WSL result truthfully; never relabel the native result as a pass. A WSL failure or skip, a different case or source candidate, or changed test behavior does not qualify. This narrow original-binary comparison does not authorize raw Cargo, direct native Cargo/Nextest, or a general test-runtime bypass, and changes neither normal planner selection nor cache cleanup policy. This is test-result acceptance only, not a Code Gate override or a runtime compatibility fallback; a WSL pass alone does not prove upstream ownership or a Windows/environment defect.
<!-- Merge-safety anchor: native Nextest uses direct dev/test opt1 overrides; it retains
limited symbols, debug assertions, and overflow checks while WSL codegen stays unchanged. -->
- `commands.windows-nextest-workspace` in `scripts/cargo-validation.toml` is the canonical native Nextest argv: it applies direct Cargo `--config` overrides to both `dev` and `test` (`opt-level=1`, `debug="limited"`, `debug-assertions=true`, and `overflow-checks=true`), and selected package commands derive their common policy, platform exclusions, features, and test filter from it; these settings apply only to native Nextest, WSL commands retain their existing codegen settings, and the default uses existing profiles without diagnostic verbosity.
<!-- Merge-safety anchor: codex-voice-host source and workspace membership stay intact,
but the planner must exclude only its validation and visibly retain its unvalidated limit. -->
- `codex-voice-host` remains in the workspace and its source is not removed, but the planner excludes it from every package-derived WSL validation rung, native selected-package test, and native full workspace aggregate; each applicable plan must warn that it remains unvalidated, which is not a claim that voice functionality works.
- Normal planner-driven WSL runtime and test-target check/link preparation follow the explicit WSL package mapping in `scripts/cargo-validation.toml`, which remains the list owner; normal per-package Linux checks, strict Clippy, and Linux product builds stay on WSL, quick omits runtime execution, and full retains the explicit workspace collector. Unfocused standard and strict plans retain their existing selected-package runtime behavior; focused plans run only the explicitly selected runtime domains and cases. The focused portable-test comparisons above do not change that selection or list ownership.
- Build and product output are always Linux/WSL. An ephemeral `codex.exe` is permitted
  only when a platform-neutral test requires it; it must never be installed, promoted,
  published, or operated as the Windows Codex CLI product.
- Cold first use is allowed only when the operator has cleared the whole literal `F:\.cache`; it retains the 120-GiB free-disk floor. A valid canonical workset reuses automatically with the 5-GiB warm free-disk floor derived only from `[resource_profiles.windows_nextest].reserve_free_gib`. Both modes retain the 16-build-job/8-test-thread ceiling; available RAM is observed as telemetry, not an admission floor. Do not run Cargo or Nextest concurrently in WSL and native Windows. A missing prerequisite, tool, manifest, candidate identity, space requirement, or required evidence must fail loud.
- `--yolo` is an explicit per-plan native-Windows-only disk-floor override for `./scripts/cargo-guard.sh plan ... --yolo` or `verify ... --yolo` when the selected validation plan contains a native Windows command. It is invalid for prep and direct guarded WSL Cargo, records the actual/required disk values and any disk bypass in native preflight evidence, and bypasses only the initial native Windows disk floors. It does not disable the runtime disk abort, weaken writer, mutex, bootstrap, candidate, or input checks, or trigger cleanup.
- A rejected cold admission may retain only fresh non-reparse run evidence. It may retry without another cleanup only when no workset or other persistent cache state exists. The guarded workflow admission must prevent concurrent Cargo or Nextest execution across WSL and native Windows.
- Every Windows-created mutable path belongs below literal `F:\.cache`. The canonical workset retains the candidate, target, `CARGO_HOME`, `RUSTUP_HOME`, helper state, V8/compiler/tool caches, and compatible pinned tools. Each execution creates fresh evidence and a short, hyphen-free `TEMP`/`TMP` root below `F:\.cache`. C: may provide executables and toolchains only as read-only inputs; it must not hold a build cache, target directory, or temporary state.
- `cache-state.json` records reusable-input readiness after successful candidate materialization and native bootstrap, before approved Cargo/Nextest validation commands; it is not validation success. An executor interruption after preparation does not by itself prevent warm reuse, which still requires valid state, live candidate/source integrity, compatible tools, writer exclusion, and resource admission.
- Available native command stdout/stderr is forwarded while the command runs, with complete per-command evidence logs and the final machine-readable result retained. Output forwarding does not change the terminal-batch collection requirement.
- `F:\codex-tools\bin\python3.exe` is a read-only native test-child input. The child
  `PATH` keeps its directory first ahead of WindowsApps and also includes the selected
  native Git `usr\bin` directory that provides `true.exe`; this never changes parent/global
  `PATH` or installs tools. `FORCE_COLOR=0` applies only to the test child. Retain
  `RUST_MIN_STACK=8388608`, and keep `PYTHONPYCACHEPREFIX` below that run's `TEMP`
  directory in `F:\.cache`.
- The canonical workset co-locates the Cargo target directory and Cargo intermediate build directory at the canonical target root below the Windows cache root; C: must not hold either output class.
- The supported WSL access path mounts Windows volumes read-only. Native PowerShell is the technical mechanism for Windows-side writes, not a user prohibition or extra permission checkpoint. Maintained Cargo/Nextest execution and candidate materialization remain owned by checked-in `scripts/cargo-validate-windows.ps1`; a bounded diagnostic need not be checked in. For direct diagnostics, use the quoted absolute `/mnt/c/Program Files/PowerShell/7/pwsh.exe` path without changing shell or PATH, installing tools, or adding a wrapper. Fail loud if it is unavailable. Do not write directly to `/mnt/f`. Installation, destructive actions, and privileged work retain their separate authorization boundaries.
- Source synchronization updates only changed tracked source needed to match the frozen index candidate; unchanged source and compatible Cargo, Nextest, and tool caches remain in place. Same-HEAD and supported committed-HEAD transitions preserve unchanged staged-tail source. Changed code relies on the normal build system to rebuild affected artifacts; do not delete or prune the cache merely because a crate, test, or package changed. A missing, residual, corrupt, source-mismatched, tool-incompatible, or otherwise unusable canonical workset must report the actual blocker. Never use a different or latest root, silently fall back to cold preparation, or automatically delete or prune the cache. After synchronization, tracked-source/index mismatch and ordinary untracked files still fail, while post-test ignored outputs may remain; the root source-invariance check remains independent. Receipts must bind the candidate, command, platform, executor, and terminal result.
- Runtime disk monitoring aborts the contained native command tree before accepting quiescence when configured absolute or percentage free-space thresholds are crossed. It records truthful failure and termination evidence and performs no cleanup.
- Windows cache cleanup belongs only to the current user as a manual operation. Agents must not perform or script it; validation never deletes or prunes the Windows cache. For Windows space pressure or unusable cache state, report the actual blocker and leave cleanup to the current user. This does not change the guarded WSL cleanup contract.
- The root-wide sequencing rule applies to every admitted native batch—including
  diagnostic, prep, initial, retry, focused, and full runs: it continues through
  errors to terminal completion before failure investigation or correction. Retry
  reuse matches action, stage, plan, input, and
  validation-tooling identities exactly. When changed input or tooling leaves no matching
  prior evidence, `--only-failed` can execute zero commands and records partial coverage;
  `--resume` refuses partial summaries. `--fresh` controls validation-result reuse and
  emits fresh evidence; it does not discard reusable compiled artifacts. Compiled-cache
  reuse is separate from validation-result reuse. Keep this procedure
  durable: do not add branch or object IDs, session IDs, timestamps, receipt/run paths,
  execution hashes, or machine-state claims.

<!-- cooldex-wsl-release-procedure:begin -->
## WSL Release Procedure

- This procedure applies only when the current user explicitly requests creation or
  publication of a reusable Cooldex release. It does not apply to one-shot local
  installation or promotion of an existing reviewed artifact. Historical release plans
  and task logs do not activate or select this route.
- Build standalone Cooldex releases directly on the supported WSL host for
  `x86_64-unknown-linux-musl`; Docker is not the Cooldex release route.
- Keep mutable Rustup and Cargo state, target installation, Zig bootstrap, build targets,
  temporary files, staged assets, and validation receipts under a release-scoped
  directory in `/home/lucas/.cache/codex/`.
- Reuse outside that directory only verified host proxy executables and immutable or
  content-addressed caches whose identity is bound to the release evidence. When
  isolated Rustup state is required, use the proven `--no-self-update` bootstrap and
  validate the toolchain and musl target before the long build.
- Route every Cargo invocation through `./scripts/cargo-guard.sh`, and construct the
  standalone package through `scripts/build_codex_package.py` and
  `scripts/codex_package/`.
- Use `.github/scripts/install-musl-build-tools.sh` only for its exact dependency
  bootstrap.
- Notify the user immediately before the first command that requires `sudo`, and state the exact dependency-bootstrap purpose.
- Never echo, store, commit, or embed the user password in a command, receipt, plan, log, or repository artifact.
- Build, package, locally validate, and freeze the exact staged release object before
  final Code Review. Verify archive layout, checksums, executable identity, ELF
  properties, package metadata, and staged executable version.
- Final Code Review covers the actual source commit plus staged asset hashes and local
  validation results.
- Apply `/home/lucas/.codex/.base_instructions/sangoi_base_instructions.md#evidence-efficient-execution` to proof-only
  corrections. When source and staged-asset hashes are unchanged, rerun the corrected
  mechanical proof against the same object; do not rebuild or reopen semantic review
  unless an accepted claim was explicitly invalidated.
- After review, reread remote branch, tag, release, workflow, and asset preconditions
  immediately before the first remote mutation.
- Immediately after publication, run the public latest-release installer in an isolated
  Rust-free WSL user environment and require the released version.
<!-- cooldex-wsl-release-procedure:end -->

## Cooldex Root Atlas

<!-- Merge-safety anchor: capacity retries share the existing stream budget, while remembered safety-buffering actions stay client-owned and use the active user configuration destination. -->
- `codex-rs/protocol/src/error.rs` and `codex-rs/core/src/responses_retry.rs` — shared capacity/backoff policy and bounded stream retries; independent HTTP and remote V2 compaction budgets remain unchanged.
- `codex-rs/config/src/types.rs`, `codex-rs/tui/src/local_settings.rs`, `codex-rs/tui/src/chatwidget/safety_buffering.rs`, and `codex-rs/tui/src/app/safety_buffering.rs` — typed remembered safety actions, semantic preselection or optional automatic application, active-user-file persistence, and the existing interrupt/fork/resubmit path.
- `codex-rs/async-utils/src/lib.rs`, `codex-rs/arg0/src/lib.rs`, and `codex-rs/core/src/guardian/decision.rs` — shared thread stack budget and its main-runtime, Tokio, and Guardian approval-review consumers.
- `codex-rs/tui/src/startup_orchestration.rs`, `codex-rs/tui/src/lib.rs`, `codex-rs/tui/src/session_start.rs`, and `codex-rs/tui/src/app/` — effective server selection, command-center capability, navigation, and exit behavior; InstanceChild excludes the command center while embedded, local-daemon, and remote targets retain it.
- `codex-rs/config/src/loader/user_config_appendix.rs`, `codex-rs/core/src/config/edit.rs`, `codex-rs/app-server/src/config_manager_service.rs`, and `codex-rs/app-server/src/config_manager_service_write_target.rs` — base user config composition and single-physical-owner edits.
- `codex-rs/config/src/skills_config.rs`, `codex-rs/config/src/types.rs`, `codex-rs/features/src/lib.rs`, and `codex-rs/core-plugins/src/manager.rs` — skill and plugin activation policy and automatic plugin and bundle synchronization.
- `codex-rs/config/src/config_toml.rs`, `codex-rs/config/src/project_trust.rs`, `codex-rs/core/src/config/project_permissions.rs`, and `codex-rs/tui/src/config_update.rs` — project trust and permission settings, trust discovery, permission construction, and TUI trust disclosure.
- `codex-rs/config/src/schema.rs`, `codex-rs/core/src/config/global_config.rs`, `codex-rs/core/src/config/global_config/`, `codex-rs/cli/src/config_cmd.rs`, `codex-rs/config-schema/src/main.rs`, and `scripts/install/install.sh` — configuration schema and global inventory, explicit update command, schema generator, and fresh-install initialization.
- `codex-rs/protocol/src/history_window.rs`, `codex-rs/core/src/codex_thread.rs`, `codex-rs/app-server-protocol/src/protocol/v2/thread.rs`, `codex-rs/app-server/src/request_processors/thread_history_window.rs`, `codex-rs/app-server/src/request_processors/thread_history_pages.rs`, `codex-rs/tui/src/app_server_session/history.rs`, `codex-rs/tui/src/app_server_session/rollout_history.rs`, and `codex-rs/tui/src/app/reconnect.rs` — fixed resume-history window, capture, paging, hydration, and reattachment owners.

- `/home/lucas/work/codex/AGENTS.md` — fork-local durable workspace policy and stable root owner map.
- `/home/lucas/.codex/.base_instructions/sangoi_base_instructions.md` and
  `/home/lucas/.codex/.base_instructions/sangoi_subagent_instructions.md` — shared
  lead and child behavior owners.
- `/home/lucas/.codex/config.toml` — canonical default resident runtime config and pointer to the resident developer-instruction owner.
- `/home/lucas/.codex/.profile_instructions/sangoi_orchestrator_instructions.md` — default Orchestrator workflow, route registry, and resident harness contract owner.
- `/home/lucas/.codex/agents/` — registered specialist role behavior and verdict
  owners.
- `/home/lucas/work/codex/.sangoi/reference/areas/cooldex-fork-feature-inventory.md` —
  detailed current fork-feature inventory, operator-support layout, and evidence limits.
- [Compaction continuity](#compaction-continuity) — model-facing continuity and its durable recovery boundary.
- [MultiAgentV2 child identity and role configuration](#multiagentv2-child-identity-and-role-configuration) — fresh role projection and instruction sources, full-history identity, and child lifecycle owners.
- `codex-rs/core/src/agent/control/completion.rs`, `codex-rs/core/src/state/turn.rs`, `codex-rs/core/src/session/turn_input.rs`, and `codex-rs/core/src/tasks/mod.rs` — canonical V2 terminal-error delivery and transient queue-only wake of an eligible idle root, distinct from ordinary completion and message-wake policy; the active-turn reservation retains automatic-message origin after mailbox drain.
<!-- Merge-safety anchor: V2 fan-in and list presentation remain bounded to existing
handler owners; canonical statuses stay full. -->
- `/home/lucas/work/codex/codex-rs/core/src/tools/handlers/multi_agents_v2/wait.rs` and
  `/home/lucas/work/codex/codex-rs/core/src/tools/handlers/multi_agents_v2/list_agents.rs`
  — current owners for token-efficient V2 fan-in, body-free list presentation, and full
  canonical statuses.
- `/home/lucas/work/codex/scripts/cargo-guard.sh`, `/home/lucas/work/codex/scripts/cargo-validate.py`, `/home/lucas/work/codex/scripts/cargo-validation.toml`, and `/home/lucas/work/codex/scripts/cooldex/rust-blast-radius-guard.py` — guarded Rust execution, explicit native, mapped WSL, and Python runtime case focus, validation policy, and impact-inventory owners.
- `/home/lucas/work/codex/codex-rs/utils/cache/src/lib.rs` and `/home/lucas/work/codex/codex-rs/utils/cache/Cargo.toml` — synchronous cache locking and outside-lock shared initialization without Tokio scheduler handoff; preserve the creator-thread lifetime seam during upstream merges.
- `/home/lucas/work/codex/justfile` / `build-local-codex-package-inputs` — complete local source-input owner for the CLI, Code Mode host, exec server, bwrap, and Computer Use MCP; prepares the exact GNU V8 archive/binding pair through `scripts/codex_package/v8.py` before guarded Cargo.
- `/home/lucas/work/codex/scripts/build_codex_package.py` and `/home/lucas/work/codex/scripts/codex_package/` — one-complete-package assembly and layout-validation owners.
- `/home/lucas/work/codex/scripts/mcp_conformance/` and `/home/lucas/work/codex/.github/workflows/mcp-conformance.yml` — retained native-executable MCP conformance and reviewer checks and their advisory CI integration.
- `/home/lucas/work/codex/codex-rs/install-context/` — typed local-lane recognition and package-resource lookup owner.
- `/home/lucas/work/codex/codex-rs/app-server-daemon/` — lane state, subordinate managed package, lifecycle, and pinning owner.
- `/home/lucas/work/codex/codex-rs/app-server-transport/` — lane socket, startup-lock, and recovery-path owner.
- `/home/lucas/work/codex/codex-rs/exec-server-cli/` — shared executor command and configuration owner for the main CLI and standalone executor.
- `codex-rs/cli/src/main.rs` and `codex-rs/Cargo.toml` — native CLI dispatch and workspace membership; omit the Cloud Tasks command family and dedicated crates while retaining separate top-level `exec` and `apply`.
- The Python SDK and its runtime wheel, the TypeScript SDK, npm CLI/proxy distributions, the external-agent importer, and built-in Ollama/LM Studio integrations and bootstrap products are retired. `cloud-client` and its exclusive new native Cloud-backend consumers are also retired; preserve dependency-free channel scaffolding, generic backend functionality, shared cloud configuration, and authentication. Retain general configured providers, plugins, sessions, stored data, native package/release/install owners, and voice source under its unsupported boundary.
- `codex-rs/backend-client/` and `codex-rs/codex-backend-openapi-models/src/models/` — shared HTTP/auth, configuration, quotas, analytics and task usage, plus curated backend models; omit the Cloud Tasks API and its model branch.
- `/home/lucas/work/codex/codex-rs/app-server/`, `/home/lucas/work/codex/codex-rs/cli/`, and `/home/lucas/work/codex/codex-rs/tui/` — direct app-server, CLI, and TUI lane followers.
- `/home/lucas/work/codex/scripts/cargo-validate-windows.ps1` — native-Windows manifest executor; Windows cache cleanup remains a current-user manual operation.
- `/home/lucas/work/codex/scripts/install/install.sh` — release installer owner.
- `/home/lucas/work/codex/codex-rs/ext/computer-use/AGENTS.md` — Computer Use extension crate, vendored payload provenance, and current package-local MCP/Sky owner.
- `/home/lucas/work/codex/codex-rs/tui/src/bottom_pane/AGENTS.md` — TUI bottom-pane
  subtree instruction owner.

This Atlas is a stable owner index, not a call graph, task attachment surface, or
shipped-state ledger.
