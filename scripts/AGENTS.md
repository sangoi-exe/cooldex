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
- `scripts/list-bazel-*.sh` lists targets; `.github/scripts/run_bazel_with_buildbuddy.py` and `.github/scripts/run-bazel-query-ci.sh` own CI execution and queries.
- `scripts/codex_package/archive.py` handles package archives; `.github/scripts/macos-signing/` contains upstream signing helpers.

## Durable Notes

- Keep Cargo/build-like validation behavior centralized in `cargo-guard.sh`, `cargo-validate.py`, and `cargo-validation.toml`; do not add parallel ad hoc validation wrappers.
- Before changing the guard, planner or executor, read the [validation procedure](../docs/cooldex-operations.md#guarded-rust-validation) and [native execution contract](../docs/cooldex-operations.md#native-windows-bulk-test-procedure). Keep command examples and tests aligned with the actual interfaces.
<!-- Merge-safety anchor: native-Windows execution remains a thin checked-in PowerShell backend for the planner-owned manifest; automatic WSL runtime and test preparation follow the config-owned package mapper, focused runtime domains opt in independently, and native validation does not clean up. -->
<!-- Merge-safety anchor: native Nextest dev/test opt1 configuration remains literal command arguments with limited symbols, debug assertions, and overflow checks; WSL codegen remains unchanged. -->
<!-- Merge-safety anchor: explicit runtime focus stays in the current planner and frozen argv transport, with affected-package/global exclusions intersected and ordinary/full selection preserved. -->
- `commands.windows-nextest-workspace` owns native profile overrides and shared argv. Preserve the existing focus, fingerprint and reuse identity without a new case registry, manifest version or executor policy.
<!-- Merge-safety anchor: voice source remains workspace-owned, while only
codex-voice-host validation is deliberately excluded through the TOML selection policy
and planner warnings retain the unvalidated limitation. -->
- `defaults.validation_excluded_packages` in `cargo-validation.toml` excludes only `codex-voice-host` from package-derived WSL validation rungs and native selected-package and full workspace aggregates; retain its explicit path classification and plan warning, and do not treat this validation exclusion as source removal or product proof.
- `cargo-guard.sh` owns one workflow admission across native execution and nested guarded WSL commands. WSL job selection uses the profile, CPU and disk limits. Available RAM is optional telemetry in both executors, not a job limit or a stop condition.
- `cargo-validate.py` owns frozen-manifest projection of the native-Windows resource contract and native-Windows-only `--yolo`; `cargo-validate-windows.ps1` owns the canonical `F:\.cache\cw\workset` lifecycle, source checks and in-place synchronization, fresh execution paths, the native test-child environment, runtime disk abort, and the recorded resource-floor bypass. `Invoke-ApprovedCommand` owns child-only environment and Python prerequisites.
- The maintained WSL launcher in `cargo-validate.py` and independent `test-cargo-validate-windows.py` harness use the absolute `/mnt/c/Program Files/PowerShell/7/pwsh.exe` executable without PATH lookup or fallback; preserve argument-list handling for the path containing spaces and fail loud when it is missing or cannot launch.
- In diagnostics, quote PowerShell source to prevent Bash expansion of `$...` expressions. Never use a diagnostic to bypass the guard or clean the Windows cache.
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
- `cargo-validate.py` gates automatic WSL runtime and test-target preparation through the `wsl_runtime_packages` path-rule mapping in `cargo-validation.toml`; unfocused standard and strict plans retain their existing selected-package runtime behavior. Focused plans execute only requested native, WSL, and Python cases, while retaining required non-test checks and fixture preparation. Explicit WSL filters may target any selected, nonexcluded package with test targets without expanding the automatic map or preparing cross-package fixtures. The ordinary native route retains configured binary prerequisites; inspected helper-free library focus omits them. Update that mapper and `test-cargo-validate.py` together when mapping changes.
<!-- Merge-safety anchor: keep selector provenance and this local validation map aligned so proven Git deletions remain plannable without weakening unknown-path failures. -->
- `cargo-validate.py` owns changed-surface selectors: `--changed`, `--commit`, `--range`, `--file`, and `--surface`. `--range` follows status-aware `git diff --name-status <rev-range>` output; `--commit` uses the matching non-merge commit view and must direct merge commits to `--range <base>..<merge>`. Revision selectors retain deletion provenance, select the destination of rename/copy records, and fail loud on malformed status records. An absent unmapped durable path is accounted for only when its deletion is proven by the selected revision or current `--changed` Git state; it needs no retired live mapping. For that unmapped durable-path accounting, deletion cannot override a revision re-add, a current path, or an explicit `--file` selector, and absence alone is not proof. Existing live mappings and package selection remain authoritative. `--json` is machine-readable output, not a selector-input schema.
- `cargo-guard.sh` preserves successful `-p/--package` caches and cleans only the failed package with `cargo clean -p <package>` after package-targeted failures or disk emergencies; broad clean stays limited to clean-required pressure without package targets.
- When changing validation command selection, resource profiles, receipt semantics, cleanup behavior, or target-cache behavior, update the matching script tests and root Atlas/validation notes if validation truth changes.
- `cargo-validate.py` and `cargo-validation.toml` should fail loud on unknown live durable surfaces and explicit unmapped durable `--file` inputs instead of silently skipping them.
- Runtime receipts belong under `.sangoi/validation`; scripts should not write validation receipts or helper state under `codex-rs/target`.
- Ignore generated Python caches such as `__pycache__/`. Do not stage cache files when editing script sources or tests.
- `scripts/codex_package/README.md` is package documentation, not an agent-instruction owner.
