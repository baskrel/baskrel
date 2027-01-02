import json
import os
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("verify.py")


class Isolation(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.core = self.root / "core"
        self.store = self.root / "store"
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        self.env["TMPDIR"] = str(self.root)
        for repo in (self.core, self.store):
            (repo / "scripts").mkdir(parents=True)
            shutil.copyfile(SCRIPT, repo / "scripts/verify.py")
            (repo / "identity").write_text(repo.name)
            self.git(repo, "init", "-q")
            self.git(repo, "add", ".")
            self.git(repo, "commit", "-qm", "test: create disposable input")

    def git(self, repo, *args):
        return subprocess.check_output(
            ["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
             "-c", "core.hooksPath=/dev/null", *args], cwd=repo, env=self.env, text=True).strip()

    def verify(self, *args, **env):
        result = subprocess.run(
            [sys.executable, "-I", "-B", "scripts/verify.py", "--full", "--base", "HEAD", *args],
            cwd=self.core, env={**self.env, **env}, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        return json.loads(result.stdout)

    def test_storefront_temp_rejected_before_output(self):
        inside = self.store / "temp"
        inside.mkdir()
        report = self.verify("--core", self.core, "--core-commit", self.git(self.core, "rev-parse", "HEAD"),
                             "--storefront", self.store, "--storefront-commit",
                             self.git(self.store, "rev-parse", "HEAD"), TMPDIR=str(inside))
        self.assertEqual(list(inside.iterdir()), [])
        self.assertEqual(report["failed_step"], "revision")
        self.assertNotIn("directory", report)

    def test_git_environment_cannot_redirect_report_or_archive(self):
        report = self.verify(GIT_DIR=str(self.store / ".git"), GIT_WORK_TREE=str(self.store))
        expected = self.git(self.core, "rev-parse", "HEAD")
        self.assertEqual(report["revision"], expected)
        self.assertEqual(report["base"], expected)
        # The fixture deliberately lacks the first test script.
        self.assertEqual(report["failed_step"], "verify-tests")
        self.assertEqual((Path(report["directory"]) / "source/identity").read_text(), "core")

    def test_hidden_untracked_file_still_blocks_archive(self):
        self.git(self.core, "config", "--local", "status.showUntrackedFiles", "no")
        (self.core / "untracked.rs").touch()
        self.assertEqual(self.git(self.core, "status", "--porcelain"), "")
        report = self.verify(GIT_DIR=str(self.store / ".git"), GIT_WORK_TREE=str(self.store))
        self.assertEqual(report["failed_step"], "prepare")
        self.assertIn("dirty", report["error"])


class Verification(unittest.TestCase):
    def test_missing_smoke_or_requested_picker_cannot_pass(self):
        complete = runpy.run_path(str(SCRIPT))["complete"]
        names = """revision prepare verify-tests release-tests release picker-tests
            guide-tests guide-public guide-internal fmt lint arithmetic lint-all
            example mcp warm-workspace warm-all warm-orders workspace postgres-all
            postgres-orders budget coverage docs credit_partition grouped_catalogue
            grouped_pricing grouped_credit recheck""".split()
        rows = [dict(name=name, passed=True) for name in names]
        self.assertTrue(complete(rows, False))
        self.assertFalse(complete(rows, True))
        del rows[-2]
        self.assertFalse(complete(rows, False))

    def test_failed_revision_command_stops_run_and_reports(self):
        with tempfile.TemporaryDirectory() as temp:
            git = Path(temp) / "git"
            git.write_text("#!/bin/sh\nexit 42\n")
            git.chmod(0o700)
            result = subprocess.run(
                [sys.executable, "-I", "-B", SCRIPT, "--full"],
                env=dict(os.environ, PATH=temp, TMPDIR=temp),
                capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            report = json.loads(result.stdout)
            self.assertFalse(report["passed"])
            self.assertEqual(report["failed_step"], "revision")
            self.assertEqual(report["steps"][0]["returncode"], 42)

    def test_serial_budget_requires_both_databases(self):
        budget = runpy.run_path(str(SCRIPT))["budget"]
        times = {"workspace": 60, "postgres-all": 60, "postgres-orders": 60}
        self.assertTrue(budget(times)["passed"])
        times["workspace"] += 0.001
        self.assertFalse(budget(times)["passed"])
        del times["postgres-orders"]
        with self.assertRaises(KeyError):
            budget(times)

    def test_counts_not_display_percentage(self):
        coverage = runpy.run_path(str(SCRIPT))["coverage"]
        for covered, passed in [(89999, False), (90000, True), (90001, True)]:
            with self.subTest(covered=covered):
                result = coverage({"covered": covered, "count": 100000})
                self.assertEqual(result["passed"], passed)
                self.assertEqual(result["percent"], covered / 1000)
        with self.assertRaises(ValueError):
            coverage({"covered": 0, "count": 0})


if __name__ == "__main__":
    unittest.main()
