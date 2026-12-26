"""Exercise the release check in a disposable repository."""
import importlib.util
import itertools
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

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
        # Git must not inherit GIT_DIR and friends, which name other repositories.
        self.environment = {"PATH": os.environ["PATH"], "HOME": str(self.root),
                            "GIT_CONFIG_NOSYSTEM": "1"}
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
            cwd=self.repo, env=self.environment, text=True).strip()

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "-qm", "test: update synthetic fixture")

    def check(self, repo=None, base=None):
        return subprocess.run([sys.executable, "-I", "-B", SCRIPT, "--base", base or self.base],
                              cwd=repo or self.repo, env=self.environment,
                              text=True, capture_output=True)

    def passes(self):
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def fails(self, text, **kwargs):
        result = self.check(**kwargs)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(text, result.stderr)

    def test_inherited_git_settings_reach_no_other_repository(self):
        elsewhere = str(self.root / "elsewhere")
        with patch.dict(os.environ, GIT_DIR=elsewhere, GIT_WORK_TREE=elsewhere):
            self.assertEqual(self.git("rev-parse", "--git-dir"), ".git")
            self.passes()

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

    def test_removal_was_deprecated_by_the_version_it_updates_from(self):
        self.version("0.45.0")
        for deprecated, allowed in (("0.43.0", True), ("0.43.1", False), ("0.44.0", False)):
            with self.subTest(deprecated=deprecated):
                self.note(note("0.45.0", api=removed(deprecated)))
                self.passes() if allowed else self.fails('newer than "from"')

    def test_schema_must_be_the_integer_one(self):
        for schema in (True, 1.0, "1", 2):
            with self.subTest(schema=schema):
                self.note(note(schema=schema))
                self.fails("schema must be 1")
        self.note(note())
        self.passes()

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

    def share(self, value):
        """Commit a version with its note and migration, then use that as the base."""
        self.version("0.44.0")
        self.write(NEXT, "SELECT 2;")
        self.note(value)
        self.commit()
        self.base = self.git("rev-parse", "HEAD")

    def shared(self, **changes):
        return note("0.44.0", **{"migrations": MIGRATION, **changes})

    def test_docs_only_change_cannot_delete_or_move_a_shared_note(self):
        self.share(self.shared())
        path = self.repo / "docs/upgrades/0.44.0.json"
        for target in (None, "docs/upgrades/examples/0.44.0.json", "docs/upgrades/0.44.0.json.bak"):
            with self.subTest(target=target):
                if target:
                    self.write(target, path.read_text())
                path.unlink()
                self.fails("0.44.0.json: a shared note cannot be removed")
                self.git("reset", "-q", "--hard")
                self.git("clean", "-qfd")
        path.unlink()
        self.commit()
        self.fails("cannot be removed")

    def test_tagged_note_is_kept_even_if_the_base_lost_it(self):
        self.share(self.shared())
        self.git("tag", "v0.44.0")
        (self.repo / "docs/upgrades/0.44.0.json").unlink()
        self.commit()
        self.base = self.git("rev-parse", "HEAD")
        self.fails("cannot be removed")

    def test_docs_only_change_cannot_weaken_a_shared_note(self):
        second = {"crate": "baskrel-demo", "file": "0003_more.sql", "effect": "Adds."}
        self.write("crates/baskrel-demo/migrations/0003_more.sql", "SELECT 3;")
        original = self.shared(
            migrations=MIGRATION + [second], status="released",
            api={**CHANGED, "removed": removed("0.43.0")["removed"]},
            behavior={**note()["behavior"], "tax": {"changed": True, "review": "Differs."}},
            rollback={"safe_after_migration": False, "limits": "Restore."})
        self.share(original)
        for text, change in (
            ("list baskrel-demo/0002_next.sql", {"migrations": []}),
            ("list baskrel-demo/0003_more.sql", {"migrations": MIGRATION}),
            ("apply order", {"migrations": [second] + MIGRATION}),
            ("candidate", {"status": "candidate"}),
            ("status cannot go back", {"status": "unreleased"}),
            ('"from" cannot change', {"from": "0.43.1"}),
            ("keep api.changed", {"api": {**original["api"], "changed": []}}),
            ("keep api.removed", {"api": {**original["api"], "removed": []}}),
            ("behavior.tax", {"behavior": note()["behavior"]}),
            ("safe_after_migration", {"rollback": {"safe_after_migration": True, "limits": "None."}}),
        ):
            with self.subTest(change=change):
                self.note({**original, **change})
                self.fails(text)
        self.note({**original, "summary": "Clearer words."})
        self.passes()

    def test_new_note_in_a_docs_only_change_is_held_to_the_same_rules(self):
        for text, value in (
            ("candidate", note(status="candidate")),
            ("newer than the workspace", note("0.44.0")),
            ("only for the workspace version", note("0.42.0", "0.42.0")),
            ('"from" must be 0.43.0', note(source="0.42.0")),
        ):
            with self.subTest(text=text):
                self.note(value)
                self.fails(text)
                (self.repo / f"docs/upgrades/{value['version']}.json").unlink()
        self.note(note())
        self.passes()

    def test_note_migrations_are_real_unique_and_in_order(self):
        self.version("0.44.0")
        self.write(NEXT, "SELECT 2;")
        first = {"crate": "baskrel-demo", "file": "0001_demo.sql", "effect": "First."}
        for text, rows in (
            ("listed twice", MIGRATION * 2),
            ("apply order", MIGRATION + [first]),
            ("is not a migration", [{**first, "file": "../src/lib.rs"}]),
        ):
            with self.subTest(text=text):
                self.note(note("0.44.0", migrations=rows))
                self.fails(text)

    def test_two_migrations_cannot_share_a_sqlx_version(self):
        self.version("0.44.0")
        directory = "crates/baskrel-demo/migrations"
        for names in (
            ("0002_a.sql", "0002_b.sql"),
            ("0002_a.sql", "2_b.sql"),
            ("2_a.sql", "+0002_a.up.sql"),
            ("0002_a.up.sql", "0002_b.up.sql"),
            ("0002_a.down.sql", "02_b.down.sql"),
            ("1_again.sql",),
        ):
            with self.subTest(names=names):
                for name in names:
                    self.write(f"{directory}/{name}", "SELECT 2;")
                self.fails("needs one simple file")
                self.git("clean", "-qfd", directory)

    def test_duplicates_already_shared_fail_a_docs_only_change(self):
        self.write("crates/baskrel-demo/migrations/1_again.sql", "SELECT 1;")
        self.commit()
        self.fails("needs one simple file")

    def test_a_version_is_one_simple_file_or_one_up_and_down_pair(self):
        """Every sequence of up to four types, in filename order and with mixed padding."""
        spec = importlib.util.spec_from_file_location("check_release", SCRIPT)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(self.repo)
        suffixes = {"simple": ".sql", "up": ".up.sql", "down": ".down.sql"}
        directory = self.repo / "crates/baskrel-demo/migrations"
        for size in range(1, 5):
            for kinds in itertools.product(suffixes, repeat=size):
                for numbers in (("2",) * 4, ("0002", "2", "+02", "02")):
                    names = [f"{number}_{letter}{suffixes[kind]}"
                             for number, letter, kind in zip(numbers, "abcd", kinds)]
                    with self.subTest(names=names):
                        for name in names:
                            (directory / name).write_text("SELECT 2;")
                        if sorted(kinds) in (["simple"], ["down", "up"]):
                            module.check_migration_files()
                        else:
                            with self.assertRaisesRegex(SystemExit, "version 2 needs one simple file"):
                                module.check_migration_files()
                        for name in names:
                            (directory / name).unlink()
        # SQLx skips directories, whatever their names.
        (directory / "1_folder.sql").mkdir()
        module.check_migration_files()

    def test_reversible_pairs_and_other_crates_may_reuse_a_number(self):
        self.version("0.44.0")
        rows = []
        for crate, file in (("baskrel-demo", "0002_a.up.sql"), ("baskrel-demo", "0002_a.down.sql"),
                            ("baskrel-other", "0002_a.sql")):
            self.write(f"crates/{crate}/migrations/{file}", "SELECT 2;")
            rows.append({"crate": crate, "file": file, "effect": "Adds."})
        self.note(note("0.44.0", migrations=rows))
        self.passes()

    def test_symlinked_notes_and_migrations_are_rejected(self):
        self.write("elsewhere", json.dumps(note()))
        for name in ("docs/upgrades/0.43.0.json", "crates/baskrel-demo/migrations/0002_link.sql"):
            with self.subTest(name=name):
                link = self.repo / name
                link.parent.mkdir(parents=True, exist_ok=True)
                link.symlink_to(self.repo / "elsewhere")
                self.fails("symlink")
                link.unlink()

    def test_published_example_follows_the_format(self):
        example = ROOT / "docs/upgrades/examples/0.43.0-to-0.44.0.json"
        value = json.loads(example.read_text())
        self.write("docs/upgrades/examples/0.43.0-to-0.44.0.json", example.read_text())
        self.passes()
        self.assertEqual((value["from"], value["version"], value["status"]),
                         ("0.43.0", "0.44.0", "candidate"))


if __name__ == "__main__":
    unittest.main()
