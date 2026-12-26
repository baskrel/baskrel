"""Exercise the release check in a disposable repository."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("check-release.py").resolve()
ROOT = SCRIPT.parents[1]
LIB = "crates/baskrel-demo/src/lib.rs"
FIRST = "crates/baskrel-demo/migrations/0001_demo.sql"
NEXT = "crates/baskrel-demo/migrations/0002_next.sql"


def note(version="0.43.0", source="0.43.0", **changes):
    value = {
        "schema": 1, "version": version, "from": source, "status": "unreleased",
        "summary": "A thing.",
        "api": {"added": [], "changed": [], "removed": []},
        "behavior": {area: {"changed": False, "review": "Compared."}
                     for area in ("prices", "tax", "stock", "orders", "reports")},
        "config": "None.",
        "migrations": [],
        "rollback": {"safe_after_migration": True, "limits": "None."},
        "actions": ["Run your tests."],
    }
    value.update(changes)
    return value


def removed(deprecated_in):
    return {"added": [], "changed": [], "removed": [
        {"crate": "baskrel-demo", "item": "old", "replacement": "new", "deprecated_in": deprecated_in}]}


CHANGED = {"added": [], "removed": [],
           "changed": [{"crate": "baskrel-demo", "item": "total", "replacement": "sum"}]}
MIGRATION = [{"crate": "baskrel-demo", "file": "0002_next.sql", "effect": "Adds a table."}]


class CheckRelease(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.repo = self.root / "repo"
        self.repo.mkdir()
        self.git("init", "-q")
        self.version("0.43.0")
        self.write(LIB, "pub fn total() {}\n")
        self.write(FIRST, "SELECT 1;")
        self.commit()
        self.base = "HEAD"

    def write(self, name, contents):
        path = self.repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(contents)

    def note(self, value):
        self.write(f"docs/upgrades/{value['version']}.json", json.dumps(value))

    def version(self, value):
        self.write("Cargo.toml", f'[workspace.package]\nversion = "{value}"\n')

    def git(self, *args):
        return subprocess.check_output(
            ["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid", *args],
            cwd=self.repo, text=True).strip()

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "-qm", "test: update synthetic fixture")

    def check(self, repo=None, base=None):
        return subprocess.run([sys.executable, "-I", "-B", SCRIPT, "--base", base or self.base],
                              cwd=repo or self.repo, text=True, capture_output=True)

    def passes(self):
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def fails(self, text, **kwargs):
        result = self.check(**kwargs)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(text, result.stderr)

    def test_source_change_needs_a_new_or_updated_note_without_any_tag(self):
        self.passes()
        self.write(LIB, "pub fn sum() {}\n")
        self.fails("docs/upgrades/0.43.0.json")
        self.note(note())
        self.passes()  # Untracked and uncommitted files count.
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        self.write(LIB, "pub fn more() {}\n")
        self.commit()
        self.fails("docs/upgrades/0.43.0.json")  # An old note does not cover a new change.

    def test_committed_change_is_compared_with_the_base_branch(self):
        base = self.git("rev-parse", "HEAD")
        self.write(LIB, "pub fn sum() {}\n")
        self.commit()
        self.fails("docs/upgrades/0.43.0.json", base=base)

    def test_new_and_removed_source_and_manifests_need_notes(self):
        for change in (
            lambda: self.write("crates/baskrel-demo/src/more.rs", "pub fn more() {}"),
            lambda: (self.repo / LIB).unlink(),
            lambda: self.write("crates/baskrel-demo/Cargo.toml", "[features]\nextra = []\n"),
            lambda: self.write("Cargo.toml", '[workspace.package]\nversion = "0.43.0"\n# dependency\n'),
        ):
            change()
            self.fails("docs/upgrades/0.43.0.json")
            self.git("reset", "-q", "--hard")
            self.git("clean", "-qfd")

    def test_tests_examples_and_readmes_need_no_note(self):
        self.write("crates/baskrel-demo/tests/total.rs", "")
        self.write("crates/baskrel-demo/examples/total.rs", "")
        self.write("crates/baskrel-demo/README.md", "words")
        self.passes()

    def test_version_change_needs_its_own_note_from_the_previous_version(self):
        self.version("0.44.0")
        self.fails("docs/upgrades/0.44.0.json")
        self.note(note("0.44.0", "0.42.0"))
        self.fails('"from" must be 0.43.0')
        self.note(note("0.44.0"))
        self.passes()

    def test_version_cannot_go_backwards(self):
        self.version("0.42.0")
        self.fails("older than 0.43.0")

    def test_patch_cannot_declare_a_break_or_add_a_migration(self):
        self.version("0.43.1")
        for changes in ({"api": CHANGED}, {"api": removed("0.41.0")}):
            self.note(note("0.43.1", **changes))
            self.fails("new minor version")
        self.write(NEXT, "SELECT 2;")
        self.note(note("0.43.1", migrations=MIGRATION))
        self.fails("new minor version")

    def test_migration_must_be_listed_and_stay_listed(self):
        self.version("0.44.0")
        self.write(NEXT, "SELECT 2;")
        self.note(note("0.44.0"))
        self.fails("list baskrel-demo/0002_next.sql")
        self.note(note("0.44.0", migrations=MIGRATION))
        self.passes()
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        self.write(LIB, "pub fn more() {}\n")
        self.note(note("0.44.0", summary="More."))
        self.fails("list baskrel-demo/0002_next.sql")

    def test_listed_migration_must_exist(self):
        self.version("0.44.0")
        self.note(note("0.44.0", migrations=MIGRATION))
        self.fails("does not exist")

    def test_existing_migration_cannot_be_edited_removed_or_preceded(self):
        self.version("0.44.0")
        self.note(note("0.44.0"))
        self.write(FIRST, "SELECT 2;")
        self.fails("0001_demo.sql: already shared")
        (self.repo / FIRST).unlink()
        self.fails("0001_demo.sql: already shared")
        self.write(FIRST, "SELECT 1;")
        self.write("crates/baskrel-demo/migrations/0000_early.sql", "SELECT 1;")
        self.fails("0000_early.sql: number it after")

    def test_tagged_migration_and_version_are_fixed(self):
        self.git("tag", "v0.43.0")
        self.write(LIB, "pub fn sum() {}\n")
        self.note(note())
        self.fails("v0.43.0 is already tagged")
        self.commit()
        self.fails("v0.43.0 is already tagged")  # Even when the base already has the change.
        self.version("0.43.1")
        self.note(note("0.43.1"))
        self.passes()

    def test_removal_waits_for_one_full_minor(self):
        for deprecated, version, allowed in (
            ("0.43.0", "0.44.0", True),
            ("0.43.1", "0.44.0", False),
            ("0.44.0", "0.44.0", False),
        ):
            with self.subTest(deprecated=deprecated):
                self.version(version)
                self.note(note(version, api=removed(deprecated)))
                self.passes() if allowed else self.fails("full minor")

    def test_note_format_is_fixed(self):
        missing = note()
        del missing["behavior"]["tax"]
        for bad in (
            missing,
            note(extra=True),
            note(config=""),
            note(actions=[]),
            note(status="done"),
            note(api={"added": [], "changed": [{"crate": "a", "item": "b"}], "removed": []}),
            note(rollback={"safe_after_migration": "yes", "limits": "None."}),
        ):
            self.note(bad)
            self.fails("0.43.0.json")
        self.write("docs/upgrades/0.43.0.json", "{")
        self.fails("0.43.0.json")

    def test_candidate_status_does_not_cover_a_change(self):
        self.write(LIB, "pub fn sum() {}\n")
        self.note(note(status="candidate"))
        self.fails("candidate")

    def test_missing_base_and_shallow_clone_fail(self):
        self.fails("Cannot compare", base="0" * 40)
        self.write(LIB, "pub fn sum() {}\n")
        self.commit()
        shallow = self.root / "shallow"
        self.git("clone", "-q", "--depth", "1", f"file://{self.repo}", str(shallow))
        self.fails("Shallow", repo=shallow, base="HEAD")

    def test_published_example_follows_the_format(self):
        example = ROOT / "docs/upgrades/examples/0.43.0-to-0.44.0.json"
        value = json.loads(example.read_text())
        self.write("docs/upgrades/examples/0.43.0-to-0.44.0.json", example.read_text())
        self.passes()
        self.assertEqual((value["from"], value["version"], value["status"]),
                         ("0.43.0", "0.44.0", "candidate"))


if __name__ == "__main__":
    unittest.main()
