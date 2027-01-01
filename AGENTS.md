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
- The supported operator path is WSL with ChatGPT Pro authentication through ordinary `codex` or `cdx` TUI sessions.
- The two supported independent local package lanes are `codex` and `cdx`, selected by the stable paths `/home/lucas/.cargo/bin/codex` and `/home/lucas/.local/bin/cdx`, respectively. Each lane owns its selected complete package, source-built helpers and sidecars, daemon namespace, and pinned subordinate managed daemon package; user authentication, sessions, general configuration, SQLite, and history remain shared under one `CODEX_HOME`.
- Both `codex` and `cdx` resolve through their package selectors, not interactive Bash aliases. `cdx-pro` is retired and must not be recreated as an alias, wrapper, or compatibility path.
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

Compare behavior, not commit counts. Pin local `dev` (F) and the requested upstream tree (U). For a local `main` comparison use `refs/heads/main`. For sync use the observed `refs/remotes/upstream/main`. Check ref freshness separately. The read-only tool never fetches, moves refs or updates decisions. The examined cursor, fork implementation baseline and product version are distinct.

```bash
# From the product root. For sync, use refs/remotes/upstream/main for tip.
fork=$(git rev-parse --verify 'refs/heads/dev^{commit}')
tip=$(git rev-parse --verify 'refs/heads/main^{commit}')
triage=(python3 tools/upstream-triage.py --fork "$fork" --upstream "$tip" --catalog)
"${triage[@]}"                     # counts, touched families and unresolved questions
"${triage[@]}" --families          # full review queue; append all for every recorded decision
"${triage[@]}" --changes           # union of changes on either side; append unmatched for unassigned paths
# For a small window: "${triage[@]}" --diff upstream    # or --diff fork
# For a larger one:   "${triage[@]}" --diff upstream --area "$area"    # or --file "$path"
# Only for full accounting: "${triage[@]}" --paths
```

- The [decision catalog](.sangoi/reference/areas/upstream-families.toml) supplies the previous upstream (P) and fork (Q). Require P → U and Q → F ancestry. Without a catalog, replace `--catalog` with `--since "$previous_upstream" "$previous_fork"` for independent windows without family routing, or omit both for a full comparison. If history diverges, investigate and reconcile a new baseline; do not silently reset the pair.
- `--paths` includes F → U differences, net B → U changes and, with a checkpoint, both P → U and Q → F. B defaults to the unique merge base; use `--base` only for a deliberate upstream reference. A/D/M mean added/deleted/changed in that direction. `-` means unchanged; `same` and `absent` mean identical or missing in both current trees. Count both move endpoints. A reversal or agreement can be new work. TSV escapes backslashes, tabs, CR and LF; metadata goes to stderr.
- Start with the changed paths, including unmatched ones, and affected decisions. A path can touch several families, including excluded and incorporated ones. A match is not semantic coverage; a miss is not a clearance. Trace moves, new consumers and shared dependencies through tests even outside the watches. Reuse unaffected evidence. An empty window does not imply parity or close older work.
- Check what changed before interpreting watch hits. The summary lists unmatched paths when there are at most 12. For larger sets use `--changes unmatched`. With a checkpoint, `--diff upstream` (P → U) and `--diff fork` (Q → F) show both `source` and `related` changes with zero context. Moves appear as separate deletions and additions. An unchanged side produces an empty diff.
- For large windows, limit `--diff` to one literal repository-relative `--file` or an exact `--area` from `--changes`. An area is not a recursive directory filter: a nested crate has its own area. An explicit filter with no changed path on that side fails.
- For context, `--patch upstream` (P → U, otherwise B → U) and `--patch fork` (Q → F) select likely Rust production files in crates with a current fork manifest plus paired renames, optionally by exact `--area`. Neither incremental view establishes the current gap. Compare a file in the current trees with `git --literal-pathspecs diff --no-renames "$fork" "$tip" -- "$path"`. For a historical fork older than Q, set `--fork` to that commit and use `--paths` without the catalog or supply a valid historical `--since` pair.
- Maintain the catalog manually in the separate `.sangoi` repository. Use one stable ID per decision, a short `decision`, a dated `evidence` pointer and narrow `watch` entries for owners and dependencies (exact product-root files or subtrees ending in `/`, present on at least one checkpoint tree). Use `pending` for open candidates, `partial` for a remaining gap, `deferred` for conditional work, `covered` for existing behavior, `incorporated` with the destination commit for adopted work, and `excluded` for intentional boundaries. These are assessment outcomes, not authorization.
- Before updating the checkpoint OIDs and `assessment`, account for changed paths and refresh affected decisions, evidence and moved watches. Give unresolved hits or new unmatched questions a `revisit` note and a current watch so they stay in `--families` even with no new changes. Retain unchanged entries. Rerun against the assessed pair to verify the remaining queue and `--families all`. Record the evidence and commit the catalog with the assessment; moving local `main` is a separate decision.
- Apply [RSI](/home/lucas/.codex/.base_instructions/sangoi_base_instructions.md#proactive-maintenance-boundaries) to this sync procedure and `tools/upstream-triage.py`. Implement and validate concrete improvements in the same round. Keep triage read-only. Normal review applies.
- Split independent components or contracts across parallel read-only `Recon Agent` assignments on the same OIDs. Require registered Recon for semantic integration and uncertain ownership. Related hunks can share one assignment. Have each compare upstream changes with the actual fork, identify changed contracts and direct followers, and report reviewed, blocked and unreviewed surfaces. Reconcile findings across components by current owner and behavioral family. Reopen judgments affected by changed dependencies even outside the inventory. Reconcile older pending families with later adoption and the actual fork; carry unresolved work even without net changes.
- Account for every endpoint and family separately from semantic coverage (reviewed, blocked, unreviewed). Record immutable (base, tip], the assessed (tip, fork), any `--since` pair, families, coverage, gaps, dispositions (evaluated, incorporated, discarded, pending), destination fork commits and actual validation in the task log and `.sangoi/CHANGELOG.md`. Evaluated means examined to the stated depth, not approved, adopted or shipped. Consult and record individual commits only for intent, dependencies, supersession or disposition; hunks can differ.
- Before advancing local `main`, finish endpoint accounting and link unresolved families and coverage gaps: the next diff omits unchanged older work. Verify authorization, ancestry, exact target and expected old ref. Preserve tracking of `upstream/main` and read back the result. No checkout, merge, version change or push follows from assessment or cursor movement.
- Present demonstrable value on retained paths, fork gaps, dependencies, retirements, risk and validation cost. Generated `config.toml` values are clues, not usage evidence. Check defaults, effective settings and actual consumers. Only the user selects behavioral families for adoption, not filenames or commits. Equivalent behavior needs no patch.
- Reconcile selected behavior at surviving canonical fork owners and map current producers and consumers, new upstream consumers, callers, and causally related automatically applied followers. Carry affected direct and integration tests, fixtures, schemas, generated outputs, documentation, and validation mapping in the same coherent closure; inspect expectations against the intended contract. Absence of textual conflicts is not evidence that the integrated behavior survives.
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

### Branch-scoped local complete-package promotion

Before any local source promotion, read the [complete lane procedure](docs/cooldex-operations.md#branch-scoped-local-complete-package-promotion). Require one clean branch and commit and one explicit destination. Never mix lanes, overwrite in place, stop processes automatically, or retire a generation without proving identity, non-use and successful selection. Stop on ambiguity and report the actual state.

## Computer Use Operator Contract

Before changing Computer Use, read the [runtime, viewer and capture contract](docs/cooldex-runtime.md#computer-use-operator-contract) and [extension guide](codex-rs/ext/computer-use/AGENTS.md). Preserve the private high-range display, session-local viewer and complete runtime pair; no mixed sources. Embedded viewer assets select the extension for validation.

## Upstream Defect Policy

<!-- Merge-safety anchor: confirmed upstream reports require environment-aware independent reproduction; fork-related repair stays at current upstream owners and material decisions remain user-owned. -->
- Before choosing a correction for a Cooldex problem, compare the affected code and related fixes with a verified current upstream revision. Record the revision and whether an upstream solution applies. Distinguish an actual fix from a missing fork-specific path or unavailable evidence. This check does not authorize incorporation.
- Do not fix an upstream bug or suspected upstream bug in this fork unless direct causal evidence shows that it affects the local harness, an approved island or its minimal seam, agent runtime performance, or token/context consumption.
- Classify any failure as a confirmed isolated upstream bug only after reproducing it independently of fork-owned behavior on the exact selected upstream baseline, establishing that expected behavior is violated, and ruling out relevant local setup effects. Reproduction in the same faulty environment is not sufficient. If upstream does not reproduce it, reassess the attribution before further action; an uncertain defect remains uncertain and is not reported as confirmed.
- For a confirmed isolated upstream bug that remains unfixed upstream, search the upstream issue tracker. React to an adequate existing report, or file a new issue using the current repository template, a redacted minimal reproduction, the exact upstream commit or version, environment evidence, and the demonstrated impact on the current task. Explicitly disclose that an agent is executing a task in a fork. The current user gives standing authorization to use authenticated `gh` for this bounded reporting disposition without new per-case permission; it does not authorize speculative reports or other remote actions. Apply `/home/lucas/.codex/skills/external-mutation-safety/SKILL.md` before the external mutation.
- The issue or reaction URL is admissible disposition evidence, not proof of causality. Filing or reacting does not authorize a local workaround, backport, compatibility path, regression-test owner, dependency change, or Scope expansion. Do not wait for an upstream response when ownership and the required local disposition are already proven.
- If authentication or reporting transport is unavailable, prepare the complete issue body and record the exact blocker instead of weakening the ownership proof or inventing a local fix. Resolve an ambiguous write outcome by readback before any retry; never repeat an ambiguous write blindly.
- For a fork-related failure, explain the causal fork change and assess optimization, improvement, simplification, or adaptation of the admitted feature to current upstream contracts and canonical owners before considering or proposing a patch or workaround. The current user retains material architecture, Scope, and remediation decisions. Do not preserve obsolete fork structure through fallbacks, aliases, wrappers, or dual reads.
- Meeting an exception makes a local fix eligible for scoped planning; it does not widen the current task automatically.

## Product Architecture

Before changing or integrating a runtime feature, read its section in [Cooldex runtime contracts](docs/cooldex-runtime.md) and follow the linked owners. Preserve fork behavior even when upstream changes apply cleanly. The [Atlas](#cooldex-root-atlas) links individual contracts.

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

Before planning, preparing, running or diagnosing validation, read [Guarded Rust Validation](docs/cooldex-operations.md#guarded-rust-validation), including the [snapshot commands](docs/cooldex-operations.md#local-snapshot-commands) when applicable.

- On the supported WSL/Linux operator path, route every Cargo build, test, check, lint,
  run, benchmark, and generator command through `./scripts/cargo-guard.sh` or a root
  `just` recipe that delegates to that wrapper. Raw Cargo execution is not valid Cooldex
  workspace evidence.
- By default, plan and verify the same inspected change and directly related cases through `./scripts/cargo-guard.sh plan ... --mode standard` and `./scripts/cargo-guard.sh verify ... --mode standard`. Check intended names against executed cases. Missing guard, policy, resource profile or receipt ownership fails closed.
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

### Native-Windows bulk test procedure

Before native planning, execution, diagnostics, reuse or portable-test comparison, read the [native procedure](docs/cooldex-operations.md#native-windows-bulk-test-procedure). Use the WSL guard and frozen PowerShell manifest only; never run Cargo or Nextest directly on Windows or concurrently across platforms. Windows cache cleanup is manual and user-only. Do not write directly to `/mnt/f`.

## WSL Release Procedure

Only for explicitly requested reusable releases, read the [WSL release procedure](docs/cooldex-operations.md#wsl-release-procedure) before starting. Build on WSL, not Docker. Notify the user immediately before `sudo`; never handle or record their password. Publication requires separate authorization.

## Cooldex Root Atlas

- [Native runtime decisions](docs/cooldex-runtime.md#native-runtime-decisions) — x86-64 only. The TUI owns foreground arbitration and queued delivery. Core owns sampling continuation, inherited recovery and tool dependencies.
- [Upstream assessment](#upstream-assessment-and-selective-adoption) — `tools/upstream-triage.py`, `.sangoi/reference/areas/upstream-families.toml` and `tools/test-upstream-triage.py` (guarded `upstream-triage-tests`).
- [Model requests, retry and remembered choice](docs/cooldex-runtime.md#model-requests-retry-and-remembered-choice) — model metadata, per-turn HTTP reuse, capacity retries and client-owned safety choices.
- [Tool catalogs and terminal sessions](docs/cooldex-runtime.md#tool-catalogs-and-terminal-sessions) — Code Mode gRPC host ownership, catalog revisions, signatures and incremental declarations, MCP binding and startup, terminal ID ownership and input cancellation.
- [Interactive replies](docs/cooldex-runtime.md#interactive-replies) — MCP HTTP reply direction, TUI prompt identity, retained answer drafts, replay and queued input.
- [Computer Use viewers](docs/cooldex-runtime.md#watch-or-control-a-computer-use-desktop) — `codex-rs/tui/src/app/viewers.rs` owns the local `/viewers` picker. `codex-rs/app-server/src/request_processors/mcp_processor/viewers.rs` selects the subscribed session family and reads the live extension clients.
- `codex-rs/async-utils/src/lib.rs` and `codex-rs/arg0/src/lib.rs` — shared thread stack budget and its main-runtime and Tokio worker consumers.
- [WhatsApp channel](docs/config.md#whatsapp-channel) — `codex-rs/config/src/whatsapp.rs` owns base settings; `codex-rs/wpp-server/` owns the dedicated browser, quoted media retrieval, shared service and confirmed recovery. The bridge in `codex-rs/app-server/src/whatsapp.rs` checks the live publisher and direct input. `codex-rs/core/src/user_message_admission.rs` owns receiving-turn checks and the recording receipt that controls document retention in `whatsapp/attachments.rs`. `codex-rs/tui/src/app/wpp_menu.rs` owns the local `/wpp` controls, Doctor and live display. `codex-rs/cli/src/main.rs` composes the private service with its base-file editor. No public WhatsApp app-server RPC is required.
- [Effective TUI backend and package lanes](docs/cooldex-runtime.md#effective-tui-backend-and-package-lanes) — server selection and command-center capability; `codex-rs/tui/src/session_start.rs` and `codex-rs/tui/src/app/` remain navigation and exit followers.
- [Root instructions, effective configuration and profiles](docs/cooldex-runtime.md#root-instructions-effective-configuration-and-profiles) — instruction, activation, trust, and user-file ownership; `codex-rs/config/src/config_toml.rs`, `codex-rs/core/src/config/edit.rs`, `codex-rs/app-server/src/config_manager_service.rs`, and `codex-rs/features/src/lib.rs` remain configuration and edit followers.
- `codex-rs/config/src/schema.rs`, `codex-rs/core/src/config/global_config.rs`, `codex-rs/core/src/config/global_config/`, `codex-rs/config-schema/src/main.rs`, and `scripts/install/install.sh` — configuration schema and global inventory, schema generator, and fresh-install initialization. Schema preparation also follows the keys and typed options in `codex-rs/features/src/{lib,legacy,feature_configs}.rs`; see [global update](docs/cooldex-runtime.md#root-instructions-effective-configuration-and-profiles).
- [Terminal Scrollback and overlays](docs/cooldex-runtime.md#terminal-scrollback-and-overlays) — inline conversation, transcript pager, paste, composer edit history, conversation visits and painted interrupt hints. `codex-rs/tui/src/app_server_session/events.rs` associates picker restores with the archive order captured by the surviving connection. [Export](docs/cooldex-runtime.md#fixed-displayed-history) distinguishes loaded messages from complete durable history.
- [Fixed displayed history](docs/cooldex-runtime.md#fixed-displayed-history) — resume-window contract; `codex-rs/core/src/codex_thread.rs`, `codex-rs/app-server-protocol/src/protocol/v2/thread.rs`, `codex-rs/app-server/src/request_processors/thread_history_pages.rs`, and `codex-rs/tui/src/app_server_session/history.rs` remain capture, paging, and hydration followers.
- `.sangoi/reference/areas/cooldex-fork-feature-inventory.md` —
  detailed current fork-feature inventory, operator-support layout, and evidence limits.
- [Explicit Recall](docs/cooldex-runtime.md#explicit-recall) — closed persisted intervals, distinct from automatic recovery.
- [Segmented session history](docs/cooldex-runtime.md#segmented-session-history) — family placement, branch selection, model-only read projection, active hook paths, writable conversion and deletion. [Local shell metadata](codex-rs/core/src/exec_env.rs) exposes the writer's effective catalog to session readers.
- [Compaction continuity](docs/cooldex-runtime.md#compaction-continuity) — `codex-rs/core/src/session/post_compact_recovery.rs` projects the window note and one-shot structured developer boundary. `codex-rs/core/src/agents_md_manager.rs` stages the project instruction refresh for installation. `codex-rs/core/src/session/undispatched_input.rs` tracks live contributions through ordinary dispatch. `codex-rs/core/src/session/compaction_installation.rs` retains these contributions and their call dependencies. `codex-rs/core/src/context_manager/history.rs` restores a missing `exec` call for a late notification on recording or replay.
- [MultiAgentV2 child identity and role configuration](docs/cooldex-runtime.md#multiagentv2-child-identity-and-role-configuration) — fresh role projection and instruction sources, full-history identity, and child lifecycle owners.
- [Native V2 coordination and turn lifecycle](docs/cooldex-runtime.md#native-v2-coordination-and-turn-lifecycle) — conditional wait, status presentation, terminal-error wake, admission, and finishing.
- `scripts/cargo-guard.sh`, `scripts/cargo-validate.py`, `scripts/cargo-validation.toml`, and `scripts/cooldex/rust-blast-radius-guard.py` — guarded Rust execution with CPU and disk limits, optional memory telemetry, WSL archive replay, automatic WSL mapping, explicit native, affected-package WSL, and Python runtime case focus, validation policy, and impact-inventory owners.
- `codex-rs/utils/cache/src/lib.rs` and `codex-rs/utils/cache/Cargo.toml` — synchronous cache locking and outside-lock shared initialization without Tokio scheduler handoff; preserve the creator-thread lifetime seam during upstream merges.
- `justfile` / `build-local-codex-package-inputs` — complete local source-input owner for the CLI, Code Mode host, exec server, bwrap, and Computer Use MCP; prepares the exact GNU V8 archive/binding pair through `scripts/codex_package/v8.py` before guarded Cargo.
- `scripts/build_codex_package.py` and `scripts/codex_package/` — package assembly and layout validation. [Local staging and readback](docs/cooldex-operations.md#mechanical-staging-and-installed-readback) use `scripts/codex_package/local.py`; selection stays with the operator.
- `scripts/mcp_conformance/` and `.github/workflows/mcp-conformance.yml` — retained native-executable MCP conformance and reviewer checks and their advisory CI integration.
- [Effective TUI backend and package lanes](docs/cooldex-runtime.md#effective-tui-backend-and-package-lanes) — typed lane recognition, package resources, managed-daemon state and lifecycle, socket, startup-lock, and recovery-path owners.
- `codex-rs/exec-server-cli/` — shared executor command and configuration owner for the main CLI and standalone executor.
- `codex-rs/cli/src/main.rs` and `codex-rs/Cargo.toml` — native CLI dispatch and workspace membership; retain interactive startup, `resume` and `apply`. The Cloud Tasks command family, noninteractive `exec` command and their dedicated crates are retired.
- The Python SDK and its runtime wheel, the TypeScript SDK, npm CLI/proxy distributions, the external-agent importer, and built-in Ollama/LM Studio integrations and bootstrap products are retired. `cloud-client` and its exclusive new native Cloud-backend consumers are also retired; preserve dependency-free channel scaffolding, generic backend functionality, shared cloud configuration, and authentication. Retain general configured providers, plugins, sessions, stored data, native package/release/install owners, and voice source under its unsupported boundary.
- `codex-rs/backend-client/` and `codex-rs/codex-backend-openapi-models/src/models/` — shared HTTP/auth, configuration, quotas, analytics and task usage, plus curated backend models; omit the Cloud Tasks API and its model branch.
- `codex-rs/app-server/`, `codex-rs/cli/`, and `codex-rs/tui/` — direct app-server, CLI, and TUI lane followers.
- Native Plan and Review modes are retired; ordinary planning and enabled `update_plan` checklist updates, subagent reviews, and approval/safety review metadata remain distinct.
- `scripts/cargo-validate-windows.ps1` — native-Windows manifest executor; Windows cache cleanup remains a current-user manual operation.
- `scripts/install/install.sh` — release installer owner.
- Scoped guides: [scripts](scripts/AGENTS.md), [Code Mode host](codex-rs/code-mode-host/AGENTS.md), [sandbox integrity](codex-rs/exec-server/src/sandbox_integrity/AGENTS.md), [Computer Use](codex-rs/ext/computer-use/AGENTS.md), and [TUI bottom pane](codex-rs/tui/src/bottom_pane/AGENTS.md). Read the applicable guide before working in its subtree.

This Atlas is a stable owner index, not a call graph, task attachment surface, or
shipped-state ledger.
