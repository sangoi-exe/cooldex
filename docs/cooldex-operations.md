# Cooldex operations

Commands and paths below assume the repository root. These procedures apply only to the selected operation; a validation run does not authorize package selection or publication.

<!-- Merge-safety anchor: local source promotion selects one complete package generation for one explicit stable local lane, preserving package-local helpers and the lane-bound daemon lifecycle without runtime Git-branch awareness. -->
## Branch-scoped local complete-package promotion

- This agent-operated procedure applies only to one WSL/Linux local source-promotion invocation for one explicit destination: `codex` or `cdx`. Windows/macOS product promotion, release publication, and remote mutation remain separate and excluded.
- Before building, verify one clean source checkout by its explicit branch and immutable HEAD, plus one explicit destination. Reject ambiguity, never infer the destination from the branch name, and never make runtime code inspect Git branches.
- Before any operation, record the live command, alias, symlink, package, and executable identities and pre-operation hashes for both the selected and excluded destinations with `type -a`, `alias -p`, `readlink -f`, and `sha256sum` as applicable.
- Rebuild every applicable source-owned package input only through root `just build-local-codex-package-inputs`, which delegates guarded Cargo work. Raw Cargo, prior-generation compiled inputs, partial helper or sidecar replacement, and cross-lane reuse are not promotion routes.
- Assemble exactly one complete package from those exact guarded inputs through `scripts/build_codex_package.py` and `scripts/codex_package/`; do not assemble, select, or reuse a second lane package in the invocation.
- Before selection, validate the package manifest and layout; CLI, Code Mode host, `codex-exec-server`, bwrap, Computer Use MCP and Sky, and rg; target, modes, and hashes; and bounded CLI `--version`, `--help`, `resume --help`, and `app-server --help` smoke behavior. Require the interactive `Usage: codex resume` line, not root help.
- Stage the complete package only beneath the selected lane package root, then atomically select that lane's `current` generation and stable command selector. Never overwrite an executable, helper, sidecar, package, or selector in place.
- Before an action that could stop or restart the selected lane's managed daemon or updater, inspect those processes and relevant users of the actual old principal and managed package files and resources. If the action would stop or restart a running process, or an old generation is in use, stop, identify the affected processes without exposing command-line secrets, and ask the user to close them; never signal or stop them automatically. Check actual executable paths and open or mapped package files and resources rather than process names alone, and include the operating agent's own process. Disclose inability to inspect unrelated system processes as an evidence limit, not proof of use; stop and escalate any concrete unresolved candidate-related process.
- Invoke the exact newly selected principal executable to use the existing app-server-daemon owner to create or select only the selected lane's validated, pinned subordinate managed copy. Respect the native lifecycle and confirmation semantics; do not blindly approve a restart. The managed copy derives from the selected complete package; it is neither another promotion nor an independent update authority.
- Observe the excluded lane itself only for required read-only identity and non-mutation proof. Build, select, and mutate only the selected lane. When observed, report each use of an excluded-lane general-purpose tool such as `rg` solely for incidental read-only source or log lookup as a non-blocking warning. Other use of excluded-lane packages, selectors, helpers, sidecars, daemons, sockets, state, or generation-bound resources outside the required checks blocks promotion, including their use as build or assembly inputs, package components, selected-lane operating or runtime resources, or substitutes for required selected-lane validation, even if the same resource was also used for an incidental lookup.
- After both selections succeed, prove selected command resolution; package and resource identity; lane identity; daemon socket, state, and managed selection; pinned status; Computer Use availability; selected candidate-to-package hash linkage; excluded-lane non-mutation; and temporary staging absence. Assembly alone does not authorize retirement. Failed validation, failed selection, or an unresolved selector also blocks retirement.
- Identify obsolete complete package generations only in the selected lane's two release roots under the effective `CODEX_HOME`: `packages/<lane>/releases` and `packages/app-server-daemon/<lane>/releases`, where `<lane>` is `local-codex` for `codex` and `local-cdx` for `cdx`. Resolve both current selections and verify that each still points to its validated new generation and that every retirement target is a complete, obsolete direct child of its matching root, distinct from the selected generation. Stop rather than delete when a target or selection is partial, ambiguous, or unresolvable; do not follow unexpected links or mounts.
- Immediately before retiring each identified generation, recheck both selections against the validated generations and inspect processes using that generation's actual executable, files, and resources under the process rule above. Retire only an identified generation that is not in use; stop and escalate a concrete unresolved candidate-related process. Retirement must not touch shared authentication, configuration or history, stable lane settings, daemon state, sockets or recovery data, arbitrary runtime temporary files, or the excluded lane.
- Retain no backup, rollback copy, or partial temporary staging directory or sibling, and perform no unrelated cleanup. If any proof or retirement fails, stop and report the actual selected state and exact remaining retirement without silently restoring or altering either lane. If selection succeeded but retirement is blocked, do not claim completion, reselect an old package, or generate another package to bypass the pending retirement.
- Complete promotion only after verifying that both selections still resolve to the validated generations, no obsolete complete generation remains in the selected lane's two release roots, and the excluded lane remains unchanged.

### Mechanical staging and installed readback

Use these actions for an existing two-lane installation on x86-64 GNU Linux with Python 3.11 or newer. First record both commands in the operator's real shell as described above. Specify each identity option once: set `lane` to `codex` or `cdx`, and `branch` and `commit` to the approved branch and full commit. Set `report` to a fresh private JSON path in the task evidence directory outside the checkout. Use the same effective operator `HOME` and `CODEX_HOME` for both actions. The builder rejects changes to tracked files and any nonignored untracked file.

Before it inventories the excluded releases or starts the build, `stage` checks the destination, build tools and vendored Sky payload. For the local build, leave `CODEX_SKIP_BWRAP_BUILD`, `CODEX_BWRAP_SOURCE_DIR` and `CODEX_BWRAP_SHA256` unset. The builder rejects these overrides even if empty.

```bash
python3 scripts/build_codex_package.py local stage --lane "$lane" --branch "$branch" --commit "$commit" > "$report"
```

Stop on failure. The builder runs the guarded root recipe once with offline Cargo and a private target, build log and temporary directory under `~/.cache/codex/<workspace>/local-package/`. Native V8 and ripgrep distribution helpers retain their own verification and download behavior. The build PATH deliberately excludes installed lane directories and is not evidence of interactive command resolution. Only the four CLI smoke commands use a private `HOME` and `CODEX_HOME` under the work directory so that CLI startup cannot clean the operator's helper directories.

Review the JSON against the approved source and pre-operation identities, including the absolute unselected stage, file hashes and modes. The builder compares the payload bytes with their inputs and checks that staged files are executable. Assembly can change permissions under the operator's umask. The recorded stage defines the exact bytes and modes for installed readback. On failure the stderr paths identify work to inspect; never promote or silently remove an incomplete stage.

**Stop before selection.** Neither action changes selectors or invokes the daemon lifecycle. Only after separate operator review, recheck the expected old links and process/resource users, atomically select the reviewed principal through its lane's `current` and stable command, and use that newly selected principal's `app-server daemon update --from-cli` under the confirmation and no-restart rules above. Check the exact source, managed destination and pin in the native prompt. Reconcile a partial or ambiguous change by readback, not by retrying the update.

```bash
python3 scripts/build_codex_package.py local verify --lane "$lane" --branch "$branch" --commit "$commit" --report "$report"
```

Use the original reviewed report, not a newly generated stage. Readback checks the stable command link, both selected direct release directories, staged manifest and payload bytes and modes, native managed alias and absence of the auto-update marker, and excluded selectors and release contents. It does not establish runtime readiness or complete promotion. Repeat the real shell checks, inspect the actual daemon socket, lane state and native pin, verify package-local MCP availability with paired Sky and excluded-resource non-use, and handle separately approved retirement and final readback under the rules above. Release inventories do not include root-level `install.lock` or `selection-history`; these are not generation directories.

## Guarded Rust Validation

- On the supported WSL/Linux operator path, route every Cargo build, test, check, lint,
  run, benchmark, and generator command through `./scripts/cargo-guard.sh` or a root
  `just` recipe that delegates to that wrapper. Raw Cargo execution is not valid Cooldex
  workspace evidence.
- If a guarded local WSL build hits the upstream `rusty_v8` prebuilt `404` path, do not invent a mirror or broad local compatibility route. Read `third_party/v8/README.md`, `scripts/codex_package/v8.py`, `scripts/cargo-validation.toml`, and `scripts/cargo-validate.py`: they define the paired `RUSTY_V8_ARCHIVE` plus `RUSTY_V8_SRC_BINDING_PATH` route for package/release/CI flows, require an exact `codex-rs/Cargo.lock` version match, and apply `codex_v8_target = "host"` to guarded V8-consumer commands.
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
<!-- Merge-safety anchor: change-related runtime proof defaults to explicit inspected case/contract selection at the existing guard/planner, with explicit affected-package WSL cases independent of automatic mapping and preparation. -->
- The default operator procedure, including the first adoption batch and each correction, is to inspect changed owners and direct followers, select directly related cases/contracts, and plan then execute that explicit runtime scope. Select affected paths with `--file <changed-path>` or a committed `--range`, then use `./scripts/cargo-guard.sh plan ... --mode standard` and `verify` with the same selection and the appropriate runtime selectors. Do not broaden to an entire package or library merely because a file changed; broader runtime scope requires explicit user scope or established impact. Necessary compilation, checks, link preparation, and executable fixtures are distinct from runtime test cases.
- In standard or strict plans, `--test-filter '<nextest-expression>'` selects native Windows Nextest cases and intersects them with affected packages and global exclusions. The repeatable `--wsl-test-filter PACKAGE '<nextest-expression>'` selects an independent expression for a selected, nonexcluded package with executable test targets, even outside the automatic WSL map, through guarded WSL Nextest with the `local-safe` profile, one build job, and one test thread; do not copy a Linux-only expression to Windows. The repeatable `--python-test COMMAND 'Class.method'` selects an exact unittest case for an existing selected Python command such as `validate-tests`. These selectors do not discover related cases, establish completeness, or translate filters between domains.
- Example: `./scripts/cargo-guard.sh plan --file codex-rs/tui/src/app.rs --mode standard --wsl-test-filter codex-tui 'test(=app::tests::pasted_text_normalizes_mixed_line_endings_at_app_boundary)'`. Use the same arguments with `verify` to run that case without activating Windows.
- Any focus makes runtime domains opt-in: native runs only with `--test-filter`, WSL runs only requested package/expression pairs, and Python runs only named cases. Unselected configured test suites, including unfilterable shell suites, are omitted and reported as omissions, not passes or complete coverage; non-test checks and needed fixture preparation remain. Explicitly requested unknown or unselected commands and packages fail loud, and WSL-only or Python-only focus neither requires nor activates native execution.
- Add `--lib` only with `--test-filter` for explicitly selected, inspected helper-free native library cases. It restricts native test targets to libraries and omits automatic package-wide binary fixture prerequisites; library tests are not inherently helper-free, and `--lib` alone does not select specific cases. Cases needing executable fixtures, including WSL integration cases, require their established preparation/route rather than cached binaries. A WSL filter neither prepares nor proves cross-package fixtures. For library-only WSL runs or specific helper builds, use direct guarded WSL Nextest (`cargo nextest run --lib`) or guarded Cargo builds as needed. Direct guarded WSL `cargo test` and `cargo nextest run` default to an 8 MiB `RUST_MIN_STACK` unless the caller supplies a value. Runtime focus requires standard or strict validation; prep, quick, and full reject it. `--mode full` remains the complete collector, never a narrowed run labelled full.
- Select tests for the changed transition and its observable result, not merely the containing module. Compare every intended named case with the actual executed cases for the selected target and platform. A nonempty result for an OR filter can hide an unmatched branch; report missing, skipped and unexpected cases separately.
- To replay a verified WSL Nextest archive, use `CARGO_GUARD_RESOURCE_PROFILE=package_test ./scripts/cargo-guard.sh cargo nextest run --archive-file "$archive" --profile local-safe --test-threads 1 --no-tests fail -E "$filter"`. Use the same tested source and inputs, and supply any required cross-package executables. An archive does not compile tests. Nextest rejects build options such as `--build-jobs` with `--archive-file`. The guard omits the automatic build option but still enforces runtime limits and workflow admission.
- `--json` prints the plan, not the final `verify` verdict. Check terminal status and the execution receipt; resolve relative command log paths against the receipt root. Summarize diagnostics with counts, deltas and pointers to the original evidence. Inspect the underlying evidence for the claim rather than treating a summary as proof.

### RAM-backed WSL test builds

For a temporary RAM-backed build, check both the available memory and the free space on the mount. The mount capacity is not additional RAM. Available memory is telemetry only. Low or missing readings never block startup, reduce the job cap or stop a running command. A build can still run out of memory. Select a lower job count when needed and keep logs outside the temporary target.

Some filesystem tests re-execute their own binary inside [Bubblewrap](../codex-rs/linux-sandbox/src/bwrap.rs). A minimal `/dev` can hide a binary under `/dev/shm` even when the host can run it. If `bwrap: execvp` reports that a known test executable is missing there, check whether `/run/shm` is a separate mount point for the same directory: use `findmnt -T` on each path, compare the two directories with `test /run/shm -ef /dev/shm`, and verify that `readlink -f /run/shm` does not resolve under `/dev`. If these checks pass and the mount permits execution, use the same private subdirectory through `/run/shm` for `CARGO_TARGET_DIR` and `TMPDIR`. Repeat the affected guarded cases without changing sandbox permissions. If no such mount is available, use an ordinary accessible build directory.

### Session viewer integration test

To check `/viewers` on Linux x86-64, build the Computer Use sidecar before running the ignored private-instance test. Use the same debug target directory for both commands and a short, fresh `TMPDIR` so the instance socket fits. The test uses an isolated Codex home, a scripted loopback model and two sleeping processes per desktop instead of Xvfb and Openbox. It checks live URLs and ownership across two sessions and a V2 child, not browser rendering or input.

```bash
CARGO_GUARD_RESOURCE_PROFILE=build ./scripts/cargo-guard.sh cargo build --locked -p codex-computer-use-extension --bin codex-computer-use-mcp
CARGO_GUARD_RESOURCE_PROFILE=package_test ./scripts/cargo-guard.sh cargo nextest run --locked --lib -p codex-tui --profile local-safe --test-threads 1 --no-tests fail --run-ignored only -E 'test(=app_server_instance::tests::viewers::private_instance_viewers_follow_the_live_family)'
```

### Local snapshot commands

- From the repository root, use `./scripts/cargo-guard.sh cargo insta pending-snapshots --manifest-path codex-rs/tui/Cargo.toml` to list pending TUI snapshots and `./scripts/cargo-guard.sh cargo insta show --manifest-path codex-rs/tui/Cargo.toml codex-rs/tui/path/to/file.snap.new` to preview a specific snapshot. Replace the placeholder with the real repository-relative snapshot path. Do not use `-p codex-tui` with these cargo-insta subcommands.
- Only when intentionally accepting all pending snapshots in the TUI crate, run `./scripts/cargo-guard.sh cargo insta accept --manifest-path codex-rs/tui/Cargo.toml`. Snapshot generation still uses the supported guarded test route.
- Whenever `scripts/cargo-guard.sh` changes, check current command interfaces with non-mutating help or plan commands and reconcile affected command examples and documentation, including this guide, root `AGENTS.md` and `scripts/AGENTS.md`; passing script tests alone does not establish that documented commands remain usable.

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
- Automatic WSL runtime and test-target check/link preparation follow the explicit WSL package mapping in `scripts/cargo-validation.toml`, which remains the list owner; normal per-package Linux checks, strict Clippy, and Linux product builds stay on WSL, quick omits runtime execution, and full retains the explicit workspace collector. Unfocused standard and strict plans retain their existing selected-package runtime behavior; focused plans run only the explicitly selected runtime domains and cases. The focused portable-test comparisons above do not change that selection or list ownership.
- Build and product output are always Linux/WSL. An ephemeral `codex.exe` is permitted
  only when a platform-neutral test requires it; it must never be installed, promoted,
  published, or operated as the Windows Codex CLI product.
- Cold first use is allowed only when the operator has cleared the whole literal `F:\.cache`; it requires at least 20 GiB free. A valid canonical workset reuses automatically with the 5-GiB warm free-disk floor derived only from `[resource_profiles.windows_nextest].reserve_free_gib`. Both modes retain the 16-build-job/8-test-thread ceiling. RAM samples are optional. A failed memory query does not stop a command or replace a prior sample. Do not run Cargo or Nextest concurrently in WSL and native Windows. A missing prerequisite, tool, manifest, candidate identity, space requirement, or required evidence must fail loud.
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
- Runtime disk monitoring aborts the contained native command tree before accepting quiescence when free space reaches or falls below a configured absolute or percentage threshold. The current absolute stop is 5 GiB, including after a cold start or an explicit initial disk bypass. It records truthful failure and termination evidence and performs no cleanup.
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
