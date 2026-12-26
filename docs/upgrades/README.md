# Upgrade notes

One file per version: `docs/upgrades/X.Y.Z.json`. The rules are in [Decision 012](../decisions/0012-compatibility.md). The [0.43.0 to 0.44.0 example](examples/0.43.0-to-0.44.0.json) describes an unreleased candidate. It is not an upgrade to install.

## Format

All keys are required and no others are allowed. Text must not be blank; write "None" with a reason when nothing applies.

| Key | Value |
| --- | --- |
| `schema` | `1` |
| `version` | `"X.Y.Z"`, matching the workspace version and file name |
| `from` | The previous version. Equals `version` for compatible changes to a version that is still in preparation and has no earlier note |
| `status` | `"unreleased"` while in preparation, `"released"` in the commit to be tagged, `"candidate"` only for examples of work outside the branch |
| `summary` | What changed |
| `api` | `added`: list of text. `changed`: list of `{crate, item, replacement}`. `removed`: list of `{crate, item, replacement, deprecated_in}`, where `deprecated_in` is no newer than `from` |
| `behavior` | `prices`, `tax`, `stock`, `orders`, `reports`, each `{changed, review}`. `changed` is true or false. `review` says what was compared or what a store must check, including changed database views that custom reports read |
| `config` | New or changed settings, environment variables, features and dependencies |
| `migrations` | In the order to apply them: `{crate, file, effect}`. `[]` if none. State any order between crates in `effect` |
| `rollback` | `safe_after_migration` (true or false) and `limits` |
| `actions` | Ordered steps for the store |

Several pull requests can prepare one version. Each adds to the same file.

## Shared notes

Once a note is on the base branch or in the latest tag, every change is checked against it, including a change to documents only. The note cannot be removed, renamed or moved. Its `from` stays, a `released` status stays, and it keeps its migrations in order, its changed and removed API entries, each behaviour marked as changed and an unsafe rollback. Wording and new entries are welcome. To retract a wrong warning, explain it in the review text and leave the warning in place.

A canonical note is never a `candidate`, a symlink or newer than the workspace version, and a new one is only for the workspace version. Its migrations must exist. In each crate, a SQLx version is either one plain `.sql` file or one `.up.sql` with one `.down.sql`. Padding does not make a new version: `2_a.sql` and `0002_b.sql` collide. List both files of a pair under `migrations`, and say in `effect` that the down file is not applied on upgrade.

## Limits of the check

The check finds changed files. It does not read Rust or SQL.

- It asks for a note on any change under `crates/` outside `tests/`, `examples/`, `benches/` and Markdown, and on the root `Cargo.toml`. Comments and internal refactors count too. Inline unit tests count.
- It cannot tell whether a note is complete or true. An unlisted API break, a false "unchanged" or a token edit to an existing note passes. A reviewer must compare the note with the diff.
- It enforces the patch and deprecation rules only for what the note declares. It does not check that `#[deprecated]` shipped.
- It ignores `Cargo.lock`. Stores resolve their own dependencies, and a new dependency release can change their build without any change here.
- A change outside `crates/` and the root manifest that reaches stores is not detected.
- CI reports a failure; only branch protection can block a merge on it. A change to the check or workflow can weaken it.
- It does not compare `added` entries, `actions` or review wording with earlier ones. Older tags than the latest are not read.
- It reads migrations only from each crate's `migrations` directory, where `sqlx::migrate!()` looks by default.
- One push that bumps the version twice fails. Submit each version separately.
- It does not create tags or verify what a tag contains beyond changes made after it.
