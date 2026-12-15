"""Stage one local GNU package or read back an operator-selected pair."""

import argparse
import hashlib
import json
import os
import platform
import shutil
import stat
import subprocess
import sys
import tempfile
from pathlib import Path

from . import cli, ripgrep, targets
from .layout import validate_package_dir
from .version import read_workspace_version


SPEC = targets.TARGET_SPECS[targets.COMPUTER_USE_INPUT_TARGET]
VARIANT = targets.PACKAGE_VARIANTS["codex"]
COMMANDS = {"codex": ".cargo/bin/codex", "cdx": ".local/bin/cdx"}
BUILT = {
    "bin/codex": "entrypoint_bin",
    "bin/codex-code-mode-host": "code_mode_host_bin",
    "bin/codex-exec-server": "exec_server_bin",
    "codex-resources/bwrap": "bwrap_bin",
    f"codex-resources/{targets.COMPUTER_USE_MCP_RESOURCE_PATH}": "computer_use_mcp_bin",
}
SKY = f"codex-resources/{targets.SKY_RESOURCE_PATH}"
RG = "codex-path/rg"
MANIFEST = "codex-package.json"


class UniqueIdentity(argparse.Action):
    def __call__(self, parser, namespace, values, option_string=None):
        if getattr(namespace, self.dest) is not None:
            parser.error(f"specify {option_string} only once")
        setattr(namespace, self.dest, values)


def check_source(branch: str, commit: str) -> None:
    def git(*args: str) -> str:
        return subprocess.check_output(
            ["git", *args], cwd=targets.REPO_ROOT, text=True
        ).strip()

    if targets.REPO_ROOT != targets.repo_root_from_script() or git("rev-parse", "--show-toplevel") != str(targets.REPO_ROOT):
        raise RuntimeError("Local staging requires the builder's own repository")
    actual = git("branch", "--show-current"), git("rev-parse", "HEAD")
    if not branch or actual != (branch, commit):
        raise RuntimeError(f"Expected clean {branch}@{commit}; checkout is {actual[0]}@{actual[1]}")
    if git("status", "--porcelain", "--untracked-files=all"):
        raise RuntimeError(f"Expected clean {branch}@{commit}; checkout is dirty")


def fingerprint(path: Path, *, executable: bool = False) -> dict:
    mode = path.lstat().st_mode
    if not stat.S_ISREG(mode) or path.resolve() != path:
        raise RuntimeError(f"Expected a direct regular file: {path}")
    with path.open("rb") as stream:
        if executable:
            header = stream.read(20)
            # ELF64, little endian, executable or PIE, EM_X86_64.
            if header[:7] != b"\x7fELF\x02\x01\x01" or header[16:20] not in (b"\x02\0\x3e\0", b"\x03\0\x3e\0"):
                raise RuntimeError(f"Expected an x86-64 Linux ELF executable: {path}")
            stream.seek(0)
        return {"mode": oct(stat.S_IMODE(mode)), "sha256": hashlib.file_digest(stream, "sha256").hexdigest()}


def package_files(root: Path, version: str, *, managed: bool = False) -> dict:
    expected = {*BUILT, SKY, RG, MANIFEST, "bin", "codex-resources", "codex-path"}
    if managed:
        expected.add("codex")
        if (root / "codex").readlink() != Path("bin/codex"):
            raise RuntimeError(f"Invalid native managed alias in {root}")
    if {str(path.relative_to(root)) for path in root.rglob("*")} != expected:
        raise RuntimeError(f"Unexpected or incomplete package inventory: {root}")
    files = {name: fingerprint(root / name, executable=name != MANIFEST) for name in (*BUILT, SKY, RG, MANIFEST)}
    validate_package_dir(root, VARIANT, SPEC, include_computer_use=True)
    if json.loads((root / MANIFEST).read_text())["version"] != version:
        raise RuntimeError(f"Unexpected package version in {root}")
    return files


def lane_paths(packages: Path, lane: str) -> tuple[Path, Path, Path]:
    return (
        Path.home() / COMMANDS[lane],
        packages / f"local-{lane}",
        packages / "app-server-daemon" / f"local-{lane}",
    )


def selections(command: Path, principal: Path, managed: Path) -> dict:
    return {
        name: os.readlink(link) if link.is_symlink() else None
        for name, link in (("command", command), ("principal", principal / "current"), ("managed", managed / "current"))
    }


def selected_release(root: Path) -> Path:
    current = root / "current"
    release = current.resolve(strict=True)
    if not current.is_symlink() or release.parent != root / "releases" or not release.is_dir():
        raise RuntimeError(f"Expected {current} to select a direct release, got {release}")
    return release


def selected_principal(command: Path, principal: Path) -> Path:
    target = Path(os.path.abspath(command.parent / command.readlink()))
    if target != principal / "current/bin/codex":
        raise RuntimeError(f"Expected {command} to select {principal}/current/bin/codex")
    release = selected_release(principal)
    if command.resolve(strict=True) != release / "bin/codex":
        raise RuntimeError(f"Unexpected command resolution: {command}")
    return release


def inventory(root: Path) -> dict:
    entries = {}
    for path in sorted(root.iterdir()):
        if path.is_symlink():
            entries[path.name] = {"link": os.readlink(path)}
        elif path.is_dir():
            entries[path.name] = {"mode": oct(stat.S_IMODE(path.stat().st_mode)), "children": inventory(path)}
        else:
            entries[path.name] = fingerprint(path)
    return entries


def excluded_snapshot(command: Path, principal: Path, managed: Path) -> dict:
    selected_principal(command, principal)
    selected_release(managed)
    releases = [inventory(root / "releases") for root in (principal, managed)]
    return {
        **selections(command, principal, managed),
        "releases_sha256": hashlib.sha256(json.dumps(releases).encode()).hexdigest(),
        "auto_update": os.path.lexists(managed / "auto-update-version"),
    }


def build_environment(work: Path, packages: Path) -> dict:
    # Skipping the vendored build still produces an ELF stub that passes the package layout checks.
    for name in ("CODEX_SKIP_BWRAP_BUILD", "CODEX_BWRAP_SOURCE_DIR", "CODEX_BWRAP_SHA256"):
        if name in os.environ:
            raise RuntimeError(f"Unset {name} before staging a local package")

    # Cargo and just can share a directory with a live command selector. Expose
    # only the toolchain, not that directory or an inherited package-local PATH.
    tools = work / "tools"
    tools.mkdir()
    for name in ("just", "cargo", "rustc", "rustup", "rustdoc", "python3"):
        source = shutil.which(name)
        if source is None or Path(source).resolve().is_relative_to(packages):
            raise RuntimeError(f"Missing independent build tool: {name}")
        (tools / name).symlink_to(Path(source).absolute())
    target = work / "target"
    tmp = work / "tmp"
    tmp.mkdir()
    return {
        **os.environ,
        "PATH": f"{tools}:/usr/local/bin:/usr/bin:/bin",
        "CARGO_TARGET_DIR": str(target),
        "CARGO_BUILD_BUILD_DIR": str(target),
        "CARGO_NET_OFFLINE": "true",
        "TMPDIR": str(tmp),
    }


def verified_sky() -> tuple[Path, str]:
    vendor = targets.REPO_ROOT / "codex-rs/ext/computer-use/vendor/openai"
    provenance = json.loads((vendor / "PROVENANCE.json").read_text())
    relative = f"sky/{provenance['source_package']['sky_version']}/bin/linux/{targets.SKY_RESOURCE_PATH}"
    artifact, = [item for item in provenance["artifacts"] if item["relative_path"] == relative]
    sky = vendor / relative
    if not targets.is_executable(sky):
        raise RuntimeError(f"Sky is not executable: {sky}")
    if sky.stat().st_size != artifact["bytes"] or fingerprint(sky, executable=True)["sha256"] != artifact["sha256"]:
        raise RuntimeError(f"Sky does not match vendor provenance: {sky}")
    return sky, artifact["sha256"]


def build_inputs(work: Path, env: dict) -> dict:
    with (work / "build.log").open("xb") as log:
        subprocess.run(
            ["just", "build-local-codex-package-inputs"],
            cwd=targets.REPO_ROOT, env=env, check=True, stdout=log, stderr=subprocess.STDOUT,
        )
    output = Path(env["CARGO_TARGET_DIR"]) / SPEC.target / "debug"
    inputs = {name: output / Path(name).name for name in BUILT}
    # DotSlash uses tempfile.gettempdir() for its archive and extracted input.
    previous = tempfile.tempdir
    try:
        tempfile.tempdir = env["TMPDIR"]
        inputs[RG] = ripgrep.fetch_rg(SPEC)
    finally:
        tempfile.tempdir = previous
    return inputs


def smoke(binary: Path, version: str, env: dict, work: Path) -> None:
    # Even --help runs the arg0 janitor before argument parsing.
    home = work / "smoke-home"
    codex_home = home / ".codex"
    codex_home.mkdir(parents=True)
    env = {**env, "HOME": str(home), "CODEX_HOME": str(codex_home)}
    for args in (("--version",), ("--help",), ("resume", "--help"), ("app-server", "--help")):
        result = subprocess.run([binary, *args], env=env, check=True, capture_output=True, timeout=30, text=True)
        if args == ("--version",):
            if result.stdout.strip() != f"codex-cli {version}":
                raise RuntimeError(f"Staged CLI did not report codex-cli {version}")
        elif args == ("resume", "--help"):
            if not any(line.startswith("Usage: codex resume ") for line in result.stdout.splitlines()):
                raise RuntimeError("Missing interactive resume usage for resume --help")
        elif "Usage:" not in result.stdout:
            raise RuntimeError(f"Missing CLI usage for {' '.join(args)}")


def stage(principal: Path, packages: Path, identity: dict, other: tuple[Path, Path, Path]) -> dict:
    releases = principal / "releases"
    if releases.resolve() != releases:
        raise RuntimeError(f"Refusing redirected release root: {releases}")
    if releases.exists() and not releases.is_dir():
        raise RuntimeError(f"Release root is not a directory: {releases}")
    cache = Path.home() / ".cache/codex" / targets.REPO_ROOT.name / "local-package"
    cache.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(dir=cache))
    print(f"Build work and log: {work}", file=sys.stderr)
    env = build_environment(work, packages)
    sky, sky_digest = verified_sky()
    excluded = excluded_snapshot(*other)
    inputs = build_inputs(work, env)
    expected = {name: fingerprint(path, executable=True)["sha256"] for name, path in inputs.items()}
    expected[SKY] = sky_digest
    releases.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix=f"{identity['commit']}-", dir=releases))
    print(f"Unselected stage: {root}", file=sys.stderr)
    args = cli.create_parser().parse_args([])
    args.package_dir = root
    args.target = SPEC.target
    args.rg_bin = inputs[RG]
    args.sky_bin = sky
    for name, option in BUILT.items():
        setattr(args, option, inputs[name])
    cli.assemble_package(args)
    files = package_files(root, identity["version"])
    # Assembly applies the caller's umask, so the reviewed stage defines the modes for readback.
    for name, digest in expected.items():
        if files[name]["sha256"] != digest:
            raise RuntimeError(f"Input bytes differ from stage: {name}")
    smoke(root / "bin/codex", identity["version"], env, work)
    return {"stage": str(root), "files": files, "work": str(work), "excluded": excluded}


def verify(paths: tuple[Path, Path, Path], report: dict) -> None:
    command, principal, managed = paths
    source = selected_principal(command, principal)
    copy = selected_release(managed)
    if str(source) != report["stage"]:
        raise RuntimeError(f"Principal does not select the reviewed stage {report['stage']}")
    if os.path.lexists(managed / "auto-update-version"):
        raise RuntimeError(f"Managed package is not pinned: {managed}")
    for root in (source, copy):
        files = package_files(root, report["version"], managed=root == copy)
        for name, actual in files.items():
            if actual != report["files"][name]:
                raise RuntimeError(f"Installed bytes or mode differ from stage: {root / name}")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="build_codex_package.py local", description=__doc__)
    actions = parser.add_subparsers(required=True, dest="action")
    for action in ("stage", "verify"):
        command = actions.add_parser(action)
        command.add_argument("--lane", action=UniqueIdentity, choices=COMMANDS, required=True)
        command.add_argument("--branch", action=UniqueIdentity, required=True)
        command.add_argument("--commit", action=UniqueIdentity, required=True, help="Full clean HEAD object ID")
        if action == "verify":
            command.add_argument("--report", type=Path, required=True, help="Reviewed stage JSON")
    args = parser.parse_args(argv)
    try:
        if sys.platform != "linux" or platform.machine() != "x86_64":
            raise RuntimeError("Local packages require x86-64 Linux")
        packages = Path(os.environ.get("CODEX_HOME") or Path.home() / ".codex").resolve(strict=True) / "packages"
        paths = lane_paths(packages, args.lane)
        other = lane_paths(packages, "cdx" if args.lane == "codex" else "codex")
        current = selections(*paths)
        if args.action == "verify":
            print(f"Actual selectors: {json.dumps(current)}", file=sys.stderr)
        check_source(args.branch, args.commit)
        identity = {"branch": args.branch, "commit": args.commit, "lane": args.lane, "version": read_workspace_version()}
        if args.action == "stage":
            staged = stage(paths[1], packages, identity, other)
            check_source(args.branch, args.commit)
            if current != selections(*paths) or staged["excluded"] != excluded_snapshot(*other):
                raise RuntimeError("Selections or excluded packages changed during staging")
            result = {**identity, **staged, "before": current}
        else:
            report = json.loads(args.report.read_text())
            if any(report[key] != value for key, value in identity.items()):
                raise RuntimeError("Stage report does not match requested source and lane")
            verify(paths, report)
            if report["excluded"] != excluded_snapshot(*other):
                raise RuntimeError("Excluded lane changed since staging")
            result = {**identity, "installed": current, "pinned": True, "excluded_unchanged": True}
        print(json.dumps(result, indent=2))
        return 0
    except (OSError, RuntimeError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        print(f"Local {args.action} failed: {error}", file=sys.stderr)
        return 1
