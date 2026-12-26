"""Exercise upstream triage at its CLI boundary with independent Git histories."""

import csv
import io
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


TRIAGE = Path(__file__).with_name("upstream-triage.py").resolve()


class TriageTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="triage-")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.env = {
            **os.environ,
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
        }
        self.git("init", "-q", "-b", "master")
        self.git("config", "user.name", "Triage")
        self.git("config", "user.email", "triage@example.invalid")
        self.base = self.commit({"stable": "original", "api/item": "initial"})

    def git(self, *args):
        return subprocess.check_output(
            ["git", *args], cwd=self.root, env=self.env, text=True
        ).strip()

    def commit(self, files):
        for name, contents in files.items():
            path = self.root / name
            if contents is None:
                path.unlink()
            else:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(contents)
        self.git("--literal-pathspecs", "add", "--", *files)
        self.git("commit", "-qm", "fixture")
        return self.git("rev-parse", "HEAD")

    def cli(self, *args, fails=False):
        result = subprocess.run(
            [sys.executable, TRIAGE, "--upstream", "master", "--fork", "dev", *args],
            cwd=self.root,
            env=self.env,
            capture_output=True,
            text=True,
        )
        if fails:
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            return result.stderr
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout

    def rows(self, *args, key="path"):
        table = csv.DictReader(
            io.StringIO(self.cli(*args)), delimiter="\t", quoting=csv.QUOTE_NONE
        )
        rows = list(table)
        by_name = {row[key]: row for row in rows}
        self.assertEqual(len(rows), len(by_name))
        return by_name

    def test_two_windows_keep_reversals_agreement_and_old_differences(self):
        previous = self.commit(
            {"stable": "temporary", "gone": "temporary", "old": "upstream"}
        )
        self.commit(
            {"stable": "original", "gone": None, "api/item": "same", "new": "upstream"}
        )
        self.git("switch", "-qc", "dev", self.base)
        old_fork = self.commit({"local": "old", "local-gone": "temporary"})
        self.commit(
            {"api/item": "same", "local": "new", "local-gone": None, "a\tb\nc": "fork"}
        )
        checkpoint = ("--since", previous, old_fork)
        changed = self.rows(*checkpoint, "--changes")
        self.assertEqual(
            {
                name: (r["P_to_U"], r["Q_to_F"], r["F_to_U"])
                for name, r in changed.items()
            },
            {
                "stable": ("M", "-", "same"),
                "gone": ("D", "-", "absent"),
                "api/item": ("M", "M", "same"),
                "new": ("A", "-", "A"),
                "local": ("-", "M", "D"),
                "local-gone": ("-", "D", "absent"),
                r"a\tb\nc": ("-", "A", "D"),
            },
        )
        full = self.rows(*checkpoint, "--paths")
        self.assertEqual(set(full), set(changed) | {"old"})
        self.assertEqual(full["old"]["Q_to_P"], "A")
        self.assertEqual((full["old"]["B_to_U"], full["old"]["B_to_F"]), ("A", "-"))
        self.assertEqual(
            (full["local-gone"]["B_to_U"], full["local-gone"]["B_to_F"]), ("-", "-")
        )
        raw = self.rows("--paths")
        self.assertEqual(set(raw), {"api/item", "old", "new", "local", r"a\tb\nc"})
        self.assertNotIn("P_to_U", raw["old"])
        upstream = self.cli(*checkpoint, "--diff", "upstream")
        self.assertIn("-temporary\n", upstream)
        self.assertIn("+original\n", upstream)
        self.assertIn("+same\n", upstream)
        self.assertNotIn("a/old ", upstream)
        fork = self.cli(*checkpoint, "--diff", "fork")
        self.assertIn("-old\n", fork)
        self.assertIn("+same\n", fork)
        self.assertNotIn("+original\n", fork)

    def test_catalog_routes_both_sides_and_keeps_unmatched_paths(self):
        self.commit({"api/item": None, "api/nested/file": "new", "api-other": "miss"})
        self.git("switch", "-qc", "dev", self.base)
        self.commit(
            {
                "api/item": "local",
                "stable": "fork",
                "outside": "miss",
                "api/local": "new",
            }
        )
        catalog = self.root / ".sangoi/reference/areas/upstream-families.toml"
        catalog.parent.mkdir(parents=True)
        data = f"""upstream = "{self.base}"
fork = "{self.base}"
assessment = "report"
[family]
exact = {{ status = "incorporated", decision = "Check deletion", evidence = "report:1", watch = ["api/item"] }}
scope = {{ status = "excluded", decision = "Check scope", evidence = "report:2", watch = ["api/", "api/item"] }}
local = {{ status = "pending", decision = "Check fork", evidence = "report:3", watch = ["stable"] }}
"""
        catalog.write_text(data)
        before = self.git("show-ref")
        changed = self.rows("--catalog", "--changes")
        self.assertEqual(changed["api/item"]["families"], "exact,scope")
        self.assertEqual(changed["api/nested/file"]["families"], "scope")
        self.assertEqual(changed["stable"]["families"], "local")
        self.assertEqual(
            set(self.rows("--catalog", "--changes", "unmatched")),
            {"api-other", "outside"},
        )
        review = self.rows("--catalog", "--families", key="family")
        self.assertEqual(set(review), {"exact", "scope", "local"})
        self.assertEqual(review["exact"]["status"], "incorporated")
        self.assertEqual(
            (review["scope"]["upstream_hits"], review["scope"]["fork_hits"]), ("2", "2")
        )
        self.assertEqual(
            (review["local"]["upstream_hits"], review["local"]["fork_hits"]), ("0", "1")
        )
        summary = self.cli("--catalog")
        self.assertIn("6 changed paths: 2 upstream only, 3 fork only, 1 both", summary)
        self.assertIn("api-other", summary)
        self.assertIn("outside", summary)
        self.assertIn("+miss", self.cli("--catalog", "--diff", "upstream"))
        self.assertEqual(catalog.read_text(), data)
        self.assertEqual(self.git("show-ref"), before)

    def test_checkpoint_carries_unresolved_work_without_new_hits(self):
        self.git("switch", "-qc", "dev", self.base)
        fork = self.commit({"local": "fork"})
        (self.root / "catalog.toml").write_text(f"""upstream = "{self.base}"
fork = "{fork}"
assessment = "next report"
[family]
open = {{ status = "partial", decision = "Check usage", evidence = "report:1", watch = ["local"], revisit = "Need an invocation count" }}
later = {{ status = "pending", decision = "Backlog", evidence = "report:2", watch = ["stable"] }}
""")
        args = ("--catalog", "catalog.toml")
        self.assertEqual(self.rows(*args, "--changes"), {})
        self.assertEqual(self.cli(*args, "--diff", "fork"), "")
        full = self.rows(*args, "--paths")
        self.assertEqual(set(full), {"local"})
        self.assertEqual(full["local"]["families"], "open")
        self.assertIn("Unresolved open: Need an invocation count", self.cli(*args))
        review = self.rows(*args, "--families", key="family")
        self.assertEqual(set(review), {"open"})
        self.assertEqual(review["open"]["revisit"], "Need an invocation count")
        self.assertEqual(review["open"]["fork_hits"], "0")
        self.assertEqual(
            set(self.rows(*args, "--families", "all", key="family")), {"open", "later"}
        )

    def test_patches_include_shared_changes_and_rename_partners_only(self):
        area = "codex-rs/kept"
        shared = f"{area}/src/lib.rs"
        converged = f"{area}/src/common.rs"
        old = f"{area}/src/old[1].rs"
        base = self.commit(
            {f"{area}/Cargo.toml": "manifest", shared: "start", old: "moved"}
        )
        self.commit(
            {
                old: None,
                "elsewhere/file": "moved",
                shared: "upstream",
                converged: "identical",
                f"{area}/src/tests/nested.rs": "test",
            }
        )
        self.git("switch", "-qc", "dev", base)
        self.commit(
            {
                shared: "fork",
                converged: "identical",
                f"{area}/src/local.rs": "only-local",
                "excluded": "outside",
            }
        )
        args = ("--since", base, base, "--area", area, "--patch")
        upstream = self.cli(*args, "upstream")
        self.assertIn("+upstream", upstream)
        self.assertIn("+identical", upstream)
        self.assertNotIn("+only-local", upstream)
        self.assertIn(f"rename from {old}", upstream)
        self.assertIn("rename to elsewhere/file", upstream)
        self.assertNotIn("nested.rs", upstream)
        fork = self.cli(*args, "fork")
        self.assertIn("+fork", fork)
        self.assertIn("+identical", fork)
        self.assertIn("+only-local", fork)
        self.assertNotIn("elsewhere", fork)
        self.assertNotIn("excluded", fork)
        compact = self.cli("--since", base, base, "--diff", "upstream", "--area", area)
        self.assertIn(f"--- a/{old}", compact)
        self.assertIn("+test", compact)
        self.assertIn("+upstream", compact)
        self.assertNotIn("elsewhere", compact)

    def test_diff_shows_all_lanes_without_context_and_accepts_one_literal_file(self):
        area = "codex-rs/kept"
        manifest = f"{area}/Cargo.toml"
        source = f"{area}/src/lib.rs"
        test = f"{area}/tests/case[1].rs"
        base = self.commit({manifest: "old", source: "before\nold\nafter\n"})
        self.commit(
            {
                manifest: "dependency",
                source: "before\nnew\nafter\n",
                test: "mock",
                f"{area}/tests/case1.rs": "other",
                "codex-rs/Cargo.lock": "lock",
            }
        )
        self.git("switch", "-qc", "dev", base)
        args = ("--since", base, base, "--diff", "upstream")
        lines = self.cli(*args).splitlines()
        for line in ("+dependency", "+new", "+mock", "+other", "+lock"):
            self.assertIn(line, lines)
        self.assertNotIn(" after", lines)
        single = self.cli(*args, "--file", test)
        self.assertIn("+mock", single)
        self.assertEqual(single.count("diff --git "), 1)
        self.assertIn("No upstream", self.cli(*args, "--file", "stable", fails=True))
        self.assertIn(
            "--since or --catalog", self.cli("--diff", "upstream", fails=True)
        )

    def test_file_and_directory_replacements_respect_the_selected_endpoints(self):
        area = "codex-rs/kept"
        inside = f"{area}/src/item"
        before = self.commit(
            {"a[1]": "file", f"{area}/Cargo.toml": "manifest", inside: "original"}
        )
        self.commit({"a[1]": None, inside: None})
        directory = self.commit({"a[1]/child": "child", f"{inside}/lib.rs": "module"})
        self.git("switch", "-qc", "dev", directory)
        self.commit({"a[1]/child": None})
        (self.root / "a[1]").rmdir()
        self.commit({"a[1]": "restored"})
        args = ("--since", before, directory, "--diff")
        for side, line in (("upstream", "-file"), ("fork", "+restored")):
            for scope in (("--file", "a[1]"), ("--area", ".")):
                with self.subTest(side=side, scope=scope):
                    diff = self.cli(*args, side, *scope)
                    self.assertIn(line, diff)
                    self.assertNotIn("child", diff)
        area_diff = self.cli(*args, "upstream", "--area", area)
        self.assertIn("-original", area_diff)
        self.assertIn("+module", area_diff)

    def test_rejects_inconsistent_ancestry_and_invalid_catalog(self):
        tip = self.commit({"incoming": "only"})
        self.git("switch", "-qc", "dev", self.base)
        fork = self.commit({"local": "only"})
        for pair in ((fork, self.base), (self.base, tip)):
            with self.subTest(pair=pair):
                self.assertIn("not an ancestor", self.cli("--since", *pair, fails=True))
        catalog = self.root / "catalog.toml"
        for field, error in (
            ('watch = ["missing"]', "missing at both"),
            ('watch = ["stable"]\nrevisit = ""', "nonempty revisit"),
        ):
            with self.subTest(field=field):
                catalog.write_text(f"""upstream = "{self.base}"
fork = "{self.base}"
assessment = "report"
[family.example]
status = "pending"
decision = "Review the owner"
evidence = "report:1"
{field}
""")
                self.assertIn(error, self.cli("--catalog", catalog, fails=True))


if __name__ == "__main__":
    unittest.main()
