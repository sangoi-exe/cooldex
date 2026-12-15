#!/usr/bin/env python3
"""Exercise local packaging without consulting deployed tools or packages."""

import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from codex_package import cli, local, targets, version


HEAD = "9" * 40


def executable(path: Path) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"\x7fELF\x02\x01\x01" + bytes(9) + b"\x03\0>\0" + path.name.encode())
    path.chmod(0o755)
    return path


@unittest.skipUnless(sys.platform == "linux", "Linux package selectors")
class LocalPackageTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        home = Path(temp.name)
        self.repo = home / "repo"
        self.packages = home / ".codex/packages"
        self.report = home / "stage.json"
        self.source = self.packages / "local-cdx"
        self.managed = self.packages / "app-server-daemon/local-cdx"
        self.other = self.packages / "local-codex"
        for lane, command in (("cdx", home / ".local/bin/cdx"), ("codex", home / ".cargo/bin/codex")):
            command.parent.mkdir(parents=True)
            command.symlink_to(self.packages / f"local-{lane}/current/bin/codex")
            for parent in (self.packages, self.packages / "app-server-daemon"):
                root = parent / f"local-{lane}"
                executable(root / "releases/old/bin/codex")
                (root / "current").symlink_to("releases/old")
                (root / "install.lock").touch()
                (root / "selection-history").write_text("old")
        vendor = self.repo / "codex-rs/ext/computer-use/vendor/openai"
        relative = "sky/0.6.2/bin/linux/sky_linux_x64"
        self.sky = executable(vendor / relative)
        (vendor / "PROVENANCE.json").write_text(json.dumps({
            "source_package": {"sky_version": "0.6.2"},
            "artifacts": [{
                "relative_path": relative,
                "bytes": self.sky.stat().st_size,
                "sha256": hashlib.sha256(self.sky.read_bytes()).hexdigest(),
            }],
        }))
        (self.repo / "codex-rs/Cargo.toml").write_text('[workspace.package]\nversion = "1.2.3"\n')
        self.enterContext(patch.dict(os.environ, HOME=str(home), CODEX_HOME=str(home / ".codex")))
        self.enterContext(patch.object(targets, "REPO_ROOT", self.repo))
        self.enterContext(patch.object(targets, "repo_root_from_script", return_value=self.repo))
        self.enterContext(patch.object(version, "REPO_ROOT", self.repo))
        self.enterContext(patch.object(local.platform, "machine", return_value="x86_64"))
        self.enterContext(patch.object(shutil, "which", side_effect=lambda name: str(home / "fake" / name)))
        self.rg = executable(home / "dist/rg")
        self.enterContext(patch.object(local.ripgrep, "fetch_rg", return_value=self.rg))
        self.enterContext(patch.object(subprocess, "check_output", side_effect=self.git))
        self.enterContext(patch.object(subprocess, "run", side_effect=self.run_child))
        self.dirty = ""
        self.builds = 0
        self.smokes = []
        self.banner = "codex-cli 1.2.3"
        self.resume_help = "Resume a previous session\n\nUsage: codex resume [OPTIONS] [SESSION_ID] [PROMPT]"

    def git(self, argv, **kwargs):
        self.assertEqual(kwargs["cwd"], self.repo)
        return {
            ("git", "rev-parse", "--show-toplevel"): str(self.repo),
            ("git", "branch", "--show-current"): "dev",
            ("git", "rev-parse", "HEAD"): HEAD,
            ("git", "status", "--porcelain", "--untracked-files=all"): self.dirty,
        }[tuple(argv)]

    def run_child(self, argv, *, env, **kwargs):
        if argv == ["just", "build-local-codex-package-inputs"]:
            self.builds += 1
            self.assertEqual(kwargs["cwd"], self.repo)
            self.assertNotIn(str(self.packages), env["PATH"])
            self.assertNotIn(str(Path.home() / ".cargo/bin"), env["PATH"])
            self.assertTrue(Path(env["TMPDIR"]).is_dir())
            output = Path(env["CARGO_TARGET_DIR"]) / "x86_64-unknown-linux-gnu/debug"
            self.assertFalse(output.exists())
            for name in ("codex", "codex-code-mode-host", "codex-exec-server", "codex-computer-use-mcp", "bwrap"):
                executable(output / name)
            return subprocess.CompletedProcess(argv, 0)
        self.assertEqual(argv[0].parents[2], self.source / "releases")
        smoke_home = Path(env["HOME"])
        smoke_codex_home = Path(env["CODEX_HOME"])
        self.assertTrue(smoke_home.is_dir() and smoke_codex_home.is_dir())
        self.assertNotEqual(smoke_home, Path.home())
        self.assertNotEqual(smoke_codex_home, self.packages.parent)
        self.assertTrue(smoke_codex_home.is_relative_to(smoke_home))
        self.assertFalse(smoke_codex_home.is_relative_to(Path(env["TMPDIR"])))
        self.assertGreater(kwargs["timeout"], 0)
        self.smokes.append(argv[1:])
        stdout = {
            ("--version",): self.banner,
            ("--help",): "Usage: codex [OPTIONS] [PROMPT]",
            ("resume", "--help"): self.resume_help,
            ("app-server", "--help"): "Usage: codex app-server [OPTIONS]",
        }[tuple(argv[1:])]
        return subprocess.CompletedProcess(argv, 0, stdout=stdout)

    def invoke(self, action, *, lane="cdx", commit=HEAD, success=True):
        argv = ["builder", "local", action, "--lane", lane, "--branch", "dev", "--commit", commit]
        if action == "verify":
            argv.extend(["--report", str(self.report)])
        stdout, stderr = io.StringIO(), io.StringIO()
        with patch.object(sys, "argv", argv), contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            code = cli.main()
        self.assertEqual(code, 0 if success else 1, stderr.getvalue())
        if not success:
            self.assertEqual(stdout.getvalue(), "")
            return stderr.getvalue()
        if action == "stage":
            self.report.write_text(stdout.getvalue())
        return json.loads(stdout.getvalue())

    def select(self, *, managed=True):
        stage = Path(self.invoke("stage")["stage"])
        self.assertEqual((self.source / "current").readlink(), Path("releases/old"))
        (self.source / "current").unlink()
        (self.source / "current").symlink_to(stage)
        if managed:
            installed = self.managed / "releases/native"
            shutil.copytree(stage, installed)
            (installed / "codex").symlink_to("bin/codex")
            (self.managed / "current").unlink()
            (self.managed / "current").symlink_to(installed)
        return stage

    def test_stage_to_native_readback(self):
        stage = self.select()
        self.assertEqual(self.builds, 1)
        self.assertEqual(self.smokes, [["--version"], ["--help"], ["resume", "--help"], ["app-server", "--help"]])
        self.assertEqual(len(json.loads(self.report.read_text())["files"]), 8)
        (self.managed / "selection-history").write_text("native")
        result = self.invoke("verify")
        self.assertEqual(result["installed"]["principal"], str(stage))
        self.assertTrue(result["pinned"])
        self.assertTrue(result["excluded_unchanged"])
        self.assertEqual(self.builds, 1)

    def test_stage_rejects_root_help_for_resume(self):
        self.resume_help = "Usage: codex [OPTIONS] [PROMPT]\n       codex [OPTIONS] <COMMAND> [ARGS]"
        self.assertIn("Missing interactive resume usage", self.invoke("stage", success=False))

    def test_partial_selection_reports_both_actual_targets(self):
        stage = self.select(managed=False)
        error = self.invoke("verify", success=False)
        self.assertIn(str(stage), error)
        self.assertIn("releases/old", error)
        self.assertIn("failed", error)

    def test_identity_and_lane_are_required_before_build(self):
        with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
            local.main(["stage", "--branch", "dev", "--commit", HEAD])
        for flag, value in (("--lane", "codex"), ("--branch", "other"), ("--commit", "a" * 40)):
            with self.subTest(flag=flag), contextlib.redirect_stderr(io.StringIO()) as error:
                with self.assertRaises(SystemExit):
                    local.main(["stage", flag, value, "--lane", "cdx", "--branch", "dev", "--commit", HEAD])
                self.assertIn(f"{flag} only once", error.getvalue())
        self.assertIn("Expected clean", self.invoke("stage", commit=HEAD[:10], success=False))
        self.dirty = " M justfile"
        self.assertIn("Expected clean", self.invoke("stage", success=False))
        self.assertEqual(self.builds, 0)

    def test_bwrap_overrides_stop_before_build(self):
        for name in ("CODEX_SKIP_BWRAP_BUILD", "CODEX_BWRAP_SOURCE_DIR", "CODEX_BWRAP_SHA256"):
            with self.subTest(name=name), patch.dict(os.environ, {name: ""}):
                self.assertIn(name, self.invoke("stage", success=False))
        self.assertEqual(self.builds, 0)

    def test_verify_refuses_other_lane_and_foreign_managed_release(self):
        self.select()
        self.assertIn("source and lane", self.invoke("verify", lane="codex", success=False))
        (self.managed / "current").unlink()
        (self.managed / "current").symlink_to(self.other / "releases/old")
        self.assertIn("direct release", self.invoke("verify", success=False))

    def test_readback_refuses_changed_mode_bytes_pin_and_excluded_inventory(self):
        previous_mask = os.umask(0o077)
        self.addCleanup(os.umask, previous_mask)
        self.select()
        self.invoke("verify")
        binary = self.managed / "current/bin/codex"
        original_mode = stat.S_IMODE(binary.stat().st_mode)
        binary.chmod(0o700)
        self.assertIn("mode differ", self.invoke("verify", success=False))
        binary.chmod(original_mode)
        original = binary.read_bytes()
        binary.write_bytes(original + b"other")
        self.assertIn("bytes or mode", self.invoke("verify", success=False))
        binary.write_bytes(original)
        marker = self.managed / "auto-update-version"
        marker.touch()
        self.assertIn("not pinned", self.invoke("verify", success=False))
        marker.unlink()
        (self.other / "current/bin/codex").write_bytes(b"changed")
        self.assertIn("Excluded lane changed", self.invoke("verify", success=False))

    def test_bad_sky_or_wrong_cli_banner_never_emits_stage_report(self):
        original = self.sky.read_bytes()
        self.sky.write_bytes(original[:-1] + b"\0")
        self.assertIn("provenance", self.invoke("stage", success=False))
        self.assertEqual(self.builds, 0)
        self.sky.write_bytes(original)
        self.banner = "codex-cli 1.2.4"
        self.assertIn("did not report", self.invoke("stage", success=False))
        self.assertFalse(self.report.exists())

    def test_redirected_stage_root_stops_before_build(self):
        root = self.source / "releases"
        root.rename(self.source / "old-releases")
        root.symlink_to(self.other / "releases")
        self.assertIn("redirected", self.invoke("stage", success=False))
        self.assertEqual(self.builds, 0)

    def test_rejects_foreign_architecture_and_substituted_payload_before_smoke(self):
        original = self.rg.read_bytes()
        self.rg.write_bytes(original[:18] + b"\xb7\0" + original[20:])
        self.assertIn("x86-64 Linux ELF", self.invoke("stage", success=False))
        self.rg.write_bytes(original)
        assemble = cli.assemble_package

        def substitute(args):
            root = assemble(args)
            shutil.copyfile(self.sky, root / "codex-path/rg")
            return root

        with patch.object(cli, "assemble_package", side_effect=substitute):
            self.assertIn("differ from stage: codex-path/rg", self.invoke("stage", success=False))
        self.assertEqual(self.smokes, [])


if __name__ == "__main__":
    unittest.main()
