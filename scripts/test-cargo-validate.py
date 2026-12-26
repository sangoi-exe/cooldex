#!/usr/bin/env python3
"""Unit tests for the deterministic Cargo validation planner."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import queue
import signal
import subprocess
import sys
import tempfile
import threading
import textwrap
import time
import tomllib
import unittest
from dataclasses import replace
from pathlib import Path
from unittest import mock

# Merge-safety anchor: these tests protect cargo-validate planner selection,
# platform-accounted manifest/receipt execution semantics, native-Windows
# bootstrap projection, and deterministic identities without compiling Rust.

REPO_ROOT = Path(__file__).resolve().parents[1]
PLANNER = REPO_ROOT / "scripts" / "cargo-validate.py"
PRODUCTION_CONFIG = REPO_ROOT / "scripts" / "cargo-validation.toml"


def load_planner_module() -> object:
    spec = importlib.util.spec_from_file_location("cargo_validate_under_test", PLANNER)
    if spec is None or spec.loader is None:
        raise AssertionError(f"failed to load planner module from {PLANNER}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


class CargoValidateTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory(prefix="cargo-validate-tests.")
        self.repo_root = Path(self.temp_dir.name)
        package_roots = {
            "codex-analytics": "analytics",
            "codex-agent-message-board-client": "agent-message-board-client",
            "codex-agent-message-board-extension": "ext/agent-message-board",
            "codex-ansi-escape": "ansi-escape",
            "codex-app-server": "app-server",
            "codex-app-server-protocol": "app-server-protocol",
            "codex-app-server-transport": "app-server-transport",
            "codex-async-utils": "async-utils",
            "codex-attachment-store": "attachment-store",
            "codex-aws-auth": "aws-auth",
            "codex-backend-client": "backend-client",
            "codex-build-info": "build-info",
            "codex-bwrap": "bwrap",
            "codex-chatgpt": "chatgpt",
            "codex-cli": "cli",
            "codex-cloud-config": "cloud-config",
            "codex-collaboration-mode-templates": "collaboration-mode-templates",
            "codex-computer-use-extension": "ext/computer-use",
            "codex-config": "config",
            "codex-config-schema": "config-schema",
            "codex-core": "core",
            "codex-core-plugin-common": "core-plugin-common",
            "codex-diagnostics": "diagnostics",
            "codex-direct-tool-timing": "direct-tool-timing",
            "codex-code-mode-host": "code-mode-host",
            "codex-code-mode-protocol": "code-mode-protocol",
            "codex-code-mode-runtime": "code-mode-runtime",
            "codex-backend-openapi-models": "codex-backend-openapi-models",
            "codex-exec-server-cli": "exec-server-cli",
            "codex-exec-server-protocol": "exec-server-protocol",
            "codex-extension-items": "ext/items",
            "codex-features": "features",
            "codex-feedback": "feedback",
            "codex-file-search": "file-search",
            "codex-file-system": "file-system",
            "codex-file-watcher": "file-watcher",
            "codex-git-attribution": "ext/git-attribution",
            "codex-git-utils": "git-utils",
            "codex-guardian-context": "guardian-context",
            "codex-guardian-reviewer": "ext/guardian-reviewer",
            "codex-guardian-v3": "ext/guardian-v3",
            "codex-history": "history",
            "codex-history-notes-extension": "ext/history-notes",
            "codex-hooks": "hooks",
            "codex-http-client": "http-client",
            "codex-install-context": "install-context",
            "codex-keyring-store": "keyring-store",
            "codex-linux-sandbox": "linux-sandbox",
            "codex-login": "login",
            "codex-mcp": "codex-mcp",
            "codex-memories-read": "memories/read",
            "codex-message-board": "message-board",
            "codex-message-board-mcp": "message-board-mcp",
            "codex-message-history": "message-history",
            "codex-mermaid": "mermaid",
            "codex-model-provider": "model-provider",
            "codex-models-manager": "models-manager",
            "codex-multi-env-copy-file": "ext/multi-env-copy-file",
            "codex-mxc-sandbox": "mxc-sandbox",
            "codex-otel-trace-websocket": "otel-trace-websocket",
            "codex-plugin-host": "plugin-host",
            "codex-prompts": "prompts",
            "codex-protocol": "protocol",
            "codex-queue-extension": "ext/queue",
            "codex-realtime-webrtc": "realtime-webrtc",
            "codex-responses-api-proxy": "responses-api-proxy",
            "codex-rmcp-client": "rmcp-client",
            "codex-runtime-agent-instance": "runtime-agent-instance",
            "codex-sandboxing": "sandboxing",
            "codex-secrets": "secrets",
            "codex-skills": "skills",
            "codex-test-binary-support": "test-binary-support",
            "codex-terminal-detection": "terminal-detection",
            "codex-tcp-tunnel": "tcp-tunnel",
            "codex-tools": "tools",
            "codex-tui": "tui",
            "codex-unmapped-fixture": "unmapped-fixture",
            "codex-uds": "uds",
            "codex-user-verification": "user-verification",
            "codex-utils-absolute-path": "utils/absolute-path",
            "codex-utils-audio": "utils/audio",
            "codex-utils-cache": "utils/cache",
            "codex-utils-cargo-bin": "utils/cargo-bin",
            "codex-utils-critical-path": "utils/critical-path",
            "codex-utils-fuzzy-match": "utils/fuzzy-match",
            "codex-utils-git-discovery": "utils/git-discovery",
            "codex-utils-head-tail-buffer": "utils/head-tail-buffer",
            "codex-utils-image": "utils/image",
            "codex-utils-path": "utils/path-utils",
            "codex-utils-process": "utils/process",
            "codex-utils-pty": "utils/pty",
            "codex-utils-redacted-string": "utils/redacted-string",
            "codex-utils-sandbox-summary": "utils/sandbox-summary",
            "codex-utils-sleep-inhibitor": "utils/sleep-inhibitor",
            "codex-utils-stream-parser": "utils/stream-parser",
            "codex-utils-string": "utils/string",
            "codex-v8-poc": "v8-poc",
            "codex-voice-host": "voice-host",
            "codex-websocket-client": "websocket-client",
            "codex-websocket-auth": "websocket-auth",
            "codex-windows-sandbox": "windows-sandbox-rs",
            "codex-windows-sandbox-service": "windows-sandbox-service",
            "codex-wpp-server": "wpp-server",
            "codex-workload-identity": "workload-identity",
            "codex-worktree": "worktree",
        }
        packages = []
        for package_name, package_root in package_roots.items():
            manifest_path = self.repo_root / "codex-rs" / package_root / "Cargo.toml"
            manifest_path.parent.mkdir(parents=True, exist_ok=True)
            manifest_path.write_text(f'[package]\nname = "{package_name}"\n')
            packages.append(
                {
                    "name": package_name,
                    "manifest_path": str(manifest_path),
                    "targets": [
                        {
                            "test": True,
                            "doctest": package_name
                            not in {
                                "codex-ansi-escape",
                                "codex-computer-use-extension",
                                "codex-diagnostics",
                                "codex-direct-tool-timing",
                                "codex-file-search",
                                "codex-file-watcher",
                                "codex-git-attribution",
                                "codex-message-board",
                                "codex-prompts",
                                "codex-responses-api-proxy",
                                "codex-runtime-agent-instance",
                                "codex-utils-critical-path",
                                "codex-utils-sleep-inhibitor",
                                "codex-utils-stream-parser",
                                "codex-wpp-server",
                            },
                        }
                    ],
                }
            )
            if package_name == "codex-chatgpt":
                packages[-1]["targets"] = [
                    {"kind": ["lib"], "test": True, "doctest": False},
                    {"kind": ["test"], "name": "all", "test": True, "doctest": False},
                ]
            elif package_name in {"codex-file-search", "codex-responses-api-proxy"}:
                packages[-1]["targets"][0]["kind"] = ["lib"]
                packages[-1]["targets"].append(
                    {"kind": ["bin"], "test": True, "doctest": False}
                )
            elif package_name == "codex-multi-env-copy-file":
                packages[-1]["targets"] = [
                    {"kind": ["lib"], "test": False, "doctest": False},
                    {"kind": ["test"], "test": True, "doctest": False},
                ]
            elif package_name == "codex-message-board-mcp":
                packages[-1]["targets"] = [
                    {"kind": ["lib"], "test": False, "doctest": False},
                    {"kind": ["bin"], "test": False, "doctest": False},
                    {"kind": ["test"], "test": True, "doctest": False},
                ]
            elif package_name in {
                "codex-collaboration-mode-templates",
                "codex-guardian-v3",
                "codex-test-binary-support",
                "codex-utils-redacted-string",
            }:
                packages[-1]["targets"] = [
                    {"kind": ["lib"], "test": False, "doctest": False},
                ]
            elif package_name == "codex-plugin-host":
                packages[-1]["targets"] = [
                    {"kind": ["lib"], "test": False, "doctest": False},
                    {
                        "kind": ["bin"],
                        "name": "codex-plugin-test-helper",
                        "test": False,
                        "doctest": False,
                    },
                    {
                        "kind": ["test"],
                        "name": "process",
                        "test": True,
                        "doctest": False,
                    },
                ]
            elif package_name == "codex-exec-server-cli":
                packages[-1]["targets"] = [
                    {"kind": ["lib"], "test": True, "doctest": False},
                    {
                        "kind": ["bin"],
                        "name": "codex-exec-server",
                        "test": True,
                        "doctest": False,
                    },
                    {
                        "kind": ["test"],
                        "name": "standalone",
                        "test": True,
                        "doctest": False,
                    },
                ]
            elif package_name in {
                "codex-message-history",
                "codex-utils-head-tail-buffer",
                "codex-v8-poc",
            }:
                packages[-1]["targets"] = [
                    {"kind": ["lib"], "test": True, "doctest": False},
                ]

        (self.repo_root / "codex-rs" / "core" / "src" / "config").mkdir(parents=True)
        (self.repo_root / "codex-rs" / "core" / "src" / "config" / "mod.rs").write_text(
            "pub fn config() {}\n"
        )
        (self.repo_root / "codex-rs" / "config-schema" / "src").mkdir(parents=True)
        (self.repo_root / "codex-rs" / "config-schema" / "src" / "main.rs").write_text(
            "fn main() {}\n"
        )
        (self.repo_root / "codex-rs" / "windows-sandbox-rs" / "src").mkdir(parents=True)
        (
            self.repo_root / "codex-rs" / "windows-sandbox-rs" / "src" / "lib.rs"
        ).write_text("pub fn windows_sandbox() {}\n")
        (self.repo_root / "codex-rs" / "core" / "src" / "feature.rs").write_text(
            '#[cfg(feature = "danger")]\npub fn feature_gate() {}\n'
        )
        (self.repo_root / "codex-rs" / "core" / "src" / "feature_all.rs").write_text(
            '#[cfg(all(unix, feature = "danger"))]\npub fn feature_gate() {}\n'
        )
        (self.repo_root / "codex-rs" / "core" / "src" / "feature_any.rs").write_text(
            '#[cfg(any(feature = "a", feature = "b"))]\npub fn feature_gate() {}\n'
        )
        (self.repo_root / "codex-rs" / "core" / "src" / "feature_attr.rs").write_text(
            '#[cfg_attr(feature = "danger", derive(Debug))]\npub struct FeatureGate;\n'
        )
        (self.repo_root / "codex-rs" / "core" / "src" / "feature_macro.rs").write_text(
            'pub fn feature_gate() -> bool { cfg!(feature = "danger") }\n'
        )
        (self.repo_root / "codex-rs" / "tui" / "src").mkdir(parents=True)
        (self.repo_root / "codex-rs" / "tui" / "src" / "app.rs").write_text(
            "pub fn app() {}\n"
        )
        (self.repo_root / "codex-rs" / "models-manager" / "src").mkdir(parents=True)
        (
            self.repo_root / "codex-rs" / "models-manager" / "src" / "manager.rs"
        ).write_text("pub fn manager() {}\n")
        (self.repo_root / "codex-rs" / "unmapped-fixture" / "src").mkdir(parents=True)
        (
            self.repo_root / "codex-rs" / "unmapped-fixture" / "src" / "lib.rs"
        ).write_text("pub fn unmapped_fixture() {}\n")
        (self.repo_root / "codex-rs" / "features" / "src").mkdir(parents=True)
        (self.repo_root / "codex-rs" / "features" / "src" / "lib.rs").write_text(
            "pub fn features() {}\n"
        )
        (self.repo_root / "codex-rs" / "protocol" / "src").mkdir(parents=True)
        (
            self.repo_root / "codex-rs" / "protocol" / "src" / "permissions.rs"
        ).write_text("pub fn permissions() {}\n")
        (self.repo_root / "codex-rs" / "app-server-transport" / "src").mkdir(
            parents=True
        )
        (
            self.repo_root / "codex-rs" / "app-server-transport" / "src" / "lib.rs"
        ).write_text("pub fn transport() {}\n")
        (self.repo_root / "codex-rs" / "cloud-config" / "src").mkdir(parents=True)
        (self.repo_root / "codex-rs" / "cloud-config" / "src" / "lib.rs").write_text(
            "pub fn cloud_config() {}\n"
        )
        (self.repo_root / "codex-rs" / "chatgpt" / "src").mkdir(parents=True)
        (self.repo_root / "codex-rs" / "chatgpt" / "src" / "lib.rs").write_text(
            "pub fn chatgpt() {}\n"
        )
        (self.repo_root / "codex-rs" / "chatgpt" / "README.md").write_text(
            "# ChatGPT\n"
        )
        (self.repo_root / "codex-rs" / "tools" / "src").mkdir(parents=True)
        (self.repo_root / "codex-rs" / "tools" / "src" / "tool_config.rs").write_text(
            "pub fn tool_config() {}\n"
        )
        (self.repo_root / "codex-rs" / "analytics" / "src").mkdir(parents=True)
        (self.repo_root / "codex-rs" / "analytics" / "src" / "reducer.rs").write_text(
            "pub fn reducer() {}\n"
        )
        (self.repo_root / "codex-rs" / "codex-mcp" / "src" / "mcp").mkdir(parents=True)
        (
            self.repo_root / "codex-rs" / "codex-mcp" / "src" / "mcp" / "mod.rs"
        ).write_text("pub fn mcp() {}\n")
        (self.repo_root / "codex-rs" / "file-system" / "src").mkdir(parents=True)
        (self.repo_root / "codex-rs" / "file-system" / "src" / "lib.rs").write_text(
            "pub fn file_system() {}\n"
        )
        (self.repo_root / "codex-rs" / "test-binary-support" / "lib.rs").write_text(
            "pub fn configure() {}\n"
        )
        production_runtime = tomllib.loads(
            PRODUCTION_CONFIG.read_text(encoding="utf-8")
        )["windows_runtime"]
        (self.repo_root / "codex-rs" / "Cargo.lock").write_text(
            "version = 4\n\n[[package]]\n"
            'name = "v8"\n'
            f'version = "{production_runtime["v8_version"]}"\n'
        )
        (self.repo_root / "codex-rs" / "rust-toolchain.toml").write_text(
            (REPO_ROOT / "codex-rs" / "rust-toolchain.toml").read_text(
                encoding="utf-8"
            ),
            encoding="utf-8",
        )
        self.metadata_path = self.repo_root / "metadata.json"
        self.metadata_path.write_text(json.dumps({"packages": packages}))

    def tearDown(self) -> None:
        self.temp_dir.cleanup()

    def run_planner(
        self, *args: str, check: bool = True, env: dict[str, str] | None = None
    ) -> subprocess.CompletedProcess[str]:
        process_env = os.environ.copy() if env is None else env.copy()
        if env is None:
            process_env.setdefault("WSL_DISTRO_NAME", "cargo-validate-test-distro")
        process = subprocess.run(
            [sys.executable, str(PLANNER), *args],
            cwd=REPO_ROOT,
            env=process_env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
        if check and process.returncode != 0:
            self.fail(
                f"planner failed: {process.returncode}\nSTDOUT:\n{process.stdout}\nSTDERR:\n{process.stderr}"
            )
        return process

    def plan_json(
        self, *args: str, receipt_dir: Path | None = None
    ) -> dict[str, object]:
        return self.action_json("plan", *args, receipt_dir=receipt_dir)

    def action_json(
        self, action: str, *args: str, receipt_dir: Path | None = None
    ) -> dict[str, object]:
        receipt_args = (
            ["--no-receipt"]
            if receipt_dir is None
            else ["--receipt-dir", str(receipt_dir)]
        )
        process = self.run_planner(
            action,
            "--json",
            *receipt_args,
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            *args,
        )
        return json.loads(process.stdout)

    def command_lines(self, plan: dict[str, object]) -> list[list[str]]:
        return [command["argv"] for command in plan["commands"]]  # type: ignore[index]

    def command_for_argv(
        self, plan: dict[str, object], argv: list[str]
    ) -> dict[str, object]:
        for command in plan["commands"]:  # type: ignore[index]
            if command["argv"] == argv:
                return command
        self.fail(f"missing command argv: {argv}")

    def windows_nextest_profile(
        self, *, jobs: int | None = None, test_threads: int | None = None
    ) -> dict[str, object]:
        profile = dict(
            tomllib.loads(PRODUCTION_CONFIG.read_text(encoding="utf-8"))[
                "resource_profiles"
            ]["windows_nextest"]
        )
        if jobs is not None:
            for field_name in (
                "cargo_jobs_min",
                "cargo_jobs_max",
                "cargo_jobs_hard_max",
                "cargo_jobs_low_disk_max",
            ):
                profile[field_name] = jobs
        if test_threads is not None:
            for field_name in ("test_threads", "low_disk_test_threads_max"):
                profile[field_name] = test_threads
        return profile

    def windows_runtime_config(
        self, *, workflow_namespace: str = "cw"
    ) -> dict[str, object]:
        runtime = dict(
            tomllib.loads(PRODUCTION_CONFIG.read_text(encoding="utf-8"))[
                "windows_runtime"
            ]
        )
        runtime["workflow_namespace"] = workflow_namespace
        return runtime

    def manifest_config(
        self, command: dict[str, object] | None = None
    ) -> dict[str, object]:
        config: dict[str, object] = {
            "schema_version": 1,
            "defaults": {
                "standard_mode": "standard",
                "unknown_rust_path_policy": "disabled",
                "workspace_features_policy": "deny-routine-all-features",
            },
            "resource_profiles": {
                "windows_nextest": self.windows_nextest_profile(),
            },
            "windows_runtime": self.windows_runtime_config(),
        }
        if command is not None:
            config["commands"] = {"fixture": command}
        return config

    def windows_runtime_manifest(self, planner: object) -> dict[str, object]:
        return planner.project_windows_runtime(
            self.manifest_config(),
            self.repo_root,
            environ={"WSL_DISTRO_NAME": "cargo-validate-test-distro"},
        )

    def windows_workspace_aggregate_argv(self) -> list[str]:
        planner = load_planner_module()
        config = planner.load_config(PRODUCTION_CONFIG)
        return planner.windows_nextest_workspace_argv(
            config["commands"]["windows-nextest-workspace"]
        )

    def windows_aggregate_command(self, planner: object) -> object:
        return planner.CommandEntry(
            argv=tuple(self.windows_workspace_aggregate_argv()),
            reason="Windows aggregate fixture",
            kind="windows-nextest-workspace",
            platform="windows",
            executor="powershell",
            classification="platform-neutral-test",
            artifact_policy="ephemeral-codex-exe",
            resource_profile="windows_nextest",
            fingerprint="f" * 64,
            job_contract_digest="j" * 64,
        )

    def exclusion_command(self, planner: object, classification: str) -> object:
        return planner.CommandEntry(
            argv=(),
            reason=f"{classification} fixture",
            kind=classification,
            platform=None,
            executor=None,
            classification=classification,
        )

    def windows_verification_plan(
        self,
        planner: object,
        commands: list[object],
        receipt_dir: Path | None,
    ) -> object:
        return planner.Plan(
            action="verify",
            stage="validation",
            mode="full",
            files=["fixture.txt"],
            selected_packages=[],
            selected_surfaces=[],
            flags=[],
            warnings=[],
            commands=commands,
            manual=[],
            receipt_dir=receipt_dir,
            telemetry_level="full",
            candidate_identity={"head": None, "merge_head": None, "index_tree": None},
            windows_runtime=self.windows_runtime_manifest(planner),
        )

    def write_windows_manifest_fixture(self, planner: object, plan: object) -> Path:
        helper_path = self.repo_root / "scripts" / "cargo-validate-windows.ps1"
        helper_path.parent.mkdir(parents=True, exist_ok=True)
        helper_path.write_text("# fixture helper\n")
        planner.write_plan_receipt(plan, self.repo_root)
        self.assertIsNotNone(plan.receipt_dir)
        manifest_path = plan.receipt_dir / "last-plan.json"
        self.assertTrue(manifest_path.is_file())
        return manifest_path

    def write_windows_executor_tools(
        self,
        *,
        summary_line: str,
        exit_code: int = 0,
        wslpath_exit_code: int = 0,
    ) -> tuple[Path, Path, Path, Path, Path]:
        tool_dir = self.repo_root / "windows-executor-tools"
        tool_dir.mkdir(exist_ok=True)
        pwsh_argv_path = self.repo_root / "pwsh-argv.json"
        wslpath_argv_path = self.repo_root / "wslpath-argv.jsonl"
        cargo_marker_path = self.repo_root / "cargo-was-invoked.txt"
        pwsh_path = self.repo_root / "PowerShell 7" / "pwsh.exe"
        pwsh_path.parent.mkdir(exist_ok=True)
        wslpath_path = tool_dir / "wslpath"
        cargo_path = tool_dir / "cargo"

        pwsh_path.write_text(
            "#!" + sys.executable + "\n"
            "import json\n"
            "import sys\n"
            "from pathlib import Path\n"
            f"Path({str(pwsh_argv_path)!r}).write_text(json.dumps(sys.argv[1:]))\n"
            f"print({summary_line!r})\n"
            f"raise SystemExit({exit_code})\n"
        )
        wslpath_path.write_text(
            "#!" + sys.executable + "\n"
            "import json\n"
            "import sys\n"
            "from pathlib import Path\n"
            f"log_path = Path({str(wslpath_argv_path)!r})\n"
            "with log_path.open('a', encoding='utf-8') as log_file:\n"
            "    log_file.write(json.dumps(sys.argv[1:]) + '\\n')\n"
            f"if {wslpath_exit_code} != 0:\n"
            "    print('fixture wslpath failure', file=sys.stderr)\n"
            f"    raise SystemExit({wslpath_exit_code})\n"
            "if len(sys.argv) != 3 or sys.argv[1] != '-w':\n"
            "    raise SystemExit(99)\n"
            "print('WINPATH:' + sys.argv[2])\n"
        )
        cargo_path.write_text(
            "#!" + sys.executable + "\n"
            "from pathlib import Path\n"
            f"Path({str(cargo_marker_path)!r}).write_text('direct cargo invocation')\n"
            "raise SystemExit(99)\n"
        )
        for path in (pwsh_path, wslpath_path, cargo_path):
            path.chmod(0o755)
        return pwsh_path, tool_dir, pwsh_argv_path, wslpath_argv_path, cargo_marker_path

    def windows_fixture_path(self, tool_dir: Path) -> str:
        return f"{tool_dir}{os.pathsep}{os.environ['PATH']}"

    def test_plan_help_works_without_codex_repo_root_env(self) -> None:
        env = os.environ.copy()
        env.pop("CODEX_REPO_ROOT", None)

        process = subprocess.run(
            [sys.executable, str(PLANNER), "plan", "--help"],
            cwd=REPO_ROOT,
            env=env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )

        self.assertEqual(
            process.returncode,
            0,
            msg=(
                f"plan --help should succeed without CODEX_REPO_ROOT\n"
                f"STDOUT:\n{process.stdout}\nSTDERR:\n{process.stderr}"
            ),
        )
        self.assertIn("usage:", process.stdout)

    def init_git_repo(self) -> None:
        subprocess.run(
            ["git", "init"],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )
        subprocess.run(
            ["git", "checkout", "-B", "main"],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )
        subprocess.run(
            ["git", "config", "user.name", "Test"],
            cwd=self.repo_root,
            check=True,
        )
        subprocess.run(
            ["git", "config", "user.email", "test@example.com"],
            cwd=self.repo_root,
            check=True,
        )

    def commit_all(self, message: str) -> str:
        subprocess.run(["git", "add", "-A"], cwd=self.repo_root, check=True)
        subprocess.run(
            ["git", "commit", "-m", message],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )
        process = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=self.repo_root,
            text=True,
            stdout=subprocess.PIPE,
            check=True,
        )
        return process.stdout.strip()

    def test_commit_selector_uses_non_merge_commit_changed_files(self) -> None:
        self.init_git_repo()
        self.commit_all("initial")
        config_path = self.repo_root / "codex-rs" / "core" / "src" / "config" / "mod.rs"
        config_path.write_text("pub fn config() { let value = 1; }\n")
        self.commit_all("update core config")

        plan = self.plan_json("--commit", "HEAD", "--mode", "standard")

        self.assertEqual(["codex-rs/core/src/config/mod.rs"], plan["changed_files"])
        self.assertIn("codex-core", plan["selected_packages"])
        self.assertIn("cli", plan["selected_surfaces"])

    def test_range_selector_includes_deleted_paths_and_dedupes_files(self) -> None:
        self.init_git_repo()
        base_commit = self.commit_all("initial")
        config_path = self.repo_root / "codex-rs" / "core" / "src" / "config" / "mod.rs"
        config_path.write_text("pub fn config() { let value = 2; }\n")
        deleted_path = self.repo_root / "codex-rs" / "tools" / "src" / "tool_config.rs"
        deleted_path.unlink()
        self.commit_all("update range files")

        plan = self.plan_json(
            "--range",
            f"{base_commit}..HEAD",
            "--file",
            "codex-rs/core/src/config/mod.rs",
            "--mode",
            "standard",
        )

        changed_files = list(plan["changed_files"])  # type: ignore[arg-type]
        self.assertEqual(1, changed_files.count("codex-rs/core/src/config/mod.rs"))
        self.assertIn("codex-rs/tools/src/tool_config.rs", changed_files)
        self.assertIn("codex-core", plan["selected_packages"])
        self.assertIn("codex-tools", plan["selected_packages"])

    def test_range_selector_ignores_non_feature_cfg_and_feature_field(self) -> None:
        self.init_git_repo()
        config_manager_path = (
            self.repo_root / "codex-rs" / "app-server" / "src" / "config_manager.rs"
        )
        config_manager_path.parent.mkdir(parents=True, exist_ok=True)
        config_manager_path.write_text("pub fn config_name() {}\n")
        base_commit = self.commit_all("initial")
        config_manager_path.write_text(
            textwrap.dedent(
                """\
                #[cfg(test)]
                mod tests {
                    #[test]
                    fn records_config_name() {}
                }

                pub fn config_name(name: &str) {
                    tracing::debug!(feature = name);
                }
                """
            )
        )
        self.commit_all("update config manager")

        plan = self.plan_json(
            "--range",
            f"{base_commit}..HEAD",
            "--mode",
            "standard",
        )

        self.assertEqual(
            ["codex-rs/app-server/src/config_manager.rs"], plan["changed_files"]
        )
        self.assertIn("codex-app-server", plan["selected_packages"])

    def test_commit_selector_rejects_merge_commits(self) -> None:
        self.init_git_repo()
        self.commit_all("initial")
        subprocess.run(
            ["git", "checkout", "-b", "side"], cwd=self.repo_root, check=True
        )
        tui_path = self.repo_root / "codex-rs" / "tui" / "src" / "app.rs"
        tui_path.write_text("pub fn app() { let value = 1; }\n")
        self.commit_all("side update")
        subprocess.run(["git", "checkout", "main"], cwd=self.repo_root, check=True)
        config_path = self.repo_root / "codex-rs" / "core" / "src" / "config" / "mod.rs"
        config_path.write_text("pub fn config() { let value = 3; }\n")
        self.commit_all("main update")
        subprocess.run(
            ["git", "merge", "--no-ff", "side", "-m", "merge side"],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )

        process = self.run_planner(
            "plan",
            "--commit",
            "HEAD",
            "--mode",
            "standard",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )

        self.assertNotEqual(0, process.returncode)
        self.assertIn("resolves to a merge commit", process.stderr)
        self.assertIn("--range <base>..HEAD", process.stderr)

    def test_invalid_range_selector_fails_loud(self) -> None:
        self.init_git_repo()
        self.commit_all("initial")

        process = self.run_planner(
            "plan",
            "--range",
            "missing-base..HEAD",
            "--mode",
            "standard",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )

        self.assertNotEqual(0, process.returncode)
        self.assertIn("command failed", process.stderr)
        self.assertIn("git diff --name-status missing-base..HEAD", process.stderr)

    def test_revision_selectors_accept_committed_deleted_package(self) -> None:
        deleted_manifest = (
            self.repo_root / "codex-rs" / "deleted-package" / "Cargo.toml"
        )
        deleted_source = (
            self.repo_root / "codex-rs" / "deleted-package" / "src" / "lib.rs"
        )
        deleted_source.parent.mkdir(parents=True)
        deleted_manifest.write_text('[package]\nname = "codex-deleted-package"\n')
        deleted_source.write_text("pub fn deleted_package() {}\n")
        self.init_git_repo()
        base_commit = self.commit_all("add deleted package")
        deleted_source.unlink()
        deleted_manifest.unlink()
        deletion_commit = self.commit_all("delete package")
        expected_files = [
            "codex-rs/deleted-package/Cargo.toml",
            "codex-rs/deleted-package/src/lib.rs",
        ]
        selector_cases = {
            "range": ["--range", f"{base_commit}..{deletion_commit}"],
            "commit": ["--commit", deletion_commit],
            "overlapping_range_and_commit": [
                "--range",
                f"{base_commit}..{deletion_commit}",
                "--commit",
                deletion_commit,
            ],
        }

        for case_name, selectors in selector_cases.items():
            with self.subTest(case_name):
                plan = self.action_json("prep-plan", *selectors, "--mode", "standard")
                commands = self.command_lines(plan)

                self.assertEqual(expected_files, plan["changed_files"])
                self.assertEqual(
                    1,
                    list(plan["changed_files"]).count(expected_files[0]),
                )
                self.assertEqual(
                    1,
                    list(plan["changed_files"]).count(expected_files[1]),
                )
                self.assertIn("rust_source", plan["flags"])
                self.assertIn("manifest_changed", plan["flags"])
                self.assertIn(["just", "fmt"], commands)
                self.assertIn(["just", "bazel-lock-update"], commands)
                self.assertNotIn("codex-deleted-package", plan["selected_packages"])

    def test_deleted_revision_provenance_does_not_override_readd_or_explicit_file(
        self,
    ) -> None:
        readded_path = (
            self.repo_root / "codex-rs" / "readded-package" / "src" / "lib.rs"
        )
        explicit_path = (
            self.repo_root / "codex-rs" / "explicit-package" / "src" / "lib.rs"
        )
        readded_path.parent.mkdir(parents=True)
        explicit_path.parent.mkdir(parents=True)
        readded_path.write_text("pub fn original_readded() {}\n")
        explicit_path.write_text("pub fn original_explicit() {}\n")
        self.init_git_repo()
        base_commit = self.commit_all("add unowned paths")
        readded_path.unlink()
        explicit_path.unlink()
        deletion_commit = self.commit_all("delete unowned paths")
        readded_path.write_text("pub fn readded() {}\n")
        readd_commit = self.commit_all("readd unowned path")

        selector_cases = {
            "revision_readd": [
                "--range",
                f"{base_commit}..{deletion_commit}",
                "--commit",
                readd_commit,
            ],
            "explicit_absent_path": [
                "--range",
                f"{base_commit}..{deletion_commit}",
                "--file",
                "codex-rs/explicit-package/src/lib.rs",
            ],
        }

        for case_name, selectors in selector_cases.items():
            with self.subTest(case_name):
                process = self.run_planner(
                    "prep-plan",
                    *selectors,
                    "--mode",
                    "standard",
                    "--no-receipt",
                    "--repo-root",
                    str(self.repo_root),
                    "--metadata-json",
                    str(self.metadata_path),
                    "--config",
                    str(PRODUCTION_CONFIG),
                    check=False,
                )

                self.assertNotEqual(0, process.returncode)
                self.assertIn("not owned by a Cargo workspace package", process.stderr)

    def test_revision_name_status_parser_handles_scored_renames_copies_and_malformed_records(
        self,
    ) -> None:
        planner = load_planner_module()

        selections = planner.parse_revision_name_status(
            "R082\told.rs\tnew.rs\n"
            "C100\tsource.rs\tcopy.rs\n"
            "D\tdeleted.rs\n"
            "M\tmodified.rs\n",
            self.repo_root,
        )

        self.assertEqual(
            [
                ("new.rs", False),
                ("copy.rs", False),
                ("deleted.rs", True),
                ("modified.rs", False),
            ],
            [(selection.path, selection.deleted) for selection in selections],
        )
        malformed_outputs = [
            "X\tunknown.rs\n",
            "R100\told.rs\n",
            "Rabc\told.rs\tnew.rs\n",
            "M\tmodified.rs\textra.rs\n",
        ]
        for output in malformed_outputs:
            with self.subTest(output=output):
                with self.assertRaises(planner.PlannerError):
                    planner.parse_revision_name_status(output, self.repo_root)

    def test_config_path_selects_core_schema_and_cli_surface(self) -> None:
        plan = self.plan_json(
            "--file", "codex-rs/core/src/config/mod.rs", "--mode", "standard"
        )
        commands = self.command_lines(plan)
        self.assertEqual("full", plan["telemetry_level"])
        self.assertIn("codex-core", plan["selected_packages"])
        self.assertIn("cli", plan["selected_surfaces"])
        self.assertEqual([], plan["warnings"])
        self.assertNotIn(["just", "fmt"], commands)
        self.assertNotIn(["just", "write-config-schema"], commands)
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-cli",
                "--bin",
                "codex",
            ],
            commands,
        )
        prep_plan = self.action_json(
            "prep-plan",
            "--file",
            "codex-rs/core/src/config/mod.rs",
            "--mode",
            "standard",
        )
        prep_commands = self.command_lines(prep_plan)
        self.assertEqual("prep", prep_plan["stage"])
        self.assertIn(["just", "fmt"], prep_commands)
        self.assertIn(["just", "write-config-schema"], prep_commands)
        self.assertNotIn(
            ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-core"],
            prep_commands,
        )
        self.assertLess(
            prep_commands.index(["just", "fmt"]),
            prep_commands.index(["just", "write-config-schema"]),
        )
        self.assertNotIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "test",
                "-p",
                "codex-core",
                "--",
                "--test-threads=4",
            ],
            commands,
        )
        check_command = self.command_for_argv(
            plan, ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-core"]
        )
        self.assertEqual("check", check_command["env"]["CARGO_GUARD_RESOURCE_PROFILE"])  # type: ignore[index]
        windows_command = next(
            command
            for command in plan["commands"]  # type: ignore[index]
            if command["kind"] == "windows-nextest-packages"
        )
        self.assertEqual(
            [
                "codex-core",
                "codex-cli",
                "codex-code-mode-host",
                "codex-rmcp-client",
                "codex-message-board-mcp",
            ],
            [
                package
                for flag, package in zip(
                    windows_command["argv"], windows_command["argv"][1:]
                )
                if flag == "-p"
            ],
        )

    def test_v8_packages_use_host_artifacts_for_generated_cargo_rungs(
        self,
    ) -> None:
        planner = load_planner_module()
        config = planner.load_config(PRODUCTION_CONFIG)
        config["path_rules"].append(
            {
                "patterns": [
                    "codex-rs/code-mode-host/**",
                    "codex-rs/code-mode-runtime/**",
                ],
                "flags": ["runtime"],
            }
        )
        plan = planner.build_plan(
            action="plan",
            stage="validation",
            mode="strict",
            files=[
                "codex-rs/code-mode-host/src/lib.rs",
                "codex-rs/code-mode-runtime/src/service.rs",
                "codex-rs/core/src/config/mod.rs",
                "codex-rs/v8-poc/src/lib.rs",
            ],
            explicit_surfaces=[],
            repo_root=self.repo_root,
            config=config,
            packages=planner.load_metadata(self.repo_root, self.metadata_path),
            receipt_dir=None,
            telemetry_level="full",
        ).to_json()
        commands = self.command_lines(plan)

        for package in (
            "codex-code-mode-host",
            "codex-code-mode-runtime",
            "codex-v8-poc",
        ):
            for argv in (
                ["./scripts/cargo-guard.sh", "cargo", "check", "-p", package],
            ):
                with self.subTest(package=package, argv=argv):
                    command = self.command_for_argv(plan, argv)
                    self.assertEqual("host", command["codex_v8_target"])

            clippy_argv = [
                "./scripts/cargo-guard.sh",
                "cargo",
                "clippy",
                "-p",
                package,
                "--",
                "-D",
                "warnings",
            ]
            clippy_command = self.command_for_argv(plan, clippy_argv)
            self.assertEqual(
                {
                    "kind": "clippy-strict",
                    "resource_profile": "clippy",
                    "codex_v8_target": "host",
                },
                {
                    key: clippy_command[key]
                    for key in ("kind", "resource_profile", "codex_v8_target")
                },
            )

        self.assertIn(["just", "clippy-strict", "-p", "codex-core"], commands)
        windows_command = next(
            command
            for command in plan["commands"]  # type: ignore[index]
            if command["kind"] == "windows-nextest-packages"
        )
        self.assertEqual(
            [
                "codex-code-mode-host",
                "codex-code-mode-runtime",
                "codex-core",
                "codex-v8-poc",
                "codex-cli",
                "codex-rmcp-client",
                "codex-message-board-mcp",
            ],
            [
                package
                for flag, package in zip(
                    windows_command["argv"], windows_command["argv"][1:]
                )
                if flag == "-p"
            ],
        )
        self.assertEqual(
            ["--features", "codex-v8-poc/sandbox"], windows_command["argv"][-2:]
        )
        for cargo_args in (
            ["check", "-p", "codex-v8-poc", "--tests"],
            ["test", "-p", "codex-v8-poc", "--no-run"],
            ["test", "-p", "codex-v8-poc", "--no-fail-fast"],
        ):
            self.assertNotIn(
                ["./scripts/cargo-guard.sh", "cargo", *cargo_args], commands
            )

    def test_config_schema_generator_path_has_explicit_strict_and_prep_ownership(
        self,
    ) -> None:
        source_path = "codex-rs/config-schema/src/main.rs"
        plan = self.plan_json("--file", source_path, "--mode", "strict")
        commands = self.command_lines(plan)

        self.assertEqual([], plan["warnings"])
        self.assertEqual(["codex-config-schema"], plan["selected_packages"])
        self.assertEqual(["config_schema"], plan["selected_surfaces"])
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-config-schema",
            ],
            commands,
        )
        self.assertIn(["just", "clippy-strict", "-p", "codex-config-schema"], commands)
        self.assertNotIn(["just", "write-config-schema"], commands)

        prep_plan = self.action_json(
            "prep-plan", "--file", source_path, "--mode", "strict"
        )
        prep_commands = self.command_lines(prep_plan)

        self.assertEqual("prep", prep_plan["stage"])
        self.assertEqual([], prep_plan["warnings"])
        self.assertEqual(["codex-config-schema"], prep_plan["selected_packages"])
        self.assertEqual(["config_schema"], prep_plan["selected_surfaces"])
        self.assertEqual(
            [["just", "fmt"], ["just", "write-config-schema"]], prep_commands
        )

    def test_runtime_selection_uses_native_nextest_packages_and_binary_prerequisites(
        self,
    ) -> None:
        planner = load_planner_module()
        config = planner.load_config(PRODUCTION_CONFIG)
        workspace_argv = config["commands"]["windows-nextest-workspace"]["argv"]
        filter_expression = workspace_argv[workspace_argv.index("-E") + 1]
        cases = (
            (
                "codex-rs/app-server/tests/common/test_app_server.rs",
                "codex-app-server",
                ["codex-code-mode-host", "codex-rmcp-client", "codex-cli"],
                False,
            ),
            (
                "codex-rs/core/tests/suite/scenarios_agent_message_board_http.rs",
                "codex-core",
                [
                    "codex-cli",
                    "codex-code-mode-host",
                    "codex-rmcp-client",
                    "codex-message-board-mcp",
                ],
                False,
            ),
            (
                "codex-rs/ext/multi-env-copy-file/tests/copy_file.rs",
                "codex-multi-env-copy-file",
                ["codex-cli"],
                False,
            ),
            (
                "codex-rs/plugin-host/tests/process.rs",
                "codex-plugin-host",
                [],
                True,
            ),
            (
                "codex-rs/exec-server-cli/tests/standalone.rs",
                "codex-exec-server-cli",
                [],
                True,
            ),
        )
        for file_path, package_name, prerequisites, wsl_runtime in cases:
            with self.subTest(file_path=file_path):
                plan = self.plan_json("--file", file_path, "--mode", "standard")
                commands = self.command_lines(plan)
                self.assertEqual([package_name], plan["selected_packages"])
                windows_commands = [
                    command
                    for command in plan["commands"]  # type: ignore[index]
                    if command["kind"] == "windows-nextest-packages"
                ]
                self.assertEqual(1, len(windows_commands))
                windows_argv = windows_commands[0]["argv"]
                self.assertEqual(
                    f"(package({package_name})) & ({filter_expression})",
                    windows_argv[windows_argv.index("-E") + 1],
                )
                self.assertEqual(
                    [package_name, *prerequisites],
                    [
                        package
                        for flag, package in zip(windows_argv, windows_argv[1:])
                        if flag == "-p"
                    ],
                )
                self.assertNotIn("--workspace", windows_argv)
                self.assertNotIn("--exclude", windows_argv)
                for cargo_args in (
                    ["check", "-p", package_name, "--tests"],
                    ["test", "-p", package_name, "--no-run"],
                    ["test", "-p", package_name, "--no-fail-fast"],
                ):
                    assertion = self.assertIn if wsl_runtime else self.assertNotIn
                    assertion(
                        ["./scripts/cargo-guard.sh", "cargo", *cargo_args], commands
                    )
                self.assertIn("windows_runtime", plan)

    def test_multi_env_snapshot_selects_owner_without_changing_full_aggregate(
        self,
    ) -> None:
        snapshot = (
            "codex-rs/ext/multi-env-copy-file/tests/suite/snapshots/"
            "copy_file__suite__transfers__multi_env_copy_file.snap"
        )
        package = "codex-multi-env-copy-file"
        test_filter = "test(copy_file_transfers_between_selected_and_native_executors)"
        plan = self.plan_json(
            "--file", snapshot, "--mode", "standard", "--test-filter", test_filter
        )
        self.assertEqual([snapshot], plan["changed_files"])
        self.assertEqual([package], plan["selected_packages"])
        self.assertEqual(["cli"], plan["selected_surfaces"])
        native = next(
            command
            for command in plan["commands"]
            if command["kind"] == "windows-nextest-packages"
        )
        argv = native["argv"]
        self.assertEqual(
            [package, "codex-cli"],
            [value for flag, value in zip(argv, argv[1:]) if flag == "-p"],
        )
        workspace_argv = self.windows_workspace_aggregate_argv()
        workspace_filter = workspace_argv[workspace_argv.index("-E") + 1]
        self.assertEqual(
            f"(package({package})) & ({workspace_filter}) & ({test_filter})",
            argv[argv.index("-E") + 1],
        )
        full = self.plan_json("--file", snapshot, "--mode", "full")
        self.assertEqual([package], full["selected_packages"])
        native_commands = [
            command
            for command in full["commands"]
            if command["kind"].startswith("windows-nextest-")
        ]
        self.assertEqual(
            ["windows-nextest-workspace"],
            [command["kind"] for command in native_commands],
        )
        self.assertEqual(workspace_argv, native_commands[0]["argv"])

    def test_guard_help_and_plan_forward_native_runtime_focus(self) -> None:
        env = {**os.environ, "WSL_DISTRO_NAME": "cargo-validate-test-distro"}
        for action in ([], ["plan"]):
            with self.subTest(action=action):
                help_result = subprocess.run(
                    [str(REPO_ROOT / "scripts" / "cargo-guard.sh"), *action, "--help"],
                    cwd=REPO_ROOT,
                    env=env,
                    text=True,
                    capture_output=True,
                    check=False,
                )
                self.assertEqual(0, help_result.returncode, help_result.stderr)
                self.assertIn("--test-filter", help_result.stdout)
                self.assertIn("--wsl-test-filter", help_result.stdout)
                self.assertIn("--python-test", help_result.stdout)
                self.assertIn("--lib", help_result.stdout)
        process = subprocess.run(
            [
                str(REPO_ROOT / "scripts" / "cargo-guard.sh"),
                "plan",
                "--json",
                "--no-receipt",
                "--repo-root",
                str(self.repo_root),
                "--metadata-json",
                str(self.metadata_path),
                "--config",
                str(PRODUCTION_CONFIG),
                "--file",
                "codex-rs/core/src/config/mod.rs",
                "--mode",
                "standard",
                "--test-filter",
                "test(=unit::case)",
                "--lib",
            ],
            cwd=REPO_ROOT,
            env=env,
            text=True,
            capture_output=True,
            check=False,
        )
        self.assertEqual(0, process.returncode, process.stderr)
        plan = json.loads(process.stdout)
        native = next(
            command for command in plan["commands"] if command["platform"] == "windows"
        )
        self.assertIn("--lib", native["argv"])
        self.assertTrue(
            native["argv"][native["argv"].index("-E") + 1].endswith(
                " & (test(=unit::case))"
            )
        )

    def test_native_runtime_focus_reaches_frozen_argv_and_preserves_checks(
        self,
    ) -> None:
        file_args = (
            "--file",
            "codex-rs/core/src/config/mod.rs",
            "--file",
            "codex-rs/tui/src/app.rs",
        )
        test_filter = "test(=unit::case) | package(unrelated)"
        for mode in ("standard", "strict"):
            normal = self.plan_json(*file_args, "--mode", mode)
            normal_native = next(
                command
                for command in normal["commands"]
                if command["kind"] == "windows-nextest-packages"
            )
            normal_argv = normal_native["argv"]
            for focus_args in (
                ("--test-filter", test_filter),
                ("--test-filter", test_filter, "--lib"),
            ):
                with self.subTest(mode=mode, focus_args=focus_args):
                    focused = self.plan_json(*file_args, "--mode", mode, *focus_args)
                    native = next(
                        command
                        for command in focused["commands"]
                        if command["kind"] == "windows-nextest-packages"
                    )
                    expected_argv = list(normal_argv)
                    if "--lib" in focus_args:
                        expected_argv.insert(expected_argv.index("-E"), "--lib")
                        for prerequisite in (
                            "codex-cli",
                            "codex-code-mode-host",
                            "codex-rmcp-client",
                            "codex-message-board-mcp",
                        ):
                            index = expected_argv.index(prerequisite)
                            self.assertEqual("-p", expected_argv[index - 1])
                            del expected_argv[index - 1 : index + 1]
                        self.assertIn("library test targets only", native["reason"])
                        self.assertTrue(
                            any(
                                "inspected helper-free" in warning
                                for warning in focused["warnings"]
                            )
                        )
                    if "--test-filter" in focus_args:
                        expected_argv[expected_argv.index("-E") + 1] += (
                            f" & ({test_filter})"
                        )
                        self.assertIn(
                            "intersects affected packages and global exclusions",
                            native["reason"],
                        )
                    self.assertEqual(expected_argv, native["argv"])
                    self.assertIn("--no-fail-fast", native["argv"])
                    self.assertEqual(
                        "fail", native["argv"][native["argv"].index("--no-tests") + 1]
                    )
                    self.assertEqual(
                        normal["selected_packages"], focused["selected_packages"]
                    )
                    self.assertEqual(
                        normal["windows_runtime"], focused["windows_runtime"]
                    )
                    self.assertEqual(
                        [
                            command
                            for command in normal["commands"]
                            if command is not normal_native
                        ],
                        [
                            command
                            for command in focused["commands"]
                            if command is not native
                        ],
                    )
                    self.assertTrue(
                        any(
                            "caller-selected coverage" in warning
                            for warning in focused["warnings"]
                        )
                    )

    def test_library_focus_keeps_selected_package_features_and_exclusions(self) -> None:
        planner = load_planner_module()
        config = planner.load_config(PRODUCTION_CONFIG)
        command = planner.windows_nextest_packages_command(
            config,
            ["codex-app-server", "codex-v8-poc", "codex-bwrap", "codex-voice-host"],
            "fixture",
            [],
            test_filter="all()",
            lib=True,
        )
        self.assertIsNotNone(command)
        self.assertEqual(
            ["codex-app-server", "codex-v8-poc"],
            [
                package
                for flag, package in zip(command.argv, command.argv[1:])
                if flag == "-p"
            ],
        )
        self.assertIn("--lib", command.argv)
        self.assertEqual(("--features", "codex-v8-poc/sandbox"), command.argv[-2:])
        workspace_argv = self.windows_workspace_aggregate_argv()
        workspace_filter = workspace_argv[workspace_argv.index("-E") + 1]
        self.assertEqual(
            f"(package(codex-app-server) | package(codex-v8-poc)) & ({workspace_filter}) & (all())",
            command.argv[command.argv.index("-E") + 1],
        )

    def test_native_runtime_focus_binds_existing_command_and_plan_identity(
        self,
    ) -> None:
        planner = load_planner_module()
        config = planner.load_config(PRODUCTION_CONFIG)
        plans = [
            planner.build_plan(
                action="plan",
                stage="validation",
                mode="standard",
                files=["codex-rs/core/src/config/mod.rs"],
                explicit_surfaces=[],
                repo_root=self.repo_root,
                config=config,
                packages=planner.load_metadata(self.repo_root, self.metadata_path),
                receipt_dir=None,
                telemetry_level="full",
                **focus,
            )
            for focus in (
                {},
                {"test_filter": "test(=unit::first)"},
                {"test_filter": "test(=unit::second)"},
                {"test_filter": "test(=unit::first)", "lib": True},
            )
        ]
        native_commands = [
            next(
                command
                for command in plan.commands
                if command.kind == "windows-nextest-packages"
            )
            for plan in plans
        ]
        self.assertEqual(
            len(plans), len({command.fingerprint for command in native_commands})
        )
        self.assertEqual(
            len(plans),
            len({planner.command_resume_id(command) for command in native_commands}),
        )
        self.assertEqual(
            len(plans), len({planner.plan_resume_id(plan, "tooling") for plan in plans})
        )
        self.assertEqual(
            1, len({command.job_contract_digest for command in native_commands})
        )

    def test_native_runtime_focus_rejects_ignored_or_full_selection(self) -> None:
        cases = (
            (
                "prep-plan",
                "standard",
                "codex-rs/core/src/config/mod.rs",
                "standard or strict validation",
            ),
            (
                "prep",
                "strict",
                "codex-rs/core/src/config/mod.rs",
                "standard or strict validation",
            ),
            (
                "plan",
                "quick",
                "codex-rs/core/src/config/mod.rs",
                "standard or strict validation",
            ),
            (
                "verify",
                "full",
                "codex-rs/core/src/config/mod.rs",
                "standard or strict validation",
            ),
            (
                "plan",
                "standard",
                "scripts/cargo-validate.py",
                "native runtime command in the selected",
            ),
            (
                "plan",
                "standard",
                "codex-rs/linux-sandbox/Cargo.toml",
                "native runtime command in the selected",
            ),
            (
                "plan",
                "strict",
                "codex-rs/voice-host/Cargo.toml",
                "native runtime command in the selected",
            ),
        )
        for action, mode, file_path, error in cases:
            for focus_args in (("--test-filter", "all()"),):
                with self.subTest(
                    action=action, mode=mode, file_path=file_path, focus_args=focus_args
                ):
                    process = self.run_planner(
                        action,
                        "--no-receipt",
                        "--repo-root",
                        str(self.repo_root),
                        "--metadata-json",
                        str(self.metadata_path),
                        "--config",
                        str(PRODUCTION_CONFIG),
                        "--file",
                        file_path,
                        "--mode",
                        mode,
                        *focus_args,
                        check=False,
                    )
                    self.assertEqual(2, process.returncode)
                    self.assertIn(error, process.stderr)
        for test_filter in ("", " \t "):
            with self.subTest(test_filter=test_filter):
                process = self.run_planner(
                    "plan",
                    "--no-receipt",
                    "--repo-root",
                    str(self.repo_root),
                    "--metadata-json",
                    str(self.metadata_path),
                    "--config",
                    str(PRODUCTION_CONFIG),
                    "--file",
                    "codex-rs/core/src/config/mod.rs",
                    "--test-filter",
                    test_filter,
                    check=False,
                )
                self.assertEqual(2, process.returncode)
                self.assertIn("requires a non-empty Nextest expression", process.stderr)

        process = self.run_planner(
            "plan",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            "--file",
            "codex-rs/core/src/config/mod.rs",
            "--lib",
            check=False,
        )
        self.assertEqual(2, process.returncode)
        self.assertIn("--lib requires --test-filter", process.stderr)

    def test_focused_mixed_domains_select_only_requested_runtime_cases(self) -> None:
        file_args = tuple(
            argument
            for file_path in (
                "codex-rs/plugin-host/tests/process.rs",
                "codex-rs/uds/Cargo.toml",
                "codex-rs/linux-sandbox/Cargo.toml",
                "codex-rs/wpp-server/src/browser/adapter.js",
                "scripts/cargo-validate.py",
                "scripts/cargo-guard.sh",
                "scripts/codex_package/v8.py",
            )
            for argument in ("--file", file_path)
        )
        filters = (
            (
                "codex-plugin-host",
                "test(=caller_can_cancel_a_stalled_handshake_and_reap_the_helper)",
            ),
            ("codex-plugin-host", "test(=another_plugin_case)"),
            ("codex-linux-sandbox", "test(=sandbox_case)"),
            ("codex-wpp-server", "test(=wpp_case)"),
        )
        plan = self.plan_json(
            *file_args,
            "--mode",
            "standard",
            "--test-filter",
            "test(=portable_case)",
            *(
                argument
                for pair in filters
                for argument in ("--wsl-test-filter", *pair)
            ),
            "--python-test",
            "validate-tests",
            "CargoValidateTests.test_first",
            "--python-test",
            "codex-v8-tests",
            "FetchCodexV8ArtifactsTest.test_first",
            "--python-test",
            "validate-tests",
            "CargoValidateTests.test_second",
        )
        commands = self.command_lines(plan)
        self.assertIn(
            [
                "python3",
                "scripts/test-cargo-validate.py",
                "CargoValidateTests.test_first",
                "CargoValidateTests.test_second",
            ],
            commands,
        )
        self.assertIn(
            [
                "python3",
                "scripts/codex_package/test_v8.py",
                "FetchCodexV8ArtifactsTest.test_first",
            ],
            commands,
        )
        for omitted in (
            ["python3", "scripts/test-cargo-validate.py"],
            ["python3", "scripts/test-cargo-validate-windows.py"],
            ["python3", "scripts/codex_package/test_v8.py"],
            ["just", "test-cargo-guard"],
        ):
            self.assertNotIn(omitted, commands)
        for package, expression in filters:
            argv = [
                "./scripts/cargo-guard.sh",
                "cargo",
                "nextest",
                "run",
                "-p",
                package,
                "--profile",
                "local-safe",
                "-E",
                expression,
                "--no-tests",
                "fail",
                "--build-jobs",
                "1",
                "--test-threads",
                "1",
            ]
            command = self.command_for_argv(plan, argv)
            self.assertEqual("package_test", command["resource_profile"])
            self.assertEqual(
                os.environ.get("RUST_MIN_STACK") or "8388608",
                command["env"]["RUST_MIN_STACK"],
            )
        for package in (
            "codex-plugin-host",
            "codex-uds",
            "codex-linux-sandbox",
            "codex-wpp-server",
        ):
            for cargo_args in (
                ["check", "-p", package],
                ["check", "-p", package, "--tests"],
                ["test", "-p", package, "--no-run"],
            ):
                self.assertIn(
                    ["./scripts/cargo-guard.sh", "cargo", *cargo_args], commands
                )
            self.assertNotIn(
                [
                    "./scripts/cargo-guard.sh",
                    "cargo",
                    "test",
                    "-p",
                    package,
                    "--no-fail-fast",
                ],
                commands,
            )
        self.assertFalse(
            any(
                argv[:4] == ["./scripts/cargo-guard.sh", "cargo", "nextest", "run"]
                and "codex-uds" in argv
                for argv in commands
            )
        )
        warnings = "\n".join(plan["warnings"])
        for omitted in ("validate-windows-tests", "guard-tests", "codex-uds"):
            self.assertIn(omitted, warnings)
        native = next(
            command
            for command in plan["commands"]
            if command["kind"] == "windows-nextest-packages"
        )
        self.assertIn(
            " & (test(=portable_case))", native["argv"][native["argv"].index("-E") + 1]
        )
        self.assertNotIn("codex-linux-sandbox", native["argv"])
        self.assertNotIn("codex-wpp-server", native["argv"])

    def test_wsl_and_python_focus_do_not_require_or_activate_native(self) -> None:
        for file_args, focus in (
            (
                ("--file", "codex-rs/tui/src/app.rs"),
                ("--wsl-test-filter", "codex-tui", "test(=app::tests::paste_case)"),
            ),
            (
                ("--file", "codex-rs/core/Cargo.toml"),
                ("--wsl-test-filter", "codex-core", "test(=core_case)"),
            ),
            (
                ("--file", "codex-rs/ext/computer-use/src/viewer/index.html"),
                ("--wsl-test-filter", "codex-computer-use-extension", "test(viewer::)"),
            ),
            (
                ("--file", "codex-rs/app-server/src/message_processor.rs"),
                ("--wsl-test-filter", "codex-app-server", "test(=message_case)"),
            ),
            (
                ("--file", "codex-rs/linux-sandbox/Cargo.toml"),
                ("--wsl-test-filter", "codex-linux-sandbox", "test(=sandbox_case)"),
            ),
            (
                ("--file", "codex-rs/app-server/src/whatsapp.rs"),
                ("--wsl-test-filter", "codex-app-server", "test(=whatsapp_case)"),
            ),
            (
                ("--file", "codex-rs/app-server/src/whatsapp/tests.rs"),
                ("--wsl-test-filter", "codex-app-server", "test(=whatsapp_case)"),
            ),
            (
                ("--file", "scripts/cargo-validate.py"),
                ("--python-test", "validate-tests", "CargoValidateTests.test_first"),
            ),
        ):
            with self.subTest(focus=focus):
                with mock.patch.dict(os.environ, {"WSL_DISTRO_NAME": ""}):
                    plan = self.plan_json(*file_args, "--mode", "standard", *focus)
                self.assertNotIn("windows_runtime", plan)
                self.assertFalse(
                    any(
                        command["platform"] == "windows" for command in plan["commands"]
                    )
                )
                self.assertTrue(
                    any("caller-selected" in warning for warning in plan["warnings"])
                )
                if focus[0] == "--wsl-test-filter":
                    expected = [
                        "./scripts/cargo-guard.sh",
                        "cargo",
                        "nextest",
                        "run",
                        "-p",
                        focus[1],
                        "--profile",
                        "local-safe",
                        "-E",
                        focus[2],
                        "--no-tests",
                        "fail",
                        "--build-jobs",
                        "1",
                        "--test-threads",
                        "1",
                    ]
                    self.assertEqual(
                        [expected],
                        [
                            command["argv"]
                            for command in plan["commands"]
                            if command["resource_profile"] == "package_test"
                        ],
                    )
                    if focus[1] == "codex-tui":
                        self.assertFalse(
                            any(
                                command["resource_profile"] in {"check_tests", "test_no_run"}
                                for command in plan["commands"]
                            )
                        )

        unrelated = self.plan_json(
            "--file",
            "codex-rs/app-server/src/message_processor.rs",
            "--mode",
            "standard",
        )
        self.assertTrue(
            any(command["platform"] == "windows" for command in unrelated["commands"])
        )
        self.assertNotIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "test",
                "-p",
                "codex-app-server",
                "--no-fail-fast",
            ],
            self.command_lines(unrelated),
        )

    def test_wpp_paths_select_wsl_runtime_and_not_windows_tests(self) -> None:
        for file_path in (
            "codex-rs/wpp-server/src/lib.rs",
            "codex-rs/wpp-server/src/browser/adapter.js",
            "codex-rs/wpp-server/Cargo.toml",
            "codex-rs/wpp-server/BUILD.bazel",
        ):
            with self.subTest(file_path=file_path):
                plan = self.plan_json(
                    "--file",
                    file_path,
                    "--mode",
                    "strict",
                    "--wsl-test-filter",
                    "codex-wpp-server",
                    "test(=wpp_case)",
                )
                self.assertEqual(["codex-wpp-server"], plan["selected_packages"])
                commands = self.command_lines(plan)
                self.assertTrue(any("test(=wpp_case)" in argv for argv in commands))
                self.assertFalse(
                    any(c["platform"] == "windows" for c in plan["commands"])
                )
                if file_path.endswith(("Cargo.toml", "BUILD.bazel")):
                    self.assertIn(["just", "bazel-lock-check"], commands)

        unfocused = self.plan_json(
            "--file", "codex-rs/wpp-server/src/lib.rs", "--mode", "standard"
        )
        self.assertFalse(any(c["platform"] == "windows" for c in unfocused["commands"]))

    def test_native_only_focus_omits_mapped_wsl_and_configured_suites(self) -> None:
        plan = self.plan_json(
            "--file",
            "codex-rs/plugin-host/tests/process.rs",
            "--file",
            "scripts/cargo-validate.py",
            "--file",
            "scripts/cargo-guard.sh",
            "--mode",
            "standard",
            "--test-filter",
            "test(=portable_case)",
        )
        commands = self.command_lines(plan)
        self.assertTrue(
            any(
                command["kind"] == "windows-nextest-packages"
                for command in plan["commands"]
            )
        )
        for omitted in (
            ["python3", "scripts/test-cargo-validate.py"],
            ["python3", "scripts/test-cargo-validate-windows.py"],
            ["just", "test-cargo-guard"],
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "test",
                "-p",
                "codex-plugin-host",
                "--no-fail-fast",
            ],
        ):
            self.assertNotIn(omitted, commands)
        self.assertFalse(
            any(
                argv[:4] == ["./scripts/cargo-guard.sh", "cargo", "nextest", "run"]
                for argv in commands
            )
        )
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "test",
                "-p",
                "codex-plugin-host",
                "--no-run",
            ],
            commands,
        )
        warnings = "\n".join(plan["warnings"])
        for omitted in (
            "codex-plugin-host",
            "validate-tests",
            "validate-windows-tests",
            "guard-tests",
        ):
            self.assertIn(omitted, warnings)

    def test_focused_selector_inputs_fail_instead_of_being_ignored(self) -> None:
        cases = (
            (
                ("--file", "codex-rs/linux-sandbox/Cargo.toml"),
                ("--wsl-test-filter", "codex-uds", "all()"),
                "selected, nonexcluded package",
            ),
            (
                ("--file", "third_party/voice/cargo_ci.py"),
                ("--wsl-test-filter", "codex-voice-host", "all()"),
                "selected, nonexcluded package",
            ),
            (
                ("--file", "codex-rs/linux-sandbox/Cargo.toml"),
                ("--wsl-test-filter", "codex-linux-sandbox", " "),
                "non-empty Nextest expression",
            ),
            (
                ("--file", "scripts/cargo-validate.py"),
                ("--python-test", "missing-command", "Class.method"),
                "selected unittest command",
            ),
            (
                ("--file", "scripts/cargo-validate.py"),
                ("--python-test", "codex-v8-tests", "Class.method"),
                "selected unittest command",
            ),
            (
                ("--file", "scripts/cargo-guard.sh"),
                ("--python-test", "guard-tests", "Class.method"),
                "selected unittest command",
            ),
            (
                ("--file", "scripts/cargo-validate.py"),
                ("--python-test", "validate-tests", "  "),
                "non-empty unittest case",
            ),
            (
                ("--file", "scripts/cargo-validate.py"),
                ("--python-test", "validate-tests", "CargoValidateTests"),
                "Class.method",
            ),
            (
                ("--file", "scripts/cargo-validate.py"),
                ("--python-test", "validate-tests", "CargoValidateTests."),
                "Class.method",
            ),
        )
        for file_args, focus, error in cases:
            with self.subTest(focus=focus):
                process = self.run_planner(
                    "plan",
                    "--no-receipt",
                    "--repo-root",
                    str(self.repo_root),
                    "--metadata-json",
                    str(self.metadata_path),
                    "--config",
                    str(PRODUCTION_CONFIG),
                    *file_args,
                    "--mode",
                    "standard",
                    *focus,
                    check=False,
                )
                self.assertEqual(2, process.returncode)
                self.assertIn(error, process.stderr)
        for action, mode in (
            ("prep-plan", "standard"),
            ("plan", "quick"),
            ("plan", "full"),
        ):
            for focus in (
                ("--wsl-test-filter", "codex-linux-sandbox", "all()"),
                ("--python-test", "validate-tests", "Class.method"),
            ):
                with self.subTest(action=action, mode=mode, focus=focus):
                    process = self.run_planner(
                        action,
                        "--no-receipt",
                        "--repo-root",
                        str(self.repo_root),
                        "--metadata-json",
                        str(self.metadata_path),
                        "--config",
                        str(PRODUCTION_CONFIG),
                        "--file",
                        "codex-rs/linux-sandbox/Cargo.toml",
                        "--mode",
                        mode,
                        *focus,
                        check=False,
                    )
                    self.assertEqual(2, process.returncode)
                    self.assertIn("standard or strict validation", process.stderr)

        metadata = json.loads(self.metadata_path.read_text())
        sandbox = next(
            package
            for package in metadata["packages"]
            if package["name"] == "codex-linux-sandbox"
        )
        sandbox["targets"] = [{"test": False, "doctest": True}]
        self.metadata_path.write_text(json.dumps(metadata))
        process = self.run_planner(
            "plan",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            "--file",
            "codex-rs/linux-sandbox/Cargo.toml",
            "--mode",
            "standard",
            "--wsl-test-filter",
            "codex-linux-sandbox",
            "all()",
            check=False,
        )
        self.assertEqual(2, process.returncode)
        self.assertIn("with test targets", process.stderr)

    def test_wsl_and_python_focus_bind_existing_reuse_identities(self) -> None:
        planner = load_planner_module()
        config = planner.load_config(PRODUCTION_CONFIG)
        plans = [
            planner.build_plan(
                action="plan",
                stage="validation",
                mode="standard",
                files=[
                    "codex-rs/tui/src/app.rs",
                    "scripts/cargo-validate.py",
                ],
                explicit_surfaces=[],
                repo_root=self.repo_root,
                config=config,
                packages=planner.load_metadata(self.repo_root, self.metadata_path),
                receipt_dir=None,
                telemetry_level="full",
                **focus,
            )
            for focus in (
                {"wsl_test_filters": [("codex-tui", "test(=first)")]},
                {"wsl_test_filters": [("codex-tui", "test(=second)")]},
                {"python_tests": [("validate-tests", "CargoValidateTests.test_first")]},
                {
                    "python_tests": [
                        ("validate-tests", "CargoValidateTests.test_second")
                    ]
                },
            )
        ]
        self.assertEqual(
            len(plans), len({planner.plan_resume_id(plan, "tooling") for plan in plans})
        )
        wsl_commands = [
            next(
                command
                for command in plan.commands
                if command.argv[2:4] == ("nextest", "run")
            )
            for plan in plans[:2]
        ]
        python_commands = [
            next(
                command for command in plan.commands if command.kind == "validate-tests"
            )
            for plan in plans[2:]
        ]
        for selected in (wsl_commands, python_commands):
            self.assertEqual(
                2, len({planner.command_resume_id(command) for command in selected})
            )
        self.assertEqual(2, len({command.fingerprint for command in wsl_commands}))

        with mock.patch.dict(os.environ, {"RUST_MIN_STACK": "16777216"}):
            overridden = planner.build_plan(
                action="plan",
                stage="validation",
                mode="standard",
                files=["codex-rs/linux-sandbox/Cargo.toml"],
                explicit_surfaces=[],
                repo_root=self.repo_root,
                config=config,
                packages=planner.load_metadata(self.repo_root, self.metadata_path),
                receipt_dir=None,
                telemetry_level="full",
                wsl_test_filters=[("codex-linux-sandbox", "test(=first)")],
            )
        overridden_command = next(
            command
            for command in overridden.commands
            if command.argv[2:4] == ("nextest", "run")
        )
        self.assertEqual("16777216", overridden_command.env["RUST_MIN_STACK"])
        with mock.patch.dict(os.environ, {"RUST_MIN_STACK": ""}):
            default_stack = planner.build_plan(
                action="plan",
                stage="validation",
                mode="standard",
                files=["codex-rs/linux-sandbox/Cargo.toml"],
                explicit_surfaces=[],
                repo_root=self.repo_root,
                config=config,
                packages=planner.load_metadata(self.repo_root, self.metadata_path),
                receipt_dir=None,
                telemetry_level="full",
                wsl_test_filters=[("codex-linux-sandbox", "test(=first)")],
            )
        default_command = next(
            command
            for command in default_stack.commands
            if command.argv[2:4] == ("nextest", "run")
        )
        self.assertEqual("8388608", default_command.env["RUST_MIN_STACK"])
        self.assertNotEqual(
            planner.command_resume_id(default_command),
            planner.command_resume_id(overridden_command),
        )

    def test_unknown_test_suite_metadata_fails_closed(self) -> None:
        planner = load_planner_module()
        config = planner.load_config(PRODUCTION_CONFIG)
        config["commands"]["validate-tests"]["test_suite"] = "unknown"
        with self.assertRaisesRegex(planner.PlannerError, "test_suite"):
            planner.validate_config(
                config,
                planner.load_metadata(self.repo_root, self.metadata_path),
                self.repo_root,
            )

    def test_windows_nextest_package_features_follow_selected_packages(self) -> None:
        planner = load_planner_module()
        config = planner.load_config(PRODUCTION_CONFIG)
        command = planner.windows_nextest_packages_command(
            config,
            ["codex-app-server", "codex-v8-poc"],
            "fixture",
            [],
        )
        self.assertIsNotNone(command)
        self.assertEqual(
            [
                "codex-app-server",
                "codex-v8-poc",
                "codex-code-mode-host",
                "codex-rmcp-client",
                "codex-cli",
            ],
            [
                package
                for flag, package in zip(command.argv, command.argv[1:])
                if flag == "-p"
            ],
        )
        self.assertEqual(
            [
                "--features",
                "codex-v8-poc/sandbox",
            ],
            list(command.argv[-2:]),
        )

    def test_windows_nextest_package_filters_inherit_windows_only_exclusions(
        self,
    ) -> None:
        planner = load_planner_module()
        config = planner.load_config(PRODUCTION_CONFIG)
        workspace_argv = config["commands"]["windows-nextest-workspace"]["argv"]
        workspace_filter = workspace_argv[workspace_argv.index("-E") + 1]
        for package, exclusion in (
            (
                "codex-utils-pty",
                "contained_std_spawn_releases_inherited_pipes_after_root_exit",
            ),
            (
                "codex-cli",
                "(package(codex-cli) & binary(=app_server_daemon_windows))",
            ),
        ):
            with self.subTest(package=package):
                self.assertIn(exclusion, workspace_filter)
                command = planner.windows_nextest_packages_command(
                    config, [package], "fixture", []
                )
                self.assertIsNotNone(command)
                selected_filter = command.argv[command.argv.index("-E") + 1]
                self.assertEqual(
                    f"(package({package})) & ({workspace_filter})", selected_filter
                )
                self.assertIn(exclusion, selected_filter)

    def test_rmcp_client_native_selection_builds_cli_without_expanding_test_scope(
        self,
    ) -> None:
        planner = load_planner_module()
        config = planner.load_config(PRODUCTION_CONFIG)
        command = planner.windows_nextest_packages_command(
            config,
            ["codex-rmcp-client"],
            "fixture",
            [],
        )
        self.assertIsNotNone(command)
        self.assertEqual(
            ["codex-rmcp-client", "codex-cli"],
            [
                package
                for flag, package in zip(command.argv, command.argv[1:])
                if flag == "-p"
            ],
        )
        workspace_argv = config["commands"]["windows-nextest-workspace"]["argv"]
        self.assertEqual(
            f"(package(codex-rmcp-client)) & ({workspace_argv[workspace_argv.index('-E') + 1]})",
            command.argv[command.argv.index("-E") + 1],
        )

    def test_structural_commands_run_before_expensive_package_ladder(self) -> None:
        plan = self.plan_json(
            "--file",
            "codex-rs/Cargo.lock",
            "--file",
            "codex-rs/core/src/config/mod.rs",
            "--mode",
            "full",
        )
        commands = self.command_lines(plan)
        windows_argv = self.windows_workspace_aggregate_argv()
        windows_index = commands.index(windows_argv)
        self.assertLess(
            commands.index(["just", "bazel-lock-check"]),
            windows_index,
        )
        self.assertLess(
            windows_index,
            commands.index(
                ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-core"]
            ),
        )
        self.assertEqual(
            [],
            [
                command
                for command in plan["commands"][:windows_index]  # type: ignore[index]
                if command["platform"] == "wsl"
                and command["classification"] == "build-like"
            ],
        )
        self.assertNotIn(["just", "write-config-schema"], commands)
        self.assertNotIn(["just", "bazel-lock-update"], commands)

    def test_manifest_change_splits_prep_lock_update_from_validation_check(
        self,
    ) -> None:
        validation_plan = self.plan_json(
            "--file", "codex-rs/Cargo.toml", "--mode", "standard"
        )
        validation_commands = self.command_lines(validation_plan)
        self.assertEqual("validation", validation_plan["stage"])
        self.assertIn(["just", "bazel-lock-check"], validation_commands)
        self.assertNotIn(["just", "fmt"], validation_commands)
        self.assertNotIn(["just", "bazel-lock-update"], validation_commands)

        prep_plan = self.action_json(
            "prep-plan", "--file", "codex-rs/Cargo.toml", "--mode", "standard"
        )
        prep_commands = self.command_lines(prep_plan)
        self.assertEqual("prep", prep_plan["stage"])
        self.assertIn(["just", "fmt"], prep_commands)
        self.assertIn(["just", "bazel-lock-update"], prep_commands)
        self.assertNotIn(["just", "bazel-lock-check"], prep_commands)
        self.assertNotIn(
            ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-core"],
            prep_commands,
        )

        full_validation_plan = self.plan_json(
            "--file", "codex-rs/Cargo.toml", "--mode", "full"
        )
        full_prep_plan = self.action_json(
            "prep-plan", "--file", "codex-rs/Cargo.toml", "--mode", "full"
        )
        windows_argv = self.windows_workspace_aggregate_argv()
        self.assertIn(windows_argv, self.command_lines(full_validation_plan))
        self.assertNotIn(windows_argv, self.command_lines(full_prep_plan))
        self.assertFalse(
            any(
                command["classification"]
                in {"windows-only-excluded", "macos-not-applicable"}
                for command in full_prep_plan["commands"]  # type: ignore[index]
            )
        )

        non_root_validation_plan = self.plan_json(
            "--file", "codex-rs/core/Cargo.toml", "--mode", "standard"
        )
        non_root_validation_commands = self.command_lines(non_root_validation_plan)
        self.assertEqual("validation", non_root_validation_plan["stage"])
        self.assertIn(["just", "bazel-lock-check"], non_root_validation_commands)
        self.assertNotIn(["just", "fmt"], non_root_validation_commands)
        self.assertNotIn(["just", "bazel-lock-update"], non_root_validation_commands)

        non_root_prep_plan = self.action_json(
            "prep-plan", "--file", "codex-rs/core/Cargo.toml", "--mode", "standard"
        )
        non_root_prep_commands = self.command_lines(non_root_prep_plan)
        self.assertEqual("prep", non_root_prep_plan["stage"])
        self.assertIn(["just", "fmt"], non_root_prep_commands)
        self.assertIn(["just", "bazel-lock-update"], non_root_prep_commands)
        self.assertNotIn(["just", "bazel-lock-check"], non_root_prep_commands)

    def test_tui_path_selects_snapshot_note_and_cli_surface(self) -> None:
        plan = self.plan_json("--file", "codex-rs/tui/src/app.rs", "--mode", "standard")
        commands = self.command_lines(plan)
        self.assertIn("codex-tui", plan["selected_packages"])
        self.assertFalse(
            any(
                command["resource_profile"] in {"check_tests", "test_no_run", "package_test"}
                for command in plan["commands"]
                if command["platform"] != "windows"
            )
        )
        self.assertIn("cli", plan["selected_surfaces"])
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-cli",
                "--bin",
                "codex",
            ],
            commands,
        )
        manual_messages = [entry["message"] for entry in plan["manual"]]  # type: ignore[index]
        self.assertIn(
            "Review generated *.snap.new files before running cargo insta accept.",
            manual_messages,
        )

    def test_explicit_cli_strict_selects_strict_and_smoke_recipes(self) -> None:
        plan = self.plan_json("--surface", "cli", "--mode", "strict")
        commands = self.command_lines(plan)
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-cli",
                "--bin",
                "codex",
            ],
            commands,
        )
        self.assertIn(["just", "strict-codex-bin"], commands)
        self.assertIn(["just", "smoke-codex-bin"], commands)

    def test_local_package_inputs_recipe_is_guarded_and_dry_runs(self) -> None:
        planner = load_planner_module()
        command = planner.CommandEntry(
            argv=("just", "build-local-codex-package-inputs"), reason="fixture"
        )
        self.assertTrue(planner.command_uses_guarded_cargo(command))

        process = subprocess.run(
            ["just", "--dry-run", "build-local-codex-package-inputs"],
            cwd=REPO_ROOT,
            text=True,
            capture_output=True,
            check=False,
        )

        self.assertEqual(0, process.returncode, process.stderr)
        self.assertEqual("", process.stdout)

    def test_features_and_tools_paths_have_explicit_cli_runtime_rules(self) -> None:
        prep = self.action_json("prep-plan", "--file", "codex-rs/features/src/lib.rs")
        self.assertIn(["just", "write-config-schema"], self.command_lines(prep))

        plan = self.plan_json(
            "--file",
            "codex-rs/features/src/lib.rs",
            "--file",
            "codex-rs/protocol/src/permissions.rs",
            "--file",
            "codex-rs/tools/src/tool_config.rs",
            "--mode",
            "strict",
        )
        commands = self.command_lines(plan)
        self.assertEqual([], plan["warnings"])
        self.assertIn("cli", plan["selected_surfaces"])
        self.assertIn("codex-features", plan["selected_packages"])
        self.assertIn("codex-protocol", plan["selected_packages"])
        self.assertIn("codex-tools", plan["selected_packages"])
        self.assertIn(
            ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-features"],
            commands,
        )
        self.assertIn(
            ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-protocol"],
            commands,
        )
        self.assertIn(
            ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-tools"],
            commands,
        )
        self.assertIn(["just", "clippy-strict", "-p", "codex-features"], commands)
        self.assertIn(["just", "clippy-strict", "-p", "codex-protocol"], commands)
        self.assertIn(["just", "clippy-strict", "-p", "codex-tools"], commands)
        self.assertIn(["just", "strict-codex-bin"], commands)

    def test_cli_runtime_leaf_paths_have_explicit_rules(self) -> None:
        plan = self.plan_json(
            "--file",
            "codex-rs/analytics/src/reducer.rs",
            "--file",
            "codex-rs/codex-mcp/src/mcp/mod.rs",
            "--file",
            "codex-rs/file-system/src/lib.rs",
            "--mode",
            "strict",
        )
        commands = self.command_lines(plan)
        self.assertEqual([], plan["warnings"])
        self.assertIn("cli", plan["selected_surfaces"])
        self.assertIn("codex-analytics", plan["selected_packages"])
        self.assertIn("codex-mcp", plan["selected_packages"])
        self.assertIn("codex-file-system", plan["selected_packages"])
        self.assertIn(
            ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-analytics"],
            commands,
        )
        self.assertIn(
            ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-mcp"], commands
        )
        self.assertIn(
            ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-file-system"],
            commands,
        )
        self.assertIn(["just", "clippy-strict", "-p", "codex-analytics"], commands)
        self.assertIn(["just", "clippy-strict", "-p", "codex-mcp"], commands)
        self.assertIn(["just", "clippy-strict", "-p", "codex-file-system"], commands)
        self.assertIn(["just", "strict-codex-bin"], commands)

    def test_test_binary_support_path_has_explicit_cli_rule(self) -> None:
        plan = self.plan_json(
            "--file", "codex-rs/test-binary-support/lib.rs", "--mode", "strict"
        )
        commands = self.command_lines(plan)
        self.assertEqual([], plan["warnings"])
        self.assertIn("codex-test-binary-support", plan["selected_packages"])
        self.assertIn("cli", plan["selected_surfaces"])
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-test-binary-support",
            ],
            commands,
        )
        self.assertIn(
            ["just", "clippy-strict", "-p", "codex-test-binary-support"], commands
        )
        self.assertIn(["just", "strict-codex-bin"], commands)

    def test_process_crate_paths_have_explicit_cli_runtime_rule(self) -> None:
        paths = (
            "codex-rs/utils/process/Cargo.toml",
            "codex-rs/utils/process/src/lib.rs",
            "codex-rs/utils/process/src/process_tests.rs",
        )

        for file_path in paths:
            with self.subTest(file_path=file_path):
                plan = self.plan_json("--file", file_path, "--mode", "strict")
                commands = self.command_lines(plan)
                self.assertEqual([], plan["warnings"])
                self.assertIn("codex-utils-process", plan["selected_packages"])
                self.assertIn("cli", plan["selected_surfaces"])
                self.assertIn("runtime", plan["flags"])
                self.assertIn(
                    [
                        "./scripts/cargo-guard.sh",
                        "cargo",
                        "check",
                        "-p",
                        "codex-utils-process",
                    ],
                    commands,
                )
                self.assertIn(
                    ["just", "clippy-strict", "-p", "codex-utils-process"],
                    commands,
                )
                self.assertIn(["just", "strict-codex-bin"], commands)

    def test_package_without_runnable_targets_skips_wsl_test_commands(self) -> None:
        config_path = self.repo_root / "mapped-test-binary-support.toml"
        config_path.write_text(
            PRODUCTION_CONFIG.read_text(encoding="utf-8")
            + '\n[[path_rules]]\npatterns = ["codex-rs/test-binary-support/**"]\n'
            + 'flags = ["runtime"]\nwsl_runtime_packages = ["codex-test-binary-support"]\n'
        )
        plan = self.plan_json(
            "--file",
            "codex-rs/test-binary-support/lib.rs",
            "--mode",
            "standard",
            "--config",
            str(config_path),
        )
        commands = self.command_lines(plan)
        self.assertEqual([], plan["warnings"])
        self.assertIn("codex-test-binary-support", plan["selected_packages"])
        self.assertIn("cli", plan["selected_surfaces"])
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-test-binary-support",
            ],
            commands,
        )
        test_commands = [
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-test-binary-support",
                "--tests",
            ],
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "test",
                "-p",
                "codex-test-binary-support",
                "--no-run",
            ],
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "test",
                "-p",
                "codex-test-binary-support",
                "--no-fail-fast",
            ],
        ]
        for command in test_commands:
            self.assertNotIn(command, commands)

        metadata = json.loads(self.metadata_path.read_text())
        package = next(
            package
            for package in metadata["packages"]
            if package["name"] == "codex-test-binary-support"
        )
        package["targets"][0]["test"] = True
        self.metadata_path.write_text(json.dumps(metadata))
        runnable_plan = self.plan_json(
            "--file",
            "codex-rs/test-binary-support/lib.rs",
            "--mode",
            "standard",
            "--config",
            str(config_path),
        )
        for command in test_commands:
            self.assertIn(command, self.command_lines(runnable_plan))

    def test_metadata_requires_target_capabilities(self) -> None:
        metadata_path = self.repo_root / "missing-target-capabilities.json"
        metadata_path.write_text(
            json.dumps(
                {
                    "packages": [
                        {
                            "name": "codex-test-binary-support",
                            "manifest_path": str(
                                self.repo_root
                                / "codex-rs"
                                / "test-binary-support"
                                / "Cargo.toml"
                            ),
                        }
                    ]
                }
            )
        )

        process = self.run_planner(
            "plan",
            "--file",
            "codex-rs/test-binary-support/lib.rs",
            "--mode",
            "standard",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )

        self.assertEqual(2, process.returncode)
        self.assertIn(
            "cargo metadata package 'codex-test-binary-support' targets must be a non-empty list",
            process.stderr,
        )

    def test_app_server_transport_path_has_explicit_app_server_runtime_rule(
        self,
    ) -> None:
        plan = self.plan_json(
            "--file",
            "codex-rs/app-server-transport/src/lib.rs",
            "--mode",
            "standard",
        )
        commands = self.command_lines(plan)
        self.assertEqual([], plan["warnings"])
        self.assertIn("codex-app-server-transport", plan["selected_packages"])
        self.assertIn("app_server", plan["selected_surfaces"])
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-app-server-transport",
            ],
            commands,
        )
        self.assertNotIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "test",
                "-p",
                "codex-app-server-transport",
                "--no-run",
            ],
            commands,
        )
        self.assertNotIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-app-server-transport",
                "--tests",
            ],
            commands,
        )
        windows_command = next(
            command
            for command in plan["commands"]  # type: ignore[index]
            if command["kind"] == "windows-nextest-packages"
        )
        self.assertEqual(
            ["-p", "codex-app-server-transport"],
            windows_command["argv"][-2:],
        )

    def test_cloud_config_path_has_explicit_cli_runtime_rule(self) -> None:
        plan = self.plan_json(
            "--file",
            "codex-rs/cloud-config/src/lib.rs",
            "--mode",
            "standard",
        )
        commands = self.command_lines(plan)
        self.assertEqual([], plan["warnings"])
        self.assertIn("codex-cloud-config", plan["selected_packages"])
        self.assertIn("cli", plan["selected_surfaces"])
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-cloud-config",
            ],
            commands,
        )
        windows_command = next(
            command
            for command in plan["commands"]  # type: ignore[index]
            if command["kind"] == "windows-nextest-packages"
        )
        self.assertEqual(
            ["codex-cloud-config"],
            [
                package
                for flag, package in zip(
                    windows_command["argv"], windows_command["argv"][1:]
                )
                if flag == "-p"
            ],
        )
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-cli",
                "--bin",
                "codex",
            ],
            commands,
        )

    def test_upstream_sync_known_library_paths_select_explicit_native_runtime(
        self,
    ) -> None:
        cases = (
            ("codex-ansi-escape", "codex-rs/ansi-escape/Cargo.toml"),
            ("codex-ansi-escape", "codex-rs/ansi-escape/src/ansi_escape_tests.rs"),
            ("codex-ansi-escape", "codex-rs/ansi-escape/src/lib.rs"),
            (
                "codex-git-attribution",
                "codex-rs/ext/git-attribution/src/world_state.rs",
            ),
            ("codex-file-search", "codex-rs/file-search/src/lib.rs"),
            ("codex-file-search", "codex-rs/file-search/src/matcher_tests.rs"),
            ("codex-file-search", "codex-rs/file-search/src/snapshot.rs"),
            (
                "codex-utils-sleep-inhibitor",
                "codex-rs/utils/sleep-inhibitor/Cargo.toml",
            ),
            (
                "codex-utils-stream-parser",
                "codex-rs/utils/stream-parser/src/inline_hidden_tag.rs",
            ),
        )
        workspace_argv = self.windows_workspace_aggregate_argv()
        workspace_filter = workspace_argv[workspace_argv.index("-E") + 1]
        for package, file_path in cases:
            with self.subTest(file_path=file_path):
                plan = self.plan_json("--file", file_path, "--mode", "strict")
                self.assertEqual([], plan["warnings"])
                self.assertEqual([package], plan["selected_packages"])
                self.assertEqual(["cli"], plan["selected_surfaces"])
                commands = self.command_lines(plan)
                self.assertIn(
                    ["./scripts/cargo-guard.sh", "cargo", "check", "-p", package],
                    commands,
                )
                windows_command = next(
                    command
                    for command in plan["commands"]
                    if command["kind"] == "windows-nextest-packages"
                )
                windows_argv = windows_command["argv"]
                self.assertEqual(["-p", package], windows_argv[-2:])
                self.assertEqual(
                    f"(package({package})) & ({workspace_filter})",
                    windows_argv[windows_argv.index("-E") + 1],
                )
                if package != "codex-file-search":
                    for command in commands:
                        if command[:2] == ["./scripts/cargo-guard.sh", "cargo"]:
                            self.assertNotIn("test", command)
                            self.assertNotIn("--tests", command)

    def test_chatgpt_paths_select_explicit_portable_runtime(self) -> None:
        for file_path in (
            "codex-rs/chatgpt/README.md",
            "codex-rs/chatgpt/Cargo.toml",
            "codex-rs/chatgpt/src/lib.rs",
        ):
            for mode in ("standard", "strict"):
                with self.subTest(file_path=file_path, mode=mode):
                    plan = self.plan_json("--file", file_path, "--mode", mode)
                    self.assertEqual([], plan["warnings"])
                    self.assertEqual(["codex-chatgpt"], plan["selected_packages"])
                    self.assertEqual(["cli"], plan["selected_surfaces"])
                    commands = self.command_lines(plan)
                    self.assertIn(
                        [
                            "./scripts/cargo-guard.sh",
                            "cargo",
                            "check",
                            "-p",
                            "codex-chatgpt",
                        ],
                        commands,
                    )
                    windows_command = next(
                        command
                        for command in plan["commands"]
                        if command["kind"] == "windows-nextest-packages"
                    )
                    self.assertEqual(
                        ["-p", "codex-chatgpt"], windows_command["argv"][-2:]
                    )
                    windows_argv = windows_command["argv"]
                    workspace_argv = self.windows_workspace_aggregate_argv()
                    workspace_filter = workspace_argv[workspace_argv.index("-E") + 1]
                    self.assertEqual(
                        f"(package(codex-chatgpt)) & ({workspace_filter})",
                        windows_argv[windows_argv.index("-E") + 1],
                    )
                    for command in commands:
                        if command[:2] == ["./scripts/cargo-guard.sh", "cargo"]:
                            self.assertNotIn("test", command)
                            self.assertNotIn("--tests", command)

        full_plan = self.plan_json(
            "--file", "codex-rs/chatgpt/src/lib.rs", "--mode", "full"
        )
        self.assertEqual(["codex-chatgpt"], full_plan["selected_packages"])
        self.assertEqual(
            1,
            self.command_lines(full_plan).count(
                self.windows_workspace_aggregate_argv()
            ),
        )

    def test_doctest_only_package_keeps_runtime_without_test_target_build(self) -> None:
        metadata = json.loads(self.metadata_path.read_text())
        cloud_config = next(
            package
            for package in metadata["packages"]
            if package["name"] == "codex-cloud-config"
        )
        cloud_config["targets"] = [{"test": False, "doctest": True}]
        self.metadata_path.write_text(json.dumps(metadata))

        plan = self.plan_json(
            "--file",
            "codex-rs/cloud-config/src/lib.rs",
            "--mode",
            "standard",
        )
        commands = self.command_lines(plan)

        self.assertNotIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-cloud-config",
                "--tests",
            ],
            commands,
        )
        self.assertNotIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "test",
                "-p",
                "codex-cloud-config",
                "--no-run",
            ],
            commands,
        )
        windows_commands = [
            command
            for command in plan["commands"]  # type: ignore[index]
            if command["kind"] == "windows-nextest-packages"
        ]
        self.assertEqual(1, len(windows_commands))
        self.assertEqual(
            ["-p", "codex-cloud-config"],
            windows_commands[0]["argv"][-2:],
        )

    def test_known_cli_fallback_roots_have_explicit_strict_rule(self) -> None:
        template_path = "codex-rs/collaboration-mode-templates/templates/default.md"
        template = self.repo_root / template_path
        template.parent.mkdir(parents=True)
        template.write_text("Default collaboration template\n")
        cases = (
            ("codex-attachment-store", "codex-rs/attachment-store/Cargo.toml"),
            ("codex-aws-auth", "codex-rs/aws-auth/Cargo.toml"),
            ("codex-build-info", "codex-rs/build-info/Cargo.toml"),
            ("codex-collaboration-mode-templates", template_path),
            ("codex-prompts", template_path),
            ("codex-code-mode-protocol", "codex-rs/code-mode-protocol/Cargo.toml"),
            (
                "codex-exec-server-protocol",
                "codex-rs/exec-server-protocol/Cargo.toml",
            ),
            ("codex-feedback", "codex-rs/feedback/Cargo.toml"),
            ("codex-install-context", "codex-rs/install-context/Cargo.toml"),
            ("codex-models-manager", "codex-rs/models-manager/src/manager.rs"),
            ("codex-mxc-sandbox", "codex-rs/mxc-sandbox/Cargo.toml"),
            ("codex-user-verification", "codex-rs/user-verification/Cargo.toml"),
            ("codex-utils-image", "codex-rs/utils/image/Cargo.toml"),
            ("codex-websocket-client", "codex-rs/websocket-client/Cargo.toml"),
            ("codex-async-utils", "codex-rs/async-utils/Cargo.toml"),
            ("codex-code-mode-runtime", "codex-rs/code-mode-runtime/Cargo.toml"),
            ("codex-guardian-v3", "codex-rs/ext/guardian-v3/Cargo.toml"),
            (
                "codex-history-notes-extension",
                "codex-rs/ext/history-notes/Cargo.toml",
            ),
            ("codex-guardian-context", "codex-rs/guardian-context/Cargo.toml"),
            (
                "codex-guardian-reviewer",
                "codex-rs/ext/guardian-reviewer/Cargo.toml",
            ),
            ("codex-history", "codex-rs/history/Cargo.toml"),
            ("codex-message-history", "codex-rs/message-history/src/batch_tests.rs"),
            ("codex-message-history", "codex-rs/message-history/src/lib.rs"),
            ("codex-message-history", "codex-rs/message-history/src/tests.rs"),
            (
                "codex-otel-trace-websocket",
                "codex-rs/otel-trace-websocket/Cargo.toml",
            ),
            ("codex-realtime-webrtc", "codex-rs/realtime-webrtc/Cargo.toml"),
            ("codex-queue-extension", "codex-rs/ext/queue/Cargo.toml"),
            ("codex-memories-read", "codex-rs/memories/read/Cargo.toml"),
            ("codex-mermaid", "codex-rs/mermaid/Cargo.toml"),
            ("codex-secrets", "codex-rs/secrets/Cargo.toml"),
            ("codex-skills", "codex-rs/skills/Cargo.toml"),
            (
                "codex-terminal-detection",
                "codex-rs/terminal-detection/Cargo.toml",
            ),
            ("codex-tcp-tunnel", "codex-rs/tcp-tunnel/Cargo.toml"),
            (
                "codex-utils-absolute-path",
                "codex-rs/utils/absolute-path/Cargo.toml",
            ),
            ("codex-utils-audio", "codex-rs/utils/audio/Cargo.toml"),
            (
                "codex-utils-fuzzy-match",
                "codex-rs/utils/fuzzy-match/Cargo.toml",
            ),
            (
                "codex-utils-git-discovery",
                "codex-rs/utils/git-discovery/Cargo.toml",
            ),
            (
                "codex-utils-head-tail-buffer",
                "codex-rs/utils/head-tail-buffer/src/head_tail_buffer_tests.rs",
            ),
            (
                "codex-windows-sandbox-service",
                "codex-rs/windows-sandbox-service/Cargo.toml",
            ),
            ("codex-uds", "codex-rs/uds/Cargo.toml"),
            ("codex-utils-path", "codex-rs/utils/path-utils/Cargo.toml"),
            ("codex-utils-pty", "codex-rs/utils/pty/Cargo.toml"),
            (
                "codex-utils-sandbox-summary",
                "codex-rs/utils/sandbox-summary/Cargo.toml",
            ),
            ("codex-utils-string", "codex-rs/utils/string/Cargo.toml"),
            (
                "codex-utils-redacted-string",
                "codex-rs/utils/redacted-string/src/lib.rs",
            ),
            ("codex-v8-poc", "codex-rs/v8-poc/src/lib.rs"),
            ("codex-worktree", "codex-rs/worktree/Cargo.toml"),
        )

        for package, file_path in cases:
            with self.subTest(package=package, file_path=file_path):
                plan = self.plan_json("--file", file_path, "--mode", "strict")
                commands = self.command_lines(plan)
                self.assertEqual([], plan["warnings"])
                self.assertIn(package, plan["selected_packages"])
                self.assertIn("cli", plan["selected_surfaces"])
                if file_path == template_path:
                    self.assertEqual(
                        ["codex-collaboration-mode-templates", "codex-prompts"],
                        plan["selected_packages"],
                    )
                    windows_commands = [
                        command
                        for command in plan["commands"]  # type: ignore[index]
                        if command["kind"] == "windows-nextest-packages"
                    ]
                    self.assertEqual(1, len(windows_commands))
                    self.assertEqual(
                        [
                            "-p",
                            "codex-collaboration-mode-templates",
                            "-p",
                            "codex-prompts",
                        ],
                        windows_commands[0]["argv"][-4:],
                    )
                self.assertIn(
                    [
                        "./scripts/cargo-guard.sh",
                        "cargo",
                        "check",
                        "-p",
                        package,
                    ],
                    commands,
                )
                if package in {"codex-code-mode-runtime", "codex-v8-poc"}:
                    self.assertIn(
                        [
                            "./scripts/cargo-guard.sh",
                            "cargo",
                            "clippy",
                            "-p",
                            package,
                            "--",
                            "-D",
                            "warnings",
                        ],
                        commands,
                    )
                else:
                    self.assertIn(["just", "clippy-strict", "-p", package], commands)
                self.assertIn(["just", "strict-codex-bin"], commands)

    def test_voice_host_validation_is_explicitly_excluded_in_all_modes(self) -> None:
        exclusion_line = 'validation_excluded_packages = ["codex-voice-host"]\n'
        native_exclusion = '  "--exclude",\n  "codex-voice-host",\n'
        runtime_packages = (
            "wsl_runtime_packages = [\n"
            '  "codex-diagnostics",\n'
            '  "codex-exec-server-cli",\n'
            '  "codex-file-search",\n'
            '  "codex-plugin-host",\n'
            '  "codex-responses-api-proxy",\n'
            '  "codex-uds",\n'
            '  "codex-utils-path",\n'
            '  "codex-utils-pty",\n'
            '  "codex-worktree",\n'
            "]\n"
        )
        runtime_packages_before_exclusion = (
            "wsl_runtime_packages = [\n"
            '  "codex-diagnostics",\n'
            '  "codex-exec-server-cli",\n'
            '  "codex-file-search",\n'
            '  "codex-plugin-host",\n'
            '  "codex-responses-api-proxy",\n'
            '  "codex-uds",\n'
            '  "codex-utils-path",\n'
            '  "codex-utils-pty",\n'
            '  "codex-voice-host",\n'
            '  "codex-worktree",\n'
            "]\n"
        )
        production_config_text = PRODUCTION_CONFIG.read_text(encoding="utf-8")
        self.assertIn(exclusion_line, production_config_text)
        self.assertIn(native_exclusion, production_config_text)
        self.assertIn(runtime_packages, production_config_text)
        baseline_config = (
            self.repo_root / "cargo-validation-without-voice-exclusion.toml"
        )
        baseline_config.write_text(
            production_config_text.replace(exclusion_line, "", 1)
            .replace(native_exclusion, "", 1)
            .replace(runtime_packages, runtime_packages_before_exclusion, 1),
            encoding="utf-8",
        )
        warning = "codex-voice-host validation is excluded and remains unvalidated"
        cases = {
            "voice-only": ("codex-rs/voice-host/Cargo.toml",),
            "voice-and-uds": (
                "codex-rs/voice-host/Cargo.toml",
                "codex-rs/uds/Cargo.toml",
            ),
        }

        for case, files in cases.items():
            for mode in ("quick", "standard", "strict", "full"):
                with self.subTest(case=case, mode=mode):
                    selector_args = [
                        argument
                        for file_path in files
                        for argument in ("--file", file_path)
                    ]
                    plan = self.plan_json(*selector_args, "--mode", mode)
                    baseline_process = self.run_planner(
                        "plan",
                        "--json",
                        "--no-receipt",
                        "--repo-root",
                        str(self.repo_root),
                        "--metadata-json",
                        str(self.metadata_path),
                        "--config",
                        str(baseline_config),
                        *selector_args,
                        "--mode",
                        mode,
                    )
                    baseline = json.loads(baseline_process.stdout)

                    self.assertEqual(
                        baseline["selected_packages"], plan["selected_packages"]
                    )
                    expected_warning = (
                        warning
                        + ", including in the full native Windows workspace aggregate"
                        if mode == "full"
                        else warning
                    )
                    self.assertEqual([expected_warning], plan["warnings"])
                    self.assertEqual([], baseline["warnings"])

                    wsl_voice_commands = [
                        command["argv"]
                        for command in plan["commands"]
                        if command["platform"] == "wsl"
                        and "codex-voice-host" in command["argv"]
                    ]
                    self.assertEqual([], wsl_voice_commands)

                    expected_commands = []
                    for command in baseline["commands"]:
                        argv = list(command["argv"])
                        if command["kind"] == "windows-nextest-packages":
                            selected_packages = [
                                package
                                for flag, package in zip(argv, argv[1:])
                                if flag == "-p"
                            ]
                            retained_packages = [
                                package
                                for package in selected_packages
                                if package != "codex-voice-host"
                            ]
                            if not retained_packages:
                                continue
                            filter_index = argv.index("-E") + 1
                            selection_prefix = f"({' | '.join(f'package({package})' for package in selected_packages)}) & ("
                            self.assertTrue(
                                argv[filter_index].startswith(selection_prefix)
                            )
                            self.assertTrue(argv[filter_index].endswith(")"))
                            argv[filter_index] = (
                                f"({' | '.join(f'package({package})' for package in retained_packages)}) & ("
                                f"{argv[filter_index][len(selection_prefix) : -1]})"
                            )
                            for index in range(len(argv) - 2, -1, -1):
                                if argv[index : index + 2] == [
                                    "-p",
                                    "codex-voice-host",
                                ]:
                                    del argv[index : index + 2]
                        if "codex-voice-host" not in argv:
                            expected_commands.append(argv)
                    actual_commands = []
                    for command in plan["commands"]:
                        argv = list(command["argv"])
                        if command["kind"] == "windows-nextest-workspace":
                            pairs = list(zip(argv, argv[1:]))
                            self.assertEqual(
                                1,
                                pairs.count(("--exclude", "codex-voice-host")),
                            )
                            exclusion_index = pairs.index(
                                ("--exclude", "codex-voice-host")
                            )
                            del argv[exclusion_index : exclusion_index + 2]
                        actual_commands.append(argv)
                    self.assertEqual(expected_commands, actual_commands)

        rendered = self.run_planner(
            "plan",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            "--file",
            "codex-rs/voice-host/Cargo.toml",
            "--mode",
            "full",
        )
        self.assertIn("warnings:\n  - " + warning, rendered.stdout)

    def test_cache_crate_paths_have_explicit_strict_rule(self) -> None:
        for file_path in (
            "codex-rs/utils/cache/Cargo.toml",
            "codex-rs/utils/cache/src/lib.rs",
        ):
            with self.subTest(file_path=file_path):
                plan = self.plan_json("--file", file_path, "--mode", "strict")
                commands = self.command_lines(plan)
                self.assertEqual([], plan["warnings"])
                self.assertIn("codex-utils-cache", plan["selected_packages"])
                self.assertIn("cli", plan["selected_surfaces"])
                self.assertIn(
                    [
                        "./scripts/cargo-guard.sh",
                        "cargo",
                        "check",
                        "-p",
                        "codex-utils-cache",
                    ],
                    commands,
                )
                self.assertIn(
                    ["just", "clippy-strict", "-p", "codex-utils-cache"], commands
                )

    def test_feature_sensitive_rust_path_fails_closed_without_profile(self) -> None:
        process = self.run_planner(
            "plan",
            "--file",
            "codex-rs/core/src/feature.rs",
            "--mode",
            "standard",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )
        self.assertNotEqual(0, process.returncode)
        self.assertIn("package_features profile", process.stderr)

    def test_feature_cfg_shapes_fail_closed_without_profile(self) -> None:
        for file_path in (
            "codex-rs/core/src/feature_all.rs",
            "codex-rs/core/src/feature_any.rs",
            "codex-rs/core/src/feature_attr.rs",
            "codex-rs/core/src/feature_macro.rs",
        ):
            with self.subTest(file_path=file_path):
                process = self.run_planner(
                    "plan",
                    "--file",
                    file_path,
                    "--mode",
                    "standard",
                    "--no-receipt",
                    "--repo-root",
                    str(self.repo_root),
                    "--metadata-json",
                    str(self.metadata_path),
                    "--config",
                    str(PRODUCTION_CONFIG),
                    check=False,
                )
                self.assertNotEqual(0, process.returncode)
                self.assertIn("package_features profile", process.stderr)

    def test_hunk_scoped_feature_detection_ignores_untouched_old_feature_gate(
        self,
    ) -> None:
        feature_path = (
            self.repo_root / "codex-rs" / "core" / "src" / "tracked_feature.rs"
        )
        feature_path.write_text(
            '#[cfg(feature = "old")]\n'
            "pub fn value() -> i32 { 1 }\n\n"
            "pub fn default_value() -> i32 { 1 }\n"
        )
        subprocess.run(
            ["git", "init"], cwd=self.repo_root, stdout=subprocess.DEVNULL, check=True
        )
        subprocess.run(["git", "add", "."], cwd=self.repo_root, check=True)
        subprocess.run(
            [
                "git",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )
        feature_path.write_text(
            '#[cfg(feature = "old")]\n'
            "pub fn value() -> i32 { 1 }\n\n"
            "pub fn default_value() -> i32 { 2 }\n"
        )
        plan = self.plan_json(
            "--file", "codex-rs/core/src/tracked_feature.rs", "--mode", "standard"
        )
        self.assertIn("codex-core", plan["selected_packages"])

    def test_hunk_scoped_feature_detection_fails_on_feature_gate_deletion(self) -> None:
        feature_path = (
            self.repo_root / "codex-rs" / "core" / "src" / "deleted_feature.rs"
        )
        feature_path.write_text(
            '#[cfg(feature = "old")]\npub fn value() -> i32 { 1 }\n'
        )
        subprocess.run(
            ["git", "init"], cwd=self.repo_root, stdout=subprocess.DEVNULL, check=True
        )
        subprocess.run(["git", "add", "."], cwd=self.repo_root, check=True)
        subprocess.run(
            [
                "git",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )
        feature_path.write_text("pub fn value() -> i32 { 1 }\n")
        process = self.run_planner(
            "plan",
            "--file",
            "codex-rs/core/src/deleted_feature.rs",
            "--mode",
            "standard",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )
        self.assertNotEqual(0, process.returncode)
        self.assertIn("package_features profile", process.stderr)

    def test_hunk_scoped_feature_region_detection_fails_inside_gated_item(self) -> None:
        feature_path = (
            self.repo_root / "codex-rs" / "core" / "src" / "feature_region.rs"
        )
        feature_path.write_text(
            '#[cfg(feature = "oauth")]\n'
            "pub fn build_oauth_client() {\n"
            "    let value = 1;\n"
            "}\n\n"
            "pub fn default_client() {\n"
            "    let value = 1;\n"
            "}\n"
        )
        subprocess.run(
            ["git", "init"], cwd=self.repo_root, stdout=subprocess.DEVNULL, check=True
        )
        subprocess.run(["git", "add", "."], cwd=self.repo_root, check=True)
        subprocess.run(
            [
                "git",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )
        feature_path.write_text(
            '#[cfg(feature = "oauth")]\n'
            "pub fn build_oauth_client() {\n"
            "    let value = 2;\n"
            "}\n\n"
            "pub fn default_client() {\n"
            "    let value = 1;\n"
            "}\n"
        )
        process = self.run_planner(
            "plan",
            "--file",
            "codex-rs/core/src/feature_region.rs",
            "--mode",
            "standard",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )
        self.assertNotEqual(0, process.returncode)
        self.assertIn(
            "changed hunk intersects cfg(feature = ...) region", process.stderr
        )

    def test_hunk_scoped_feature_region_detection_fails_inside_nested_gated_item(
        self,
    ) -> None:
        feature_path = (
            self.repo_root / "codex-rs" / "core" / "src" / "feature_region_nested.rs"
        )
        feature_path.write_text(
            '#[cfg(all(not(windows), feature = "oauth"))]\n'
            "pub fn build_oauth_client() {\n"
            "    let value = 1;\n"
            "}\n\n"
            "pub fn default_client() {\n"
            "    let value = 1;\n"
            "}\n"
        )
        subprocess.run(
            ["git", "init"], cwd=self.repo_root, stdout=subprocess.DEVNULL, check=True
        )
        subprocess.run(["git", "add", "."], cwd=self.repo_root, check=True)
        subprocess.run(
            [
                "git",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )
        feature_path.write_text(
            '#[cfg(all(not(windows), feature = "oauth"))]\n'
            "pub fn build_oauth_client() {\n"
            "    let value = 2;\n"
            "}\n\n"
            "pub fn default_client() {\n"
            "    let value = 1;\n"
            "}\n"
        )
        process = self.run_planner(
            "plan",
            "--file",
            "codex-rs/core/src/feature_region_nested.rs",
            "--mode",
            "standard",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )
        self.assertNotEqual(0, process.returncode)
        self.assertIn(
            "changed hunk intersects cfg(feature = ...) region", process.stderr
        )

    def test_hunk_scoped_feature_region_detection_fails_inside_deep_nested_gated_item(
        self,
    ) -> None:
        feature_path = (
            self.repo_root
            / "codex-rs"
            / "core"
            / "src"
            / "feature_region_deep_nested.rs"
        )
        feature_path.write_text(
            '#[cfg(all(any(unix, target_os = "linux"), feature = "oauth"))]\n'
            "pub fn build_oauth_client() {\n"
            "    let value = 1;\n"
            "}\n\n"
            "pub fn default_client() {\n"
            "    let value = 1;\n"
            "}\n"
        )
        subprocess.run(
            ["git", "init"], cwd=self.repo_root, stdout=subprocess.DEVNULL, check=True
        )
        subprocess.run(["git", "add", "."], cwd=self.repo_root, check=True)
        subprocess.run(
            [
                "git",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )
        feature_path.write_text(
            '#[cfg(all(any(unix, target_os = "linux"), feature = "oauth"))]\n'
            "pub fn build_oauth_client() {\n"
            "    let value = 2;\n"
            "}\n\n"
            "pub fn default_client() {\n"
            "    let value = 1;\n"
            "}\n"
        )
        process = self.run_planner(
            "plan",
            "--file",
            "codex-rs/core/src/feature_region_deep_nested.rs",
            "--mode",
            "standard",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )
        self.assertNotEqual(0, process.returncode)
        self.assertIn(
            "changed hunk intersects cfg(feature = ...) region", process.stderr
        )

    def test_hunk_scoped_feature_region_detection_fails_inside_multiline_gated_item(
        self,
    ) -> None:
        feature_path = (
            self.repo_root / "codex-rs" / "core" / "src" / "feature_region_multiline.rs"
        )
        feature_path.write_text(
            "#[cfg(all(\n"
            "    unix,\n"
            '    feature = "oauth",\n'
            "))]\n"
            "pub fn build_oauth_client() {\n"
            "    let value = 1;\n"
            "}\n\n"
            "pub fn default_client() {\n"
            "    let value = 1;\n"
            "}\n"
        )
        subprocess.run(
            ["git", "init"], cwd=self.repo_root, stdout=subprocess.DEVNULL, check=True
        )
        subprocess.run(["git", "add", "."], cwd=self.repo_root, check=True)
        subprocess.run(
            [
                "git",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )
        feature_path.write_text(
            "#[cfg(all(\n"
            "    unix,\n"
            '    feature = "oauth",\n'
            "))]\n"
            "pub fn build_oauth_client() {\n"
            "    let value = 2;\n"
            "}\n\n"
            "pub fn default_client() {\n"
            "    let value = 1;\n"
            "}\n"
        )
        process = self.run_planner(
            "plan",
            "--file",
            "codex-rs/core/src/feature_region_multiline.rs",
            "--mode",
            "standard",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )
        self.assertNotEqual(0, process.returncode)
        self.assertIn(
            "changed hunk intersects cfg(feature = ...) region", process.stderr
        )

    def test_hunk_scoped_feature_region_detection_fails_inside_nested_cfg_attr_item(
        self,
    ) -> None:
        feature_path = (
            self.repo_root
            / "codex-rs"
            / "core"
            / "src"
            / "feature_region_attr_nested.rs"
        )
        feature_path.write_text(
            '#[cfg_attr(all(not(windows), feature = "oauth"), derive(Debug))]\n'
            "pub struct OAuthClient {\n"
            "    value: i32,\n"
            "}\n\n"
            "pub struct DefaultClient {\n"
            "    value: i32,\n"
            "}\n"
        )
        subprocess.run(
            ["git", "init"], cwd=self.repo_root, stdout=subprocess.DEVNULL, check=True
        )
        subprocess.run(["git", "add", "."], cwd=self.repo_root, check=True)
        subprocess.run(
            [
                "git",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )
        feature_path.write_text(
            '#[cfg_attr(all(not(windows), feature = "oauth"), derive(Debug))]\n'
            "pub struct OAuthClient {\n"
            "    value: i64,\n"
            "}\n\n"
            "pub struct DefaultClient {\n"
            "    value: i32,\n"
            "}\n"
        )
        process = self.run_planner(
            "plan",
            "--file",
            "codex-rs/core/src/feature_region_attr_nested.rs",
            "--mode",
            "standard",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )
        self.assertNotEqual(0, process.returncode)
        self.assertIn(
            "changed hunk intersects cfg(feature = ...) region", process.stderr
        )

    def test_hunk_scoped_feature_region_detection_fails_inside_multiline_cfg_attr_item(
        self,
    ) -> None:
        feature_path = (
            self.repo_root
            / "codex-rs"
            / "core"
            / "src"
            / "feature_region_attr_multiline.rs"
        )
        feature_path.write_text(
            "#[cfg_attr(\n"
            '    all(not(windows), feature = "oauth"),\n'
            "    derive(Debug),\n"
            ")]\n"
            "pub struct OAuthClient {\n"
            "    value: i32,\n"
            "}\n\n"
            "pub struct DefaultClient {\n"
            "    value: i32,\n"
            "}\n"
        )
        subprocess.run(
            ["git", "init"], cwd=self.repo_root, stdout=subprocess.DEVNULL, check=True
        )
        subprocess.run(["git", "add", "."], cwd=self.repo_root, check=True)
        subprocess.run(
            [
                "git",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )
        feature_path.write_text(
            "#[cfg_attr(\n"
            '    all(not(windows), feature = "oauth"),\n'
            "    derive(Debug),\n"
            ")]\n"
            "pub struct OAuthClient {\n"
            "    value: i64,\n"
            "}\n\n"
            "pub struct DefaultClient {\n"
            "    value: i32,\n"
            "}\n"
        )
        process = self.run_planner(
            "plan",
            "--file",
            "codex-rs/core/src/feature_region_attr_multiline.rs",
            "--mode",
            "standard",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )
        self.assertNotEqual(0, process.returncode)
        self.assertIn(
            "changed hunk intersects cfg(feature = ...) region", process.stderr
        )

    def test_hunk_scoped_feature_region_detection_ignores_outside_gated_item(
        self,
    ) -> None:
        feature_path = (
            self.repo_root / "codex-rs" / "core" / "src" / "feature_region_outside.rs"
        )
        feature_path.write_text(
            '#[cfg(feature = "oauth")]\n'
            "pub fn build_oauth_client() {\n"
            "    let value = 1;\n"
            "}\n\n"
            "pub fn default_client() {\n"
            "    let value = 1;\n"
            "}\n"
        )
        subprocess.run(
            ["git", "init"], cwd=self.repo_root, stdout=subprocess.DEVNULL, check=True
        )
        subprocess.run(["git", "add", "."], cwd=self.repo_root, check=True)
        subprocess.run(
            [
                "git",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )
        feature_path.write_text(
            '#[cfg(feature = "oauth")]\n'
            "pub fn build_oauth_client() {\n"
            "    let value = 1;\n"
            "}\n\n"
            "pub fn default_client() {\n"
            "    let value = 2;\n"
            "}\n"
        )
        plan = self.plan_json(
            "--file",
            "codex-rs/core/src/feature_region_outside.rs",
            "--mode",
            "standard",
        )
        self.assertIn("codex-core", plan["selected_packages"])

    def test_hunk_scoped_feature_region_detection_fails_on_old_region_deletion(
        self,
    ) -> None:
        feature_path = (
            self.repo_root / "codex-rs" / "core" / "src" / "feature_region_deleted.rs"
        )
        feature_path.write_text(
            '#[cfg(feature = "oauth")]\n'
            "pub fn build_oauth_client() {\n"
            "    let value = 1;\n"
            "}\n"
        )
        subprocess.run(
            ["git", "init"], cwd=self.repo_root, stdout=subprocess.DEVNULL, check=True
        )
        subprocess.run(["git", "add", "."], cwd=self.repo_root, check=True)
        subprocess.run(
            [
                "git",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )
        feature_path.write_text(
            '#[cfg(feature = "oauth")]\npub fn build_oauth_client() {\n}\n'
        )
        process = self.run_planner(
            "plan",
            "--file",
            "codex-rs/core/src/feature_region_deleted.rs",
            "--mode",
            "standard",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )
        self.assertNotEqual(0, process.returncode)
        self.assertIn(
            "changed hunk intersects cfg(feature = ...) region", process.stderr
        )

    def test_hunk_scoped_manifest_features_deletion_fails_closed(self) -> None:
        manifest_path = self.repo_root / "codex-rs" / "core" / "Cargo.toml"
        manifest_path.write_text(
            '[package]\nname = "codex-core"\n\n[features]\nold = []\n'
        )
        subprocess.run(
            ["git", "init"], cwd=self.repo_root, stdout=subprocess.DEVNULL, check=True
        )
        subprocess.run(["git", "add", "."], cwd=self.repo_root, check=True)
        subprocess.run(
            [
                "git",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )
        manifest_path.write_text('[package]\nname = "codex-core"\n')
        process = self.run_planner(
            "plan",
            "--file",
            "codex-rs/core/Cargo.toml",
            "--mode",
            "standard",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )
        self.assertNotEqual(0, process.returncode)
        self.assertIn("package_features profile", process.stderr)

    def test_default_receipt_dir_is_sangoi_validation(self) -> None:
        process = self.run_planner(
            "plan",
            "--json",
            "--file",
            "justfile",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
        )
        plan = json.loads(process.stdout)
        receipt_dir = self.repo_root / ".sangoi" / "validation"
        self.assertEqual(str(receipt_dir), plan["receipt_dir"])
        self.assertTrue((receipt_dir / "last-plan.json").is_file())

    def test_config_validation_rejects_unknown_references(self) -> None:
        cases = {
            "unknown package": (
                '[[path_rules]]\npatterns = ["fixture.txt"]\npackages = ["missing"]\n',
                "unknown",
            ),
            "unknown WSL runtime package": (
                '[[path_rules]]\npatterns = ["fixture.txt"]\nflags = ["runtime"]\nwsl_runtime_packages = ["missing"]\n',
                "unknown WSL runtime package",
            ),
            "WSL runtime package without runtime flag": (
                '[[path_rules]]\npatterns = ["fixture.txt"]\nwsl_runtime_packages = ["codex-uds"]\n',
                "wsl_runtime_packages requires flags to include 'runtime'",
            ),
            "unknown surface": (
                '[[path_rules]]\npatterns = ["fixture.txt"]\nsurfaces = ["missing"]\n',
                "unknown",
            ),
            "unknown command": (
                '[[path_rules]]\npatterns = ["fixture.txt"]\ncommands = ["missing"]\n',
                "unknown",
            ),
            "unknown generator": (
                '[[path_rules]]\npatterns = ["fixture.txt"]\ngenerators = ["missing"]\n',
                "unknown",
            ),
            "unknown profile": (
                '[commands.bad]\nargv = ["true"]\nprofile = "missing"\n',
                "unknown",
            ),
        }
        for label, (extra_config, expected_error) in cases.items():
            with self.subTest(label=label):
                config_path = self.repo_root / f"{label.replace(' ', '-')}.toml"
                config_path.write_text(
                    textwrap.dedent(f"""
                    schema_version = 1

                    [defaults]
                    standard_mode = "standard"
                    unknown_rust_path_policy = "package-plus-cli-strict"
                    workspace_features_policy = "deny-routine-all-features"

                    [receipts]
                    dir = "receipts"

                    {extra_config}
                """).strip()
                    + "\n"
                )
                (self.repo_root / "fixture.txt").write_text("fixture\n")
                process = self.run_planner(
                    "plan",
                    "--file",
                    "fixture.txt",
                    "--repo-root",
                    str(self.repo_root),
                    "--metadata-json",
                    str(self.metadata_path),
                    "--config",
                    str(config_path),
                    "--no-receipt",
                    check=False,
                )
                self.assertNotEqual(0, process.returncode)
                self.assertIn(expected_error, process.stderr)

    def test_windows_runtime_projection_is_exact_and_byte_stable(self) -> None:
        planner = load_planner_module()
        production_config = planner.load_config(PRODUCTION_CONFIG)
        windows_profile = production_config["resource_profiles"]["windows_nextest"]
        runtime = planner.project_windows_runtime(
            production_config,
            self.repo_root,
            environ={"WSL_DISTRO_NAME": "cargo-validate-test-distro"},
        )
        self.assertEqual(
            {
                **{
                    key: value
                    for key, value in self.windows_runtime_config().items()
                    if key != "minimum_free_disk_gib"
                },
                "resource_contract": {
                    "resource_profile": "windows_nextest",
                    "cold_minimum_free_disk_gib": 120,
                    "warm_minimum_free_disk_gib": windows_profile["reserve_free_gib"],
                    "cargo_build_jobs": windows_profile["cargo_jobs_max"],
                    "nextest_test_threads": windows_profile["test_threads"],
                    "monitor": windows_profile["monitor"],
                    "abort_free_gib": windows_profile["abort_free_gib"],
                    "abort_free_pct": windows_profile["abort_free_pct"],
                },
                "source_materialization": {
                    "posix_repo_root": str(self.repo_root.resolve()),
                    "wsl_distro_name": "cargo-validate-test-distro",
                },
            },
            runtime,
        )

        receipt_dir = self.repo_root / "windows-runtime-receipts"
        plan = self.windows_verification_plan(
            planner, [self.windows_aggregate_command(planner)], receipt_dir
        )
        self.assertEqual(runtime, plan.windows_runtime)
        planner.write_plan_receipt(plan, self.repo_root)
        first = (receipt_dir / "last-plan.json").read_bytes()
        planner.write_plan_receipt(plan, self.repo_root)
        self.assertEqual(first, (receipt_dir / "last-plan.json").read_bytes())
        self.assertEqual(
            runtime,
            json.loads((receipt_dir / "last-plan.json").read_text())["windows_runtime"],
        )

    def test_windows_reuse_root_cli_and_manifest_field_are_rejected(self) -> None:
        process = self.run_planner(
            "plan",
            "--json",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            "--file",
            "scripts/cargo-validate.py",
            "--mode",
            "full",
            "--windows-reuse-root",
            r"F:\.cache\cw\workset",
            check=False,
        )
        self.assertEqual(2, process.returncode)
        self.assertIn("unrecognized arguments: --windows-reuse-root", process.stderr)

        planner = load_planner_module()
        plan = self.windows_verification_plan(
            planner, [self.windows_aggregate_command(planner)], None
        )
        stale_runtime = json.loads(json.dumps(plan.windows_runtime))
        stale_runtime["reuse_run_root"] = r"F:\.cache\cw\workset"
        with self.assertRaises(planner.PlannerError) as context:
            planner.validate_windows_plan_runtime(
                replace(plan, windows_runtime=stale_runtime), self.repo_root
            )
        self.assertIn("unknown keys: reuse_run_root", str(context.exception))

    def test_windows_runtime_manifest_rejects_abort_percentage_above_100(
        self,
    ) -> None:
        planner = load_planner_module()
        plan = self.windows_verification_plan(
            planner, [self.windows_aggregate_command(planner)], None
        )
        invalid_runtime = json.loads(json.dumps(plan.windows_runtime))
        invalid_runtime["resource_contract"]["abort_free_pct"] = 101
        with self.assertRaises(planner.PlannerError) as context:
            planner.validate_windows_plan_runtime(
                replace(plan, windows_runtime=invalid_runtime), self.repo_root
            )
        self.assertIn(
            "resource_contract.abort_free_pct must not exceed 100",
            str(context.exception),
        )

    def test_yolo_requires_a_native_windows_validation_plan(self) -> None:
        for action in ("prep-plan", "prep"):
            with self.subTest(action=action):
                process = self.run_planner(
                    action,
                    "--json",
                    "--no-receipt",
                    "--repo-root",
                    str(self.repo_root),
                    "--metadata-json",
                    str(self.metadata_path),
                    "--config",
                    str(PRODUCTION_CONFIG),
                    "--file",
                    "scripts/cargo-validate.py",
                    "--mode",
                    "full",
                    "--yolo",
                    check=False,
                )
                self.assertEqual(2, process.returncode)
                self.assertIn(
                    "--yolo requires a native Windows command", process.stderr
                )
                self.assertIn("prep actions", process.stderr)

        process = self.run_planner(
            "plan",
            "--json",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            "--file",
            "scripts/cargo-validate.py",
            "--mode",
            "standard",
            "--yolo",
            check=False,
        )
        self.assertEqual(2, process.returncode)
        self.assertIn(
            "--yolo requires a native Windows command in the selected validation plan",
            process.stderr,
        )

    def test_yolo_serializes_in_flags_and_binds_plan_identity(self) -> None:
        planner = load_planner_module()
        normal = self.windows_verification_plan(
            planner, [self.windows_aggregate_command(planner)], None
        )
        yolo = replace(
            normal,
            flags=["yolo"],
            warnings=["--yolo fixture warning"],
        )
        self.assertNotEqual(
            planner.plan_resume_id(normal, "tooling"),
            planner.plan_resume_id(yolo, "tooling"),
        )
        self.assertEqual(
            planner.plan_input_digest(normal, self.repo_root),
            planner.plan_input_digest(yolo, self.repo_root),
        )

        rendered = self.plan_json(
            "--file", "scripts/cargo-validate.py", "--mode", "full", "--yolo"
        )
        self.assertIn("yolo", rendered["flags"])
        warning = next(
            warning
            for warning in rendered["warnings"]
            if warning.startswith("--yolo bypasses only native Windows disk")
        )
        self.assertIn("does not disable the native runtime disk abort", warning)
        self.assertIn("automatic cleanup", warning)

    def test_normal_runs_do_not_reuse_yolo_results(self) -> None:
        planner = load_planner_module()
        success_summary = json.dumps(
            {
                "schema": 1,
                "status": "success",
                "exit_code": 0,
                "evidence_dir": r"F:\\.cache\\e",
                "result_path": r"F:\\.cache\\e\\result.json",
            },
            separators=(",", ":"),
        )
        failed_summary = json.dumps(
            {
                "schema": 1,
                "status": "command-failed",
                "exit_code": 7,
                "evidence_dir": r"F:\\.cache\\e",
                "result_path": r"F:\\.cache\\e\\result.json",
            },
            separators=(",", ":"),
        )
        receipt_dir = self.repo_root / "yolo-resume-receipts"
        normal = self.windows_verification_plan(
            planner, [self.windows_aggregate_command(planner)], receipt_dir
        )
        yolo = replace(normal, flags=["yolo"])
        (
            pwsh_path,
            tool_dir,
            pwsh_argv_path,
            _wslpath_argv_path,
            _cargo_marker_path,
        ) = self.write_windows_executor_tools(summary_line=success_summary)
        self.write_windows_manifest_fixture(planner, yolo)
        with (
            mock.patch.object(
                planner,
                "WINDOWS_EXECUTOR_POWERSHELL",
                str(pwsh_path),
            ),
            mock.patch.dict(
                os.environ, {"PATH": self.windows_fixture_path(tool_dir)}, clear=False
            ),
        ):
            self.assertEqual(
                0, planner.verify_plan(yolo, self.repo_root, keep_going=False)
            )
            self.write_windows_manifest_fixture(planner, normal)
            self.assertEqual(
                0,
                planner.verify_plan(
                    normal, self.repo_root, keep_going=False, resume=True
                ),
            )
        normal_resume_entry = json.loads(
            (receipt_dir / "last-run.jsonl").read_text().splitlines()[0]
        )
        self.assertEqual("executed", normal_resume_entry["coverage"])
        self.assertTrue(pwsh_argv_path.is_file())

        only_failed_receipt_dir = self.repo_root / "yolo-only-failed-receipts"
        normal_only_failed = replace(normal, receipt_dir=only_failed_receipt_dir)
        yolo_failure = replace(normal_only_failed, flags=["yolo"])
        self.write_windows_manifest_fixture(planner, yolo_failure)
        self.write_windows_executor_tools(summary_line=failed_summary, exit_code=7)
        with (
            mock.patch.object(
                planner,
                "WINDOWS_EXECUTOR_POWERSHELL",
                str(pwsh_path),
            ),
            mock.patch.dict(
                os.environ, {"PATH": self.windows_fixture_path(tool_dir)}, clear=False
            ),
        ):
            self.assertEqual(
                7, planner.verify_plan(yolo_failure, self.repo_root, keep_going=False)
            )
            self.write_windows_manifest_fixture(planner, normal_only_failed)
            pwsh_argv_path.unlink(missing_ok=True)
            self.assertEqual(
                0,
                planner.verify_plan(
                    normal_only_failed,
                    self.repo_root,
                    keep_going=False,
                    only_failed=True,
                ),
            )
        normal_only_failed_entry = json.loads(
            (only_failed_receipt_dir / "last-run.jsonl").read_text().splitlines()[0]
        )
        self.assertEqual("skipped", normal_only_failed_entry["coverage"])
        self.assertFalse(pwsh_argv_path.exists())

    def test_windows_runtime_changes_bind_plan_identities(self) -> None:
        planner = load_planner_module()
        runtime = self.windows_runtime_manifest(planner)
        plan = self.windows_verification_plan(
            planner,
            [self.windows_aggregate_command(planner)],
            self.repo_root / "windows-runtime-identity-receipts",
        )

        base_resume_id = planner.plan_resume_id(plan, "tooling")
        base_input_digest = planner.plan_input_digest(plan, self.repo_root)
        for field_name, value in (
            ("nextest_version", "0.9.104"),
            ("workflow_namespace", "cw-next"),
        ):
            with self.subTest(field_name=field_name):
                changed_runtime = json.loads(json.dumps(runtime))
                changed_runtime[field_name] = value
                changed_plan = replace(plan, windows_runtime=changed_runtime)
                self.assertNotEqual(
                    base_resume_id,
                    planner.plan_resume_id(changed_plan, "tooling"),
                )
                self.assertNotEqual(
                    base_input_digest,
                    planner.plan_input_digest(changed_plan, self.repo_root),
                )
        changed_runtime = json.loads(json.dumps(runtime))
        changed_runtime["resource_contract"]["cargo_build_jobs"] += 1
        changed_plan = replace(plan, windows_runtime=changed_runtime)
        self.assertNotEqual(
            base_resume_id,
            planner.plan_resume_id(changed_plan, "tooling"),
        )
        self.assertNotEqual(
            base_input_digest,
            planner.plan_input_digest(changed_plan, self.repo_root),
        )
        changed_runtime = json.loads(json.dumps(runtime))
        changed_runtime["resource_contract"]["cold_minimum_free_disk_gib"] += 1
        changed_plan = replace(plan, windows_runtime=changed_runtime)
        self.assertNotEqual(
            base_resume_id,
            planner.plan_resume_id(changed_plan, "tooling"),
        )
        self.assertNotEqual(
            base_input_digest,
            planner.plan_input_digest(changed_plan, self.repo_root),
        )

    def test_windows_runtime_config_fails_closed(self) -> None:
        planner = load_planner_module()
        windows_command = {
            "argv": ["cargo", "nextest", "run", "-p", "codex-cli"],
            "profile": "windows_nextest",
            "platform": "windows",
            "executor": "powershell",
            "classification": "platform-neutral-test",
            "artifact_policy": "ephemeral-codex-exe",
        }
        valid_config = self.manifest_config(windows_command)
        planner.validate_config(valid_config, [], self.repo_root)

        missing_runtime = json.loads(json.dumps(valid_config))
        missing_runtime.pop("windows_runtime")
        with self.assertRaises(planner.PlannerError) as context:
            planner.validate_config(missing_runtime, [], self.repo_root)
        self.assertIn("requires [windows_runtime]", str(context.exception))

        runtime = valid_config["windows_runtime"]
        cases = {
            "cache root": ("cache_root", r"F:\cache"),
            "unsafe namespace": ("workflow_namespace", "../cw"),
            "disk minimum": (
                "minimum_free_disk_gib",
                planner.WINDOWS_RUNTIME_MINIMUM_FREE_DISK_GIB - 1,
            ),
            "toolchain": (
                "rust_toolchain",
                f"0.0.0-{runtime['target']}",
            ),
            "invalid nextest version": ("nextest_version", "not-a-version"),
            "incoherent nextest URL": (
                "nextest_url",
                planner.windows_runtime_release_urls(
                    "0.9.104",
                    str(runtime["v8_version"]),
                    str(runtime["target"]),
                )["nextest_url"],
            ),
            "uppercase digest": ("nextest_sha256", "F" * 64),
            "unknown key": ("unexpected", "value"),
        }
        for label, (field_name, value) in cases.items():
            with self.subTest(label=label):
                invalid_config = json.loads(json.dumps(valid_config))
                invalid_config["windows_runtime"][field_name] = value
                with self.assertRaises(planner.PlannerError):
                    planner.validate_config(invalid_config, [], self.repo_root)

        profile_cases = {
            "warm disk floor": ("reserve_free_gib", 4),
            "runtime monitor": ("monitor", False),
            "runtime abort disk threshold": ("abort_free_gib", 0),
            "runtime abort percentage": ("abort_free_pct", 101),
        }
        for label, (field_name, value) in profile_cases.items():
            with self.subTest(label=label):
                invalid_config = json.loads(json.dumps(valid_config))
                invalid_config["resource_profiles"]["windows_nextest"][field_name] = (
                    value
                )
                with self.assertRaises(planner.PlannerError):
                    planner.validate_config(invalid_config, [], self.repo_root)

    def test_windows_runtime_accepts_coherent_toml_pin_and_resource_changes(
        self,
    ) -> None:
        planner = load_planner_module()
        windows_command = {
            "argv": ["cargo", "nextest", "run", "-p", "codex-cli"],
            "profile": "windows_nextest",
            "platform": "windows",
            "executor": "powershell",
            "classification": "platform-neutral-test",
            "artifact_policy": "ephemeral-codex-exe",
        }
        config = self.manifest_config(windows_command)
        runtime = config["windows_runtime"]
        runtime["minimum_free_disk_gib"] = (
            planner.WINDOWS_RUNTIME_MINIMUM_FREE_DISK_GIB + 1
        )
        nextest_version = "0.9.104"
        runtime["nextest_version"] = nextest_version
        runtime["nextest_url"] = planner.windows_runtime_release_urls(
            nextest_version,
            str(runtime["v8_version"]),
            str(runtime["target"]),
        )["nextest_url"]
        runtime["nextest_sha256"] = "a" * 64

        profile = config["resource_profiles"]["windows_nextest"]
        cargo_build_jobs = int(profile["cargo_jobs_max"]) + 1
        nextest_test_threads = int(profile["test_threads"]) + 1
        warm_minimum_free_disk_gib = int(profile["reserve_free_gib"]) + 1
        abort_free_gib = int(profile["abort_free_gib"]) + 1
        abort_free_pct = 100
        profile["reserve_free_gib"] = warm_minimum_free_disk_gib
        profile["abort_free_gib"] = abort_free_gib
        profile["abort_free_pct"] = abort_free_pct
        for field_name in (
            "cargo_jobs_min",
            "cargo_jobs_max",
            "cargo_jobs_hard_max",
            "cargo_jobs_low_disk_max",
        ):
            profile[field_name] = cargo_build_jobs
        for field_name in ("test_threads", "low_disk_test_threads_max"):
            profile[field_name] = nextest_test_threads

        planner.validate_config(config, [], self.repo_root)
        projected = planner.project_windows_runtime(
            config,
            self.repo_root,
            environ={"WSL_DISTRO_NAME": "cargo-validate-test-distro"},
        )
        self.assertEqual(
            {
                "resource_profile": "windows_nextest",
                "cold_minimum_free_disk_gib": runtime["minimum_free_disk_gib"],
                "warm_minimum_free_disk_gib": warm_minimum_free_disk_gib,
                "cargo_build_jobs": cargo_build_jobs,
                "nextest_test_threads": nextest_test_threads,
                "monitor": True,
                "abort_free_gib": abort_free_gib,
                "abort_free_pct": abort_free_pct,
            },
            projected["resource_contract"],
        )

    def test_production_windows_v8_pins_match_locked_source_artifact_identities(
        self,
    ) -> None:
        planner = load_planner_module()
        runtime = tomllib.loads(PRODUCTION_CONFIG.read_text(encoding="utf-8"))[
            "windows_runtime"
        ]
        # Unlike the synthetic lock in setUp, these are independently maintained source inputs.
        planner.validate_windows_runtime_values(
            runtime, REPO_ROOT, "production runtime"
        )
        checksum_path = (
            REPO_ROOT
            / "third_party"
            / "v8"
            / f"rusty_v8_{runtime['v8_version'].replace('.', '_')}.sha256"
        )
        checksums = {
            filename: digest
            for digest, filename in (
                line.split()
                for line in checksum_path.read_text(encoding="utf-8").splitlines()
            )
        }
        for artifact in ("archive", "binding"):
            with self.subTest(artifact=artifact):
                filename = runtime[f"v8_{artifact}_url"].rsplit("/", 1)[1]
                self.assertEqual(checksums[filename], runtime[f"v8_{artifact}_sha256"])

    def test_windows_runtime_v8_version_must_match_cargo_lock(self) -> None:
        planner = load_planner_module()
        config = self.manifest_config(
            {
                "argv": ["cargo", "nextest", "run", "-p", "codex-cli"],
                "profile": "windows_nextest",
                "platform": "windows",
                "executor": "powershell",
                "classification": "platform-neutral-test",
                "artifact_policy": "ephemeral-codex-exe",
            }
        )
        cases = {
            "mismatch": (
                'version = 4\n\n[[package]]\nname = "v8"\nversion = "149.0.0"\n',
                "does not match codex-rs/Cargo.lock v8 version",
            ),
            "missing entry": (
                'version = 4\n\n[[package]]\nname = "other"\nversion = "1.0.0"\n',
                "must define exactly one v8 package version",
            ),
        }
        for label, (lock_content, expected_error) in cases.items():
            with self.subTest(label=label):
                (self.repo_root / "codex-rs" / "Cargo.lock").write_text(lock_content)
                with self.assertRaises(planner.PlannerError) as context:
                    planner.validate_config(config, [], self.repo_root)
                self.assertIn(expected_error, str(context.exception))

    def test_windows_plan_requires_wsl_distro_before_manifest_projection(self) -> None:
        environment = os.environ.copy()
        environment.pop("WSL_DISTRO_NAME", None)
        process = self.run_planner(
            "plan",
            "--json",
            "--no-receipt",
            "--file",
            "scripts/cargo-validate.py",
            "--mode",
            "full",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
            env=environment,
        )
        self.assertEqual(2, process.returncode)
        self.assertIn("WSL_DISTRO_NAME", process.stderr)

    def test_non_windows_plans_do_not_require_or_emit_windows_runtime(self) -> None:
        planner = load_planner_module()
        no_windows_config = self.manifest_config()
        no_windows_config.pop("windows_runtime")
        planner.validate_config(no_windows_config, [], self.repo_root)

        plan = self.plan_json("--file", "AGENTS.md", "--mode", "standard")
        self.assertNotIn("windows_runtime", plan)

    def test_manifest_fails_loud_and_windows_raw_cargo_is_explicit(self) -> None:
        planner = load_planner_module()
        cases = (
            (
                "platform",
                {"argv": [sys.executable, "fixture.py"], "platform": "darwin"},
            ),
            ("executor", {"argv": [sys.executable, "fixture.py"], "executor": "bash"}),
            (
                "classification",
                {"argv": [sys.executable, "fixture.py"], "classification": "unknown"},
            ),
            (
                "requires executor",
                {
                    "argv": ["cargo", "nextest", "run"],
                    "profile": "windows_nextest",
                    "platform": "windows",
                    "executor": "command",
                    "classification": "platform-neutral-test",
                },
            ),
            (
                "raw build-like cargo",
                {"argv": ["cargo", "check"], "classification": "build-like"},
            ),
        )
        for expected_error, command in cases:
            with self.subTest(expected_error=expected_error):
                with self.assertRaises(planner.PlannerError) as context:
                    planner.validate_config(self.manifest_config(command), [])
                self.assertIn(expected_error, str(context.exception))

        config = self.manifest_config(
            {
                "argv": ["cargo", "nextest", "run", "-p", "codex-cli"],
                "profile": "windows_nextest",
                "platform": "windows",
                "executor": "powershell",
                "classification": "platform-neutral-test",
                "artifact_policy": "ephemeral-codex-exe",
            }
        )
        planner.validate_config(config, [])
        payload = planner.command_from_config(
            config, "fixture", "fixture", []
        ).to_json()
        self.assertEqual(
            {
                "platform": "windows",
                "executor": "powershell",
                "classification": "platform-neutral-test",
                "resource_profile": "windows_nextest",
                "artifact_policy": "ephemeral-codex-exe",
                "env": {},
            },
            {
                key: payload[key]
                for key in (
                    "platform",
                    "executor",
                    "classification",
                    "resource_profile",
                    "artifact_policy",
                    "env",
                )
            },
        )

    def test_profile_identity_and_explicit_exclusion_manifest_contract(self) -> None:
        planner = load_planner_module()
        production_config = planner.load_config(PRODUCTION_CONFIG)
        profile = production_config["resource_profiles"]["windows_nextest"]
        self.assertEqual(
            {
                "resource_profile": "windows_nextest",
                "cold_minimum_free_disk_gib": production_config["windows_runtime"][
                    "minimum_free_disk_gib"
                ],
                "warm_minimum_free_disk_gib": profile["reserve_free_gib"],
                "cargo_build_jobs": profile["cargo_jobs_max"],
                "nextest_test_threads": profile["test_threads"],
                "monitor": profile["monitor"],
                "abort_free_gib": profile["abort_free_gib"],
                "abort_free_pct": profile["abort_free_pct"],
            },
            planner.windows_resource_contract_from_config(
                production_config,
                production_config["windows_runtime"],
                "cargo-validation.toml [resource_profiles.windows_nextest]",
            ),
        )
        invalid_config = self.manifest_config(
            {
                "argv": ["cargo", "nextest", "run", "-p", "codex-cli"],
                "profile": "windows_nextest",
                "platform": "windows",
                "executor": "powershell",
                "classification": "platform-neutral-test",
                "artifact_policy": "ephemeral-codex-exe",
            }
        )
        invalid_profile = invalid_config["resource_profiles"]["windows_nextest"]
        invalid_profile["cargo_jobs_hard_max"] = (
            int(invalid_profile["cargo_jobs_max"]) + 1
        )
        with self.assertRaises(planner.PlannerError):
            planner.validate_config(invalid_config, [], self.repo_root)

        command = planner.CommandEntry(
            argv=("cargo", "nextest", "run"),
            reason="fixture",
            platform="windows",
            executor="powershell",
            classification="platform-neutral-test",
            resource_profile="windows_nextest",
            artifact_policy="ephemeral-codex-exe",
        )
        equivalent = planner.CommandEntry(
            argv=("cargo", "nextest", "run"),
            reason="fixture",
            platform="windows",
            executor="powershell",
            classification="platform-neutral-test",
            resource_profile="windows_nextest",
            artifact_policy="ephemeral-codex-exe",
        )
        self.assertEqual(
            json.dumps(
                command.to_json(), sort_keys=True, separators=(",", ":")
            ).encode(),
            json.dumps(
                equivalent.to_json(), sort_keys=True, separators=(",", ":")
            ).encode(),
        )
        original_identity = command.to_json()["command_id"]
        for changed in (
            replace(command, platform="wsl"),
            replace(command, executor="command"),
            replace(command, classification="build-like"),
            replace(command, artifact_policy="none"),
            replace(command, resource_profile="check"),
        ):
            self.assertNotEqual(original_identity, changed.to_json()["command_id"])
        exclusion_config = self.manifest_config(
            {"argv": [], "classification": "windows-only-excluded"}
        )
        planner.validate_config(exclusion_config, [])
        exclusion = planner.command_from_config(
            exclusion_config, "fixture", "Windows-only test excluded", []
        ).to_json()
        self.assertEqual(
            {
                "platform": None,
                "executor": None,
                "classification": "windows-only-excluded",
                "argv": [],
                "resource_profile": None,
                "artifact_policy": "none",
                "reason": "Windows-only test excluded",
            },
            {
                key: exclusion[key]
                for key in (
                    "platform",
                    "executor",
                    "classification",
                    "argv",
                    "resource_profile",
                    "artifact_policy",
                    "reason",
                )
            },
        )
        planner.validate_config(
            self.manifest_config(
                {"argv": [], "classification": "macos-not-applicable"}
            ),
            [],
        )
        planner.validate_config(
            self.manifest_config(
                {
                    "argv": ["./scripts/cargo-guard.sh", "cargo", "test"],
                    "classification": "wsl-unix-test",
                }
            ),
            [],
        )
        for invalid in (
            self.manifest_config({"argv": [], "classification": "excluded"}),
            self.manifest_config(
                {
                    "argv": ["cargo", "test"],
                    "classification": "windows-only-excluded",
                }
            ),
            self.manifest_config(
                {
                    "argv": [],
                    "platform": "windows",
                    "executor": "powershell",
                    "classification": "windows-only-excluded",
                }
            ),
        ):
            with self.assertRaises(planner.PlannerError):
                planner.validate_config(invalid, [])

    def test_production_windows_workspace_filter_selects_only_windows_only_sandbox_tests(
        self,
    ) -> None:
        argv = self.windows_workspace_aggregate_argv()
        # Merge-safety anchor: Windows aggregate defaults retain direct dev/test opt1
        # configuration plus limited symbols, debug assertions, and overflow checks; WSL
        # codegen does not use these arguments.
        self.assertEqual(
            [
                "cargo",
                "nextest",
                "run",
                "--workspace",
                "--config",
                "profile.dev.opt-level=1",
                "--config",
                'profile.dev.debug="limited"',
                "--config",
                "profile.dev.debug-assertions=true",
                "--config",
                "profile.dev.overflow-checks=true",
                "--config",
                "profile.test.opt-level=1",
                "--config",
                'profile.test.debug="limited"',
                "--config",
                "profile.test.debug-assertions=true",
                "--config",
                "profile.test.overflow-checks=true",
                "--features",
                "codex-v8-poc/sandbox",
                "--profile",
                "local",
                "--no-fail-fast",
                "--no-tests",
                "fail",
            ],
            argv[:27],
        )
        self.assertNotIn("--cargo-verbose", argv)
        argument_pairs = tuple(zip(argv, argv[1:]))
        for excluded_package in (
            "codex-bwrap",
            "codex-linux-sandbox",
            "codex-wpp-server",
            "codex-windows-sandbox-service",
        ):
            self.assertIn(("--exclude", excluded_package), argument_pairs)
        self.assertNotIn(("--exclude", "codex-windows-sandbox"), argument_pairs)

        filter_index = argv.index("-E")
        filter_expression = argv[filter_index + 1]
        self.assertIn("all() - (", filter_expression)
        sandbox_exclusion = (
            "(package(codex-windows-sandbox) & test(/(?:^|::)"
            "(?:acl::tests|allow::tests|audit::tests|cap::tests|deny_read_acl::tests|deny_read_state::tests|"
            "desktop::tests|elevated::ipc_framed::tests|elevated::runner_client::tests|"
            "file_write::tests|helper_materialization::tests|identity::tests|logging::tests|"
            "no_reparse_dir::tests|path_normalization::tests|resolved_permissions::tests|"
            "sandbox_utils::tests|setup::tests|setup_error::tests|setup_launch::tests|"
            "spawn_prep::tests|stdio_bridge::tests|token::tests|"
            "unified_exec::backends::elevated::tests|unified_exec::tests|wfp::tests|"
            "winutil::tests|wrapper::tests|windows_impl::tests|win|"
            "setup_helper_embeds_as_invoker_manifest|environment_child|"
            "large_payload_survives_windows_process_creation|"
            "only_native_bad_or_expired_passwords_trigger_credential_repair|"
            "runner_receipt_distinguishes_incomplete_setup_from_owner_and_removal|"
            "runtime_repair_handles_long_directory_and_file_paths|"
            "windows_equivalent_names_are_scrubbed_decoded_and_deduplicated)(?:$|::)/))"
        )
        self.assertIn(sandbox_exclusion, filter_expression)
        for neutral_prefix in (
            "ssh_config_dependencies::tests",
            "ssh_config_dependencies::tests::collects_path_directive_profile_entries",
            "deny_read_resolver::access_tests",
            "deny_read_resolver::walker::tests",
            "deny_read_resolver::tests",
        ):
            self.assertNotIn(neutral_prefix, filter_expression)

    def test_native_filters_exclude_windows_only_cases_and_preserve_neutral_tests(
        self,
    ) -> None:
        planner = load_planner_module()
        config = planner.load_config(PRODUCTION_CONFIG)
        argv = self.windows_workspace_aggregate_argv()
        filter_expression = argv[argv.index("-E") + 1]
        self.assertIsInstance(filter_expression, str)

        expected_tests = {
            "codex-app-server-daemon": (
                "captured_stdio_closes_while_child_is_alive",
                "detached_launch_preflight_allows_residual_job",
                "managed_children_launch_in_workdir_without_changing_private_state_directory",
            ),
            "codex-app-server": ("setup_validates_permissions_before_provisioning",),
            "codex-cli": ("restrictive_launcher_uses_embedded_if_daemon_cannot_start",),
            "codex-exec-server": (
                "file_system_elevated_relative_read_denial_uses_policy_cwd",
            ),
            "codex-rmcp-client": (
                "local_stdio_initializes_without_a_console_directly_and_through_cmd",
            ),
            "codex-tui": ("mouse_capture_restores_console_mode_and_encoding",),
            "codex-utils-pty": (
                "piped_child_has_no_console_with_or_without_job_containment",
            ),
            "codex-windows-sandbox": (
                "deny_read_state::tests",
                "windows_equivalent_names_are_scrubbed_decoded_and_deduplicated",
                "large_payload_survives_windows_process_creation",
                "environment_child",
                "only_native_bad_or_expired_passwords_trigger_credential_repair",
                "runner_receipt_distinguishes_incomplete_setup_from_owner_and_removal",
                "runtime_repair_handles_long_directory_and_file_paths",
            ),
        }
        parameterized_tests = {
            "codex-app-server": (
                "setup_validates_permissions_before_provisioning::full_access_reaches_the_service",
                "setup_validates_permissions_before_provisioning::supported_restricted_permissions_reach_the_service",
                "setup_validates_permissions_before_provisioning::unsupported_restricted_permissions_fail_before_the_service",
                "setup_validates_permissions_before_provisioning::legacy_full_access_skips_the_service_and_reaches_shared_setup",
            ),
            "codex-exec-server": (
                "file_system_elevated_relative_read_denial_uses_policy_cwd::local",
                "file_system_elevated_relative_read_denial_uses_policy_cwd::remote",
            ),
            "codex-windows-sandbox": (
                "deny_read_state::tests::sync_rejects_linked_state_before_changing_acls",
            ),
        }
        neutral_tests = {
            "codex-app-server": (
                "suite::v2::windows_sandbox_setup::startup_mxc_preference_is_resolved_before_readiness",
            ),
            "codex-cli": (
                "login_with_api_key_reads_stdin_and_writes_auth_json",
                "execpolicy_check_matches_expected_json",
            ),
            "codex-core": (
                "session::tests::turn_start_mcp_tests::turn_start_refreshes_dirty_mcp_reuses_clean_runtime_and_cancels_discovery",
            ),
            "codex-exec-server": (
                "exec_process_starts_and_exits::local",
                "exec_process_starts_and_exits::remote",
            ),
            "codex-hooks": (
                "events::session_end::tests::session_end_matches_other_reason",
            ),
            "codex-keyring-store": (
                "error_kind::tests::preserves_typed_causes_without_guessing_from_messages",
                "error_kind::tests::classifies_native_backend_errors",
            ),
            "codex-windows-sandbox": (
                "deny_read_resolver::tests::exact_missing_paths_are_preserved",
                "launch_environment::tests::only_large_payloads_use_environment_transport",
                "environment_transport::tests::unicode_payload_roundtrips_and_stale_chunks_are_replaced",
                "environment_transport::tests::malformed_transport_is_rejected_and_scrubbed",
                "environment_transport::tests::rejected_payload_preserves_environment",
                "environment_transport::tests::native_environment_ignores_unrelated_non_unicode_and_rejects_invalid_transport",
            ),
        }
        for package in sorted(expected_tests.keys() | neutral_tests.keys()):
            command = planner.windows_nextest_packages_command(
                config, [package], "fixture", []
            )
            self.assertIsNotNone(command)
            self.assertIn(("-p", package), tuple(zip(command.argv, command.argv[1:])))
            self.assertNotIn(("--exclude", package), tuple(zip(argv, argv[1:])))
            selected_filter = command.argv[command.argv.index("-E") + 1]
            self.assertEqual(
                f"(package({package})) & ({filter_expression})", selected_filter
            )
            for selection, expression in (
                ("full", filter_expression),
                ("affected", selected_filter),
            ):
                with self.subTest(package=package, selection=selection):
                    if package == "codex-cli":
                        self.assertIn(
                            "(package(codex-cli) & binary(=app_server_daemon_windows))",
                            expression,
                        )
                        self.assertNotIn("binary(=login)", expression)
                        self.assertNotIn("binary(=execpolicy)", expression)
                    if package == "codex-core":
                        self.assertIn(
                            "(package(codex-core) & binary(=windows_sandbox))",
                            expression,
                        )
                        self.assertNotIn(
                            "windows_elevated_temp_only_core_and_direct_spawn_enforce_carveouts",
                            expression,
                        )
                    if package == "codex-exec-server":
                        self.assertIn(
                            "(package(codex-exec-server) & binary(=exec_process) & test(/^windows_sandbox::/))",
                            expression,
                        )
                        self.assertNotIn(
                            "(package(codex-exec-server) & binary(=exec_process))",
                            expression,
                        )
                        for test_name in (
                            "windows_sandbox::powershell_alias_falls_back_without_primary_runtime_over_rpc::lowercase_pwsh",
                            "windows_sandbox::powershell_alias_falls_back_without_primary_runtime_over_rpc::uppercase_pwsh",
                            "windows_sandbox::powershell_alias_falls_back_without_primary_runtime_over_rpc::lowercase_powershell",
                            "windows_sandbox::powershell_alias_falls_back_without_primary_runtime_over_rpc::mixed_case_powershell",
                            "windows_sandbox::tmpdir_uses_command_environment_over_rpc::mxc",
                            "windows_sandbox::tmpdir_uses_command_environment_over_rpc::elevated",
                        ):
                            self.assertRegex(test_name, "^windows_sandbox::")
                        for test_name in neutral_tests[package]:
                            self.assertNotRegex(test_name, "^windows_sandbox::")
                    prefix = f"(package({package}) & test(/(?:^|::)(?:"
                    if prefix not in expression:
                        self.assertNotIn(package, expected_tests)
                        continue
                    start = expression.index(prefix) + len(prefix)
                    end = expression.index(")(?:$|::)/))", start)
                    package_filter = expression[start:end]
                    pattern = "(?:^|::)(?:" + package_filter + ")(?:$|::)"
                    for test_name in expected_tests.get(package, ()):
                        self.assertEqual(1, package_filter.split("|").count(test_name))
                        self.assertRegex(test_name, pattern)
                    for test_name in parameterized_tests.get(package, ()):
                        self.assertRegex(test_name, pattern)
                    for test_name in neutral_tests.get(package, ()):
                        self.assertNotRegex(test_name, pattern)

    def test_windows_sandbox_owner_selects_native_aggregate(self) -> None:
        plan = self.plan_json(
            "--file", "codex-rs/windows-sandbox-rs/src/lib.rs", "--mode", "full"
        )
        commands = self.command_lines(plan)

        self.assertIn("codex-windows-sandbox", plan["selected_packages"])
        self.assertIn(self.windows_workspace_aggregate_argv(), commands)
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-windows-sandbox",
            ],
            commands,
        )

    def test_full_mode_uses_windows_aggregate_and_explicit_exclusions(self) -> None:
        plan = self.plan_json("--file", "scripts/cargo-validate.py", "--mode", "full")
        commands = self.command_lines(plan)
        windows_argv = self.windows_workspace_aggregate_argv()

        self.assertEqual(1, commands.count(windows_argv))
        self.assertNotIn(["just", "test"], commands)
        windows_commands = [
            command
            for command in plan["commands"]  # type: ignore[index]
            if command["kind"] == "windows-nextest-workspace"
        ]
        self.assertEqual(1, len(windows_commands))
        windows_command = windows_commands[0]
        self.assertEqual(windows_argv, windows_command["argv"])
        windows_index = commands.index(windows_argv)
        self.assertEqual("windows-nextest-workspace", windows_command["kind"])
        self.assertEqual(
            {
                "platform": "windows",
                "executor": "powershell",
                "classification": "platform-neutral-test",
                "resource_profile": "windows_nextest",
                "artifact_policy": "ephemeral-codex-exe",
            },
            {
                key: windows_command[key]
                for key in (
                    "platform",
                    "executor",
                    "classification",
                    "resource_profile",
                    "artifact_policy",
                )
            },
        )
        exclusions = [
            command
            for command in plan["commands"]  # type: ignore[index]
            if command["classification"]
            in {"windows-only-excluded", "macos-not-applicable"}
        ]
        self.assertEqual(
            ["windows-only-excluded", "macos-not-applicable"],
            [command["classification"] for command in exclusions],
        )
        self.assertTrue(all(command["argv"] == [] for command in exclusions))
        self.assertEqual(
            [
                "platform-neutral-test",
                "windows-only-excluded",
                "macos-not-applicable",
            ],
            [
                command["classification"]
                for command in plan["commands"][windows_index : windows_index + 3]  # type: ignore[index]
            ],
        )

        process = self.run_planner(
            "plan",
            "--file",
            "scripts/cargo-validate.py",
            "--mode",
            "full",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
        )
        self.assertIn("(excluded: windows-only-excluded)", process.stdout)
        self.assertIn("(excluded: macos-not-applicable)", process.stdout)
        self.assertIn("platform: windows", process.stdout)
        self.assertIn("executor: powershell", process.stdout)

        justfile = (REPO_ROOT / "justfile").read_text(encoding="utf-8")
        windows_test_recipe = justfile.split("[windows]\ntest *args:\n", 1)[1].split(
            "\n\n", 1
        )[0]
        self.assertNotIn("cargo nextest run", windows_test_recipe)
        self.assertIn(
            "./scripts/cargo-guard.sh verify --file <corrected-path> --mode standard",
            windows_test_recipe,
        )
        self.assertIn(
            "--mode full remains the complete collector",
            windows_test_recipe,
        )
        self.assertIn("--test-filter", windows_test_recipe)
        self.assertIn("--wsl-test-filter", windows_test_recipe)
        self.assertIn("--python-test", windows_test_recipe)

    def test_full_mode_scopes_wsl_test_preparation_and_runtime_to_explicit_linux_unix_packages(
        self,
    ) -> None:
        files = (
            "codex-rs/core/Cargo.toml",
            "codex-rs/diagnostics/Cargo.toml",
            "codex-rs/exec-server-cli/Cargo.toml",
            "codex-rs/file-search/Cargo.toml",
            "codex-rs/plugin-host/Cargo.toml",
            "codex-rs/responses-api-proxy/Cargo.toml",
            "codex-rs/uds/Cargo.toml",
            "codex-rs/linux-sandbox/Cargo.toml",
            "codex-rs/wpp-server/Cargo.toml",
        )
        file_args = tuple(
            argument for file_path in files for argument in ("--file", file_path)
        )
        plans = {
            mode: self.plan_json(*file_args, "--mode", mode)
            for mode in ("quick", "standard", "strict", "full")
        }
        commands_by_mode = {
            mode: self.command_lines(plan) for mode, plan in plans.items()
        }
        packages = (
            "codex-core",
            "codex-diagnostics",
            "codex-exec-server-cli",
            "codex-file-search",
            "codex-plugin-host",
            "codex-responses-api-proxy",
            "codex-uds",
            "codex-linux-sandbox",
            "codex-wpp-server",
        )
        wsl_runtime_packages = {
            "codex-diagnostics",
            "codex-exec-server-cli",
            "codex-file-search",
            "codex-plugin-host",
            "codex-responses-api-proxy",
            "codex-uds",
            "codex-linux-sandbox",
            "codex-wpp-server",
        }

        for plan in plans.values():
            self.assertNotIn("wsl_runtime_packages", plan)
        for mode, commands in commands_by_mode.items():
            for package in packages:
                with self.subTest(mode=mode, package=package, rung="check"):
                    self.assertIn(
                        [
                            "./scripts/cargo-guard.sh",
                            "cargo",
                            "check",
                            "-p",
                            package,
                        ],
                        commands,
                    )

        full_commands = commands_by_mode["full"]
        for package in packages:
            test_preparation = (
                [
                    "./scripts/cargo-guard.sh",
                    "cargo",
                    "check",
                    "-p",
                    package,
                    "--tests",
                ],
                [
                    "./scripts/cargo-guard.sh",
                    "cargo",
                    "test",
                    "-p",
                    package,
                    "--no-run",
                ],
            )
            for argv in test_preparation:
                with self.subTest(mode="full", package=package, argv=argv):
                    assertion = (
                        self.assertIn
                        if package in wsl_runtime_packages
                        else self.assertNotIn
                    )
                    assertion(argv, full_commands)

        for package in packages:
            with self.subTest(mode="full", package=package, rung="runtime"):
                assertion = (
                    self.assertIn
                    if package in wsl_runtime_packages
                    else self.assertNotIn
                )
                assertion(
                    [
                        "./scripts/cargo-guard.sh",
                        "cargo",
                        "test",
                        "-p",
                        package,
                        "--no-fail-fast",
                    ],
                    full_commands,
                )

        for mode in ("standard", "strict", "full"):
            commands = commands_by_mode[mode]
            for package in packages:
                test_preparation = (
                    [
                        "./scripts/cargo-guard.sh",
                        "cargo",
                        "check",
                        "-p",
                        package,
                        "--tests",
                    ],
                    [
                        "./scripts/cargo-guard.sh",
                        "cargo",
                        "test",
                        "-p",
                        package,
                        "--no-run",
                    ],
                    [
                        "./scripts/cargo-guard.sh",
                        "cargo",
                        "test",
                        "-p",
                        package,
                        "--no-fail-fast",
                    ],
                )
                for argv in test_preparation:
                    with self.subTest(mode=mode, package=package, argv=argv):
                        assertion = (
                            self.assertIn
                            if package in wsl_runtime_packages
                            else self.assertNotIn
                        )
                        assertion(argv, commands)

        quick_commands = commands_by_mode["quick"]
        for package in packages:
            test_preparation = (
                [
                    "./scripts/cargo-guard.sh",
                    "cargo",
                    "check",
                    "-p",
                    package,
                    "--tests",
                ],
                [
                    "./scripts/cargo-guard.sh",
                    "cargo",
                    "test",
                    "-p",
                    package,
                    "--no-run",
                ],
                [
                    "./scripts/cargo-guard.sh",
                    "cargo",
                    "test",
                    "-p",
                    package,
                    "--no-fail-fast",
                ],
            )
            for argv in test_preparation:
                with self.subTest(mode="quick", package=package, argv=argv):
                    self.assertNotIn(argv, quick_commands)

    def test_windows_helper_and_harness_select_direct_python_validation(self) -> None:
        planner = load_planner_module()
        self.assertIn(
            "scripts/cargo-validate-windows.ps1", planner.VALIDATION_TOOLING_PATHS
        )
        self.assertNotIn(
            "scripts/test-cargo-validate-windows.py", planner.VALIDATION_TOOLING_PATHS
        )
        for file_path in (
            "scripts/cargo-validate-windows.ps1",
            "scripts/test-cargo-validate-windows.py",
        ):
            with self.subTest(file_path=file_path):
                plan = self.plan_json("--file", file_path, "--mode", "standard")
                commands = self.command_lines(plan)
                self.assertIn(["python3", "scripts/test-cargo-validate.py"], commands)
                self.assertIn(
                    ["python3", "scripts/test-cargo-validate-windows.py"], commands
                )

    def test_validation_map_selects_planner_and_windows_executor_tests(self) -> None:
        plan = self.plan_json(
            "--file", "scripts/cargo-validation.toml", "--mode", "standard"
        )
        commands = self.command_lines(plan)
        for argv in (
            ["python3", "scripts/test-cargo-validate.py"],
            ["python3", "scripts/test-cargo-validate-windows.py"],
        ):
            self.assertIn(argv, commands)

    def test_verify_delegates_windows_aggregate_by_direct_powershell_argv(
        self,
    ) -> None:
        planner = load_planner_module()
        self.assertEqual(
            "/mnt/c/Program Files/PowerShell/7/pwsh.exe",
            planner.WINDOWS_EXECUTOR_POWERSHELL,
        )
        receipt_dir = self.repo_root / "windows-delegation-receipts"
        wsl_log_path = self.repo_root / "wsl-command-ran.txt"
        wsl_stub_path = self.repo_root / "wsl-command.py"
        wsl_stub_path.write_text(
            f"from pathlib import Path\nPath({str(wsl_log_path)!r}).write_text('ran')\n"
        )
        wsl_command = planner.CommandEntry(
            argv=(sys.executable, str(wsl_stub_path)),
            reason="WSL fixture",
            kind="wsl-fixture",
            platform="wsl",
            executor="command",
            classification="command",
        )
        windows_command = self.windows_aggregate_command(planner)
        exclusions = [
            self.exclusion_command(planner, "windows-only-excluded"),
            self.exclusion_command(planner, "macos-not-applicable"),
        ]
        plan = self.windows_verification_plan(
            planner, [wsl_command, windows_command, *exclusions], receipt_dir
        )
        manifest_path = self.write_windows_manifest_fixture(planner, plan)
        summary_line = json.dumps(
            {
                "schema": 1,
                "status": "success",
                "exit_code": 0,
                "evidence_dir": r"F:\\.cache\\cw\\r\\fixture\\e",
                "result_path": r"F:\\.cache\\cw\\r\\fixture\\e\\result.json",
            },
            separators=(",", ":"),
        )
        (
            pwsh_path,
            tool_dir,
            pwsh_argv_path,
            wslpath_argv_path,
            cargo_marker_path,
        ) = self.write_windows_executor_tools(summary_line=summary_line)

        with (
            mock.patch.object(
                planner,
                "WINDOWS_EXECUTOR_POWERSHELL",
                str(pwsh_path),
            ),
            mock.patch.dict(
                os.environ, {"PATH": self.windows_fixture_path(tool_dir)}, clear=False
            ),
        ):
            status = planner.verify_plan(plan, self.repo_root, keep_going=False)

        self.assertEqual(0, status)
        self.assertEqual("ran", wsl_log_path.read_text())
        self.assertFalse(cargo_marker_path.exists())
        helper_path = self.repo_root / "scripts" / "cargo-validate-windows.ps1"
        self.assertEqual(
            [
                ["-w", str(helper_path.resolve())],
                ["-w", str(manifest_path.resolve())],
            ],
            [json.loads(line) for line in wslpath_argv_path.read_text().splitlines()],
        )
        self.assertEqual(
            [
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                f"WINPATH:{helper_path.resolve()}",
                "-Manifest",
                f"WINPATH:{manifest_path.resolve()}",
            ],
            json.loads(pwsh_argv_path.read_text()),
        )

        entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual(
            ["executed", "executed", "excluded", "excluded"],
            [entry["coverage"] for entry in entries],
        )
        self.assertEqual([0, 0, 0, 0], [entry["status"] for entry in entries])
        self.assertEqual("windows-only-excluded", entries[2]["coverage_source"])
        self.assertEqual("macos-not-applicable", entries[3]["coverage_source"])
        self.assertEqual(
            r"F:\\.cache\\cw\\r\\fixture\\e", entries[1]["windows_evidence_dir"]
        )
        self.assertEqual(
            r"F:\\.cache\\cw\\r\\fixture\\e\\result.json",
            entries[1]["windows_result_path"],
        )
        for entry, command in zip(entries, plan.commands, strict=True):
            self.assertEqual(command.platform, entry["platform"])
            self.assertEqual(command.executor, entry["executor"])
            self.assertEqual(command.classification, entry["classification"])
            self.assertEqual(command.artifact_policy, entry["artifact_policy"])
        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertEqual("full", summary["coverage"])
        self.assertEqual(2, summary["excluded_count"])
        self.assertEqual(2, summary["covered_count"])

    def test_windows_executor_setup_and_summary_failures_fail_closed(self) -> None:
        planner = load_planner_module()
        scenarios = (
            ("missing-pwsh", "valid", 0, 0, "failed to launch"),
            ("unlaunchable-pwsh", "valid", 0, 0, "failed to launch"),
            ("wslpath-failure", "valid", 0, 9, "wslpath -w"),
            ("invalid-summary", "not-json", 0, 0, "invalid Windows helper summary"),
            ("summary-process-mismatch", "valid", 7, 0, "exit_code"),
        )
        for (
            label,
            summary_kind,
            process_exit,
            wslpath_exit,
            expected_error,
        ) in scenarios:
            with self.subTest(label=label):
                receipt_dir = self.repo_root / f"windows-{label}-receipts"
                plan = self.windows_verification_plan(
                    planner, [self.windows_aggregate_command(planner)], receipt_dir
                )
                self.write_windows_manifest_fixture(planner, plan)
                valid_summary = json.dumps(
                    {
                        "schema": 1,
                        "status": "success",
                        "exit_code": 0,
                        "evidence_dir": r"F:\\.cache\\e",
                        "result_path": r"F:\\.cache\\e\\result.json",
                    },
                    separators=(",", ":"),
                )
                summary_line = (
                    valid_summary if summary_kind == "valid" else str(summary_kind)
                )
                (
                    pwsh_path,
                    tool_dir,
                    _pwsh_argv_path,
                    _wslpath_argv_path,
                    cargo_marker_path,
                ) = self.write_windows_executor_tools(
                    summary_line=summary_line,
                    exit_code=process_exit,
                    wslpath_exit_code=wslpath_exit,
                )
                if label == "missing-pwsh":
                    pwsh_path.unlink()
                elif label == "unlaunchable-pwsh":
                    pwsh_path.chmod(0o644)
                with (
                    mock.patch.object(
                        planner, "WINDOWS_EXECUTOR_POWERSHELL", str(pwsh_path)
                    ),
                    mock.patch.dict(
                        os.environ,
                        {"PATH": self.windows_fixture_path(tool_dir)},
                        clear=False,
                    ),
                ):
                    status = planner.verify_plan(plan, self.repo_root, keep_going=False)

                self.assertEqual(2, status)
                self.assertFalse(cargo_marker_path.exists())
                entry = json.loads(
                    (receipt_dir / "last-run.jsonl").read_text().splitlines()[0]
                )
                self.assertEqual(
                    "setup_failed"
                    if label in {"missing-pwsh", "unlaunchable-pwsh"}
                    or wslpath_exit != 0
                    else "executed",
                    entry["coverage"],
                )
                failure = entry.get("windows_executor_error") or entry.get(
                    "windows_helper_summary_error"
                )
                self.assertIn(expected_error, failure)

    def test_windows_helper_rejects_obsolete_candidate_materialization_status(
        self,
    ) -> None:
        planner = load_planner_module()
        summary_path = self.repo_root / "obsolete-windows-helper-summary.stdout.log"
        summary_path.write_text(
            json.dumps(
                {
                    "schema": 1,
                    "status": "candidate-materialization-required",
                    "exit_code": 2,
                    "evidence_dir": r"F:\\.cache\\e",
                    "result_path": r"F:\\.cache\\e\\result.json",
                },
                separators=(",", ":"),
            )
            + "\n"
        )

        with self.assertRaisesRegex(
            planner.PlannerError,
            r"^invalid Windows helper summary: unknown status$",
        ):
            planner.read_windows_helper_summary(summary_path, 2)

    def test_windows_verify_requires_current_receipt_before_native_launch(self) -> None:
        planner = load_planner_module()
        plan = self.windows_verification_plan(
            planner, [self.windows_aggregate_command(planner)], None
        )
        summary_line = json.dumps(
            {
                "schema": 1,
                "status": "success",
                "exit_code": 0,
                "evidence_dir": r"F:\\.cache\\e",
                "result_path": r"F:\\.cache\\e\\result.json",
            },
            separators=(",", ":"),
        )
        (
            pwsh_path,
            tool_dir,
            _pwsh_argv_path,
            _wslpath_argv_path,
            cargo_marker_path,
        ) = self.write_windows_executor_tools(summary_line=summary_line)
        with (
            mock.patch.object(
                planner,
                "WINDOWS_EXECUTOR_POWERSHELL",
                str(pwsh_path),
            ),
            mock.patch.dict(
                os.environ, {"PATH": self.windows_fixture_path(tool_dir)}, clear=False
            ),
            self.assertRaises(planner.PlannerError) as context,
        ):
            planner.verify_plan(plan, self.repo_root, keep_going=False)
        self.assertIn("--no-receipt", str(context.exception))
        self.assertFalse(cargo_marker_path.exists())

    def test_windows_aggregate_retains_resume_partial_and_failure_controls(
        self,
    ) -> None:
        planner = load_planner_module()
        receipt_dir = self.repo_root / "windows-control-receipts"
        windows_command = self.windows_aggregate_command(planner)
        plan = self.windows_verification_plan(planner, [windows_command], receipt_dir)
        self.write_windows_manifest_fixture(planner, plan)
        success_summary = json.dumps(
            {
                "schema": 1,
                "status": "success",
                "exit_code": 0,
                "evidence_dir": r"F:\\.cache\\e",
                "result_path": r"F:\\.cache\\e\\result.json",
            },
            separators=(",", ":"),
        )
        (
            pwsh_path,
            tool_dir,
            pwsh_argv_path,
            _wslpath_argv_path,
            _cargo_marker_path,
        ) = self.write_windows_executor_tools(summary_line=success_summary)
        with (
            mock.patch.object(
                planner,
                "WINDOWS_EXECUTOR_POWERSHELL",
                str(pwsh_path),
            ),
            mock.patch.dict(
                os.environ, {"PATH": self.windows_fixture_path(tool_dir)}, clear=False
            ),
        ):
            self.assertEqual(
                0, planner.verify_plan(plan, self.repo_root, keep_going=False)
            )
            first_argv = pwsh_argv_path.read_text()
            self.assertEqual(
                0,
                planner.verify_plan(
                    plan, self.repo_root, keep_going=False, resume=True
                ),
            )
        self.assertEqual(first_argv, pwsh_argv_path.read_text())
        resume_entry = json.loads(
            (receipt_dir / "last-run.jsonl").read_text().splitlines()[0]
        )
        self.assertEqual("skipped", resume_entry["coverage"])
        self.assertEqual("resume", resume_entry["coverage_source"])
        self.assertEqual(0, resume_entry["status"])

        failure_receipt_dir = self.repo_root / "windows-only-failed-receipts"
        failure_plan = self.windows_verification_plan(
            planner, [self.windows_aggregate_command(planner)], failure_receipt_dir
        )
        self.write_windows_manifest_fixture(planner, failure_plan)
        failed_summary = json.dumps(
            {
                "schema": 1,
                "status": "command-failed",
                "exit_code": 7,
                "evidence_dir": r"F:\\.cache\\e",
                "result_path": r"F:\\.cache\\e\\result.json",
            },
            separators=(",", ":"),
        )
        self.write_windows_executor_tools(summary_line=failed_summary, exit_code=7)
        with (
            mock.patch.object(
                planner,
                "WINDOWS_EXECUTOR_POWERSHELL",
                str(pwsh_path),
            ),
            mock.patch.dict(
                os.environ, {"PATH": self.windows_fixture_path(tool_dir)}, clear=False
            ),
        ):
            self.assertEqual(
                7, planner.verify_plan(failure_plan, self.repo_root, keep_going=False)
            )
            self.write_windows_executor_tools(summary_line=success_summary)
            self.assertEqual(
                0,
                planner.verify_plan(
                    failure_plan,
                    self.repo_root,
                    keep_going=False,
                    only_failed=True,
                ),
            )
        only_failed_entry = json.loads(
            (failure_receipt_dir / "last-run.jsonl").read_text().splitlines()[0]
        )
        self.assertEqual("executed", only_failed_entry["coverage"])
        self.assertEqual("only-failed", only_failed_entry["partial_mode"])

        wsl_log_path = self.repo_root / "post-windows-wsl-log.txt"
        wsl_stub_path = self.repo_root / "post-windows-wsl.py"
        wsl_stub_path.write_text(
            f"from pathlib import Path\nPath({str(wsl_log_path)!r}).write_text('ran')\n"
        )
        trailing_wsl_command = planner.CommandEntry(
            argv=(sys.executable, str(wsl_stub_path)),
            reason="trailing WSL fixture",
            kind="wsl-fixture",
            platform="wsl",
            executor="command",
            classification="command",
        )
        stop_receipt_dir = self.repo_root / "windows-stop-receipts"
        stop_plan = self.windows_verification_plan(
            planner,
            [
                self.windows_aggregate_command(planner),
                trailing_wsl_command,
                self.exclusion_command(planner, "windows-only-excluded"),
                self.exclusion_command(planner, "macos-not-applicable"),
            ],
            stop_receipt_dir,
        )
        self.write_windows_manifest_fixture(planner, stop_plan)
        self.write_windows_executor_tools(summary_line=failed_summary, exit_code=7)
        with (
            mock.patch.object(
                planner,
                "WINDOWS_EXECUTOR_POWERSHELL",
                str(pwsh_path),
            ),
            mock.patch.dict(
                os.environ, {"PATH": self.windows_fixture_path(tool_dir)}, clear=False
            ),
        ):
            self.assertEqual(
                7, planner.verify_plan(stop_plan, self.repo_root, keep_going=False)
            )
        self.assertFalse(wsl_log_path.exists())
        stop_entries = [
            json.loads(line)
            for line in (stop_receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual("not-run-after-failure", stop_entries[1]["coverage_source"])
        self.assertEqual("wsl", stop_entries[1]["platform"])
        self.assertEqual("command", stop_entries[1]["executor"])
        self.assertEqual(
            ["excluded", "excluded"],
            [entry["coverage"] for entry in stop_entries[2:]],
        )
        self.assertEqual(
            ["windows-only-excluded", "macos-not-applicable"],
            [entry["coverage_source"] for entry in stop_entries[2:]],
        )
        self.assertEqual([0, 0], [entry["status"] for entry in stop_entries[2:]])

        keep_going_receipt_dir = self.repo_root / "windows-keep-going-receipts"
        keep_going_plan = self.windows_verification_plan(
            planner,
            [self.windows_aggregate_command(planner), trailing_wsl_command],
            keep_going_receipt_dir,
        )
        self.write_windows_manifest_fixture(planner, keep_going_plan)
        with (
            mock.patch.object(
                planner,
                "WINDOWS_EXECUTOR_POWERSHELL",
                str(pwsh_path),
            ),
            mock.patch.dict(
                os.environ, {"PATH": self.windows_fixture_path(tool_dir)}, clear=False
            ),
        ):
            self.assertEqual(
                7, planner.verify_plan(keep_going_plan, self.repo_root, keep_going=True)
            )
        self.assertEqual("ran", wsl_log_path.read_text())

        completion_unknown_receipt_dir = (
            self.repo_root / "windows-completion-unknown-receipts"
        )
        completion_unknown_plan = self.windows_verification_plan(
            planner,
            [self.windows_aggregate_command(planner), trailing_wsl_command],
            completion_unknown_receipt_dir,
        )
        self.write_windows_manifest_fixture(planner, completion_unknown_plan)
        self.write_windows_executor_tools(summary_line="not-json")
        wsl_log_path.unlink(missing_ok=True)
        with (
            mock.patch.object(
                planner,
                "WINDOWS_EXECUTOR_POWERSHELL",
                str(pwsh_path),
            ),
            mock.patch.dict(
                os.environ, {"PATH": self.windows_fixture_path(tool_dir)}, clear=False
            ),
        ):
            self.assertEqual(
                2,
                planner.verify_plan(
                    completion_unknown_plan, self.repo_root, keep_going=True
                ),
            )
        self.assertFalse(wsl_log_path.exists())
        completion_unknown_entries = [
            json.loads(line)
            for line in (completion_unknown_receipt_dir / "last-run.jsonl")
            .read_text()
            .splitlines()
        ]
        self.assertIn(
            "invalid Windows helper summary",
            completion_unknown_entries[0]["windows_helper_summary_error"],
        )
        self.assertEqual(
            "not-run-after-failure", completion_unknown_entries[1]["coverage_source"]
        )

        missing_completion_receipt_dir = (
            self.repo_root / "windows-missing-completion-receipts"
        )
        missing_completion_plan = self.windows_verification_plan(
            planner,
            [self.windows_aggregate_command(planner), trailing_wsl_command],
            missing_completion_receipt_dir,
        )
        self.write_windows_manifest_fixture(planner, missing_completion_plan)
        wsl_log_path.unlink(missing_ok=True)
        pwsh_path.unlink()
        with (
            mock.patch.object(planner, "WINDOWS_EXECUTOR_POWERSHELL", str(pwsh_path)),
            mock.patch.dict(
                os.environ, {"PATH": self.windows_fixture_path(tool_dir)}, clear=False
            ),
        ):
            self.assertEqual(
                2,
                planner.verify_plan(
                    missing_completion_plan, self.repo_root, keep_going=True
                ),
            )
        self.assertFalse(wsl_log_path.exists())
        missing_completion_entries = [
            json.loads(line)
            for line in (missing_completion_receipt_dir / "last-run.jsonl")
            .read_text()
            .splitlines()
        ]
        self.assertIn(
            "failed to launch",
            missing_completion_entries[0]["windows_executor_error"],
        )
        self.assertEqual(
            "not-run-after-failure", missing_completion_entries[1]["coverage_source"]
        )

        from_index_receipt_dir = self.repo_root / "windows-from-index-receipts"
        from_index_plan = self.windows_verification_plan(
            planner,
            [trailing_wsl_command, self.windows_aggregate_command(planner)],
            from_index_receipt_dir,
        )
        self.write_windows_manifest_fixture(planner, from_index_plan)
        self.write_windows_executor_tools(summary_line=success_summary)
        wsl_log_path.unlink(missing_ok=True)
        with (
            mock.patch.object(
                planner,
                "WINDOWS_EXECUTOR_POWERSHELL",
                str(pwsh_path),
            ),
            mock.patch.dict(
                os.environ, {"PATH": self.windows_fixture_path(tool_dir)}, clear=False
            ),
        ):
            self.assertEqual(
                0,
                planner.verify_plan(
                    from_index_plan,
                    self.repo_root,
                    keep_going=False,
                    from_index=2,
                ),
            )
        self.assertFalse(wsl_log_path.exists())
        from_index_entries = [
            json.loads(line)
            for line in (from_index_receipt_dir / "last-run.jsonl")
            .read_text()
            .splitlines()
        ]
        self.assertEqual(
            "partial:before-index", from_index_entries[0]["coverage_source"]
        )
        self.assertEqual("executed", from_index_entries[1]["coverage"])

    def test_existing_wsl_commands_and_candidate_identity_are_deterministic(
        self,
    ) -> None:
        planner = load_planner_module()
        plan = self.plan_json(
            "--file", "codex-rs/core/src/config/mod.rs", "--mode", "standard"
        )
        check = self.command_for_argv(
            plan, ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-core"]
        )
        self.assertEqual(
            {
                "platform": "wsl",
                "executor": "cargo-guard",
                "classification": "build-like",
                "artifact_policy": "none",
            },
            {
                key: check[key]
                for key in ("platform", "executor", "classification", "artifact_policy")
            },
        )
        windows_command = next(
            command
            for command in plan["commands"]  # type: ignore[index]
            if command["kind"] == "windows-nextest-packages"
        )
        self.assertEqual(
            [
                "codex-core",
                "codex-cli",
                "codex-code-mode-host",
                "codex-rmcp-client",
                "codex-message-board-mcp",
            ],
            [
                package
                for flag, package in zip(
                    windows_command["argv"], windows_command["argv"][1:]
                )
                if flag == "-p"
            ],
        )
        self.assertTrue(
            all(
                command["artifact_policy"] == "none"
                for command in plan["commands"]  # type: ignore[index]
                if command["platform"] == "wsl"
            )
        )
        self.assertEqual(
            {"head": None, "merge_head": None, "index_tree": None},
            plan["candidate_identity"],
        )

        self.init_git_repo()
        self.commit_all("initial")
        source = self.repo_root / "codex-rs" / "core" / "src" / "config" / "mod.rs"

        def planned_candidate() -> object:
            state = tuple(
                subprocess.run(
                    ["git", *argv],
                    cwd=self.repo_root,
                    text=True,
                    stdout=subprocess.PIPE,
                    check=True,
                ).stdout
                for argv in (
                    ("show-ref",),
                    ("ls-files", "--stage"),
                    ("status", "--porcelain=v1"),
                )
            )
            candidate = self.plan_json(
                "--file", "codex-rs/core/src/config/mod.rs", "--mode", "standard"
            )["candidate_identity"]
            self.assertEqual(
                state,
                tuple(
                    subprocess.run(
                        ["git", *argv],
                        cwd=self.repo_root,
                        text=True,
                        stdout=subprocess.PIPE,
                        check=True,
                    ).stdout
                    for argv in (
                        ("show-ref",),
                        ("ls-files", "--stage"),
                        ("status", "--porcelain=v1"),
                    )
                ),
            )
            return candidate

        def plan_ids(candidate: object) -> tuple[str, str]:
            manifest = planner.Plan(
                "plan",
                "validation",
                "standard",
                [],
                [],
                [],
                [],
                [],
                [],
                [],
                None,
                "full",
                candidate,
            )
            return (
                planner.plan_resume_id(manifest, "tooling"),
                planner.plan_input_digest(manifest, self.repo_root),
            )

        initial = planned_candidate()
        source.write_text("pub fn config() { let value = 1; }\n")
        subprocess.run(["git", "add", str(source)], cwd=self.repo_root, check=True)
        indexed = planned_candidate()
        self.assertEqual(initial["head"], indexed["head"])
        self.assertNotEqual(initial["index_tree"], indexed["index_tree"])
        self.assertIsNone(initial["merge_head"])
        self.assertNotEqual(plan_ids(initial)[0], plan_ids(indexed)[0])
        self.assertNotEqual(plan_ids(initial)[1], plan_ids(indexed)[1])

        self.commit_all("indexed change")
        committed = planned_candidate()
        self.assertNotEqual(indexed["head"], committed["head"])
        self.assertEqual(indexed["index_tree"], committed["index_tree"])
        self.assertNotEqual(plan_ids(indexed)[0], plan_ids(committed)[0])
        self.assertNotEqual(plan_ids(indexed)[1], plan_ids(committed)[1])

    def test_guard_harness_path_selects_guard_self_tests(self) -> None:
        plan = self.plan_json(
            "--file", "scripts/test-cargo-guard.sh", "--mode", "standard"
        )
        commands = self.command_lines(plan)
        self.assertIn(["bash", "-n", "scripts/test-cargo-guard.sh"], commands)
        self.assertIn(["just", "test-cargo-guard"], commands)

    def test_justfile_path_selects_cheap_entrypoint_checks(self) -> None:
        plan = self.plan_json("--file", "justfile", "--mode", "standard")
        commands = self.command_lines(plan)
        self.assertIn(["just", "--summary"], commands)
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "plan",
                "--file",
                "scripts/cargo-validate.py",
                "--mode",
                "standard",
                "--no-receipt",
            ],
            commands,
        )

    def test_nextest_config_path_selects_profile_shape_check_only(self) -> None:
        plan = self.plan_json(
            "--file", "codex-rs/.config/nextest.toml", "--mode", "standard"
        )
        commands = self.command_lines(plan)
        self.assertIn("nextest_config", plan["selected_surfaces"])
        self.assertTrue(any(command[:2] == ["python3", "-c"] for command in commands))
        self.assertNotIn(["./scripts/cargo-guard.sh", "cargo", "check"], commands)

    def test_mixed_file_unknown_rust_path_keeps_cli_surface(self) -> None:
        plan = self.plan_json(
            "--file",
            "codex-rs/.config/nextest.toml",
            "--file",
            "codex-rs/unmapped-fixture/src/lib.rs",
            "--mode",
            "standard",
        )
        commands = self.command_lines(plan)
        self.assertIn("nextest_config", plan["selected_surfaces"])
        self.assertIn("cli", plan["selected_surfaces"])
        self.assertTrue(
            any(
                "codex-rs/unmapped-fixture/src/lib.rs" in warning
                for warning in plan["warnings"]
            )
        )  # type: ignore[index]
        self.assertIn("codex-unmapped-fixture", plan["selected_packages"])
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-unmapped-fixture",
            ],
            commands,
        )
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-cli",
                "--bin",
                "codex",
            ],
            commands,
        )

    def test_mixed_file_unknown_package_manifest_keeps_cli_surface(self) -> None:
        plan = self.plan_json(
            "--file",
            "codex-rs/.config/nextest.toml",
            "--file",
            "codex-rs/unmapped-fixture/Cargo.toml",
            "--mode",
            "standard",
        )
        commands = self.command_lines(plan)
        self.assertIn("nextest_config", plan["selected_surfaces"])
        self.assertIn("cli", plan["selected_surfaces"])
        self.assertTrue(
            any(
                "codex-rs/unmapped-fixture/Cargo.toml" in warning
                for warning in plan["warnings"]
            )
        )  # type: ignore[index]
        self.assertIn("codex-unmapped-fixture", plan["selected_packages"])
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-unmapped-fixture",
            ],
            commands,
        )
        self.assertIn(
            [
                "./scripts/cargo-guard.sh",
                "cargo",
                "check",
                "-p",
                "codex-cli",
                "--bin",
                "codex",
            ],
            commands,
        )

    def test_unknown_package_fallback_prints_warning_and_strict_fails(self) -> None:
        process = self.run_planner(
            "plan",
            "--file",
            "codex-rs/.config/nextest.toml",
            "--file",
            "codex-rs/unmapped-fixture/Cargo.toml",
            "--mode",
            "standard",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
        )
        self.assertIn("warnings:", process.stdout)
        self.assertIn("codex-rs/unmapped-fixture/Cargo.toml", process.stdout)

        strict_process = self.run_planner(
            "plan",
            "--file",
            "codex-rs/.config/nextest.toml",
            "--file",
            "codex-rs/unmapped-fixture/Cargo.toml",
            "--mode",
            "strict",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )
        self.assertNotEqual(0, strict_process.returncode)
        self.assertIn(
            "strict mode requires explicit validation path rules", strict_process.stderr
        )
        self.assertIn("codex-rs/unmapped-fixture/Cargo.toml", strict_process.stderr)

    def test_known_package_roots_do_not_use_cli_fallback_in_strict(self) -> None:
        plan = self.plan_json(
            "--file",
            "codex-rs/http-client/src/default_client.rs",
            "--mode",
            "strict",
        )

        self.assertEqual([], plan["warnings"])
        self.assertIn("codex-http-client", plan["selected_packages"])
        self.assertIn("cli", plan["selected_surfaces"])
        commands = self.command_lines(plan)
        self.assertIn(
            [
                "just",
                "clippy-strict",
                "-p",
                "codex-http-client",
            ],
            commands,
        )

    def test_final_sync_known_workspace_roots_are_explicit_in_strict_mode(
        self,
    ) -> None:
        cases = {
            "codex-rs/ext/agent-message-board/src/lib.rs": "codex-agent-message-board-extension",
            "codex-rs/websocket-auth/src/lib.rs": "codex-websocket-auth",
            "codex-rs/workload-identity/src/lib.rs": "codex-workload-identity",
        }
        for file_path, package_name in cases.items():
            with self.subTest(file_path=file_path):
                plan = self.plan_json("--file", file_path, "--mode", "strict")
                self.assertEqual([], plan["warnings"])
                self.assertIn(package_name, plan["selected_packages"])
                self.assertIn("cli", plan["selected_surfaces"])
                self.assertIn(
                    ["just", "clippy-strict", "-p", package_name],
                    self.command_lines(plan),
                )

    def test_upstream_sync_new_package_paths_are_explicit_in_strict_mode(self) -> None:
        cases = {
            "codex-agent-message-board-client": (
                "codex-rs/agent-message-board-client/src/client.rs",
                "codex-rs/agent-message-board-client/src/lib.rs",
                "codex-rs/agent-message-board-client/src/protocol.rs",
                "codex-rs/agent-message-board-client/tests/remote_board.rs",
            ),
            "codex-core-plugin-common": (
                "codex-rs/core-plugin-common/src/installed.rs",
                "codex-rs/core-plugin-common/src/lib.rs",
                "codex-rs/core-plugin-common/src/plugin_id.rs",
                "codex-rs/core-plugin-common/src/plugin_id_tests.rs",
            ),
            "codex-diagnostics": (
                "codex-rs/diagnostics/Cargo.toml",
                "codex-rs/diagnostics/src/lib.rs",
            ),
            "codex-direct-tool-timing": (
                "codex-rs/direct-tool-timing/Cargo.toml",
                "codex-rs/direct-tool-timing/src/lib.rs",
                "codex-rs/direct-tool-timing/src/direct_tool_timing_tests.rs",
            ),
            "codex-file-watcher": (
                "codex-rs/file-watcher/src/file_watcher_tests.rs",
                "codex-rs/file-watcher/src/lib.rs",
            ),
            "codex-keyring-store": (
                "codex-rs/keyring-store/src/error_kind.rs",
                "codex-rs/keyring-store/src/error_kind_tests.rs",
                "codex-rs/keyring-store/src/lib.rs",
            ),
            "codex-message-board": (
                "codex-rs/message-board/Cargo.toml",
                "codex-rs/message-board/src/local/connection.rs",
                "codex-rs/message-board/tests/local_board.rs",
            ),
            "codex-message-board-mcp": (
                "codex-rs/message-board-mcp/Cargo.toml",
                "codex-rs/message-board-mcp/src/lib.rs",
                "codex-rs/message-board-mcp/src/main.rs",
                "codex-rs/message-board-mcp/tests/startup.rs",
            ),
            "codex-multi-env-copy-file": (
                "codex-rs/ext/multi-env-copy-file/Cargo.toml",
                "codex-rs/ext/multi-env-copy-file/src/extension.rs",
                "codex-rs/ext/multi-env-copy-file/src/lib.rs",
                "codex-rs/ext/multi-env-copy-file/src/tool.rs",
                "codex-rs/ext/multi-env-copy-file/tests/copy_file.rs",
                "codex-rs/ext/multi-env-copy-file/tests/suite/connectivity.rs",
                "codex-rs/ext/multi-env-copy-file/tests/suite/mod.rs",
                "codex-rs/ext/multi-env-copy-file/tests/suite/transfers.rs",
            ),
            "codex-responses-api-proxy": (
                "codex-rs/responses-api-proxy/Cargo.toml",
                "codex-rs/responses-api-proxy/src/lib.rs",
                "codex-rs/responses-api-proxy/src/auth_tests.rs",
            ),
            "codex-runtime-agent-instance": (
                "codex-rs/runtime-agent-instance/Cargo.toml",
                "codex-rs/runtime-agent-instance/src/lib.rs",
                "codex-rs/runtime-agent-instance/src/bootstrap_tests.rs",
            ),
            "codex-utils-cargo-bin": (
                "codex-rs/utils/cargo-bin/src/executable.rs",
                "codex-rs/utils/cargo-bin/src/lib.rs",
            ),
            "codex-utils-critical-path": (
                "codex-rs/utils/critical-path/Cargo.toml",
                "codex-rs/utils/critical-path/src/lib.rs",
                "codex-rs/utils/critical-path/src/critical_path_tests.rs",
            ),
        }
        for package_name, paths in cases.items():
            for file_path in paths:
                with self.subTest(file_path=file_path):
                    plan = self.plan_json("--file", file_path, "--mode", "strict")
                    self.assertEqual([], plan["warnings"])
                    self.assertEqual([package_name], plan["selected_packages"])
                    self.assertEqual(["cli"], plan["selected_surfaces"])
                    self.assertIn(
                        [
                            "./scripts/cargo-guard.sh",
                            "cargo",
                            "check",
                            "-p",
                            package_name,
                        ],
                        self.command_lines(plan),
                    )
                    self.assertIn(
                        ["just", "clippy-strict", "-p", package_name],
                        self.command_lines(plan),
                    )

    def test_message_board_plugin_inputs_select_direct_follower_packages(self) -> None:
        paths = (
            "codex-rs/message-board-mcp/plugin/.codex-plugin/plugin.json",
            "codex-rs/message-board-mcp/plugin/.mcp.json",
        )
        expected_packages = ["codex-core", "codex-message-board-mcp"]
        cargo_check = ["./scripts/cargo-guard.sh", "cargo", "check", "-p"]
        normal_filter = None
        cases = [(path, "standard") for path in paths] + [(paths[0], "strict")]
        for file_path, mode in cases:
            with self.subTest(file_path=file_path, mode=mode):
                plan = self.plan_json("--file", file_path, "--mode", mode)
                self.assertEqual([file_path], plan["changed_files"])
                self.assertEqual([], plan["warnings"])
                self.assertEqual(expected_packages, plan["selected_packages"])
                self.assertEqual(["cli"], plan["selected_surfaces"])
                self.assertEqual(["runtime"], plan["flags"])
                native = next(
                    command
                    for command in plan["commands"]
                    if command["kind"] == "windows-nextest-packages"
                )
                argv = native["argv"]
                if (file_path, mode) == (paths[0], "standard"):
                    normal_filter = argv[argv.index("-E") + 1]
                for package in expected_packages:
                    self.assertIn([*cargo_check, package], self.command_lines(plan))
                    self.assertIn(f"package({package})", argv[argv.index("-E") + 1])

        self.assertIsNotNone(normal_filter)
        test_filter = "test(=synthetic_plugin_case)"
        focused = self.plan_json(
            "--file", paths[0], "--mode", "standard", "--test-filter", test_filter
        )
        self.assertEqual(expected_packages, focused["selected_packages"])
        focused_native = next(
            command
            for command in focused["commands"]
            if command["kind"] == "windows-nextest-packages"
        )
        focused_argv = focused_native["argv"]
        self.assertEqual(
            f"{normal_filter} & ({test_filter})",
            focused_argv[focused_argv.index("-E") + 1],
        )
        self.assertFalse(
            any(
                command["resource_profile"] == "package_test"
                or command["argv"][:1] == ["python3"]
                for command in focused["commands"]
            )
        )
        python_case = "CargoValidateTests.test_synthetic"
        python_focused = self.plan_json(
            "--file",
            paths[0],
            "--file",
            "scripts/cargo-validate.py",
            "--mode",
            "standard",
            "--python-test",
            "validate-tests",
            python_case,
        )
        self.assertEqual(expected_packages, python_focused["selected_packages"])
        self.assertFalse(
            any(
                command["kind"] == "windows-nextest-packages"
                or command["resource_profile"] == "package_test"
                for command in python_focused["commands"]
            )
        )
        self.assertIn(
            ["python3", "scripts/test-cargo-validate.py", python_case],
            self.command_lines(python_focused),
        )

    def test_deleted_unowned_rust_path_does_not_block_current_workspace_validation(
        self,
    ) -> None:
        deleted_path = (
            self.repo_root / "codex-rs" / "deleted-package" / "src" / "lib.rs"
        )
        deleted_path.parent.mkdir(parents=True, exist_ok=True)
        deleted_path.write_text('#[cfg(feature = "removed")]\npub fn removed() {}\n')
        subprocess.run(
            ["git", "init"], cwd=self.repo_root, stdout=subprocess.DEVNULL, check=True
        )
        subprocess.run(["git", "add", "."], cwd=self.repo_root, check=True)
        subprocess.run(
            [
                "git",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
            cwd=self.repo_root,
            stdout=subprocess.DEVNULL,
            check=True,
        )
        deleted_path.unlink()

        plan = self.plan_json(
            "--file", "codex-rs/deleted-package/src/lib.rs", "--mode", "standard"
        )
        commands = self.command_lines(plan)

        self.assertNotIn(["just", "fmt"], commands)

        prep_plan = self.action_json(
            "prep-plan",
            "--file",
            "codex-rs/deleted-package/src/lib.rs",
            "--mode",
            "standard",
        )
        prep_commands = self.command_lines(prep_plan)
        self.assertIn(["just", "fmt"], prep_commands)

    def test_missing_unowned_rust_path_still_fails_closed(self) -> None:
        process = self.run_planner(
            "plan",
            "--file",
            "codex-rs/missing-package/src/lib.rs",
            "--mode",
            "standard",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )

        self.assertNotEqual(0, process.returncode)
        self.assertIn("not owned by a Cargo workspace package", process.stderr)

    def test_revision_selectors_account_for_retired_durable_paths(self) -> None:
        retired_paths = ["scripts/removed-tool.py", "scripts/test-removed-tool.py"]
        for file_path in retired_paths:
            path = self.repo_root / file_path
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("# removed tooling\n")
        self.init_git_repo()
        base_commit = self.commit_all("initial tooling")
        for file_path in retired_paths:
            (self.repo_root / file_path).unlink()
        (self.repo_root / "scripts" / "cargo-validate.py").write_text(
            "# current planner\n"
        )
        deletion_commit = self.commit_all("retire tooling and update planner")

        for selectors in (
            ["--range", f"{base_commit}..{deletion_commit}"],
            ["--commit", deletion_commit],
        ):
            with self.subTest(selectors=selectors):
                plan = self.plan_json(*selectors, "--mode", "standard")
                self.assertEqual(
                    ["scripts/cargo-validate.py", *retired_paths], plan["changed_files"]
                )
                self.assertEqual(["validation_tooling"], plan["selected_surfaces"])
                self.assertIn(
                    ["python3", "scripts/test-cargo-validate.py"],
                    self.command_lines(plan),
                )

    def test_changed_selector_accounts_for_staged_and_unstaged_durable_deletions(
        self,
    ) -> None:
        retired_paths = ["scripts/removed-tool.py", "scripts/test-removed-tool.py"]
        for file_path in retired_paths:
            path = self.repo_root / file_path
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("# removed tooling\n")
        self.init_git_repo()
        self.commit_all("initial tooling")
        for file_path in retired_paths:
            (self.repo_root / file_path).unlink()
        subprocess.run(
            ["git", "add", "--", retired_paths[0]], cwd=self.repo_root, check=True
        )

        plan = self.plan_json("--changed", "--mode", "standard")
        self.assertEqual(retired_paths, plan["changed_files"])
        self.assertEqual([], self.command_lines(plan))

        for file_path in retired_paths:
            with self.subTest(explicit_file=file_path):
                process = self.run_planner(
                    "plan",
                    "--changed",
                    "--file",
                    file_path,
                    "--mode",
                    "standard",
                    "--no-receipt",
                    "--repo-root",
                    str(self.repo_root),
                    "--metadata-json",
                    str(self.metadata_path),
                    "--config",
                    str(PRODUCTION_CONFIG),
                    check=False,
                )
                self.assertEqual(2, process.returncode)
                self.assertIn("changed durable paths do not map", process.stderr)
                self.assertIn(file_path, process.stderr)

        (self.repo_root / retired_paths[0]).write_text("# live unknown tooling\n")
        process = self.run_planner(
            "plan",
            "--changed",
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )
        self.assertEqual(2, process.returncode)
        self.assertIn("changed durable paths do not map", process.stderr)
        self.assertIn(retired_paths[0], process.stderr)

    def test_durable_deletion_provenance_does_not_override_readd_or_explicit_file(
        self,
    ) -> None:
        file_path = "scripts/unknown-tool.py"
        path = self.repo_root / file_path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("# original tooling\n")
        self.init_git_repo()
        base_commit = self.commit_all("initial tooling")
        path.unlink()
        deletion_commit = self.commit_all("delete tooling")
        deletion_selectors = ["--range", f"{base_commit}..{deletion_commit}"]

        for selectors in (
            ["--file", file_path],
            [*deletion_selectors, "--file", file_path],
        ):
            with self.subTest(selectors=selectors):
                process = self.run_planner(
                    "plan",
                    *selectors,
                    "--no-receipt",
                    "--repo-root",
                    str(self.repo_root),
                    "--metadata-json",
                    str(self.metadata_path),
                    "--config",
                    str(PRODUCTION_CONFIG),
                    check=False,
                )
                self.assertEqual(2, process.returncode)
                self.assertIn("changed durable paths do not map", process.stderr)
                self.assertIn(file_path, process.stderr)

        path.write_text("# readded tooling\n")
        process = self.run_planner(
            "plan",
            *deletion_selectors,
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )
        self.assertEqual(2, process.returncode)
        self.assertIn("changed durable paths do not map", process.stderr)
        self.assertIn(file_path, process.stderr)

        readd_commit = self.commit_all("readd tooling")
        path.unlink()
        self.commit_all("delete readded tooling")
        process = self.run_planner(
            "plan",
            *deletion_selectors,
            "--commit",
            readd_commit,
            "--no-receipt",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(PRODUCTION_CONFIG),
            check=False,
        )
        self.assertEqual(2, process.returncode)
        self.assertIn("changed durable paths do not map", process.stderr)
        self.assertIn(file_path, process.stderr)

    def test_unmapped_durable_paths_fail_loudly_for_plan_and_verify(self) -> None:
        for file_path in (
            ".github/workflows/unmapped.yml",
            ".github/actions/unmapped/action.yml",
            "scripts/test-unmapped-env.sh",
            "scripts/codex_package/unmapped.py",
            "scripts/install/unmapped.sh",
            "codex-rs/.cargo/unmapped.toml",
            "tools/argument-comment-lint/unmapped.py",
        ):
            for action in ("plan", "verify"):
                with self.subTest(file_path=file_path, action=action):
                    process = self.run_planner(
                        action,
                        "--file",
                        file_path,
                        "--mode",
                        "standard",
                        "--no-receipt",
                        "--repo-root",
                        str(self.repo_root),
                        "--metadata-json",
                        str(self.metadata_path),
                        "--config",
                        str(PRODUCTION_CONFIG),
                        check=False,
                    )

                    self.assertEqual(2, process.returncode)
                    self.assertIn(
                        "changed durable paths do not map to validation rules",
                        process.stderr,
                    )
                    self.assertIn(file_path, process.stderr)

    def test_normalize_repo_path_preserves_dotfile_and_parent_identity(self) -> None:
        planner = load_planner_module()
        self.assertEqual(
            ".github/workflows/rust-release-prepare.yml",
            planner.normalize_repo_path(
                ".github/workflows/rust-release-prepare.yml", self.repo_root
            ),
        )
        self.assertEqual(
            "../github/workflows/rust-release-prepare.yml",
            planner.normalize_repo_path(
                "../github/workflows/rust-release-prepare.yml", self.repo_root
            ),
        )
        self.assertEqual(
            "ordinary/path",
            planner.normalize_repo_path("./ordinary/path", self.repo_root),
        )

    def test_final_sync_durable_path_rules_use_exact_existing_owners(self) -> None:
        paths = (
            "AGENTS.md",
            "scripts/AGENTS.md",
            ".github/workflows/rust-release-prepare.yml",
            "scripts/check-module-bazel-lock.sh",
            "codex-rs/app-server-protocol/scripts/write_schema_fixtures.py",
        )
        file_args = [argument for path in paths for argument in ("--file", path)]

        for path in paths[:3]:
            with self.subTest(path=path):
                classification_only_plan = self.plan_json(
                    "--file", path, "--mode", "standard"
                )
                self.assertEqual([path], classification_only_plan["changed_files"])
                self.assertEqual([], self.command_lines(classification_only_plan))

        schema_path = paths[4]
        prep_plan = self.action_json(
            "prep-plan", "--file", schema_path, "--mode", "full"
        )
        self.assertEqual([schema_path], prep_plan["changed_files"])
        self.assertEqual(["codex-app-server-protocol"], prep_plan["selected_packages"])
        self.assertEqual(["app_server_protocol"], prep_plan["selected_surfaces"])
        self.assertEqual(
            [["just", "write-app-server-schema"]], self.command_lines(prep_plan)
        )

        bazel_lock_plan = self.plan_json("--file", paths[3], "--mode", "standard")
        self.assertEqual([paths[3]], bazel_lock_plan["changed_files"])
        self.assertEqual(
            [["just", "bazel-lock-check"]], self.command_lines(bazel_lock_plan)
        )

        prep_plan = self.action_json("prep-plan", *file_args, "--mode", "full")
        self.assertEqual(list(paths), prep_plan["changed_files"])
        self.assertEqual(
            [["just", "write-app-server-schema"]], self.command_lines(prep_plan)
        )

        validation_plan = self.plan_json(*file_args, "--mode", "full")
        validation_commands = self.command_lines(validation_plan)
        self.assertEqual(list(paths), validation_plan["changed_files"])
        self.assertIn(["just", "bazel-lock-check"], validation_commands)
        self.assertNotIn(["just", "write-app-server-schema"], validation_commands)

    def test_upstream_sync_cli_inputs_select_existing_cli_surface(self) -> None:
        for file_path in (
            ".cargo/config.toml",
            "codex-rs/.cargo/config.toml",
            "codex-rs/agent-message-board-client/README.md",
            "codex-rs/message-board-mcp/README.md",
        ):
            with self.subTest(file_path=file_path):
                plan = self.plan_json("--file", file_path, "--mode", "standard")
                self.assertEqual([file_path], plan["changed_files"])
                self.assertEqual([], plan["warnings"])
                self.assertEqual(["cli"], plan["selected_surfaces"])
                self.assertEqual(
                    [
                        [
                            "./scripts/cargo-guard.sh",
                            "cargo",
                            "check",
                            "-p",
                            "codex-cli",
                            "--bin",
                            "codex",
                        ]
                    ],
                    self.command_lines(plan),
                )

    def test_upstream_sync_bazel_inputs_select_existing_lock_check(self) -> None:
        for file_path in (
            ".bazelrc",
            ".bazelversion",
            ".github/scripts/run_bazel_with_buildbuddy.py",
            ".github/scripts/rusty_v8_bazel.py",
            ".github/scripts/test_rusty_v8_bazel.py",
            "bazel/extensions/codex_release_archive.bzl",
            "bazel/rules/BUILD.bazel",
            "bazel/rules/runtime_package.bzl",
            "bazel/rules/schema_bundle.bzl",
            "bazel/schema/BUILD.bazel",
            "bazel/tools/BUILD.bazel",
            "bazel/tools/dsymutil",
            "codex-rs/BUILD.bazel",
            "defs.bzl",
            "patches/BUILD.bazel",
            "patches/mxc-sdk_utf8_resources.patch",
            "patches/rules_cc_windows_native_llvm.patch",
            "patches/rules_rs_rust_debug_modes.patch",
            "patches/rules_rs_workspace_package_version.patch",
            "patches/rules_rust_compiler_thp.patch",
            "patches/rules_rust_process_wrapper_param_file.patch",
            "patches/rules_rust_release_build_script_profile.patch",
            "patches/rusty_v8_prebuilt_out_dir.patch",
            "patches/tonic-zstd-level1.patch",
            "patches/v8_array_sort_elements_kind.patch",
            "patches/v8_bazel_rules.patch",
            "patches/v8_module_deps.patch",
            "patches/v8_source_portability.patch",
            "third_party/v8/BUILD.bazel",
            "third_party/v8/abseil.BUILD.bazel",
            "third_party/v8/abseil_repository.bzl",
            "third_party/v8/artifact_profile.bzl",
            "third_party/v8/dependencies.bzl",
            "third_party/v8/dependency_config.bzl",
            "third_party/v8/dragonbox.BUILD.bazel",
            "third_party/v8/engine.BUILD.bazel",
            "third_party/v8/engine_repository.bzl",
            "third_party/v8/engine_rules.bzl",
            "third_party/v8/fast_float.BUILD.bazel",
            "third_party/v8/fp16.BUILD.bazel",
            "third_party/v8/gnu_libcxx_shared_exception_symbols.txt",
            "third_party/v8/highway.BUILD.bazel",
            "third_party/v8/icu.BUILD.bazel",
            "third_party/v8/libcxx.BUILD.bazel",
            "third_party/v8/libcxx_rules.bzl",
            "third_party/v8/native_windows.bzl",
            "third_party/v8/push_registers_gnullvm.S",
            "third_party/v8/rusty_v8_152_2_0.sha256",
            "third_party/v8/rusty_v8_152_2_0_release_manifests.sha256",
            "third_party/v8/simdutf.BUILD.bazel",
            "third_party/v8/v8_crate.BUILD.bazel",
            "third_party/v8/v8_defs.patch",
        ):
            with self.subTest(file_path=file_path):
                plan = self.plan_json("--file", file_path, "--mode", "standard")
                self.assertEqual([file_path], plan["changed_files"])
                self.assertEqual([], plan["warnings"])
                self.assertEqual([], plan["selected_packages"])
                self.assertEqual([], plan["selected_surfaces"])
                self.assertEqual(["bazel"], plan["flags"])
                self.assertEqual(
                    [["just", "bazel-lock-check"]], self.command_lines(plan)
                )

    def test_formatter_source_selects_existing_non_mutating_native_check(self) -> None:
        file_path = "scripts/format.py"
        plan = self.plan_json("--file", file_path, "--mode", "standard")
        self.assertEqual([file_path], plan["changed_files"])
        self.assertEqual([], plan["warnings"])
        self.assertEqual([], plan["selected_packages"])
        self.assertEqual(["validation_tooling"], plan["selected_surfaces"])
        self.assertEqual([["just", "fmt-check"]], self.command_lines(plan))

        prep_plan = self.action_json("prep-plan", "--file", file_path, "--mode", "full")
        self.assertEqual([], self.command_lines(prep_plan))

    def test_upstream_sync_v8_helper_selects_planner_and_direct_tests(self) -> None:
        helper_path = "scripts/codex_package/v8.py"
        direct_tests = ["python3", "scripts/codex_package/test_v8.py"]
        helper_commands = [
            ["python3", "-m", "py_compile", "scripts/cargo-validate.py"],
            ["python3", "scripts/test-cargo-validate.py"],
            ["python3", "scripts/test-cargo-validate-windows.py"],
            [
                "./scripts/cargo-guard.sh",
                "plan",
                "--file",
                "scripts/cargo-validate.py",
                "--mode",
                "standard",
                "--no-receipt",
            ],
            direct_tests,
        ]
        for file_path, expected_commands in (
            (helper_path, helper_commands),
            ("scripts/codex_package/test_v8.py", [direct_tests]),
        ):
            with self.subTest(file_path=file_path):
                plan = self.plan_json("--file", file_path, "--mode", "standard")
                self.assertEqual([file_path], plan["changed_files"])
                self.assertEqual([], plan["warnings"])
                self.assertEqual(["validation_tooling"], plan["selected_surfaces"])
                self.assertEqual(expected_commands, self.command_lines(plan))

        prep_plan = self.action_json(
            "prep-plan", "--file", helper_path, "--mode", "full"
        )
        self.assertEqual([], self.command_lines(prep_plan))
        full_plan = self.plan_json("--file", helper_path, "--mode", "full")
        full_commands = self.command_lines(full_plan)
        self.assertEqual(helper_commands, full_commands[: len(helper_commands)])
        windows_argv = self.windows_workspace_aggregate_argv()
        self.assertEqual(1, full_commands.count(windows_argv))
        self.assertIn(
            ("--exclude", "codex-voice-host"),
            list(zip(windows_argv, windows_argv[1:])),
        )
        self.assertEqual(
            [
                "codex-voice-host validation is excluded and remains unvalidated, including in the full native Windows workspace aggregate"
            ],
            full_plan["warnings"],
        )

    def test_upstream_triage_selects_only_its_git_tests(self) -> None:
        for path in ("tools/upstream-triage.py", "tools/test-upstream-triage.py"):
            with self.subTest(path=path):
                plan = self.plan_json("--file", path, "--mode", "standard")
                self.assertEqual([], plan["warnings"])
                self.assertEqual([], plan["selected_packages"])
                self.assertEqual(
                    [["python3", "tools/test-upstream-triage.py"]],
                    self.command_lines(plan),
                )

    def test_upstream_sync_external_inputs_remain_classification_only(self) -> None:
        for file_path in (
            ".codespellignore",
            ".gitattributes",
            ".gitignore",
            ".prettierignore",
            ".github/ISSUE_TEMPLATE/3-cli.yml",
            ".github/actions/build-bazel-package-binaries/action.yml",
            ".github/actions/build-bazel-release/action.yml",
            ".github/actions/build-cargo-package-binaries/action.yml",
            ".github/actions/build-codex-packages/action.yml",
            ".github/actions/linux-code-sign/action.yml",
            ".github/actions/prepare-bazel-ci/action.yml",
            ".github/actions/publish-dotslash/action.yml",
            ".github/actions/run-argument-comment-lint/action.yml",
            ".github/actions/setup-bazel-ci/action.yml",
            ".github/actions/setup-ci/action.yml",
            ".github/actions/setup-rusty-v8/action.yml",
            ".github/actions/windows-code-sign/action.yml",
            ".github/blob-size-allowlist.txt",
            ".github/scripts/build-codex-package-archive.sh",
            ".github/scripts/check_github_canary.py",
            ".github/scripts/compute-bazel-windows-path.ps1",
            ".github/scripts/contract_releases.py",
            ".github/scripts/fixtures/codex-0.167.0-alpha.2-assets.txt",
            ".github/scripts/macos-signing/codex-exec-server.entitlements.plist",
            ".github/scripts/macos-signing/provisioned_macos_cli_package.py",
            ".github/scripts/macos-signing/sign_macos_cli_package.py",
            ".github/scripts/macos-signing/sign_macos_code.sh",
            ".github/scripts/macos-signing/test_sign_macos_cli_package.py",
            ".github/scripts/publish_r2_release.py",
            ".github/scripts/releases.py",
            ".github/scripts/resolve_exec_server_releases.py",
            ".github/scripts/run-argument-comment-lint-bazel.sh",
            ".github/scripts/run-bazel-ci.sh",
            ".github/scripts/select_windows_bazel_targets.py",
            ".github/scripts/test_contract_releases.py",
            ".github/scripts/test_releases.py",
            ".github/scripts/test_run_bazel_with_buildbuddy.py",
            ".github/scripts/test_select_windows_bazel_targets.py",
            ".github/scripts/test_v8_canary_changes.py",
            ".github/scripts/v8_canary_changes.py",
            ".github/scripts/verify_cargo_workspace_manifests.py",
            ".github/scripts/windows_bazel_test_durations.tsv",
            ".github/scripts/voice_windows_tools.py",
            ".github/workflows/bazel.yml",
            ".github/workflows/blob-size-policy.yml",
            ".github/workflows/blocking-ci.yml",
            ".github/workflows/cargo-deny.yml",
            ".github/workflows/issue-labeler.yml",
            ".github/workflows/mcp-conformance.yml",
            ".github/workflows/r2-release.yml",
            ".github/workflows/repo-checks.yml",
            ".github/workflows/rust-ci-full.yml",
            ".github/workflows/rust-ci-full-nextest-platform.yml",
            ".github/workflows/rust-ci.yml",
            ".github/workflows/rust-release.yml",
            ".github/workflows/rust-release-argument-comment-lint.yml",
            ".github/workflows/rust-release-provisioned-macos.yml",
            ".github/workflows/rust-release-windows.yml",
            ".github/workflows/rusty-v8-release.yml",
            ".github/workflows/v8-canary.yml",
            ".nvmrc",
            "codex-rs/.cargo/audit.toml",
            "codex-rs/deny.toml",
            "codex-rs/docs/bazel.md",
            "codex-rs/docs/protocol_v1.md",
            "codex-rs/responses-api-proxy/README.md",
            "codex-rs/rust-toolchain.toml",
            "codex-rs/scripts/setup-windows.ps1",
            "docs/install.md",
            "package.json",
            "pnpm-lock.yaml",
            "pnpm-workspace.yaml",
            "ruff.toml",
            "scripts/codex_package/README.md",
            "scripts/codex_package/cargo.py",
            "scripts/codex_package/cli.py",
            "scripts/codex_package/dotslash.py",
            "scripts/codex_package/layout.py",
            "scripts/codex_package/local.py",
            "scripts/codex_package/smoke_tests/fixtures.py",
            "scripts/codex_package/smoke_tests/mock_responses.py",
            "scripts/codex_package/smoke_tests/pyproject.toml",
            "scripts/codex_package/smoke_tests/test_codex_package.py",
            "scripts/codex_package/smoke_tests/uv.lock",
            "scripts/codex_package/symbols.py",
            "scripts/codex_package/targets.py",
            "scripts/codex_package/test_cargo.py",
            "scripts/codex_package/test_layout.py",
            "scripts/codex_package/test_local.py",
            "scripts/install/install.ps1",
            "scripts/install/install.sh",
            "scripts/install/test_install_sh.py",
            "scripts/mcp_conformance/README.md",
            "scripts/test-remote-env.sh",
            "tools/argument-comment-lint/Cargo.lock",
            "tools/argument-comment-lint/Cargo.toml",
            "tools/argument-comment-lint/README.md",
            "tools/argument-comment-lint/argument-comment-lint",
            "tools/argument-comment-lint/rust-toolchain",
            "tools/argument-comment-lint/test-with-clippy-compat.sh",
            "tools/argument-comment-lint/ui/uncommented_literal.stderr",
            "tools/argument-comment-lint/wrapper_common.py",
            "CHANGELOG.md",
            "README.md",
            "third_party/v8/README.md",
            "third_party/v8/native_windows_link_probe.c",
        ):
            with self.subTest(file_path=file_path):
                plan = self.plan_json("--file", file_path, "--mode", "standard")
                self.assertEqual([file_path], plan["changed_files"])
                self.assertEqual([], plan["warnings"])
                self.assertEqual([], plan["selected_packages"])
                self.assertEqual([], plan["selected_surfaces"])
                self.assertEqual([], self.command_lines(plan))

    def test_voice_external_inputs_warn_without_selecting_voice_execution(self) -> None:
        warning = "codex-voice-host validation is excluded and remains unvalidated"
        paths = (
            "third_party/voice/BUILD.bazel",
            "third_party/voice/cargo-ci/produce/action.yml",
            "third_party/voice/cargo-ci/setup/action.yml",
            "third_party/voice/cargo_ci.py",
            "third_party/voice/native.bzl",
            "third_party/voice/test_cargo_ci.py",
        )
        representative = "third_party/voice/cargo_ci.py"
        prep_plan = self.action_json(
            "prep-plan", "--file", representative, "--mode", "full"
        )
        self.assertEqual(["codex-voice-host"], prep_plan["selected_packages"])
        self.assertEqual(
            [warning + ", including in the full native Windows workspace aggregate"],
            prep_plan["warnings"],
        )
        self.assertEqual([], self.command_lines(prep_plan))
        cases = [(path, "standard") for path in paths] + [
            (representative, mode) for mode in ("quick", "strict", "full")
        ]
        for file_path, mode in cases:
            with self.subTest(file_path=file_path, mode=mode):
                plan = self.plan_json("--file", file_path, "--mode", mode)
                self.assertEqual([file_path], plan["changed_files"])
                self.assertEqual(["codex-voice-host"], plan["selected_packages"])
                self.assertEqual([], plan["selected_surfaces"])
                self.assertEqual([], plan["flags"])
                expected_warning = warning
                if mode == "full":
                    expected_warning += (
                        ", including in the full native Windows workspace aggregate"
                    )
                self.assertEqual([expected_warning], plan["warnings"])
                if mode != "full":
                    self.assertEqual([], self.command_lines(plan))
                else:
                    aggregate = next(
                        command
                        for command in plan["commands"]
                        if command["kind"] == "windows-nextest-workspace"
                    )
                    pairs = list(zip(aggregate["argv"], aggregate["argv"][1:]))
                    self.assertIn(("--exclude", "codex-voice-host"), pairs)
                    self.assertNotIn(("-p", "codex-voice-host"), pairs)
                    self.assertFalse(
                        any(
                            "codex-voice-host" in command["argv"]
                            for command in plan["commands"]
                            if command is not aggregate
                        )
                    )

    def test_resource_profile_env_includes_adaptive_job_contract(self) -> None:
        plan = self.plan_json(
            "--file", "codex-rs/core/src/config/mod.rs", "--mode", "standard"
        )
        check_command = self.command_for_argv(
            plan, ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-core"]
        )
        env = check_command["env"]  # type: ignore[index]
        self.assertEqual("auto", env["CARGO_GUARD_JOBS_MODE"])
        self.assertEqual("min", env["CARGO_GUARD_JOBS_DEFAULT"])
        self.assertEqual("4", env["CARGO_GUARD_JOBS_MIN"])
        self.assertEqual("16", env["CARGO_GUARD_JOBS_MAX"])
        self.assertEqual("8192", env["CARGO_GUARD_JOBS_MEM_RESERVE_MIB"])
        self.assertEqual("0", env["CARGO_GUARD_EXPECTED_GROWTH_GIB"])
        self.assertEqual(0, check_command["fallback_expected_growth_gib"])
        self.assertEqual(0, check_command["effective_expected_growth_gib"])
        self.assertEqual("fallback:no-history", check_command["expected_growth_source"])
        self.assertIn("fingerprint", check_command)
        self.assertIn("job_contract_digest", check_command)

    def test_config_validation_rejects_stale_profile_aliases_and_bad_history_limit(
        self,
    ) -> None:
        cases = {
            "stale expected growth key": (
                "",
                """
                [resource_profiles.check]
                reserve_free_pct = 15
                reserve_free_gib = 12
                expected_growth_gib = 6
                abort_free_pct = 6
                abort_free_gib = 6
                monitor = false
                """,
                "uses a stale key name",
            ),
            "stale profile key": (
                "",
                """
                [resource_profiles.check]
                reserve_free_pct = 15
                reserve_free_gib = 12
                abort_free_pct = 6
                abort_free_gib = 6
                monitor = false
                jobs_max = 4
                """,
                "uses a stale key name",
            ),
            "zero history sample limit": (
                "history_sample_limit = 0",
                "",
                "defaults.history_sample_limit must be positive",
            ),
            "stale history multiplier": (
                "history_growth_multiplier_pct = 125",
                "",
                "defaults.history_growth_multiplier_pct uses a stale key name",
            ),
        }
        for label, (defaults_extra, extra_config, expected_error) in cases.items():
            with self.subTest(label=label):
                config_path = self.repo_root / f"{label.replace(' ', '-')}.toml"
                config_path.write_text(
                    textwrap.dedent(f"""
                    schema_version = 1

                    [defaults]
                    standard_mode = "standard"
                    unknown_rust_path_policy = "package-plus-cli-strict"
                    workspace_features_policy = "deny-routine-all-features"
                    {defaults_extra}

                    [receipts]
                    dir = "receipts"

                    {extra_config}

                    [[path_rules]]
                    patterns = ["fixture.txt"]
                """).strip()
                    + "\n"
                )
                (self.repo_root / "fixture.txt").write_text("fixture\n")
                process = self.run_planner(
                    "plan",
                    "--file",
                    "fixture.txt",
                    "--repo-root",
                    str(self.repo_root),
                    "--metadata-json",
                    str(self.metadata_path),
                    "--config",
                    str(config_path),
                    "--no-receipt",
                    check=False,
                )
                self.assertNotEqual(0, process.returncode)
                self.assertIn(expected_error, process.stderr)

    def write_direct_guard_fixture(
        self, *, metrics_kind: str = "valid"
    ) -> tuple[Path, Path, Path]:
        scripts_dir = self.repo_root / "scripts"
        scripts_dir.mkdir(parents=True, exist_ok=True)
        guard_path = scripts_dir / "cargo-guard.sh"
        metrics_payload = {
            "schema_version": 1,
            "resource_profile": "__RESOURCE_PROFILE__",
            "command_fingerprint": "__FINGERPRINT__",
            "job_contract_digest": "__JOB_CONTRACT_DIGEST__",
            "cargo_subcommand": "check",
            "jobs_mode": "fixed",
            "jobs_default": "min",
            "selected_cargo_build_job_cap": 4,
            "effective_cargo_build_jobs": 4,
            "effective_cargo_build_jobs_source": "min",
            "selected_runtime_test_threads": None,
            "target_dir": "/tmp/target",
            "build_dir": "/tmp/build",
            "monitored_paths": [
                {
                    "label": "target",
                    "path": "/tmp/target",
                    "fs_id": "dev-1",
                    "cleanable": True,
                    "start_available_bytes": 20 * 1024**3,
                    "min_available_bytes": 9 * 1024**3,
                    "end_available_bytes": 12 * 1024**3,
                    "observed_growth_bytes": 11 * 1024**3,
                }
            ],
            "observed_growth_gib": 11,
            "mem_available_selection_mib": 32768,
            "disk_emergency": False,
            "status": 0,
            "telemetry_level": "__TELEMETRY_LEVEL__",
            "telemetry_schema_version": 1,
            "telemetry_log_path": "__TELEMETRY_LOG_PATH__",
            "telemetry_sample_count": 0,
            "telemetry_error_count": 0,
            "top_rustc_crates": [],
        }
        if metrics_kind == "fingerprint_mismatch":
            metrics_payload["command_fingerprint"] = "wrong"
        if metrics_kind == "profile_mismatch":
            metrics_payload["resource_profile"] = "wrong"
        if metrics_kind == "job_contract_mismatch":
            metrics_payload["job_contract_digest"] = "wrong"
        if metrics_kind == "extra_top_level":
            metrics_payload["low_disk_clamp"] = False
        if metrics_kind == "stale_field_name":
            metrics_payload["fingerprint"] = "old"
        if metrics_kind == "disk_emergency":
            metrics_payload["disk_emergency"] = True
            metrics_payload["status"] = 80
            metrics_payload["observed_growth_gib"] = 17
        if metrics_kind in {"valid", "disk_emergency"} or metrics_kind.endswith(
            "_mismatch"
        ):
            rendered_payload = repr(metrics_payload)
            metrics_code = (
                "metrics_path = os.environ.get('CARGO_GUARD_METRICS_PATH')\n"
                "if metrics_path:\n"
                f"    payload = {rendered_payload}\n"
                "    if payload['command_fingerprint'] == '__FINGERPRINT__':\n"
                "        payload['command_fingerprint'] = os.environ['CARGO_GUARD_COMMAND_FINGERPRINT']\n"
                "    if payload['resource_profile'] == '__RESOURCE_PROFILE__':\n"
                "        payload['resource_profile'] = os.environ['CARGO_GUARD_RESOURCE_PROFILE']\n"
                "    if payload['job_contract_digest'] == '__JOB_CONTRACT_DIGEST__':\n"
                "        jobs_max = int(os.environ.get('CARGO_GUARD_JOBS_MAX', '4'))\n"
                "        digest_payload = {\n"
                "            'schema': 1,\n"
                "            'resource_profile': os.environ.get('CARGO_GUARD_RESOURCE_PROFILE') or None,\n"
                "            'jobs_mode': os.environ.get('CARGO_GUARD_JOBS_MODE', 'fixed'),\n"
                "            'jobs_default': os.environ.get('CARGO_GUARD_JOBS_DEFAULT', 'min'),\n"
                "            'jobs_min': int(os.environ.get('CARGO_GUARD_JOBS_MIN', '4')),\n"
                "            'jobs_max': jobs_max,\n"
                "            'jobs_hard_max': int(os.environ.get('CARGO_GUARD_JOBS_HARD_MAX', str(jobs_max))),\n"
                "            'jobs_low_disk_max': int(os.environ.get('CARGO_GUARD_LOW_DISK_JOBS_MAX', str(jobs_max))),\n"
                "            'jobs_cpu_pct': int(os.environ.get('CARGO_GUARD_JOBS_CPU_PCT', '100')),\n"
                "            'jobs_cpu_reserve': int(os.environ.get('CARGO_GUARD_JOBS_CPU_RESERVE', '0')),\n"
                "            'jobs_mem_per_job_mib': int(os.environ.get('CARGO_GUARD_JOBS_MEM_PER_JOB_MIB', '1')),\n"
                "            'jobs_mem_reserve_mib': int(os.environ.get('CARGO_GUARD_JOBS_MEM_RESERVE_MIB', '0')),\n"
                "        }\n"
                "        payload['job_contract_digest'] = hashlib.sha256(json.dumps(digest_payload, sort_keys=True, separators=(',', ':')).encode()).hexdigest()\n"
                "    if payload['telemetry_level'] == '__TELEMETRY_LEVEL__':\n"
                "        payload['telemetry_level'] = os.environ.get('CARGO_GUARD_TELEMETRY_LEVEL', 'off')\n"
                "    if payload['telemetry_log_path'] == '__TELEMETRY_LOG_PATH__':\n"
                "        payload['telemetry_log_path'] = os.environ.get('CARGO_GUARD_TELEMETRY_PATH')\n"
                "    Path(metrics_path).write_text(json.dumps(payload, sort_keys=True) + '\\n')\n"
            )
        elif metrics_kind == "malformed":
            metrics_code = (
                "metrics_path = os.environ.get('CARGO_GUARD_METRICS_PATH')\n"
                "if metrics_path:\n"
                "    Path(metrics_path).write_text('{not json')\n"
            )
        elif metrics_kind in {"extra_top_level", "stale_field_name"}:
            rendered_payload = repr(metrics_payload)
            metrics_code = (
                "metrics_path = os.environ.get('CARGO_GUARD_METRICS_PATH')\n"
                "if metrics_path:\n"
                f"    payload = {rendered_payload}\n"
                "    if payload['command_fingerprint'] == '__FINGERPRINT__':\n"
                "        payload['command_fingerprint'] = os.environ['CARGO_GUARD_COMMAND_FINGERPRINT']\n"
                "    if payload['resource_profile'] == '__RESOURCE_PROFILE__':\n"
                "        payload['resource_profile'] = os.environ['CARGO_GUARD_RESOURCE_PROFILE']\n"
                "    if payload.get('job_contract_digest') == '__JOB_CONTRACT_DIGEST__':\n"
                "        payload['job_contract_digest'] = 'bad-digest-for-extra-field-case'\n"
                "    if payload.get('telemetry_level') == '__TELEMETRY_LEVEL__':\n"
                "        payload['telemetry_level'] = os.environ.get('CARGO_GUARD_TELEMETRY_LEVEL', 'off')\n"
                "    if payload.get('telemetry_log_path') == '__TELEMETRY_LOG_PATH__':\n"
                "        payload['telemetry_log_path'] = os.environ.get('CARGO_GUARD_TELEMETRY_PATH')\n"
                "    Path(metrics_path).write_text(json.dumps(payload, sort_keys=True) + '\\n')\n"
            )
        elif metrics_kind == "missing":
            metrics_code = ""
        else:
            raise AssertionError(f"unknown metrics kind: {metrics_kind}")
        exit_code = 80 if metrics_kind == "disk_emergency" else 0
        guard_path.write_text(
            "#!/usr/bin/env python3\n"
            "import hashlib\n"
            "import json\n"
            "import os\n"
            "import sys\n"
            "from pathlib import Path\n"
            "Path(os.environ['CARGO_VALIDATE_TEST_LOG']).write_text(' '.join(sys.argv[1:]) + '\\n')\n"
            "v8_log = os.environ.get('CARGO_VALIDATE_V8_TEST_LOG')\n"
            "if v8_log:\n"
            "    Path(v8_log).write_text('|'.join([\n"
            "        os.environ.get('RUSTY_V8_ARCHIVE', ''),\n"
            "        os.environ.get('RUSTY_V8_SRC_BINDING_PATH', ''),\n"
            "        os.environ.get('V8_FROM_SOURCE', ''),\n"
            "        os.environ.get('RUSTY_V8_MIRROR', ''),\n"
            "    ]) + '\\n')\n"
            f"{metrics_code}"
            f"raise SystemExit({exit_code})\n"
        )
        guard_path.chmod(0o755)

        config_path = self.repo_root / "direct-guard-config.toml"
        config_path.write_text(
            textwrap.dedent("""
            schema_version = 1

            [defaults]
            standard_mode = "standard"
            unknown_rust_path_policy = "disabled"
            workspace_features_policy = "deny-routine-all-features"
            history_sample_limit = 2

            [receipts]
            dir = "receipts"

            [resource_profiles.check]
            reserve_free_pct = 0
            reserve_free_gib = 5
            abort_free_pct = 0
            abort_free_gib = 5
            monitor = false

            [commands.guard-check]
            argv = ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-core"]
            profile = "check"

            [[path_rules]]
            patterns = ["fixture.txt"]
            commands = ["guard-check"]
        """).strip()
            + "\n"
        )
        (self.repo_root / "fixture.txt").write_text("fixture\n")
        command_log = self.repo_root / "guard-command-log.txt"
        return config_path, self.metadata_path, command_log

    def run_direct_guard_plan(
        self, config_path: Path, receipt_dir: Path
    ) -> dict[str, object]:
        process = self.run_planner(
            "plan",
            "--json",
            "--file",
            "fixture.txt",
            "--mode",
            "quick",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(config_path),
            "--receipt-dir",
            str(receipt_dir),
        )
        return json.loads(process.stdout)

    def run_direct_guard_verify(
        self,
        *,
        metrics_kind: str,
        receipt_dir_name: str,
        extra_args: tuple[str, ...] = (),
    ) -> tuple[subprocess.CompletedProcess[str], Path]:
        config_path, metadata_path, command_log = self.write_direct_guard_fixture(
            metrics_kind=metrics_kind
        )
        receipt_dir = self.repo_root / receipt_dir_name
        env = os.environ.copy()
        env["CARGO_VALIDATE_TEST_LOG"] = str(command_log)
        process = self.run_planner(
            "verify",
            "--file",
            "fixture.txt",
            "--mode",
            "quick",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(metadata_path),
            "--config",
            str(config_path),
            "--receipt-dir",
            str(receipt_dir),
            *extra_args,
            check=False,
            env=env,
        )
        return process, receipt_dir

    def test_history_tuning_uses_recent_matching_successes(self) -> None:
        config_path, _metadata_path, _command_log = self.write_direct_guard_fixture()
        receipt_dir = self.repo_root / "history-receipts"
        initial_plan = self.run_direct_guard_plan(config_path, receipt_dir)
        command = self.command_for_argv(
            initial_plan,
            ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-core"],
        )
        fingerprint = command["fingerprint"]
        self.assertEqual(0, command["fallback_expected_growth_gib"])
        self.assertEqual(0, command["effective_expected_growth_gib"])
        self.assertEqual("0", command["env"]["CARGO_GUARD_EXPECTED_GROWTH_GIB"])  # type: ignore[index]
        self.assertEqual("fallback:no-history", command["expected_growth_source"])
        history_path = receipt_dir / "history.jsonl"
        history_path.write_text(
            "\n".join(
                json.dumps(entry)
                for entry in [
                    {
                        "resource_profile": "check",
                        "fingerprint": fingerprint,
                        "risk_kind": "success",
                        "status": 0,
                        "disk_emergency": False,
                        "observed_growth_gib": 100,
                    },
                    {
                        "resource_profile": "other",
                        "fingerprint": fingerprint,
                        "risk_kind": "success",
                        "status": 0,
                        "disk_emergency": False,
                        "observed_growth_gib": 50,
                    },
                    {
                        "resource_profile": "check",
                        "fingerprint": fingerprint,
                        "risk_kind": "success",
                        "status": 7,
                        "disk_emergency": False,
                        "observed_growth_gib": 40,
                    },
                    {
                        "resource_profile": "check",
                        "fingerprint": fingerprint,
                        "risk_kind": "success",
                        "status": 0,
                        "disk_emergency": False,
                        "observed_growth_gib": 4,
                    },
                    {
                        "resource_profile": "check",
                        "fingerprint": fingerprint,
                        "risk_kind": "success",
                        "status": 0,
                        "disk_emergency": False,
                        "observed_growth_gib": 8,
                    },
                ]
            )
            + "\n"
        )
        tuned_plan = self.run_direct_guard_plan(config_path, receipt_dir)
        tuned_command = self.command_for_argv(
            tuned_plan,
            ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-core"],
        )
        self.assertEqual(8, tuned_command["effective_expected_growth_gib"])
        self.assertEqual("8", tuned_command["env"]["CARGO_GUARD_EXPECTED_GROWTH_GIB"])  # type: ignore[index]
        self.assertEqual(
            "history:success:max=8,samples=2", tuned_command["expected_growth_source"]
        )

    def test_history_tuning_uses_matching_disk_emergencies(self) -> None:
        config_path, _metadata_path, _command_log = self.write_direct_guard_fixture()
        receipt_dir = self.repo_root / "risk-history-receipts"
        initial_plan = self.run_direct_guard_plan(config_path, receipt_dir)
        command = self.command_for_argv(
            initial_plan,
            ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-core"],
        )
        fingerprint = command["fingerprint"]
        (receipt_dir / "history.jsonl").write_text(
            "\n".join(
                json.dumps(entry)
                for entry in [
                    {
                        "resource_profile": "check",
                        "fingerprint": fingerprint,
                        "risk_kind": "success",
                        "status": 0,
                        "disk_emergency": False,
                        "observed_growth_gib": 8,
                    },
                    {
                        "resource_profile": "check",
                        "fingerprint": fingerprint,
                        "risk_kind": "disk_emergency",
                        "status": 80,
                        "disk_emergency": True,
                        "observed_growth_gib": 17,
                    },
                    {
                        "resource_profile": "check",
                        "fingerprint": "other",
                        "risk_kind": "disk_emergency",
                        "status": 80,
                        "disk_emergency": True,
                        "observed_growth_gib": 100,
                    },
                    {
                        "resource_profile": "check",
                        "fingerprint": fingerprint,
                        "risk_kind": "success",
                        "status": 7,
                        "disk_emergency": False,
                        "observed_growth_gib": 40,
                    },
                ]
            )
            + "\n"
        )
        tuned_plan = self.run_direct_guard_plan(config_path, receipt_dir)
        tuned_command = self.command_for_argv(
            tuned_plan,
            ["./scripts/cargo-guard.sh", "cargo", "check", "-p", "codex-core"],
        )
        self.assertEqual(17, tuned_command["effective_expected_growth_gib"])
        self.assertEqual("17", tuned_command["env"]["CARGO_GUARD_EXPECTED_GROWTH_GIB"])  # type: ignore[index]
        self.assertEqual(
            "history:success:max=8,samples=1;disk_emergency:max=17,samples=1",
            tuned_command["expected_growth_source"],
        )

    def test_history_tuning_ignores_non_direct_profiled_commands(self) -> None:
        config_path = self.repo_root / "profiled-just-config.toml"
        config_path.write_text(
            textwrap.dedent("""
            schema_version = 1

            [defaults]
            standard_mode = "standard"
            unknown_rust_path_policy = "disabled"
            workspace_features_policy = "deny-routine-all-features"
            history_sample_limit = 2

            [receipts]
            dir = "receipts"

            [resource_profiles.check]
            reserve_free_pct = 0
            reserve_free_gib = 5
            abort_free_pct = 0
            abort_free_gib = 5
            monitor = false

            [commands.just-check]
            argv = ["just", "thing"]
            profile = "check"

            [[path_rules]]
            patterns = ["fixture.txt"]
            commands = ["just-check"]
        """).strip()
            + "\n"
        )
        metadata_path = self.repo_root / "empty-metadata.json"
        metadata_path.write_text(json.dumps({"packages": []}))
        (self.repo_root / "fixture.txt").write_text("fixture\n")
        receipt_dir = self.repo_root / "profiled-just-receipts"
        receipt_dir.mkdir()
        payload = json.dumps(
            {"resource_profile": "check", "argv": ["just", "thing"]},
            sort_keys=True,
            separators=(",", ":"),
        )
        fingerprint = hashlib.sha256(payload.encode("utf-8")).hexdigest()
        (receipt_dir / "history.jsonl").write_text(
            json.dumps(
                {
                    "resource_profile": "check",
                    "fingerprint": fingerprint,
                    "risk_kind": "success",
                    "status": 0,
                    "disk_emergency": False,
                    "observed_growth_gib": 100,
                }
            )
            + "\n"
        )
        process = self.run_planner(
            "plan",
            "--json",
            "--file",
            "fixture.txt",
            "--mode",
            "quick",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(metadata_path),
            "--config",
            str(config_path),
            "--receipt-dir",
            str(receipt_dir),
        )
        plan = json.loads(process.stdout)
        command = self.command_for_argv(plan, ["just", "thing"])
        self.assertNotIn("fallback_expected_growth_gib", command)
        self.assertNotIn("effective_expected_growth_gib", command)
        self.assertNotIn("expected_growth_source", command)
        self.assertNotIn("CARGO_GUARD_EXPECTED_GROWTH_GIB", command["env"])  # type: ignore[index]

    def test_verify_passes_telemetry_to_guarded_just_recipe(self) -> None:
        config_path = self.repo_root / "guarded-just-config.toml"
        config_path.write_text(
            textwrap.dedent("""
            schema_version = 1

            [defaults]
            standard_mode = "standard"
            unknown_rust_path_policy = "disabled"
            workspace_features_policy = "deny-routine-all-features"
            history_sample_limit = 2

            [receipts]
            dir = "receipts"

            [resource_profiles.build]
            reserve_free_pct = 0
            reserve_free_gib = 5
            abort_free_pct = 0
            abort_free_gib = 5
            monitor = false

            [commands.guarded-just]
            argv = ["just", "strict-codex-bin"]
            profile = "build"

            [[path_rules]]
            patterns = ["fixture.txt"]
            commands = ["guarded-just"]
        """).strip()
            + "\n"
        )
        (self.repo_root / "fixture.txt").write_text("fixture\n")
        fake_bin = self.repo_root / "fake-bin"
        fake_bin.mkdir()
        fake_just = fake_bin / "just"
        command_log = self.repo_root / "just-command-log.json"
        fake_just.write_text(
            "#!/usr/bin/env python3\n"
            "import json\n"
            "import os\n"
            "import sys\n"
            "from pathlib import Path\n"
            "telemetry_path = os.environ.get('CARGO_GUARD_TELEMETRY_PATH')\n"
            "Path(os.environ['CARGO_VALIDATE_TEST_LOG']).write_text(json.dumps({\n"
            "    'argv': sys.argv[1:],\n"
            "    'telemetry_level': os.environ.get('CARGO_GUARD_TELEMETRY_LEVEL'),\n"
            "    'telemetry_path': telemetry_path,\n"
            "    'metrics_path': os.environ.get('CARGO_GUARD_METRICS_PATH'),\n"
            "}) + '\\n')\n"
            "if telemetry_path:\n"
            "    path = Path(telemetry_path)\n"
            "    path.parent.mkdir(parents=True, exist_ok=True)\n"
            "    path.write_text('schema_version\\trow_type\\n1\\taggregate\\n')\n"
        )
        fake_just.chmod(0o755)
        receipt_dir = self.repo_root / "guarded-just-receipts"
        env = os.environ.copy()
        env["CARGO_VALIDATE_TEST_LOG"] = str(command_log)
        env["PATH"] = f"{fake_bin}{os.pathsep}{env['PATH']}"

        process = self.run_planner(
            "verify",
            "--file",
            "fixture.txt",
            "--mode",
            "quick",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(config_path),
            "--receipt-dir",
            str(receipt_dir),
            check=False,
            env=env,
        )

        self.assertEqual(0, process.returncode, process.stderr)
        command_log_payload = json.loads(command_log.read_text())
        self.assertEqual(["strict-codex-bin"], command_log_payload["argv"])
        self.assertEqual("full", command_log_payload["telemetry_level"])
        self.assertIsNone(command_log_payload["metrics_path"])
        run_entry = json.loads(
            (receipt_dir / "last-run.jsonl").read_text().splitlines()[0]
        )
        self.assertIn("telemetry_log_path", run_entry)
        telemetry_path = receipt_dir / run_entry["telemetry_log_path"]
        self.assertEqual(str(telemetry_path), command_log_payload["telemetry_path"])
        self.assertTrue(telemetry_path.exists())
        self.assertNotIn("guard_metrics", run_entry)

    def test_verify_passes_fingerprint_reads_metrics_and_appends_history(self) -> None:
        process, receipt_dir = self.run_direct_guard_verify(
            metrics_kind="valid", receipt_dir_name="direct-receipts"
        )
        self.assertEqual(0, process.returncode, process.stderr)
        run_entry = json.loads(
            (receipt_dir / "last-run.jsonl").read_text().splitlines()[0]
        )
        self.assertEqual(
            run_entry["fingerprint"], run_entry["guard_metrics"]["command_fingerprint"]
        )
        self.assertEqual(
            run_entry["job_contract_digest"],
            run_entry["guard_metrics"]["job_contract_digest"],
        )
        self.assertEqual("full", run_entry["guard_metrics"]["telemetry_level"])
        self.assertIn("telemetry_log_path", run_entry)
        self.assertEqual(
            str(receipt_dir / run_entry["telemetry_log_path"]),
            run_entry["guard_metrics"]["telemetry_log_path"],
        )
        history_entry = json.loads(
            (receipt_dir / "history.jsonl").read_text().splitlines()[0]
        )
        self.assertEqual(run_entry["fingerprint"], history_entry["fingerprint"])
        self.assertEqual(
            run_entry["job_contract_digest"], history_entry["job_contract_digest"]
        )
        self.assertEqual("success", history_entry["risk_kind"])
        self.assertFalse(history_entry["disk_emergency"])
        self.assertEqual(11, history_entry["observed_growth_gib"])
        self.assertEqual("min", history_entry["jobs_default"])
        self.assertEqual("min", history_entry["selected_jobs_source"])

    def test_verify_appends_disk_emergency_history_when_metrics_are_valid(self) -> None:
        process, receipt_dir = self.run_direct_guard_verify(
            metrics_kind="disk_emergency", receipt_dir_name="disk-emergency-receipts"
        )
        self.assertEqual(80, process.returncode, process.stderr)
        run_entry = json.loads(
            (receipt_dir / "last-run.jsonl").read_text().splitlines()[0]
        )
        self.assertTrue(run_entry["guard_metrics"]["disk_emergency"])
        history_entry = json.loads(
            (receipt_dir / "history.jsonl").read_text().splitlines()[0]
        )
        self.assertEqual(run_entry["fingerprint"], history_entry["fingerprint"])
        self.assertEqual(
            run_entry["job_contract_digest"], history_entry["job_contract_digest"]
        )
        self.assertEqual("disk_emergency", history_entry["risk_kind"])
        self.assertTrue(history_entry["disk_emergency"])
        self.assertEqual(80, history_entry["status"])
        self.assertEqual(17, history_entry["observed_growth_gib"])

    def test_verify_resume_ignores_expected_growth_only_changes(self) -> None:
        first, receipt_dir = self.run_direct_guard_verify(
            metrics_kind="valid", receipt_dir_name="expected-growth-resume-receipts"
        )
        self.assertEqual(0, first.returncode, first.stderr)

        second = self.run_planner(
            "verify",
            "--file",
            "fixture.txt",
            "--mode",
            "quick",
            "--resume",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(self.repo_root / "direct-guard-config.toml"),
            "--receipt-dir",
            str(receipt_dir),
            check=False,
            env={
                **os.environ,
                "CARGO_VALIDATE_TEST_LOG": str(
                    self.repo_root / "guard-command-log.txt"
                ),
            },
        )
        self.assertEqual(0, second.returncode, second.stderr)
        self.assertEqual(
            "cargo check -p codex-core\n",
            (self.repo_root / "guard-command-log.txt").read_text(),
        )
        run_entry = json.loads(
            (receipt_dir / "last-run.jsonl").read_text().splitlines()[0]
        )
        self.assertEqual("skipped", run_entry["coverage"])
        self.assertEqual("resume", run_entry["coverage_source"])
        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertEqual("full", summary["coverage"])
        self.assertEqual("full", summary["telemetry_level"])

    def test_verify_resume_reruns_after_telemetry_level_changes(self) -> None:
        first, receipt_dir = self.run_direct_guard_verify(
            metrics_kind="valid", receipt_dir_name="telemetry-level-resume-receipts"
        )
        self.assertEqual(0, first.returncode, first.stderr)

        second = self.run_planner(
            "verify",
            "--file",
            "fixture.txt",
            "--mode",
            "quick",
            "--resume",
            "--telemetry-level",
            "summary",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(self.metadata_path),
            "--config",
            str(self.repo_root / "direct-guard-config.toml"),
            "--receipt-dir",
            str(receipt_dir),
            check=False,
            env={
                **os.environ,
                "CARGO_VALIDATE_TEST_LOG": str(
                    self.repo_root / "guard-command-log.txt"
                ),
            },
        )
        self.assertEqual(0, second.returncode, second.stderr)
        run_entry = json.loads(
            (receipt_dir / "last-run.jsonl").read_text().splitlines()[0]
        )
        self.assertEqual("executed", run_entry["coverage"])
        self.assertEqual("summary", run_entry["guard_metrics"]["telemetry_level"])
        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertEqual("summary", summary["telemetry_level"])

    def test_verify_fails_loud_when_guard_metrics_are_missing(self) -> None:
        process, receipt_dir = self.run_direct_guard_verify(
            metrics_kind="missing", receipt_dir_name="missing-metrics-receipts"
        )
        self.assertEqual(2, process.returncode)
        self.assertIn("guard metrics were not written", process.stderr)
        run_entry = json.loads(
            (receipt_dir / "last-run.jsonl").read_text().splitlines()[0]
        )
        self.assertIn("guard_metrics_error", run_entry)
        self.assertIn(
            "guard metrics were not written", run_entry["guard_metrics_error"]
        )
        self.assertFalse((receipt_dir / "history.jsonl").exists())

    def test_verify_records_guard_metrics_error_for_malformed_and_mismatch_cases(
        self,
    ) -> None:
        cases = {
            "malformed": "guard metrics are malformed JSON",
            "fingerprint_mismatch": "guard metrics fingerprint mismatch",
            "profile_mismatch": "guard metrics resource_profile mismatch",
            "job_contract_mismatch": "guard metrics job_contract_digest mismatch",
            "extra_top_level": "guard metrics contain unknown top-level keys: low_disk_clamp",
            "stale_field_name": "guard metrics contain unknown top-level keys: fingerprint",
        }
        for metrics_kind, expected_error in cases.items():
            with self.subTest(metrics_kind=metrics_kind):
                process, receipt_dir = self.run_direct_guard_verify(
                    metrics_kind=metrics_kind,
                    receipt_dir_name=f"{metrics_kind}-receipts",
                )
                self.assertEqual(2, process.returncode)
                self.assertIn(expected_error, process.stderr)
                run_entry = json.loads(
                    (receipt_dir / "last-run.jsonl").read_text().splitlines()[0]
                )
                self.assertIn(expected_error, run_entry["guard_metrics_error"])
                self.assertFalse((receipt_dir / "history.jsonl").exists())

    def write_verify_fixture(self) -> tuple[Path, Path, Path]:
        command_log = self.repo_root / "command-log.txt"
        stub_path = self.repo_root / "stub_command.py"
        stub_path.write_text(
            "import os\n"
            "import sys\n"
            "from pathlib import Path\n"
            'Path(os.environ["CARGO_VALIDATE_TEST_LOG"]).open("a").write(sys.argv[1] + "\\n")\n'
            'if sys.argv[1].startswith("fail"):\n'
            "    raise SystemExit(7)\n"
        )
        config_path = self.repo_root / "verify-config.toml"
        config_path.write_text(
            textwrap.dedent(f"""
            # Merge-safety anchor: test fixture for cargo-validate verify behavior.
            schema_version = 1

            [defaults]
            standard_mode = "standard"
            unknown_rust_path_policy = "package-plus-cli-strict"
            workspace_features_policy = "deny-routine-all-features"

            [receipts]
            dir = "receipts"

            [commands.ok-one]
            argv = ["{sys.executable}", "{stub_path}", "ok-one"]

            [commands.fail-two]
            argv = ["{sys.executable}", "{stub_path}", "fail-two"]

            [commands.ok-three]
            argv = ["{sys.executable}", "{stub_path}", "ok-three"]

            [[path_rules]]
            patterns = ["fixture.txt"]
            commands = ["ok-one", "fail-two", "ok-three"]
        """).strip()
            + "\n"
        )
        metadata_path = self.repo_root / "empty-metadata.json"
        metadata_path.write_text(json.dumps({"packages": []}))
        (self.repo_root / "fixture.txt").write_text("fixture\n")
        return config_path, metadata_path, command_log

    def run_verify_fixture(
        self, *extra_args: str
    ) -> tuple[subprocess.CompletedProcess[str], Path]:
        config_path, metadata_path, command_log = self.write_verify_fixture()
        receipt_dir = self.repo_root / "verify-receipts"
        env = os.environ.copy()
        env["CARGO_VALIDATE_TEST_LOG"] = str(command_log)
        process = self.run_planner(
            "verify",
            "--file",
            "fixture.txt",
            "--mode",
            "standard",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(metadata_path),
            "--config",
            str(config_path),
            "--receipt-dir",
            str(receipt_dir),
            *extra_args,
            check=False,
            env=env,
        )
        return process, receipt_dir

    def write_prep_fixture(self) -> tuple[Path, Path, Path]:
        command_log = self.repo_root / "prep-command-log.txt"
        stub_path = self.repo_root / "prep_stub_command.py"
        stub_path.write_text(
            "import os\n"
            "import sys\n"
            "from pathlib import Path\n"
            'Path(os.environ["CARGO_VALIDATE_TEST_LOG"]).open("a").write(sys.argv[1] + "\\n")\n'
        )
        config_path = self.repo_root / "prep-config.toml"
        config_path.write_text(
            textwrap.dedent(f"""
            # Merge-safety anchor: test fixture for cargo-validate prep receipt behavior.
            schema_version = 1

            [defaults]
            standard_mode = "standard"
            unknown_rust_path_policy = "package-plus-cli-strict"
            workspace_features_policy = "deny-routine-all-features"

            [receipts]
            dir = "receipts"

            [commands.ok-prep]
            argv = ["{sys.executable}", "{stub_path}", "ok-prep"]

            [commands.validation-only]
            argv = ["{sys.executable}", "{stub_path}", "validation-only"]

            [[path_rules]]
            patterns = ["fixture.txt"]
            prep_commands = ["ok-prep"]
            commands = ["validation-only"]
        """).strip()
            + "\n"
        )
        metadata_path = self.repo_root / "empty-metadata.json"
        metadata_path.write_text(json.dumps({"packages": []}))
        (self.repo_root / "fixture.txt").write_text("fixture\n")
        return config_path, metadata_path, command_log

    def test_prep_executes_only_prep_commands_and_marks_receipt_stage(self) -> None:
        config_path, metadata_path, command_log = self.write_prep_fixture()
        receipt_dir = self.repo_root / "prep-receipts"
        env = os.environ.copy()
        env["CARGO_VALIDATE_TEST_LOG"] = str(command_log)
        process = self.run_planner(
            "prep",
            "--file",
            "fixture.txt",
            "--mode",
            "standard",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(metadata_path),
            "--config",
            str(config_path),
            "--receipt-dir",
            str(receipt_dir),
            check=False,
            env=env,
        )

        self.assertEqual(0, process.returncode, process.stderr)
        self.assertEqual(["ok-prep"], command_log.read_text().splitlines())
        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertEqual("prep", summary["action"])
        self.assertEqual("prep", summary["stage"])
        run_entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual(["ok-prep"], [entry["argv"][-1] for entry in run_entries])
        self.assertEqual(["prep"], [entry["action"] for entry in run_entries])
        self.assertEqual(["prep"], [entry["stage"] for entry in run_entries])

    def write_shared_prep_verify_fixture(self) -> tuple[Path, Path, Path]:
        command_log = self.repo_root / "shared-prep-verify-command-log.txt"
        stub_path = self.repo_root / "shared_prep_verify_stub.py"
        stub_path.write_text(
            "import os\n"
            "import sys\n"
            "from pathlib import Path\n"
            'Path(os.environ["CARGO_VALIDATE_TEST_LOG"]).open("a").write(sys.argv[1] + "\\n")\n'
        )
        config_path = self.repo_root / "shared-prep-verify-config.toml"
        config_path.write_text(
            textwrap.dedent(f"""
            # Merge-safety anchor: test fixture for prep-vs-validation receipt identity.
            schema_version = 1

            [defaults]
            standard_mode = "standard"
            unknown_rust_path_policy = "package-plus-cli-strict"
            workspace_features_policy = "deny-routine-all-features"

            [receipts]
            dir = "receipts"

            [commands.shared]
            argv = ["{sys.executable}", "{stub_path}", "shared"]

            [[path_rules]]
            patterns = ["fixture.txt"]
            prep_commands = ["shared"]
            commands = ["shared"]
        """).strip()
            + "\n"
        )
        metadata_path = self.repo_root / "empty-shared-prep-verify-metadata.json"
        metadata_path.write_text(json.dumps({"packages": []}))
        (self.repo_root / "fixture.txt").write_text("fixture\n")
        return config_path, metadata_path, command_log

    def test_verify_resume_does_not_reuse_prep_receipts(self) -> None:
        config_path, metadata_path, command_log = (
            self.write_shared_prep_verify_fixture()
        )
        receipt_dir = self.repo_root / "shared-prep-verify-receipts"
        env = os.environ.copy()
        env["CARGO_VALIDATE_TEST_LOG"] = str(command_log)
        prep = self.run_planner(
            "prep",
            "--file",
            "fixture.txt",
            "--mode",
            "standard",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(metadata_path),
            "--config",
            str(config_path),
            "--receipt-dir",
            str(receipt_dir),
            check=False,
            env=env,
        )
        self.assertEqual(0, prep.returncode, prep.stderr)

        verify = self.run_planner(
            "verify",
            "--file",
            "fixture.txt",
            "--mode",
            "standard",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(metadata_path),
            "--config",
            str(config_path),
            "--receipt-dir",
            str(receipt_dir),
            "--resume",
            "--explain-skip",
            check=False,
            env=env,
        )

        self.assertEqual(0, verify.returncode, verify.stderr)
        self.assertEqual(["shared", "shared"], command_log.read_text().splitlines())
        self.assertNotIn("[cargo-validate][skip]", verify.stdout)
        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertEqual("verify", summary["action"])
        self.assertEqual("validation", summary["stage"])
        run_entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual(["executed"], [entry["coverage"] for entry in run_entries])
        self.assertEqual(["verify"], [entry["action"] for entry in run_entries])
        self.assertEqual(["validation"], [entry["stage"] for entry in run_entries])

    def test_verify_fail_fast_stops_at_first_failure_and_writes_run_receipt(
        self,
    ) -> None:
        process, receipt_dir = self.run_verify_fixture("--fail-fast")
        self.assertEqual(7, process.returncode)
        command_log = (self.repo_root / "command-log.txt").read_text().splitlines()
        self.assertEqual(["ok-one", "fail-two"], command_log)
        run_entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual([0, 7, None], [entry["status"] for entry in run_entries])
        self.assertEqual(
            ["executed", "executed", "skipped"],
            [entry["coverage"] for entry in run_entries],
        )
        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertEqual("partial", summary["coverage"])
        self.assertEqual(7, summary["status"])

    def test_verify_continues_after_failure_by_default(self) -> None:
        process, receipt_dir = self.run_verify_fixture()
        self.assertEqual(7, process.returncode)
        command_log = (self.repo_root / "command-log.txt").read_text().splitlines()
        self.assertEqual(["ok-one", "fail-two", "ok-three"], command_log)
        run_entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual([0, 7, 0], [entry["status"] for entry in run_entries])

    def test_verify_records_stdout_and_stderr_logs_for_each_executed_command(
        self,
    ) -> None:
        stub_path = self.repo_root / "output_stub_command.py"
        stub_path.write_text(
            "import sys\n"
            "label = sys.argv[1]\n"
            "print(f'stdout:{label}')\n"
            "print(f'stderr:{label}', file=sys.stderr)\n"
        )
        config_path = self.repo_root / "output-log-config.toml"
        config_path.write_text(
            textwrap.dedent(f"""
            # Merge-safety anchor: test fixture for cargo-validate command output logs.
            schema_version = 1

            [defaults]
            standard_mode = "standard"
            unknown_rust_path_policy = "package-plus-cli-strict"
            workspace_features_policy = "deny-routine-all-features"

            [receipts]
            dir = "receipts"

            [commands.ok-one]
            argv = ["{sys.executable}", "{stub_path}", "ok-one"]

            [commands.ok-two]
            argv = ["{sys.executable}", "{stub_path}", "ok-two"]

            [[path_rules]]
            patterns = ["fixture.txt"]
            commands = ["ok-one", "ok-two"]
        """).strip()
            + "\n"
        )
        metadata_path = self.repo_root / "empty-output-log-metadata.json"
        metadata_path.write_text(json.dumps({"packages": []}))
        (self.repo_root / "fixture.txt").write_text("fixture\n")
        receipt_dir = self.repo_root / "output-log-receipts"

        process = self.run_planner(
            "verify",
            "--file",
            "fixture.txt",
            "--mode",
            "standard",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(metadata_path),
            "--config",
            str(config_path),
            "--receipt-dir",
            str(receipt_dir),
            check=False,
        )

        self.assertEqual(0, process.returncode, process.stderr)
        self.assertIn("stdout:ok-one", process.stdout)
        self.assertIn("stdout:ok-two", process.stdout)
        self.assertIn("stderr:ok-one", process.stderr)
        self.assertIn("stderr:ok-two", process.stderr)
        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertTrue(summary["command_log_dir"].startswith("command-logs/"))
        run_entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual(2, len(run_entries))
        for label, entry in zip(("ok-one", "ok-two"), run_entries):
            stdout_log_path = receipt_dir / entry["stdout_log_path"]
            stderr_log_path = receipt_dir / entry["stderr_log_path"]
            self.assertEqual(f"stdout:{label}\n", stdout_log_path.read_text())
            self.assertEqual(f"stderr:{label}\n", stderr_log_path.read_text())

    def test_verify_streams_sparse_stdout_before_command_exits(self) -> None:
        stub_path = self.repo_root / "sparse_output_stub.py"
        stub_path.write_text(
            "import time\n"
            "print('stdout:first', flush=True)\n"
            "time.sleep(5)\n"
            "print('stdout:done', flush=True)\n"
        )
        config_path = self.repo_root / "sparse-output-config.toml"
        config_path.write_text(
            textwrap.dedent(f"""
            # Merge-safety anchor: test fixture for live cargo-validate output teeing.
            schema_version = 1

            [defaults]
            standard_mode = "standard"
            unknown_rust_path_policy = "package-plus-cli-strict"
            workspace_features_policy = "deny-routine-all-features"

            [receipts]
            dir = "receipts"

            [commands.sparse-output]
            argv = ["{sys.executable}", "{stub_path}"]

            [[path_rules]]
            patterns = ["fixture.txt"]
            commands = ["sparse-output"]
        """).strip()
            + "\n"
        )
        metadata_path = self.repo_root / "empty-sparse-output-metadata.json"
        metadata_path.write_text(json.dumps({"packages": []}))
        (self.repo_root / "fixture.txt").write_text("fixture\n")
        receipt_dir = self.repo_root / "sparse-output-receipts"

        process = subprocess.Popen(
            [
                sys.executable,
                str(PLANNER),
                "verify",
                "--file",
                "fixture.txt",
                "--mode",
                "standard",
                "--repo-root",
                str(self.repo_root),
                "--metadata-json",
                str(metadata_path),
                "--config",
                str(config_path),
                "--receipt-dir",
                str(receipt_dir),
            ],
            cwd=REPO_ROOT,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        self.assertIsNotNone(process.stdout)
        stdout_queue: queue.Queue[str] = queue.Queue()

        def read_stdout() -> None:
            assert process.stdout is not None
            for line in process.stdout:
                stdout_queue.put(line)

        stdout_thread = threading.Thread(target=read_stdout, daemon=True)
        stdout_thread.start()
        seen_lines: list[str] = []
        try:
            deadline = time.monotonic() + 2
            saw_first_output = False
            while time.monotonic() < deadline:
                timeout = max(0.01, deadline - time.monotonic())
                try:
                    line = stdout_queue.get(timeout=timeout)
                except queue.Empty:
                    break
                seen_lines.append(line)
                if "stdout:first" in line:
                    saw_first_output = True
                    break
            self.assertTrue(saw_first_output, seen_lines)
            self.assertIsNone(process.poll(), "sparse output arrived only after exit")
            return_code = process.wait(timeout=10)
            stderr_output = process.stderr.read() if process.stderr is not None else ""
            self.assertEqual(0, return_code, stderr_output)
        finally:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=5)
            stdout_thread.join(timeout=1)
            if process.stdout is not None:
                process.stdout.close()
            if process.stderr is not None:
                process.stderr.close()

    def test_output_log_write_failure_keeps_draining_child_output(self) -> None:
        planner = load_planner_module()
        stub_path = self.repo_root / "drain_after_log_failure_stub.py"
        completion_marker = self.repo_root / "drain-completion.txt"
        log_failure_marker = self.repo_root / "log-failure.txt"
        stub_path.write_text(
            "import os\n"
            "import sys\n"
            "import time\n"
            "from pathlib import Path\n"
            "marker = Path(sys.argv[1])\n"
            "log_failure = Path(sys.argv[2])\n"
            "stdout_fd = sys.stdout.fileno()\n"
            "os.set_blocking(stdout_fd, False)\n"
            "print('trigger-log-failure', flush=True)\n"
            "deadline = time.monotonic() + 2\n"
            "while not log_failure.exists():\n"
            "    if time.monotonic() >= deadline:\n"
            "        marker.write_text('log-failure-not-observed')\n"
            "        raise SystemExit(8)\n"
            "    time.sleep(0.001)\n"
            "remaining = 2 * 1024 * 1024\n"
            "blocked_since = None\n"
            "while remaining:\n"
            "    try:\n"
            "        written = os.write(stdout_fd, b'x' * min(4096, remaining))\n"
            "        remaining -= written\n"
            "        blocked_since = None\n"
            "    except BlockingIOError:\n"
            "        if blocked_since is None:\n"
            "            blocked_since = time.monotonic()\n"
            "        elif time.monotonic() - blocked_since >= 0.5:\n"
            "            marker.write_text('blocked')\n"
            "            raise SystemExit(9)\n"
            "    time.sleep(0.001)\n"
            "marker.write_text('drained')\n"
        )
        stdout_log_path = self.repo_root / "stdout.log"
        stderr_log_path = self.repo_root / "stderr.log"
        original_open = Path.open

        class FailingLogFile:
            def __enter__(self) -> "FailingLogFile":
                return self

            def __exit__(self, *args: object) -> None:
                return None

            def write(self, _chunk: bytes) -> int:
                log_failure_marker.write_text("failed")
                raise OSError("forced log write failure")

            def flush(self) -> None:
                return None

        class DiscardingBinaryStream:
            def write(self, chunk: bytes) -> int:
                return len(chunk)

            def flush(self) -> None:
                return None

        class ConsoleStream:
            def __init__(self) -> None:
                self.buffer = DiscardingBinaryStream()

            def write(self, text: str) -> int:
                return len(text)

            def flush(self) -> None:
                return None

        def fake_open(path: Path, *args: object, **kwargs: object) -> object:
            if path == stdout_log_path:
                return FailingLogFile()
            return original_open(path, *args, **kwargs)

        with (
            mock.patch.object(Path, "open", fake_open),
            mock.patch.object(planner.sys, "stdout", ConsoleStream()),
            self.assertRaises(planner.PlannerError) as context,
        ):
            planner.run_command_with_output_logs(
                [
                    sys.executable,
                    str(stub_path),
                    str(completion_marker),
                    str(log_failure_marker),
                ],
                cwd=self.repo_root,
                env=os.environ.copy(),
                stdout_log_path=stdout_log_path,
                stderr_log_path=stderr_log_path,
            )
        self.assertIn(
            "failed to record command output: stdout log: forced log write failure",
            str(context.exception),
        )
        self.assertEqual("drained", completion_marker.read_text())

    def test_output_log_short_writes_are_completed(self) -> None:
        planner = load_planner_module()
        stub_path = self.repo_root / "short_write_stub.py"
        stub_path.write_text(
            "import sys\nsys.stdout.write('abcdef')\nsys.stdout.flush()\n"
        )
        stdout_log_path = self.repo_root / "stdout.log"
        stderr_log_path = self.repo_root / "stderr.log"
        original_open = Path.open

        class ShortWritingFile:
            def __init__(self, log_file: object) -> None:
                self.log_file = log_file

            def __enter__(self) -> "ShortWritingFile":
                self.log_file.__enter__()
                return self

            def __exit__(self, *args: object) -> object:
                return self.log_file.__exit__(*args)

            def write(self, chunk: bytes) -> int:
                return self.log_file.write(chunk[:1])

            def flush(self) -> None:
                self.log_file.flush()

        def fake_open(path: Path, *args: object, **kwargs: object) -> object:
            if path == stdout_log_path:
                return ShortWritingFile(original_open(path, *args, **kwargs))
            return original_open(path, *args, **kwargs)

        with mock.patch.object(Path, "open", fake_open):
            return_code = planner.run_command_with_output_logs(
                [sys.executable, str(stub_path)],
                cwd=self.repo_root,
                env=os.environ.copy(),
                stdout_log_path=stdout_log_path,
                stderr_log_path=stderr_log_path,
            )

        self.assertEqual(0, return_code)
        self.assertEqual("abcdef", stdout_log_path.read_text())

    def test_output_log_parent_creation_failure_is_planner_error(self) -> None:
        planner = load_planner_module()
        marker_path = self.repo_root / "command-ran.txt"
        stub_path = self.repo_root / "mkdir_failure_stub.py"
        stub_path.write_text(
            "import sys\n"
            "from pathlib import Path\n"
            "Path(sys.argv[1]).write_text('ran')\n"
        )
        conflicting_parent = self.repo_root / "stdout-parent"
        conflicting_parent.write_text("not a directory\n")

        with self.assertRaises(planner.PlannerError) as context:
            planner.run_command_with_output_logs(
                [sys.executable, str(stub_path), str(marker_path)],
                cwd=self.repo_root,
                env=os.environ.copy(),
                stdout_log_path=conflicting_parent / "stdout.log",
                stderr_log_path=self.repo_root / "stderr.log",
            )

        self.assertIn("failed to open command output logs", str(context.exception))
        self.assertFalse(marker_path.exists())

    def test_verify_records_receipt_when_output_log_fails_after_command_runs(
        self,
    ) -> None:
        planner = load_planner_module()
        config_path, metadata_path, command_log = self.write_direct_guard_fixture(
            metrics_kind="valid"
        )
        guard_path = self.repo_root / "scripts" / "cargo-guard.sh"
        guard_path.write_text(
            guard_path.read_text().replace(
                "from pathlib import Path\n",
                "from pathlib import Path\nprint('guard-output', flush=True)\n",
            )
        )
        receipt_dir = self.repo_root / "output-log-failure-receipts"
        config = planner.load_config(config_path)
        packages = planner.load_metadata(self.repo_root, metadata_path)
        plan = planner.build_plan(
            action="verify",
            stage="validation",
            mode="quick",
            files=["fixture.txt"],
            explicit_surfaces=[],
            repo_root=self.repo_root,
            config=config,
            packages=packages,
            receipt_dir=receipt_dir,
            telemetry_level="full",
        )
        original_open = Path.open

        class FailingLogFile:
            def __enter__(self) -> "FailingLogFile":
                return self

            def __exit__(self, *args: object) -> None:
                return None

            def write(self, _chunk: bytes) -> int:
                raise OSError("forced log write failure")

            def flush(self) -> None:
                return None

        class DiscardingBinaryStream:
            def write(self, chunk: bytes) -> int:
                return len(chunk)

            def flush(self) -> None:
                return None

        class ConsoleStream:
            def __init__(self) -> None:
                self.buffer = DiscardingBinaryStream()

            def write(self, text: str) -> int:
                return len(text)

            def flush(self) -> None:
                return None

        def fake_open(path: Path, *args: object, **kwargs: object) -> object:
            mode = str(args[0] if args else kwargs.get("mode", "r"))
            if path.name.endswith(".stdout.log") and "w" in mode and "b" in mode:
                return FailingLogFile()
            return original_open(path, *args, **kwargs)

        with (
            mock.patch.object(Path, "open", fake_open),
            mock.patch.object(planner.sys, "stdout", ConsoleStream()),
            mock.patch.dict(os.environ, {"CARGO_VALIDATE_TEST_LOG": str(command_log)}),
        ):
            status = planner.verify_plan(
                plan,
                self.repo_root,
                keep_going=False,
            )

        self.assertEqual(2, status)
        self.assertEqual(
            "cargo check -p codex-core\n",
            command_log.read_text(),
        )
        run_entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual(1, len(run_entries))
        run_entry = run_entries[0]
        self.assertEqual("executed", run_entry["coverage"])
        self.assertEqual(0, run_entry["status"])
        self.assertIn("stdout_log_path", run_entry)
        self.assertIn("stderr_log_path", run_entry)
        self.assertIn(
            "stdout log: forced log write failure",
            run_entry["output_log_error"],
        )
        self.assertIn("guard_metrics", run_entry)
        self.assertFalse(list(receipt_dir.glob(".guard-metrics-*.json")))
        self.assertFalse((receipt_dir / "history.jsonl").exists())
        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertEqual(2, summary["status"])
        self.assertEqual("partial", summary["coverage"])
        self.assertEqual(1, summary["executed_count"])
        self.assertEqual(0, summary["covered_count"])
        self.assertEqual(1, len(summary["failed_commands"]))
        self.assertEqual(1, len(summary["output_log_failures"]))
        self.assertIn(
            "stdout log: forced log write failure",
            summary["output_log_failures"][0]["error"],
        )

    @unittest.skipUnless(os.name == "posix", "inherited pipe behavior is POSIX-only")
    def test_wrapper_exit_does_not_wait_for_descendant_inherited_pipes(self) -> None:
        planner = load_planner_module()
        descendant_path = self.repo_root / "sleeping_descendant.py"
        descendant_path.write_text("import time\ntime.sleep(30)\n")
        descendant_pid_path = self.repo_root / "descendant.pid"
        wrapper_path = self.repo_root / "descendant_wrapper.py"
        wrapper_path.write_text(
            "import subprocess\n"
            "import sys\n"
            "from pathlib import Path\n"
            f"descendant = {str(descendant_path)!r}\n"
            f"pid_path = Path({str(descendant_pid_path)!r})\n"
            "child = subprocess.Popen([sys.executable, descendant])\n"
            "pid_path.write_text(str(child.pid))\n"
            "print('wrapper:done', flush=True)\n"
        )
        stdout_log_path = self.repo_root / "stdout.log"
        stderr_log_path = self.repo_root / "stderr.log"

        started_at = time.monotonic()
        descendant_pid: int | None = None
        try:
            return_code = planner.run_command_with_output_logs(
                [sys.executable, str(wrapper_path)],
                cwd=self.repo_root,
                env=os.environ.copy(),
                stdout_log_path=stdout_log_path,
                stderr_log_path=stderr_log_path,
            )
            elapsed_seconds = time.monotonic() - started_at
            descendant_pid = int(descendant_pid_path.read_text())

            self.assertEqual(0, return_code)
            self.assertLess(elapsed_seconds, 2)
            self.assertEqual("wrapper:done\n", stdout_log_path.read_text())
        finally:
            if descendant_pid is None and descendant_pid_path.exists():
                descendant_pid = int(descendant_pid_path.read_text())
            if descendant_pid is not None:
                try:
                    os.kill(descendant_pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass

    @unittest.skipUnless(os.name == "posix", "process-group signals are POSIX-only")
    def test_logged_command_stays_in_supervisor_process_group(self) -> None:
        child_path = self.repo_root / "signal_child.py"
        ready_path = self.repo_root / "signal-child-ready.txt"
        terminated_path = self.repo_root / "signal-child-terminated.txt"
        child_path.write_text(
            "import os\n"
            "import signal\n"
            "import sys\n"
            "import time\n"
            "from pathlib import Path\n"
            "ready = Path(sys.argv[1])\n"
            "terminated = Path(sys.argv[2])\n"
            "def handle_sigterm(_signum, _frame):\n"
            "    terminated.write_text('terminated')\n"
            "    raise SystemExit(0)\n"
            "signal.signal(signal.SIGTERM, handle_sigterm)\n"
            "ready.write_text(f'{os.getpid()} {os.getpgrp()}')\n"
            "while True:\n"
            "    time.sleep(1)\n"
        )
        helper_path = self.repo_root / "signal_runner.py"
        helper_path.write_text(
            "import importlib.util\n"
            "import os\n"
            "import sys\n"
            "from pathlib import Path\n"
            f"planner_path = Path({str(PLANNER)!r})\n"
            "spec = importlib.util.spec_from_file_location('signal_test_planner', planner_path)\n"
            "if spec is None or spec.loader is None:\n"
            "    raise SystemExit('failed to load planner')\n"
            "planner = importlib.util.module_from_spec(spec)\n"
            "sys.modules[spec.name] = planner\n"
            "spec.loader.exec_module(planner)\n"
            f"child_path = {str(child_path)!r}\n"
            f"ready_path = {str(ready_path)!r}\n"
            f"terminated_path = {str(terminated_path)!r}\n"
            f"cwd = Path({str(self.repo_root)!r})\n"
            "planner.run_command_with_output_logs(\n"
            "    [sys.executable, child_path, ready_path, terminated_path],\n"
            "    cwd=cwd,\n"
            "    env=os.environ.copy(),\n"
            "    stdout_log_path=cwd / 'signal.stdout.log',\n"
            "    stderr_log_path=cwd / 'signal.stderr.log',\n"
            ")\n"
        )
        helper = subprocess.Popen(
            [sys.executable, str(helper_path)],
            cwd=self.repo_root,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
        child_pid: int | None = None
        try:
            deadline = time.monotonic() + 5
            while not ready_path.exists() and time.monotonic() < deadline:
                time.sleep(0.02)
            self.assertTrue(ready_path.exists(), "logged command did not start")
            child_pid, child_process_group = map(int, ready_path.read_text().split())
            self.assertEqual(helper.pid, child_process_group)

            os.killpg(helper.pid, signal.SIGTERM)
            helper.wait(timeout=5)
            deadline = time.monotonic() + 2
            while not terminated_path.exists() and time.monotonic() < deadline:
                time.sleep(0.02)
            stderr_output = helper.stderr.read() if helper.stderr is not None else ""
            self.assertTrue(terminated_path.exists(), stderr_output)
        finally:
            if helper.poll() is None:
                try:
                    os.killpg(helper.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                helper.wait(timeout=5)
            if child_pid is not None and not terminated_path.exists():
                try:
                    os.kill(child_pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            if helper.stdout is not None:
                helper.stdout.close()
            if helper.stderr is not None:
                helper.stderr.close()

    def write_resume_verify_fixture(self, count: int = 5) -> tuple[Path, Path, Path]:
        command_log = self.repo_root / "resume-command-log.txt"
        stub_path = self.repo_root / "resume_stub_command.py"
        stub_path.write_text(
            "import os\n"
            "import sys\n"
            "from pathlib import Path\n"
            "label = sys.argv[1]\n"
            "Path(os.environ['CARGO_VALIDATE_TEST_LOG']).open('a').write(label + '\\n')\n"
            "fail_labels = {item for item in os.environ.get('CARGO_VALIDATE_FAIL_LABELS', '').split(',') if item}\n"
            "if label in fail_labels:\n"
            "    raise SystemExit(7)\n"
        )
        command_names = [f"cmd-{index:02d}" for index in range(1, count + 1)]
        command_blocks = []
        for command_name in command_names:
            command_blocks.append(
                textwrap.dedent(f"""
                [commands.{command_name}]
                argv = ["{sys.executable}", "{stub_path}", "{command_name}"]
            """).strip()
            )
        config_path = self.repo_root / "resume-verify-config.toml"
        config_path.write_text(
            textwrap.dedent(f"""
            # Merge-safety anchor: test fixture for resumable cargo-validate verify behavior.
            schema_version = 1

            [defaults]
            standard_mode = "standard"
            unknown_rust_path_policy = "package-plus-cli-strict"
            workspace_features_policy = "deny-routine-all-features"

            [receipts]
            dir = "receipts"

            {chr(10).join(command_blocks)}

            [[path_rules]]
            patterns = ["fixture.txt"]
            commands = [{", ".join(json.dumps(command_name) for command_name in command_names)}]
        """).strip()
            + "\n"
        )
        metadata_path = self.repo_root / "empty-resume-metadata.json"
        metadata_path.write_text(json.dumps({"packages": []}))
        (self.repo_root / "fixture.txt").write_text("fixture\n")
        return config_path, metadata_path, command_log

    def run_resume_verify_fixture(
        self,
        config_path: Path,
        metadata_path: Path,
        command_log: Path,
        receipt_dir: Path,
        *extra_args: str,
        fail_labels: str = "",
    ) -> subprocess.CompletedProcess[str]:
        env = os.environ.copy()
        env["CARGO_VALIDATE_TEST_LOG"] = str(command_log)
        env["CARGO_VALIDATE_FAIL_LABELS"] = fail_labels
        return self.run_planner(
            "verify",
            "--file",
            "fixture.txt",
            "--mode",
            "standard",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(metadata_path),
            "--config",
            str(config_path),
            "--receipt-dir",
            str(receipt_dir),
            *extra_args,
            check=False,
            env=env,
        )

    def test_verify_resume_rejects_failed_partial_summary(self) -> None:
        config_path, metadata_path, command_log = self.write_resume_verify_fixture(
            count=5
        )
        receipt_dir = self.repo_root / "resume-receipts"

        first = self.run_resume_verify_fixture(
            config_path,
            metadata_path,
            command_log,
            receipt_dir,
            fail_labels="cmd-05",
        )
        self.assertEqual(7, first.returncode)

        second = self.run_resume_verify_fixture(
            config_path,
            metadata_path,
            command_log,
            receipt_dir,
            "--resume",
            "--explain-skip",
        )
        self.assertEqual(2, second.returncode)
        self.assertIn("coverage=full", second.stderr)
        self.assertEqual(
            ["cmd-01", "cmd-02", "cmd-03", "cmd-04", "cmd-05"],
            command_log.read_text().splitlines(),
        )

        run_entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual(
            ["executed", "executed", "executed", "executed", "executed"],
            [entry["coverage"] for entry in run_entries],
        )
        self.assertEqual([0, 0, 0, 0, 7], [entry["status"] for entry in run_entries])
        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertEqual("partial", summary["coverage"])

    def test_verify_resume_reruns_after_changed_input_digest(self) -> None:
        config_path, metadata_path, command_log = self.write_resume_verify_fixture(
            count=3
        )
        receipt_dir = self.repo_root / "input-digest-receipts"

        first = self.run_resume_verify_fixture(
            config_path, metadata_path, command_log, receipt_dir
        )
        self.assertEqual(0, first.returncode, first.stderr)
        (self.repo_root / "fixture.txt").write_text("fixture changed\n")
        second = self.run_resume_verify_fixture(
            config_path, metadata_path, command_log, receipt_dir, "--resume"
        )
        self.assertEqual(0, second.returncode, second.stderr)
        self.assertEqual(
            ["cmd-01", "cmd-02", "cmd-03", "cmd-01", "cmd-02", "cmd-03"],
            command_log.read_text().splitlines(),
        )

    def test_verify_resume_reruns_surface_only_plan_after_unstaged_source_change(
        self,
    ) -> None:
        planner = load_planner_module()
        source_path = self.repo_root / "surface-only-source.rs"
        stub_path = self.repo_root / "surface-only-stub.py"
        receipt_dir = self.repo_root / "surface-only-receipts"
        command_log = receipt_dir / "command-log.txt"
        source_path.write_text("pub fn initial() {}\n")
        stub_path.write_text(
            "import sys\n"
            "from pathlib import Path\n"
            "Path(sys.argv[1]).parent.mkdir(parents=True, exist_ok=True)\n"
            "Path(sys.argv[1]).open('a').write('ran\\n')\n"
        )
        self.init_git_repo()
        self.commit_all("surface-only initial")

        plan = planner.Plan(
            action="verify",
            stage="validation",
            mode="strict",
            files=[],
            selected_packages=[],
            selected_surfaces=["cli"],
            flags=[],
            warnings=[],
            commands=[
                planner.CommandEntry(
                    argv=(sys.executable, str(stub_path), str(command_log)),
                    reason="surface-only resume fixture",
                )
            ],
            manual=[],
            receipt_dir=receipt_dir,
            telemetry_level="full",
            candidate_identity=planner.git_candidate_identity(self.repo_root),
        )

        initial_input_digest = planner.plan_input_digest(plan, self.repo_root)
        self.assertEqual(0, planner.verify_plan(plan, self.repo_root, keep_going=False))
        self.assertEqual(
            initial_input_digest, planner.plan_input_digest(plan, self.repo_root)
        )

        source_path.write_text("pub fn changed() {}\n")
        self.assertNotEqual(
            initial_input_digest, planner.plan_input_digest(plan, self.repo_root)
        )
        self.assertEqual(
            0, planner.verify_plan(plan, self.repo_root, keep_going=False, resume=True)
        )
        self.assertEqual(["ran", "ran"], command_log.read_text().splitlines())
        self.assertEqual(
            0, planner.verify_plan(plan, self.repo_root, keep_going=False, resume=True)
        )
        self.assertEqual(["ran", "ran"], command_log.read_text().splitlines())

    def test_verify_resume_reruns_after_validation_tooling_digest_changes(self) -> None:
        config_path, metadata_path, command_log = self.write_resume_verify_fixture(
            count=2
        )
        receipt_dir = self.repo_root / "tooling-digest-receipts"

        first = self.run_resume_verify_fixture(
            config_path, metadata_path, command_log, receipt_dir
        )
        self.assertEqual(0, first.returncode, first.stderr)
        tooling_path = self.repo_root / "scripts" / "cargo-guard.sh"
        tooling_path.parent.mkdir(parents=True, exist_ok=True)
        tooling_path.write_text("# changed validation tooling\n")
        second = self.run_resume_verify_fixture(
            config_path, metadata_path, command_log, receipt_dir, "--resume"
        )
        self.assertEqual(0, second.returncode, second.stderr)
        self.assertEqual(
            ["cmd-01", "cmd-02", "cmd-01", "cmd-02"],
            command_log.read_text().splitlines(),
        )

    def test_verify_rejects_terminal_candidate_input_and_tooling_identity_drift(
        self,
    ) -> None:
        planner = load_planner_module()
        fixture_path = self.repo_root / "fixture.txt"
        tooling_path = self.repo_root / "scripts" / "cargo-guard.sh"
        drift_stub_path = self.repo_root / "identity-drift-stub.py"
        receipt_dir = self.repo_root / "identity-drift-receipts"
        fixture_path.write_text("initial fixture\n")
        tooling_path.parent.mkdir(parents=True, exist_ok=True)
        tooling_path.write_text("initial validation tooling\n")
        drift_stub_path.write_text(
            "import subprocess\n"
            "from pathlib import Path\n"
            f"repo_root = Path({str(self.repo_root)!r})\n"
            "(repo_root / 'fixture.txt').write_text('changed fixture\\n')\n"
            "(repo_root / 'scripts' / 'cargo-guard.sh').write_text('changed validation tooling\\n')\n"
            "subprocess.run(['git', 'add', 'fixture.txt'], cwd=repo_root, check=True)\n"
        )
        self.init_git_repo()
        self.commit_all("identity drift fixture")

        plan = planner.Plan(
            action="verify",
            stage="validation",
            mode="standard",
            files=["fixture.txt"],
            selected_packages=[],
            selected_surfaces=[],
            flags=[],
            warnings=[],
            commands=[
                planner.CommandEntry(
                    argv=(sys.executable, str(drift_stub_path)),
                    reason="terminal identity drift fixture",
                )
            ],
            manual=[],
            receipt_dir=receipt_dir,
            telemetry_level="full",
            candidate_identity=planner.git_candidate_identity(self.repo_root),
        )
        initial_input_digest = planner.plan_input_digest(plan, self.repo_root)
        initial_tooling_digest = planner.validation_tooling_digest(self.repo_root)

        self.assertEqual(2, planner.verify_plan(plan, self.repo_root, keep_going=False))

        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertEqual("partial", summary["coverage"])
        self.assertEqual(2, summary["status"])
        self.assertEqual(initial_input_digest, summary["input_digest"])
        self.assertEqual(initial_tooling_digest, summary["validation_tooling_digest"])
        identity_drift = summary["identity_drift"]
        self.assertEqual(
            {"candidate_identity", "input_digest", "validation_tooling_digest"},
            set(identity_drift),
        )
        self.assertEqual(
            plan.candidate_identity, identity_drift["candidate_identity"]["planned"]
        )
        self.assertNotEqual(
            plan.candidate_identity, identity_drift["candidate_identity"]["observed"]
        )
        self.assertEqual(
            initial_input_digest, identity_drift["input_digest"]["planned"]
        )
        self.assertNotEqual(
            initial_input_digest, identity_drift["input_digest"]["observed"]
        )
        self.assertEqual(
            initial_tooling_digest,
            identity_drift["validation_tooling_digest"]["planned"],
        )
        self.assertNotEqual(
            initial_tooling_digest,
            identity_drift["validation_tooling_digest"]["observed"],
        )

    def test_prep_accepts_terminal_input_identity_drift(self) -> None:
        planner = load_planner_module()
        fixture_path = self.repo_root / "fixture.txt"
        tooling_path = self.repo_root / "scripts" / "cargo-guard.sh"
        prep_stub_path = self.repo_root / "prep-identity-drift-stub.py"
        receipt_dir = self.repo_root / "prep-identity-drift-receipts"
        fixture_path.write_text("initial fixture\n")
        tooling_path.parent.mkdir(parents=True, exist_ok=True)
        tooling_path.write_text("initial validation tooling\n")
        prep_stub_path.write_text(
            "from pathlib import Path\n"
            f"repo_root = Path({str(self.repo_root)!r})\n"
            "(repo_root / 'fixture.txt').write_text('prepared fixture\\n')\n"
        )
        self.init_git_repo()
        self.commit_all("prep identity drift fixture")

        plan = planner.Plan(
            action="prep",
            stage="prep",
            mode="standard",
            files=["fixture.txt"],
            selected_packages=[],
            selected_surfaces=[],
            flags=[],
            warnings=[],
            commands=[
                planner.CommandEntry(
                    argv=(sys.executable, str(prep_stub_path)),
                    reason="terminal prep input drift fixture",
                )
            ],
            manual=[],
            receipt_dir=receipt_dir,
            telemetry_level="full",
            candidate_identity=planner.git_candidate_identity(self.repo_root),
        )
        initial_input_digest = planner.plan_input_digest(plan, self.repo_root)
        initial_tooling_digest = planner.validation_tooling_digest(self.repo_root)

        self.assertEqual(0, planner.verify_plan(plan, self.repo_root, keep_going=False))

        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertEqual("full", summary["coverage"])
        self.assertEqual(0, summary["status"])
        self.assertEqual(initial_input_digest, summary["input_digest"])
        self.assertEqual(initial_tooling_digest, summary["validation_tooling_digest"])
        identity_drift = summary["identity_drift"]
        self.assertEqual({"input_digest"}, set(identity_drift))
        self.assertEqual(
            initial_input_digest, identity_drift["input_digest"]["planned"]
        )
        self.assertNotEqual(
            initial_input_digest, identity_drift["input_digest"]["observed"]
        )
        self.assertEqual("prepared fixture\n", fixture_path.read_text())

    def test_verify_from_index_is_partial_and_does_not_reuse_full_summary(self) -> None:
        config_path, metadata_path, command_log = self.write_resume_verify_fixture(
            count=4
        )
        receipt_dir = self.repo_root / "from-index-receipts"
        receipt_dir.mkdir()
        (receipt_dir / "last-run-summary.json").write_text(
            json.dumps({"coverage": "full", "status": 0}) + "\n"
        )

        process = self.run_resume_verify_fixture(
            config_path,
            metadata_path,
            command_log,
            receipt_dir,
            "--from-index",
            "3",
            "--explain-skip",
        )
        self.assertEqual(0, process.returncode, process.stderr)
        self.assertEqual(["cmd-03", "cmd-04"], command_log.read_text().splitlines())
        self.assertIn("before --from-index 3", process.stdout)
        run_entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual([None, None, 0, 0], [entry["status"] for entry in run_entries])
        self.assertEqual(
            ["from-index"] * 4, [entry["partial_mode"] for entry in run_entries]
        )
        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertEqual("partial", summary["coverage"])
        self.assertEqual("from-index", summary["partial_mode"])

    def test_verify_resume_does_not_trust_from_index_partial_receipt(self) -> None:
        config_path, metadata_path, command_log = self.write_resume_verify_fixture(
            count=4
        )
        receipt_dir = self.repo_root / "from-index-then-resume-receipts"

        partial = self.run_resume_verify_fixture(
            config_path,
            metadata_path,
            command_log,
            receipt_dir,
            "--from-index",
            "3",
        )
        self.assertEqual(0, partial.returncode, partial.stderr)
        resume = self.run_resume_verify_fixture(
            config_path, metadata_path, command_log, receipt_dir, "--resume"
        )
        self.assertEqual(2, resume.returncode)
        self.assertIn("coverage=full", resume.stderr)
        self.assertEqual(["cmd-03", "cmd-04"], command_log.read_text().splitlines())
        run_entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual(
            ["skipped", "skipped", "executed", "executed"],
            [entry["coverage"] for entry in run_entries],
        )
        self.assertEqual(
            ["from-index"] * 4, [entry["partial_mode"] for entry in run_entries]
        )
        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertEqual("partial", summary["coverage"])

    def test_verify_from_index_rejects_index_past_plan(self) -> None:
        config_path, metadata_path, command_log = self.write_resume_verify_fixture(
            count=2
        )
        receipt_dir = self.repo_root / "from-index-past-plan-receipts"

        process = self.run_resume_verify_fixture(
            config_path,
            metadata_path,
            command_log,
            receipt_dir,
            "--from-index",
            "3",
        )
        self.assertEqual(2, process.returncode)
        self.assertIn("--from-index 3 exceeds plan length 2", process.stderr)
        self.assertFalse(command_log.exists())

    def test_verify_only_failed_is_partial(self) -> None:
        config_path, metadata_path, command_log = self.write_resume_verify_fixture(
            count=3
        )
        receipt_dir = self.repo_root / "only-failed-receipts"

        first = self.run_resume_verify_fixture(
            config_path,
            metadata_path,
            command_log,
            receipt_dir,
            fail_labels="cmd-02",
        )
        self.assertEqual(7, first.returncode)
        second = self.run_resume_verify_fixture(
            config_path,
            metadata_path,
            command_log,
            receipt_dir,
            "--only-failed",
            "--explain-skip",
        )
        self.assertEqual(0, second.returncode, second.stderr)
        self.assertEqual(
            ["cmd-01", "cmd-02", "cmd-03", "cmd-02"],
            command_log.read_text().splitlines(),
        )
        self.assertIn("previous matching run passed", second.stdout)
        run_entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual(
            ["only-failed"] * 3, [entry["partial_mode"] for entry in run_entries]
        )
        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertEqual("partial", summary["coverage"])
        self.assertEqual("only-failed", summary["partial_mode"])

    def test_verify_resume_does_not_trust_only_failed_partial_receipt(self) -> None:
        config_path, metadata_path, command_log = self.write_resume_verify_fixture(
            count=3
        )
        receipt_dir = self.repo_root / "only-failed-then-resume-receipts"

        first = self.run_resume_verify_fixture(
            config_path,
            metadata_path,
            command_log,
            receipt_dir,
            fail_labels="cmd-02",
        )
        self.assertEqual(7, first.returncode)
        partial = self.run_resume_verify_fixture(
            config_path, metadata_path, command_log, receipt_dir, "--only-failed"
        )
        self.assertEqual(0, partial.returncode, partial.stderr)
        resume = self.run_resume_verify_fixture(
            config_path, metadata_path, command_log, receipt_dir, "--resume"
        )
        self.assertEqual(2, resume.returncode)
        self.assertIn("coverage=full", resume.stderr)
        self.assertEqual(
            ["cmd-01", "cmd-02", "cmd-03", "cmd-02"],
            command_log.read_text().splitlines(),
        )
        run_entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual(
            ["skipped", "executed", "skipped"],
            [entry["coverage"] for entry in run_entries],
        )
        self.assertEqual(
            ["only-failed"] * 3, [entry["partial_mode"] for entry in run_entries]
        )
        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertEqual("partial", summary["coverage"])

    def test_verify_resume_does_not_trust_old_receipts_without_resume_ids(self) -> None:
        config_path, metadata_path, command_log = self.write_resume_verify_fixture(
            count=2
        )
        receipt_dir = self.repo_root / "old-receipt-reject-receipts"
        receipt_dir.mkdir()
        (receipt_dir / "last-run.jsonl").write_text(
            json.dumps({"index": 1, "argv": ["old"], "status": 0})
            + "\n"
            + json.dumps({"index": 2, "argv": ["old"], "status": 0})
            + "\n"
        )

        process = self.run_resume_verify_fixture(
            config_path, metadata_path, command_log, receipt_dir, "--resume"
        )
        self.assertEqual(2, process.returncode)
        self.assertIn("last-run-summary.json", process.stderr)
        self.assertFalse(command_log.exists())

    def test_verify_resume_rejects_in_progress_summary(self) -> None:
        config_path, metadata_path, command_log = self.write_resume_verify_fixture(
            count=2
        )
        receipt_dir = self.repo_root / "in-progress-receipts"

        first = self.run_resume_verify_fixture(
            config_path, metadata_path, command_log, receipt_dir
        )
        self.assertEqual(0, first.returncode, first.stderr)
        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        summary["coverage"] = "in_progress"
        (receipt_dir / "last-run-summary.json").write_text(
            json.dumps(summary, sort_keys=True) + "\n"
        )

        second = self.run_resume_verify_fixture(
            config_path, metadata_path, command_log, receipt_dir, "--resume"
        )
        self.assertEqual(2, second.returncode)
        self.assertIn("coverage=full", second.stderr)
        self.assertEqual(["cmd-01", "cmd-02"], command_log.read_text().splitlines())

    def test_verify_resume_matches_command_key_not_command_id_only(self) -> None:
        config_path, metadata_path, command_log = self.write_resume_verify_fixture(
            count=2
        )
        receipt_dir = self.repo_root / "command-key-receipts"

        first = self.run_resume_verify_fixture(
            config_path, metadata_path, command_log, receipt_dir
        )
        self.assertEqual(0, first.returncode, first.stderr)
        prior_entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        misleading_entry = dict(prior_entries[1])
        misleading_entry["command_id"] = prior_entries[0]["command_id"]
        (receipt_dir / "last-run.jsonl").write_text(
            json.dumps(misleading_entry, sort_keys=True) + "\n"
        )

        second = self.run_resume_verify_fixture(
            config_path, metadata_path, command_log, receipt_dir, "--resume"
        )
        self.assertEqual(0, second.returncode, second.stderr)
        self.assertEqual(
            ["cmd-01", "cmd-02", "cmd-01"], command_log.read_text().splitlines()
        )
        run_entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual(
            ["executed", "skipped"], [entry["coverage"] for entry in run_entries]
        )

    def test_codex_v8_target_config_is_host_only_and_guarded(self) -> None:
        planner = load_planner_module()
        cases = [
            (
                "unsupported target",
                {
                    "argv": ["./scripts/cargo-guard.sh", "cargo", "build"],
                    "codex_v8_target": "musl",
                },
                "codex_v8_target must be 'host'",
            ),
            (
                "unguarded command",
                {
                    "argv": [sys.executable, "fixture.py"],
                    "codex_v8_target": "host",
                },
                "requires a direct guarded Cargo build-like command",
            ),
        ]
        for name, command, expected_error in cases:
            with self.subTest(name=name):
                config = {
                    "schema_version": 1,
                    "defaults": {
                        "standard_mode": "standard",
                        "unknown_rust_path_policy": "disabled",
                        "workspace_features_policy": "deny-routine-all-features",
                    },
                    "commands": {"fixture": command},
                }
                with self.assertRaises(planner.PlannerError) as context:
                    planner.validate_config(config, [])
                self.assertIn(expected_error, str(context.exception))

    def test_codex_v8_runtime_env_uses_host_artifacts_and_workflow_cache(
        self,
    ) -> None:
        planner = load_planner_module()
        command = planner.CommandEntry(
            argv=("./scripts/cargo-guard.sh", "cargo", "build"),
            reason="fixture",
            codex_v8_target="host",
        )
        resolved_env = {
            "RUSTY_V8_ARCHIVE": "/cache/archive.gz",
            "RUSTY_V8_SRC_BINDING_PATH": "/cache/binding.rs",
        }
        with (
            mock.patch.object(
                planner, "rustc_host_target", return_value="x86_64-unknown-linux-gnu"
            ),
            mock.patch.object(
                planner,
                "resolve_codex_v8_cargo_env",
                return_value=resolved_env,
            ) as resolver,
            mock.patch.object(planner.Path, "home", return_value=Path("/home/test")),
        ):
            actual_env, cleared_env = planner.resolve_codex_v8_command_env(command)

        self.assertEqual(resolved_env, actual_env)
        self.assertEqual(planner.CODEX_V8_INHERITED_ENV_KEYS, cleared_env)
        resolver.assert_called_once_with(
            planner.TARGET_SPECS["x86_64-unknown-linux-gnu"],
            environ={},
            cache_root=Path("/home/test/.cache/codex/cargo-validation/rusty-v8"),
        )

    def test_verify_applies_and_records_resolved_codex_v8_env(self) -> None:
        planner = load_planner_module()
        config_path, metadata_path, command_log = self.write_direct_guard_fixture()
        config_path.write_text(
            config_path.read_text().replace(
                'profile = "check"\n',
                'profile = "check"\ncodex_v8_target = "host"\n',
            )
        )
        receipt_dir = self.repo_root / "v8-env-receipts"
        config = planner.load_config(config_path)
        packages = planner.load_metadata(self.repo_root, metadata_path)
        plan = planner.build_plan(
            action="verify",
            stage="validation",
            mode="quick",
            files=["fixture.txt"],
            explicit_surfaces=[],
            repo_root=self.repo_root,
            config=config,
            packages=packages,
            receipt_dir=receipt_dir,
            telemetry_level="off",
        )
        v8_log = self.repo_root / "v8-env-log.txt"
        resolved_env = {
            "RUSTY_V8_ARCHIVE": "/cache/canonical-archive.gz",
            "RUSTY_V8_SRC_BINDING_PATH": "/cache/canonical-binding.rs",
        }
        with (
            mock.patch.object(
                planner,
                "resolve_codex_v8_command_env",
                return_value=(resolved_env, planner.CODEX_V8_INHERITED_ENV_KEYS),
            ),
            mock.patch.dict(
                os.environ,
                {
                    "CARGO_VALIDATE_TEST_LOG": str(command_log),
                    "CARGO_VALIDATE_V8_TEST_LOG": str(v8_log),
                    "RUSTY_V8_ARCHIVE": "/cache/inherited-archive.gz",
                    "RUSTY_V8_MIRROR": "https://invalid.example",
                    "RUSTY_V8_SRC_BINDING_PATH": "/cache/inherited-binding.rs",
                    "V8_FROM_SOURCE": "1",
                },
            ),
        ):
            status = planner.verify_plan(plan, self.repo_root, keep_going=False)

        self.assertEqual(0, status)
        self.assertEqual(
            "/cache/canonical-archive.gz|/cache/canonical-binding.rs||\n",
            v8_log.read_text(),
        )
        run_entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual(1, len(run_entries))
        self.assertEqual("host", run_entries[0]["codex_v8_target"])
        self.assertEqual(resolved_env, run_entries[0]["resolved_env"])
        self.assertEqual(
            list(planner.CODEX_V8_INHERITED_ENV_KEYS), run_entries[0]["cleared_env"]
        )
        self.assertNotIn("runtime_env_error", run_entries[0])

    def test_verify_records_codex_v8_runtime_env_failure_without_running_command(
        self,
    ) -> None:
        planner = load_planner_module()
        config_path, metadata_path, command_log = self.write_direct_guard_fixture()
        config_path.write_text(
            config_path.read_text().replace(
                'profile = "check"\n',
                'profile = "check"\ncodex_v8_target = "host"\n',
            )
        )
        receipt_dir = self.repo_root / "v8-env-failure-receipts"
        config = planner.load_config(config_path)
        packages = planner.load_metadata(self.repo_root, metadata_path)
        plan = planner.build_plan(
            action="verify",
            stage="validation",
            mode="quick",
            files=["fixture.txt"],
            explicit_surfaces=[],
            repo_root=self.repo_root,
            config=config,
            packages=packages,
            receipt_dir=receipt_dir,
            telemetry_level="off",
        )
        error = "failed to prepare checksum-verified V8 artifacts"
        with mock.patch.object(
            planner,
            "resolve_codex_v8_command_env",
            side_effect=planner.PlannerError(error),
        ):
            status = planner.verify_plan(plan, self.repo_root, keep_going=False)

        self.assertEqual(2, status)
        self.assertFalse(command_log.exists())
        run_entries = [
            json.loads(line)
            for line in (receipt_dir / "last-run.jsonl").read_text().splitlines()
        ]
        self.assertEqual(1, len(run_entries))
        self.assertEqual(
            {
                "coverage": "setup_failed",
                "coverage_source": "runtime-env-setup",
                "runtime_env_error": error,
                "status": 2,
            },
            {
                key: run_entries[0][key]
                for key in (
                    "coverage",
                    "coverage_source",
                    "runtime_env_error",
                    "status",
                )
            },
        )
        summary = json.loads((receipt_dir / "last-run-summary.json").read_text())
        self.assertEqual(
            [
                {
                    "index": 1,
                    "argv": list(plan.commands[0].argv),
                    "error": error,
                }
            ],
            summary["runtime_env_failures"],
        )

    def test_verify_command_env_overrides_inherited_env(self) -> None:
        command_log = self.repo_root / "env-command-log.txt"
        stub_path = self.repo_root / "env_stub.py"
        stub_path.write_text(
            "import os\n"
            "from pathlib import Path\n"
            'Path(os.environ["CARGO_VALIDATE_TEST_LOG"]).write_text(\n'
            '    os.environ.get("CARGO_GUARD_RESOURCE_PROFILE", "") + "|"\n'
            '    + os.environ.get("CARGO_GUARD_EXPECTED_GROWTH_GIB", "") + "|"\n'
            '    + os.environ.get("CARGO_GUARD_MONITOR", "") + "\\n"\n'
            ")\n"
        )
        config_path = self.repo_root / "env-config.toml"
        config_path.write_text(
            textwrap.dedent(f"""
            schema_version = 1

            [defaults]
            standard_mode = "standard"
            unknown_rust_path_policy = "package-plus-cli-strict"
            workspace_features_policy = "deny-routine-all-features"

            [receipts]
            dir = "receipts"

            [resource_profiles.check]
            reserve_free_pct = 15
            reserve_free_gib = 12
            abort_free_pct = 6
            abort_free_gib = 6
            monitor = false

            [commands.env-check]
            argv = ["{sys.executable}", "{stub_path}"]
            profile = "check"

            [[path_rules]]
            patterns = ["fixture.txt"]
            commands = ["env-check"]
        """).strip()
            + "\n"
        )
        metadata_path = self.repo_root / "empty-metadata.json"
        metadata_path.write_text(json.dumps({"packages": []}))
        (self.repo_root / "fixture.txt").write_text("fixture\n")
        env = os.environ.copy()
        env["CARGO_VALIDATE_TEST_LOG"] = str(command_log)
        env["CARGO_GUARD_RESOURCE_PROFILE"] = "inherited"
        env["CARGO_GUARD_EXPECTED_GROWTH_GIB"] = "999"
        env["CARGO_GUARD_MONITOR"] = "1"
        process = self.run_planner(
            "verify",
            "--file",
            "fixture.txt",
            "--mode",
            "standard",
            "--repo-root",
            str(self.repo_root),
            "--metadata-json",
            str(metadata_path),
            "--config",
            str(config_path),
            "--receipt-dir",
            str(self.repo_root / "env-receipts"),
            check=False,
            env=env,
        )
        self.assertEqual(0, process.returncode)
        self.assertEqual("check||0\n", command_log.read_text())


if __name__ == "__main__":
    unittest.main()
