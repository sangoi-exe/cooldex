"""Compare local upstream and fork trees; revisit recorded decisions without closing them."""

import argparse
import os
import re
import subprocess
import sys
import tomllib
from collections import Counter, defaultdict
from dataclasses import dataclass
from functools import cache
from pathlib import Path
from typing import NamedTuple


GIT_ENV = {**os.environ, "GIT_NO_LAZY_FETCH": "1", "GIT_OPTIONAL_LOCKS": "0"}
CATALOG = Path(".sangoi/reference/areas/upstream-families.toml")
SUMMARY_LIMIT = 12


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


def change(left, right, path):
    if left.get(path) == right.get(path):
        return "-"
    if path not in left:
        return "A"
    if path not in right:
        return "D"
    return "M"


class Endpoint(NamedTuple):
    path: str
    fork_to_upstream: str
    base_to_upstream: str
    upstream: str
    fork: str
    base_to_fork: str
    previous_gap: str
    lane: str
    area: str

    @property
    def recent(self):
        return self.upstream != "-" or self.fork != "-"


EXCLUDED = set(
    "tests test fixtures examples snapshots generated benches test_support test_utils voice-host".split()
)
TEST_NAMES = ("test.rs", "tests.rs", "test_support.rs", "test_utils.rs")
TEST_SUFFIXES = tuple("_" + name for name in TEST_NAMES)


def classify(path, fork, crates):
    directory, _, name = path.rpartition("/")
    crate = directory
    while crate and crate not in crates:
        crate = crate.rpartition("/")[0]
    area = crate or directory or "."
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


def inventory(base, tip, fork, previous, old_fork):
    trees = tuple(map(tree, (base, tip, fork, previous, old_fork)))
    base, tip, fork, previous, old_fork = trees
    crates = {
        path.removesuffix("/Cargo.toml")
        for entries in trees
        for path in entries
        if path.startswith("codex-rs/")
        and path.endswith("/Cargo.toml")
        and path != "codex-rs/Cargo.toml"
    }
    # Recent reversals or convergent edits can disappear from both net comparisons.
    for path in sorted(set().union(*trees)):
        gap = change(fork, tip, path)
        net = change(base, tip, path)
        upstream = change(previous, tip, path)
        local = change(old_fork, fork, path)
        if gap == net == upstream == local == "-":
            continue
        if gap == "-":
            gap = "same" if path in tip else "absent"
        lane, area = classify(path, fork, crates)
        yield Endpoint(
            path,
            gap,
            net,
            upstream,
            local,
            change(base, fork, path),
            change(old_fork, previous, path),
            lane,
            area,
        )


def tsv(*fields):
    print(
        *(
            s.replace("\\", "\\\\")
            .replace("\t", "\\t")
            .replace("\r", "\\r")
            .replace("\n", "\\n")
            for s in fields
        ),
        sep="\t",
    )


@dataclass(frozen=True)
class Family:
    status: str
    decision: str
    evidence: str
    watch: list[str]
    revisit: str = ""


STATUSES = {"pending", "partial", "covered", "incorporated", "excluded", "deferred"}


def read_catalog(path):
    with path.open("rb") as stream:
        document = tomllib.load(stream)
    if document.keys() != {"upstream", "fork", "assessment", "family"}:
        raise ValueError(
            "expected upstream, fork, assessment and [family.<id>] entries"
        )
    for key in ("upstream", "fork"):
        oid = document[key]
        if not isinstance(oid, str) or not re.fullmatch(
            "[0-9a-f]{40}|[0-9a-f]{64}", oid
        ):
            raise ValueError(f"{key} must be a full commit ID")
        try:
            commit = resolve(oid)
        except subprocess.CalledProcessError as error:
            raise ValueError(f"cannot resolve {key} commit {oid}") from error
        if commit != oid:
            raise ValueError(f"{key} must name the commit itself, not a tag: {oid}")
    if (
        not isinstance(document["assessment"], str)
        or not document["assessment"].strip()
    ):
        raise ValueError("expected an assessment pointer")
    if not isinstance(document["family"], dict) or not document["family"]:
        raise ValueError("catalog has no families")

    # Validate at the checkpoint, not at the tip: a newly deleted owner is a hit.
    pair = document["upstream"], document["fork"]
    known = tree(pair[0]).keys() | tree(pair[1]).keys()
    families = {}
    for name, entry in document["family"].items():
        if not re.fullmatch("[a-z0-9][a-z0-9-]*", name):
            raise ValueError(f"invalid family ID: {name!r}")
        try:
            family = Family(**entry)
        except TypeError as error:
            raise ValueError(f"{name}: {error}") from error
        if not isinstance(family.status, str) or family.status not in STATUSES:
            raise ValueError(f"{name}: unknown status {family.status!r}")
        for key in ("decision", "evidence", "revisit"):
            if key in entry and (
                not isinstance(entry[key], str) or not entry[key].strip()
            ):
                raise ValueError(f"{name}: expected nonempty {key}")
        if not isinstance(family.watch, list) or not family.watch:
            raise ValueError(f"{name}: expected a nonempty watch list")
        for owner in family.watch:
            if not isinstance(owner, str) or not owner:
                raise ValueError(f"{name}: expected a file or directory ending in /")
            if owner.endswith("/"):
                found = any(p.startswith(owner) for p in known)
            else:
                found = owner in known
            if not found:
                raise ValueError(
                    f"{name}: {owner!r} missing at both checkpoint commits"
                )
        families[name] = family
    return pair, document["assessment"], families


def parent_directories(path):
    while "/" in path:
        path = path.rpartition("/")[0]
        yield path


def family_matches(rows, families):
    watches = defaultdict(set)
    for name, family in families.items():
        for owner in family.watch:
            watches[owner].add(name)
    matches = {}
    for row in rows:
        names = set(watches.get(row.path, ()))
        for directory in parent_directories(row.path):
            names.update(watches.get(directory + "/", ()))
        if names:
            matches[row.path] = sorted(names)
    return matches


def family_counts(rows, matches):
    counts = defaultdict(Counter)
    for row in rows:
        if row.recent:
            for name in matches.get(row.path, ()):
                counts[name]["upstream"] += row.upstream != "-"
                counts[name]["fork"] += row.fork != "-"
    return counts


def summary(rows, incremental, families, matches):
    gaps = Counter(row.fork_to_upstream for row in rows)
    print(
        f"{len(rows)} inventory paths; {gaps['A'] + gaps['D'] + gaps['M']} fork/upstream differences "
        f"({gaps['A']} upstream only, {gaps['D']} fork only, {gaps['M']} modified)."
    )
    if not incremental:
        print("Full comparison; no previous assessment supplied.")
        return
    recent = [row for row in rows if row.recent]
    both = sum(row.upstream != "-" and row.fork != "-" for row in recent)
    incoming = sum(row.upstream != "-" for row in recent)
    print(
        f"{len(recent)} changed paths: {incoming - both} upstream only, "
        f"{len(recent) - incoming} fork only, {both} both."
    )
    if families:
        counts = family_counts(recent, matches)
        hit_ids = [name for name in families if name in counts]
        unmatched = [row for row in recent if row.path not in matches]
        print(
            f"{len(hit_ids)} families touched; {len(unmatched)} changed paths unmatched. "
            "Watches are leads, not semantic coverage."
        )
        for name in hit_ids[:SUMMARY_LIMIT]:
            family = families[name]
            hits = counts[name]
            print(
                f"  {name} [{family.status}] upstream={hits['upstream']} fork={hits['fork']}  {family.evidence}"
            )
        if len(hit_ids) > SUMMARY_LIMIT:
            print(f"  ... {len(hit_ids) - SUMMARY_LIMIT} more in --families")
        if len(unmatched) <= SUMMARY_LIMIT:
            for row in unmatched:
                tsv(f"  Unmatched upstream={row.upstream} fork={row.fork}", row.path)
        else:
            print("Use --changes unmatched for changes outside the recorded watches.")
        for name, family in families.items():
            if family.revisit:
                print(f"  Unresolved {name}: {family.revisit}")
        standing = Counter(
            f.status for name, f in families.items() if name not in counts
        )
        print(
            "No path hit (not reassessed):",
            ", ".join(f"{count} {status}" for status, count in sorted(standing.items()))
            or "none",
        )
        print(
            "Use --families for touched and unresolved decisions; --families all includes the backlog."
        )
    print("Use --changes for every changed endpoint, --paths for the full inventory.")
    if recent:
        print(
            "Use --diff upstream or --diff fork for changed lines in all lanes; narrow with --area or --file."
        )


def include_rename_partners(paths, diff, start, end):
    # Limiting Git to one endpoint can turn a move into an addition or deletion.
    records = git(
        *diff, "--name-status", "-z", "--diff-filter=R", start, end, "--"
    ).split(b"\0")
    for old, new in zip(records[1::3], records[2::3]):
        origin, destination = os.fsdecode(old), os.fsdecode(new)
        if origin in paths or destination in paths:
            paths.update((origin, destination))


def show_diff(rows, side, start, end, *, source_only, area, file):
    # An unrestricted diff needs neither the full inventory nor a path per argument.
    changed = []
    paths = set()
    if source_only or area is not None or file is not None:
        changed = [
            row
            for row in rows
            if (row.upstream if side == "upstream" else row.fork) != "-"
        ]
        paths = {
            row.path
            for row in changed
            if (not source_only or row.lane == "source")
            and (area is None or row.area == area)
            and (file is None or row.path == file)
        }
        if not paths:
            kind = "source" if source_only else "changed"
            sys.exit(f"No {side} {kind} paths in the requested scope.")

    diff = ["diff", "--no-ext-diff", "--no-textconv", "--no-color"]
    if source_only:
        print(
            f"{side}: {len(paths)} source paths only, plus paired rename endpoints. See --paths for all lanes.",
            file=sys.stderr,
        )
        diff.extend(["-M", "-l0"])
        include_rename_partners(paths, diff, start, end)
        diff.append("-U3")
    else:
        diff.extend(["--no-renames", "-U0"])
    specs = [f":(top,literal){p}" for p in sorted(paths)]
    # A literal file path still matches a directory at the other end of the diff.
    # Exclude only unselected children: an area or a paired move can include both.
    for row in changed:
        if row.path not in paths and not paths.isdisjoint(parent_directories(row.path)):
            specs.append(f":(top,literal,exclude){row.path}")
    subprocess.run(
        ["git", "--no-pager", *diff, start, end, "--", *specs],
        env=GIT_ENV,
        check=True,
    )


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        epilog="Uses local refs; they may be stale. Rename endpoints count separately.",
    )
    parser.add_argument(
        "--base", help="upstream divergence reference (default: unique merge base)"
    )
    parser.add_argument(
        "--upstream",
        default="refs/remotes/upstream/main",
        help="observed tip (upstream/main)",
    )
    parser.add_argument("--fork", default="refs/heads/dev", help="fork candidate (dev)")
    checkpoint = parser.add_mutually_exclusive_group()
    checkpoint.add_argument(
        "--since",
        nargs=2,
        metavar=("PREVIOUS_UPSTREAM", "PREVIOUS_FORK"),
        help="compare both sides with a previous assessment",
    )
    checkpoint.add_argument(
        "--catalog",
        type=Path,
        nargs="?",
        const=CATALOG,
        help=f"use a TOML decision catalog (default path: {CATALOG})",
    )
    output = parser.add_mutually_exclusive_group()
    output.add_argument(
        "--paths", action="store_true", help="all paths as TSV; metadata on stderr"
    )
    output.add_argument(
        "--changes",
        nargs="?",
        const="all",
        choices=("all", "unmatched"),
        help="changed endpoints as TSV; optionally only those outside catalog watches",
    )
    output.add_argument(
        "--families",
        nargs="?",
        const="review",
        choices=("review", "all"),
        help="touched or unresolved decisions as TSV; optionally include the entire catalog",
    )
    output.add_argument(
        "--diff",
        choices=("upstream", "fork"),
        help="zero-context changes since the checkpoint, all lanes, moves shown as delete/add",
    )
    output.add_argument(
        "--patch",
        choices=("upstream", "fork"),
        help="contextual source-only diff, including shared changes and paired moves",
    )
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument(
        "--area", help="limit --diff or --patch to an exact inventory area"
    )
    scope.add_argument(
        "--file", help="limit --diff to one literal repository-relative path"
    )
    args = parser.parse_args()
    side = args.diff or args.patch
    if args.area is not None and not side:
        parser.error("--area requires --diff or --patch")
    if args.file is not None and not args.diff:
        parser.error("--file requires --diff")
    if (args.families or args.changes == "unmatched") and not args.catalog:
        parser.error("--families and --changes unmatched require --catalog")
    pair = None
    families = {}
    if args.since:
        pair = tuple(map(resolve, args.since))
    elif args.catalog:
        try:
            pair, assessment, families = read_catalog(args.catalog)
        except (OSError, ValueError) as error:
            parser.error(f"{args.catalog}: {error}")
    if (args.patch == "fork" or args.changes or args.diff) and not pair:
        parser.error("--patch fork, --changes and --diff require --since or --catalog")

    tip, fork = resolve(args.upstream), resolve(args.fork)
    if args.base is not None:
        base = resolve(args.base)
        require_ancestor(base, tip)
    else:
        try:
            bases = git("merge-base", "--all", fork, tip).decode().splitlines()
        except subprocess.CalledProcessError as error:
            if error.returncode != 1:
                raise
            bases = []
        if len(bases) != 1:
            parser.error("expected a unique merge base; specify --base")
        base = bases[0]
    if pair:
        previous, old_fork = pair
        require_ancestor(previous, tip)
        require_ancestor(old_fork, fork)
    else:
        previous, old_fork = base, fork

    stream = (
        sys.stderr
        if args.paths or args.changes or args.families or side
        else sys.stdout
    )
    print("Local refs may be stale; no fetch requested.", file=stream)
    print(f"B base {base}\nU upstream {tip}\nF fork {fork}", file=stream)
    if pair:
        print(
            f"P previous_upstream {previous}\nQ previous_fork {old_fork}", file=stream
        )
    if args.catalog:
        print(f"Assessment: {assessment}", file=stream)
    endpoints = inventory(base, tip, fork, previous, old_fork)
    if side:
        start, end = (previous, tip) if side == "upstream" else (old_fork, fork)
        show_diff(
            endpoints,
            side,
            start,
            end,
            source_only=bool(args.patch),
            area=args.area,
            file=args.file,
        )
        return

    rows = list(endpoints)
    matches = family_matches(rows, families) if families else {}
    if args.families:
        counts = family_counts(rows, matches)
        tsv(
            "family",
            "status",
            "upstream_hits",
            "fork_hits",
            "revisit",
            "decision",
            "evidence",
        )
        for name, family in families.items():
            if args.families == "review" and name not in counts and not family.revisit:
                continue
            hits = counts[name]
            tsv(
                name,
                family.status,
                str(hits["upstream"]),
                str(hits["fork"]),
                family.revisit,
                family.decision,
                family.evidence,
            )
    elif args.paths or args.changes:
        if pair:
            tsv(
                "path",
                "F_to_U",
                "B_to_U",
                "P_to_U",
                "Q_to_F",
                "B_to_F",
                "Q_to_P",
                "lane",
                "area",
                "families",
            )
        else:
            tsv("path", "F_to_U", "B_to_U", "B_to_F", "lane", "area")
        for row in rows:
            if args.changes and not row.recent:
                continue
            if args.changes == "unmatched" and row.path in matches:
                continue
            if pair:
                tsv(*row, ",".join(matches.get(row.path, ())))
            else:
                tsv(
                    row.path,
                    row.fork_to_upstream,
                    row.base_to_upstream,
                    row.base_to_fork,
                    row.lane,
                    row.area,
                )
    else:
        summary(rows, pair is not None, families, matches)


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        sys.exit(str(error))
