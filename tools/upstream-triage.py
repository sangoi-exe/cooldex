"""Inventory upstream endpoint changes against the fork, using local Git objects."""

import argparse
import os
import subprocess
import sys
from collections import Counter
from functools import cache


GIT_ENV = {**os.environ, "GIT_NO_LAZY_FETCH": "1", "GIT_OPTIONAL_LOCKS": "0"}


def git(*args):
    return subprocess.check_output(["git", "--no-pager", *args], env=GIT_ENV)


def resolve(ref):
    return (
        git("rev-parse", "--verify", "--end-of-options", f"{ref}^{{commit}}")
        .decode()
        .strip()
    )


def require_ancestor(start, end):
    try:
        git("merge-base", "--is-ancestor", start, end)
    except subprocess.CalledProcessError as error:
        if error.returncode == 1:
            sys.exit(f"{start} is not an ancestor of {end}.")
        raise


@cache
def tree(oid):
    entries = {}
    for record in git("ls-tree", "-rz", "--full-tree", oid).split(b"\0"):
        if record:
            identity, path = record.split(b"\t", 1)
            entries[os.fsdecode(path)] = identity  # mode, type and object ID
    return entries


def delta(left, right):
    return {p for p in left.keys() | right.keys() if left.get(p) != right.get(p)}


EXCLUDED = set(
    "tests test fixtures examples snapshots generated benches test_support test_utils voice-host".split()
)
TEST_NAMES = ("test.rs", "tests.rs", "test_support.rs", "test_utils.rs")
TEST_SUFFIXES = tuple("_" + name for name in TEST_NAMES)


def classify(path, tip, fork, crates):
    directory, _, name = path.rpartition("/")
    crate = directory
    while crate and crate not in crates:
        crate = crate.rpartition("/")[0]
    area = crate or directory or "."
    if fork.get(path) == tip.get(path):
        return "equal", area
    if path not in tip:
        return "removed", area
    folders = directory.split("/")
    if (
        crate
        and f"{crate}/Cargo.toml" in fork
        and path.startswith(f"{crate}/src/")
        and name.endswith(".rs")
        and EXCLUDED.isdisjoint(folders)
        and not any(folder.endswith("_tests") for folder in folders)
        and name not in TEST_NAMES
        and not name.endswith(TEST_SUFFIXES)
    ):
        return "source", area
    return "related", area


def inventory(commits):
    trees = [tree(oid) for oid in commits]
    base, tip, fork = trees[:3]
    previous, old_fork = trees[3:] or (base, fork)
    crates = {
        path.removesuffix("/Cargo.toml")
        for entries in trees
        for path in entries
        if path.startswith("codex-rs/")
        and path.endswith("/Cargo.toml")
        and path != "codex-rs/Cargo.toml"
    }
    net = delta(base, tip)
    fresh = net if previous is base else delta(previous, tip)
    rows = []
    # A recent reversal can disappear from the net upstream diff.
    for path in sorted(net | fresh):
        if path in fresh:
            reason = "upstream"
        elif old_fork.get(path) != fork.get(path):
            reason = "recheck"
        else:
            reason = "carry"
        lane, area = classify(path, tip, fork, crates)
        rows.append((reason, lane, area, path))
    return rows, len(net)


def summary(rows, net_count, incremental):
    print(f"{net_count} net upstream paths; {len(rows)} inventory paths.")
    if incremental:
        print(
            "The upstream row counts recent changes since previous_upstream, including reversals."
        )
    counts = Counter((reason, lane) for reason, lane, _, _ in rows)
    lanes = ("equal", "removed", "source", "related")
    print("reason", *lanes, "total", sep="\t")
    for reason in ("upstream", "recheck", "carry"):
        values = [counts[reason, lane] for lane in lanes]
        print(reason, *values, sum(values), sep="\t")
    print("First look by source count (upstream + recheck):")
    areas = Counter(
        area for reason, lane, area, _ in rows if lane == "source" and reason != "carry"
    )
    for area, count in areas.most_common(12):
        print(f"{count:5}  {area}")
    print(
        "Areas are navigation hints, not owners. Equal means identical entries or both absent, not behavioral equivalence."
    )
    print(
        "Carry is not closed. Consult older pending work separately. Use --paths for all lanes or --since OLD_UPSTREAM OLD_FORK to compare."
    )
    print(
        "View source changes: --patch upstream [--area EXACT_AREA] or --patch recheck with --since."
    )


def patch(rows, reason, area, start, end):
    paths = {
        p
        for r, lane, group, p in rows
        if r == reason and lane == "source" and (area is None or group == area)
    }
    if not paths:
        sys.exit(f"No {reason} source paths in the requested scope.")
    print(
        f"{reason}: {len(paths)} source paths only, plus paired rename endpoints. See --paths for all lanes.",
        file=sys.stderr,
    )
    diff = ["diff", "--no-ext-diff", "--no-textconv", "-M"]
    # Limiting Git to one endpoint can turn a move into an addition or deletion.
    records = git(
        *diff, "--name-status", "-z", "--diff-filter=R", start, end, "--"
    ).split(b"\0")
    for old, new in zip(records[1::3], records[2::3]):
        origin, destination = os.fsdecode(old), os.fsdecode(new)
        if origin in paths or destination in paths:
            paths.update((origin, destination))
    specs = [f":(top,literal){p}" for p in sorted(paths)]
    subprocess.run(
        ["git", "--no-pager", *diff, "--no-color", "-U3", start, end, "--", *specs],
        env=GIT_ENV,
        check=True,
    )


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        epilog="Uses local refs; they may be stale. Rename endpoints count separately.",
    )
    parser.add_argument(
        "--base", default="refs/heads/main", help="examined cursor (main)"
    )
    parser.add_argument(
        "--upstream",
        default="refs/remotes/upstream/main",
        help="observed tip (upstream/main)",
    )
    parser.add_argument("--fork", default="refs/heads/dev", help="fork candidate (dev)")
    parser.add_argument(
        "--since",
        nargs=2,
        metavar=("PREVIOUS_UPSTREAM", "PREVIOUS_FORK"),
        help="include reversals and separate fork rechecks from carry",
    )
    output = parser.add_mutually_exclusive_group()
    output.add_argument(
        "--paths", action="store_true", help="all paths as TSV; metadata on stderr"
    )
    output.add_argument(
        "--patch",
        choices=("upstream", "recheck"),
        help="source-only diff for the selected interval",
    )
    parser.add_argument("--area", help="limit --patch to an exact area from --paths")
    args = parser.parse_args()
    if args.area is not None and not args.patch:
        parser.error("--area requires --patch")
    if args.patch == "recheck" and not args.since:
        parser.error("--patch recheck requires --since")
    refs = [args.base, args.upstream, args.fork, *(args.since or [])]
    commits = [resolve(ref) for ref in refs]
    stream = sys.stderr if args.paths or args.patch else sys.stdout
    print("Local refs may be stale; no fetch requested.", file=stream)
    for label, oid in zip(
        ("base", "upstream", "fork", "previous_upstream", "previous_fork"), commits
    ):
        print(label, oid, file=stream)
    base, tip, fork = commits[:3]
    previous, old_fork = commits[3:] or (base, fork)
    if args.since:
        require_ancestor(base, previous)
        require_ancestor(old_fork, fork)
    require_ancestor(previous, tip)
    rows, net_count = inventory(commits)
    if args.patch:
        start, end = (previous, tip) if args.patch == "upstream" else (old_fork, fork)
        patch(rows, args.patch, args.area, start, end)
    elif args.paths:
        print("reason\tlane\tarea\tpath")
        for row in rows:
            print(
                *(
                    s.replace("\\", "\\\\")
                    .replace("\t", "\\t")
                    .replace("\r", "\\r")
                    .replace("\n", "\\n")
                    for s in row
                ),
                sep="\t",
            )
    else:
        summary(rows, net_count, args.since)


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        sys.exit(str(error))
