"""Run the installed hook protocol against Git in a disposable repository."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


class ReviewGate(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.env = dict(os.environ, HOME=temp.name, PATH=temp.name + os.pathsep + os.environ["PATH"])
        self.git("init", "-q")
        self.git("config", "user.name", "Tester")
        self.git("config", "user.email", "test@example.org")
        self.git("config", "core.hooksPath", ".git/hooks")
        self.git("commit", "--allow-empty", "-qm", "test: baseline")
        skill = self.root / ".codex/skills/documentation-writer/SKILL.md"
        skill.parent.mkdir(parents=True)
        skill.write_text("Review the docs.")
        fake = self.root / "codex"
        fake.write_text("""#!/usr/bin/env python3
import json, os, re, sys
sha = re.search(r'\\b[0-9a-f]{40,64}\\b', sys.stdin.read())[0]
mode = os.environ["MODE"]
def event(**item):
    print(json.dumps(dict(type="item.completed", item=item)))
if mode != "missing":
    event(type="sub_agent_activity", kind="completed")
if mode == "stale":
    sha = "0" * 40
if mode in ("missing", "stale"):
    mode = "PASS"
event(type="agent_message", phase="final_answer", text=f"{mode} {sha} Reviewed the API guide.")
print(json.dumps(dict(type="turn.completed")))
""")
        fake.chmod(0o755)
        shutil.copy(Path(__file__).with_name("reference-transaction"), self.root / ".git/hooks")

    def git(self, *args, check=True):
        return subprocess.run(["git", *args], cwd=self.root, env=self.env, text=True,
                              capture_output=True, check=check)

    def test_blocked_even_with_no_verify_and_on_amend(self):
        self.env["MODE"] = "PASS"
        self.git("commit", "--allow-empty", "-qm", "test: reviewed")
        before = self.git("rev-parse", "HEAD").stdout
        for mode in ("CHANGES_REQUIRED", "missing", "stale"):
            self.env["MODE"] = mode
            result = self.git("commit", "--allow-empty", "--amend", "--no-verify",
                              "-qm", "test: changed", check=False)
            self.assertNotEqual(result.returncode, 0, mode)
            self.assertEqual(self.git("rev-parse", "HEAD").stdout, before)

        record, = (self.root / ".git/documentation-reviews.jsonl").read_text().splitlines()
        self.assertEqual(json.loads(record)["commit"], before.strip())

    def test_one_branch_update_reviews_each_new_commit_once(self):
        tree = self.git("rev-parse", "HEAD^{tree}").stdout.strip()
        first = self.git("commit-tree", tree, "-p", "HEAD", "-m", "test: first").stdout.strip()
        second = self.git("commit-tree", tree, "-p", first, "-m", "test: second").stdout.strip()
        self.env["MODE"] = "PASS"
        self.git("update-ref", "HEAD", second)
        records = (self.root / ".git/documentation-reviews.jsonl").read_text().splitlines()
        self.assertEqual([json.loads(line)["commit"] for line in records], [first, second])

    def test_detached_commit_and_unavailable_reviewer(self):
        self.git("switch", "--detach")
        self.env["MODE"] = "NO_DOCUMENTATION_IMPACT"
        self.git("commit", "--allow-empty", "-qm", "test: reviewed")
        (self.root / "codex").write_text("#!/bin/sh\nexit 1\n")
        result = self.git("commit", "--allow-empty", "-qm", "test: blocked", check=False)
        self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
