# Scripts Atlas

## Purpose

`scripts/` owns local validation orchestration, release/package helpers, Bazel helper wrappers, install scripts, and Cooldex-specific workflow tooling. Root `AGENTS.md` remains the policy owner for when these scripts must be used; this file is a local map for editing inside this directory.

## Key Files

- `scripts/cargo-guard.sh` - guarded Cargo/build-like command wrapper, disk/resource enforcement, cleanup boundaries, and receipt writing.
- `scripts/cargo-validate.py` - deterministic planner/runner for changed-surface mechanical prep and validation.
- `scripts/cargo-validation.toml` - validation/prep command map, resource profiles, generator commands, and package/surface routing.
- `scripts/test-cargo-guard.sh` and `scripts/test-cargo-validate.py` - local regression coverage for the guard and planner.
- `scripts/cargo-validate-windows.ps1` and `scripts/test-cargo-validate-windows.py` - native-Windows manifest executor and its deterministic PowerShell/fake-tool coverage.
- `scripts/cooldex/rust-blast-radius-guard.py` - Rust reachability/impact-map helper for unresolved impact questions.
- `scripts/cooldex/test-rust-blast-radius-guard-items.py` - Python regression coverage for blast-radius item resolution and report-summary behavior.
- `scripts/codex_package/` - native package/release layout helpers and package smoke tests.
- `scripts/install/install.sh` and `scripts/install/test_install_sh.py` - standalone GitHub Release resolution, checksum-verified installation, and regression coverage.
- `scripts/mcp_conformance/` and `.github/workflows/mcp-conformance.yml` - native-executable MCP conformance and reviewer checks, fixture tests, and advisory CI integration.
- `scripts/run_bazel_with_buildbuddy.py`, `scripts/run-bazel-query.sh`, `scripts/list-bazel-*.sh` - Bazel execution/query helpers.
- `scripts/macos-signing/` and release/archive scripts - remaining platform packaging and signing helpers.

## Durable Notes

- Keep Cargo/build-like validation behavior centralized in `cargo-guard.sh`, `cargo-validate.py`, and `cargo-validation.toml`; do not add parallel ad hoc validation wrappers.
<!-- Merge-safety anchor: native-Windows execution remains a thin checked-in PowerShell backend for the planner-owned manifest; WSL runtime and test preparation follow the config-owned package mapper, focused runtime domains opt in independently, and native validation does not clean up. -->
- `cargo-validation.toml` and `cargo-validate.py` own the frozen manifest, platform
  partitions, explicit exclusions, and the native-Windows 16-build-job/8-test-thread
  resource contract. The executor fixes native test-child `RUST_MIN_STACK` at `8388608`
  (8 MiB). `cargo-guard.sh` owns WSL dispatch; the PowerShell executor owns native Windows
  execution and writes, not cleanup or a second partitioning policy.
<!-- Merge-safety anchor: native Nextest dev/test opt1 configuration remains literal command arguments with limited symbols, debug assertions, and overflow checks; WSL codegen remains unchanged. -->
- `commands.windows-nextest-workspace` owns the exact native `--config` pairs for `profile.dev` and `profile.test` (`opt-level=1`, `debug="limited"`, `debug-assertions=true`, and `overflow-checks=true`); selected package commands derive common native policy, platform exclusions, features, and the test filter from that canonical argv. Ordinary package targeting retains `native_binary_prerequisites` as evidenced helper-producing build packages without expanding the affected test filter; explicit inspected helper-free `--lib` focus with `--test-filter` omits those prerequisites and unrelated integration targets.
<!-- Merge-safety anchor: explicit runtime focus stays in the current planner and frozen argv transport, with affected-package/global exclusions intersected and ordinary/full selection preserved. -->
- Default to the root `Guarded Rust Validation` explicit case/contract selection from the first adoption batch and for corrections. The planner accepts independent native `--test-filter`, repeatable mapped WSL `--wsl-test-filter PACKAGE EXPR`, and repeatable selected Python `--python-test COMMAND CASE`; it does not infer related cases or translate filters across domains. Focus opts each runtime domain in separately, omits and reports other configured suites including unfilterable shell tests, and retains non-test checks and needed fixture preparation. A broader runtime scope requires explicit user scope or established impact, not merely membership in an affected package.
- Add `--lib` only with `--test-filter` for explicitly selected, inspected helper-free native library cases; not every library test is helper-free. Tests needing executable fixtures, including WSL integration cases, must use their established preparation/route rather than cached helpers. Runtime focus is valid only for standard/strict plans; prep, quick, and full reject it, and WSL-only or Python-only focus does not require or activate native execution. Explicitly requested unknown or unselected commands/packages fail loud. `--mode full` retains the complete aggregate. Focus is carried by existing argv/fingerprint/reuse identity, without a new manifest, schema version, case registry, or executor policy.
<!-- Merge-safety anchor: voice source remains workspace-owned, while only
codex-voice-host validation is deliberately excluded through the TOML selection policy
and planner warnings retain the unvalidated limitation. -->
- `defaults.validation_excluded_packages` in `cargo-validation.toml` excludes only `codex-voice-host` from package-derived WSL validation rungs and native selected-package and full workspace aggregates; retain its explicit path classification and plan warning, and do not treat this validation exclusion as source removal or product proof.
- `cargo-guard.sh` owns one workflow admission across native execution and nested guarded WSL commands.
- `cargo-validate.py` owns frozen-manifest projection of the native-Windows resource contract and native-Windows-only `--yolo`; `cargo-validate-windows.ps1` owns the canonical `F:\.cache\cw\workset` lifecycle, source checks and in-place synchronization, fresh execution paths, the native test-child environment, runtime disk abort, and the recorded resource-floor bypass. Root `AGENTS.md` owns the operator-facing cold/reuse, override, cleanup, and validation-result-reuse rules.
- Native Windows Cargo/Nextest is valid only through the WSL guard, frozen manifest, and
  checked-in PowerShell executor. Direct Windows Cargo/Nextest and the former Windows
  `just test` route are invalid.
- The supported WSL access path mounts Windows volumes read-only. Native PowerShell is the technical mechanism for Windows-side writes, not a user prohibition or extra permission checkpoint. The checked-in executor owns maintained native Cargo/Nextest and candidate materialization; a bounded diagnostic need not be checked in. Installation, destructive actions, and privileged work retain their separate authorization boundaries.
- The maintained WSL launcher in `cargo-validate.py` and independent `test-cargo-validate-windows.py` harness use the absolute `/mnt/c/Program Files/PowerShell/7/pwsh.exe` executable without PATH lookup or fallback; preserve argument-list handling for the path containing spaces and fail loud when it is missing or cannot launch.
- For a direct WSL-to-PowerShell diagnostic, use `"/mnt/c/Program Files/PowerShell/7/pwsh.exe"` and quote PowerShell source so Bash cannot expand `$...` expressions, such as by passing the PowerShell program in Bash single quotes. Fail loud if that executable is unavailable; do not change shell or PATH, install tools, or add a wrapper. This remains a bounded diagnostic and does not create a direct native Cargo/Nextest route.
- Every native validation uses the one canonical reusable workset at `F:\.cache\cw\workset`. Its persistent candidate, target, Cargo/Rustup homes, helper, tool, and compatible cache state remain in place; each execution creates fresh evidence and short temporary paths below literal `F:\.cache`. Missing, residual, corrupt, source-mismatched, or tool-incompatible canonical state fails loud. Validation never chooses another root, falls back to cold preparation, or deletes or prunes the cache. C: toolchains are read-only inputs, and WSL must not write directly to `/mnt/f`.
- `cargo-validate-windows.ps1` publishes reusable-input readiness after successful candidate materialization and bootstrap, before approved validation commands; this is not a validation verdict. Its native pipe copy forwards available stdout/stderr through the existing outer runner while preserving complete per-command logs and the final JSON summary. Root `AGENTS.md` owns the interrupted-run reuse and terminal-collection contract.
- The canonical workset co-locates the Cargo target directory and Cargo intermediate build directory at its canonical target root. A rejected cold admission may retain only its non-reparse run-evidence shape and retry without cleanup; any other residual state without the canonical workset fails loud.
- `Invoke-ApprovedCommand` in `cargo-validate-windows.ps1` owns the native Python
  prerequisite, child-only PATH/`true.exe`/color/stack settings, and run-local bytecode
  cache. Root `AGENTS.md` owns the corresponding operator contract.
- Windows cache cleanup belongs only to the current user as a manual operation. Agents must not perform or script it; validation never deletes or prunes the Windows cache. Report space pressure or unusable cache state without cleanup. The WSL cleanup contract remains unchanged.
- The standalone installer's default GitHub Release repository is
  `sangoi-exe/cooldex`. The `releases.openai.com` source remains an explicit
  opt-in path; keep its upstream URLs and behavior separate from the Cooldex
  GitHub owner.
- The retired `scripts/cooldex/native-diff-budget.sh` is intentionally absent and is not a validation gate, proof owner, seam selector, or progress metric.
- `scripts/cargo-validation.toml` resource profiles own build-job bounds and runtime-thread
  caps. Official WSL/Linux profiles keep runtime tests serialized at one thread, restore the
  historical build-job max/hard caps, and set `cargo_jobs_default = "min"` so ordinary runs
  use the profile minimum unless a lower/equal inline Cargo/nextest build-job override is
  explicit. This WSL/Linux serialization rule does not redefine the separate planner-owned
  native-Windows 16/8 profile.
- `cargo-guard.sh` rejects inline Cargo/nextest build-job values above the selected cap, but inline values below or equal to that cap are allowed and should not require temporary profile edits.
- Supported WSL/Linux developer helpers must build through `cargo-guard.sh`. Helpers
  that start long-lived Codex processes build first under the guard, resolve the
  effective Cargo target directory, and then launch the built binaries outside the
  guard so the build lock is not held for the process lifetime.
- `test-cargo-guard.sh` executes the real `tui-with-exec-server` just recipe with fake
  Cargo and fake built binaries so the transitive helper route remains covered.
- `test-cargo-guard.sh` executes the real `build-local-codex-package-inputs` recipe and guard with fake Cargo and isolated artifact availability to cover V8 environment propagation, fail-before-Cargo preparation, and the complete GNU input-build/resource contract; artifact authentication remains covered by `codex_package/test_v8.py`.
- Planner-driven `verify` defaults to `--telemetry-level full`; direct guarded Cargo commands and known profiled `just` recipes that invoke `cargo-guard.sh` receive TSV paths under `.sangoi/validation/command-logs/**` beside stdout/stderr logs. Non-Cargo commands do not get fake telemetry artifacts. Use `summary` for lighter receipt metadata, `debug` for per-process rustc detail rows, and `off` only when telemetry is intentionally disabled.
- `cargo-validate.py` keeps pre-review mechanical materialization separate from validation: `prep-plan`/`prep` may run tree-mutating formatter, generator, and lock-refresh commands before review, while `plan`/`verify` must stay non-mutating validation actions.
- `cargo-validate.py` gates WSL runtime and test-target preparation through the `wsl_runtime_packages` path-rule mapping in `cargo-validation.toml`; unfocused standard and strict plans retain their existing selected-package runtime behavior. Focused plans execute only separately selected native, mapped WSL, and Python cases, while retaining required non-test checks and fixture preparation. The ordinary native route retains configured binary prerequisites; inspected helper-free library focus omits them. Update that mapper and `test-cargo-validate.py` together when mapping changes.
- Root `AGENTS.md` `Guarded Rust Validation` and `Native-Windows bulk test procedure`
  own all-batch terminal collection before failure investigation/correction plus the
  exact-match retry and fresh-collection requirements.
<!-- Merge-safety anchor: keep selector provenance and this local validation map aligned so proven Git deletions remain plannable without weakening unknown-path failures. -->
- `cargo-validate.py` owns changed-surface selectors: `--changed`, `--commit`, `--range`, `--file`, and `--surface`. `--range` follows status-aware `git diff --name-status <rev-range>` output; `--commit` uses the matching non-merge commit view and must direct merge commits to `--range <base>..<merge>`. Revision selectors retain deletion provenance, select the destination of rename/copy records, and fail loud on malformed status records. An absent unmapped durable path is accounted for only when its deletion is proven by the selected revision or current `--changed` Git state; it needs no retired live mapping. For that unmapped durable-path accounting, deletion cannot override a revision re-add, a current path, or an explicit `--file` selector, and absence alone is not proof. Existing live mappings and package selection remain authoritative. `--json` is machine-readable output, not a selector-input schema.
- `--changed` selects all current cached, unstaged, and ordinary untracked worktree changes rather than changes since a prior full collection; use `--file` or an appropriate correction `--range` for a narrower batch. It does not turn arbitrary worktree bytes into a native candidate: `cargo-validate-windows.ps1` consumes the index candidate and requires worktree/index equality with no ordinary untracked source, and the root owns exact task staging while Workers do not stage.
- `cargo-guard.sh` preserves successful `-p/--package` caches and cleans only the failed package with `cargo clean -p <package>` after package-targeted failures or disk emergencies; broad clean stays limited to clean-required pressure without package targets.
- When changing validation command selection, resource profiles, receipt semantics, cleanup behavior, or target-cache behavior, update the matching script tests and root Atlas/validation notes if validation truth changes.
- `cargo-validate.py` and `cargo-validation.toml` should fail loud on unknown live durable surfaces and explicit unmapped durable `--file` inputs instead of silently skipping them.
- Runtime receipts belong under `.sangoi/validation`; scripts should not write validation receipts or helper state under `codex-rs/target`.
- Ignore generated Python caches such as `__pycache__/`. Do not stage cache files when editing script sources or tests.
- `scripts/codex_package/README.md` is package documentation, not an agent-instruction owner.
