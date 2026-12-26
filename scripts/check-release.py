"""Require upgrade notes for source, manifest, migration and version changes.

The rules are in docs/decisions/0012-compatibility.md and the note format is in
docs/upgrades/README.md. Works before the first release tag. It does not read
Rust, so it cannot tell whether a note names every API change.
"""
import argparse
import json
from pathlib import Path, PurePosixPath
import re
import subprocess

NOTES = Path("docs/upgrades")
AREAS = ("prices", "tax", "stock", "orders", "reports")


def git(*args):
    return subprocess.check_output(["git", *args], text=True, stderr=subprocess.PIPE)


def parse(version):
    match = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)", str(version))
    if not match:
        raise ValueError(f"{version!r} is not an X.Y.Z version")
    return tuple(map(int, match.groups()))


def workspace_version(manifest):
    match = re.search(r'^version = "([^"]+)"$', manifest, re.M)
    if not match:
        raise SystemExit("Cargo.toml has no workspace version")
    return match[1]


def show(ref, path):
    """Read a file at a commit, or None if it was not there."""
    if not git("ls-tree", "--name-only", ref, "--", str(path)).strip():
        return None
    return git("show", f"{ref}:{path}")


def changes(ref):
    """Map each path that differs from ref, including uncommitted work, to its status."""
    fields = git("diff", "--name-status", "--no-renames", "-z", ref, "--").split("\0")[:-1]
    found = dict(zip(fields[1::2], fields[::2]))
    for name in git("ls-files", "--others", "--exclude-standard", "-z").split("\0")[:-1]:
        found[name] = "A"
    return found


def shipped(name):
    """Whether a change to this file can reach an application that uses Core."""
    parts = PurePosixPath(name).parts
    if name == "Cargo.toml":
        return True
    return (parts[0] == "crates" and not name.endswith(".md")
            and not (len(parts) > 3 and parts[2] in ("tests", "examples", "benches")))


def migration(name):
    """Return (crate, file, number) for a path that SQLx reads as a migration."""
    match = re.fullmatch(r"crates/([^/]+)/migrations/(([+-]?[0-9]+)_[^/]*\.sql)", name)
    return match and (match[1], match[2], int(match[3]))


def added_migrations(ref):
    """Reject edits to migrations that ref already has. Return the new ones."""
    latest = {}
    for name in git("ls-tree", "-r", "--name-only", "-z", ref).split("\0"):
        if found := migration(name):
            latest[found[0]] = max(latest.get(found[0], 0), found[2])
    added = set()
    for name, status in changes(ref).items():
        if found := migration(name):
            crate, file, number = found
            if status != "A":
                raise SystemExit(f"{name}: already shared at {ref[:12]}. Restore it and add a new migration.")
            if number <= latest.get(crate, 0):
                raise SystemExit(f"{name}: number it after the migrations at {ref[:12]}.")
            added.add((crate, file))
    return added


def check_migration_files():
    """Each SQLx version in a crate is one simple file or one up and down pair."""
    versions = {}
    for path in sorted(Path("crates").glob("*/migrations/*")):
        found = migration(path.as_posix())
        if not found:
            continue
        if path.is_symlink() or path.parent.is_symlink():
            raise SystemExit(f"{path}: a migration cannot be a symlink")
        if not path.is_file():  # SQLx skips directories.
            continue
        crate, file, number = found
        # The same suffixes SQLx uses to choose a migration type.
        kind = "up" if file.endswith(".up.sql") else "down" if file.endswith(".down.sql") else "simple"
        versions.setdefault((crate, number), []).append((kind, file))
    for (crate, number), files in versions.items():
        if sorted(kind for kind, _ in files) not in (["simple"], ["down", "up"]):
            names = ", ".join(file for _, file in files)
            raise SystemExit(f"crates/{crate}/migrations: version {number} needs one simple file "
                             f"or one .up.sql and .down.sql pair, found {names}")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def fields(value, names, where):
    require(isinstance(value, dict) and set(value) == set(names.split()),
            f"{where} needs exactly: {names}")


def text(value, where):
    require(isinstance(value, str) and value.strip(), f"{where} needs text")


def rows(value, names, where):
    require(isinstance(value, list), f"{where} must be a list")
    for row in value:
        fields(row, names, where)
        for name in names.split():
            text(row[name], f"{where}.{name}")


def validate(note):
    fields(note, "schema version from status summary api behavior config migrations rollback actions",
           "The note")
    require(type(note["schema"]) is int and note["schema"] == 1, "schema must be 1")
    version, source = parse(note["version"]), parse(note["from"])
    require(source <= version, '"from" is newer than "version"')
    require(note["status"] in ("unreleased", "released", "candidate"),
            "status must be unreleased, released or candidate")
    text(note["summary"], "summary")
    text(note["config"], "config")

    api = note["api"]
    fields(api, "added changed removed", "api")
    require(isinstance(api["added"], list), "api.added must be a list")
    for item in api["added"]:
        text(item, "api.added")
    rows(api["changed"], "crate item replacement", "api.changed")
    rows(api["removed"], "crate item replacement deprecated_in", "api.removed")

    fields(note["behavior"], " ".join(AREAS), "behavior")
    for area in AREAS:
        fields(note["behavior"][area], "changed review", f"behavior.{area}")
        require(isinstance(note["behavior"][area]["changed"], bool),
                f"behavior.{area}.changed must be true or false")
        text(note["behavior"][area]["review"], f"behavior.{area}.review")

    rows(note["migrations"], "crate file effect", "migrations")
    fields(note["rollback"], "safe_after_migration limits", "rollback")
    require(isinstance(note["rollback"]["safe_after_migration"], bool),
            "rollback.safe_after_migration must be true or false")
    text(note["rollback"]["limits"], "rollback.limits")
    require(isinstance(note["actions"], list) and note["actions"], "actions needs at least one step")
    for action in note["actions"]:
        text(action, "actions")

    if source[:2] == version[:2]:
        require(not (api["changed"] or api["removed"] or note["migrations"]),
                "A change, removal or migration needs a new minor version")
    for item in api["removed"]:
        # Deprecated in X.Y.0 covers minor Y. A later patch first covers minor Y+1.
        major, minor, patch = parse(item["deprecated_in"])
        require(version[:2] >= (major, minor + (1 if patch == 0 else 2)),
                f"{item['item']} must stay deprecated for one full minor before removal")
        require((major, minor, patch) <= source,
                f'{item["item"]} has a deprecated_in newer than "from"')


def read_note(path):
    if path.is_symlink():
        raise SystemExit(f"{path}: a note cannot be a symlink")
    try:
        note = json.loads(path.read_text())
        validate(note)
        if path.parent == NOTES:
            require(path.stem == note["version"], "The file name must match its version")
    except ValueError as error:
        raise SystemExit(f"{path}: {error}")
    return note


def listed(note):
    return [(row["crate"], row["file"]) for row in note["migrations"]]


def check_canonical(path, note, version):
    """Rules for every docs/upgrades/X.Y.Z.json, whether or not this change edits it."""
    if note["status"] == "candidate":
        raise SystemExit(f"{path}: a candidate note describes work outside this branch")
    if parse(note["version"]) > parse(version):
        raise SystemExit(f"{path}: newer than the workspace version {version}")
    last, seen = {}, set()
    for crate, file in listed(note):
        name = f"crates/{crate}/migrations/{file}"
        found = migration(name)
        if not found:
            raise SystemExit(f"{path}: {name} is not a migration")
        if not Path(name).is_file():
            raise SystemExit(f"{path}: {crate}/{file} does not exist")
        if (crate, file) in seen:
            raise SystemExit(f"{path}: {crate}/{file} is listed twice")
        if found[2] < last.get(crate, found[2]):
            raise SystemExit(f"{path}: list {crate} migrations in apply order")
        seen.add((crate, file))
        last[crate] = found[2]


def check_kept(ref, notes):
    """A note that ref has can gain entries and clearer wording, but not lose warnings."""
    for name in git("ls-tree", "--name-only", "-z", ref, "--", f"{NOTES}/").split("\0")[:-1]:
        path = Path(name)
        if path.suffix != ".json":
            continue
        if path not in notes:
            raise SystemExit(f"{path}: a shared note cannot be removed or renamed")
        old, new = json.loads(show(ref, path)), notes[path]
        if new["from"] != old["from"]:
            raise SystemExit(f'{path}: "from" cannot change')
        if old["status"] == "released" and new["status"] != "released":
            raise SystemExit(f"{path}: status cannot go back from released")
        remaining = iter(listed(new))
        for crate, file in listed(old):
            if (crate, file) not in remaining:
                raise SystemExit(f"{path}: list {crate}/{file} under migrations; "
                                 "earlier entries stay, in apply order")
        for kind in ("changed", "removed"):
            kept = {(row["crate"], row["item"]) for row in new["api"][kind]}
            for row in old["api"][kind]:
                if (row["crate"], row["item"]) not in kept:
                    raise SystemExit(f"{path}: keep api.{kind} entry {row['crate']} {row['item']}")
        for area in AREAS:
            if old["behavior"][area]["changed"] and not new["behavior"][area]["changed"]:
                raise SystemExit(f"{path}: behavior.{area} was already declared changed")
        if not old["rollback"]["safe_after_migration"] and new["rollback"]["safe_after_migration"]:
            raise SystemExit(f"{path}: rollback.safe_after_migration was already false")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--base", default="origin/main",
                     help="Commit or branch that the change starts from (default: origin/main)")
    base = cli.parse_args().base

    # A shallow clone can hide tags and the common ancestor.
    if git("rev-parse", "--is-shallow-repository").strip() != "false":
        raise SystemExit("Shallow clone. Fetch the full history and tags first.")
    try:
        base = git("merge-base", base, "HEAD").strip()
    except subprocess.CalledProcessError:
        raise SystemExit(f"Cannot compare with {base}. Fetch it or pass --base.")

    notes = {path: read_note(path) for path in sorted(NOTES.rglob("*.json"))}
    version = workspace_version(Path("Cargo.toml").read_text())
    before = workspace_version(show(base, "Cargo.toml") or "")
    tags = [tag for tag in git("tag", "--merged", "HEAD").splitlines()
            if re.fullmatch(r"v\d+\.\d+\.\d+", tag)]
    latest = max(tags, key=lambda tag: parse(tag[1:]), default=None)
    newest = max([before, *([latest[1:]] if latest else [])], key=parse)
    if parse(version) < parse(newest):
        raise SystemExit(f"The workspace version is older than {newest}")

    check_migration_files()
    added = added_migrations(base)
    if latest:
        added_migrations(f"refs/tags/{latest}")
    # Note integrity applies to every change, including one that only edits documents.
    canonical = {path: note for path, note in notes.items() if path.parent == NOTES}
    for path, note in canonical.items():
        check_canonical(path, note, version)
    check_kept(base, canonical)
    if latest:
        check_kept(f"refs/tags/{latest}", canonical)
    tag = f"v{version}"
    if tag in tags and any(map(shipped, changes(f"refs/tags/{tag}"))):
        raise SystemExit(f"{tag} is already tagged. Choose a new version for these changes.")

    changed = changes(base)
    current = NOTES / f"{version}.json"
    for path, note in canonical.items():
        if path != current and show(base, path) is None:
            raise SystemExit(f"{path}: add a note only for the workspace version {version}")
    needed = version != before or any(map(shipped, changed))
    if needed and (str(current) not in changed or current not in notes):
        raise SystemExit(f"Add or update {current} for this change. See {NOTES}/README.md.")

    if str(current) in changed and current in notes:
        earlier = show(base, current)
        source = before if version != before else json.loads(earlier)["from"] if earlier else version
        if notes[current]["from"] != source:
            raise SystemExit(f'{current}: "from" must be {source}')
    for crate, file in sorted(added - set(listed(notes[current])) if needed else []):
        raise SystemExit(f"{current}: list {crate}/{file} under migrations, in the order to apply it")

    if not needed:
        return print("No source, manifest, migration or version change. Upgrade notes are intact.")
    print(f"{current} accompanies this change. A reviewer still has to check what it says.")


if __name__ == "__main__":
    main()
