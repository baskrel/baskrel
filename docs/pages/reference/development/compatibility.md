# Release compatibility and upgrade note fields

[Decision 012](https://github.com/baskrel/baskrel/blob/main/docs/decisions/0012-compatibility.md) governs Core’s shared workspace version. Store applications pin their selected Core dependencies to one full revision and commit their own lockfile.

## Version rules during 0.x

| Change | Rule |
| --- | --- |
| Compatible fix | A patch can change behaviour. The note records relevant differences. |
| Public API change or removal | Requires a new minor version. |
| Migration | Requires a new minor version. Older code can refuse a newer schema. |
| Removal after deprecation | The previous version must already contain the deprecation and at least one full minor version must have elapsed. |
| Further shipped change after tagging | A new version is required. |

An item deprecated in 0.44.0 is eligible for removal in 0.45.0. An item deprecated in 0.44.1 first becomes eligible in 0.46.0. The deprecation names the replacement.

## Required note fields

The canonical path is `docs/upgrades/X.Y.Z.json`. The [format](https://github.com/baskrel/baskrel/blob/main/docs/upgrades/README.md) requires every field, forbids additional keys and requires nonblank text.

| Field | Contract |
| --- | --- |
| `schema` | Integer 1. |
| `version` | Version string matching the filename. A new canonical note targets the workspace version. |
| `from` | Previous version. Can equal the current version for compatible changes still in preparation without a prior note. |
| `status` | `unreleased` during preparation or `released` for release. `candidate` is reserved for examples outside canonical notes. |
| `summary` | Description of the changes. |
| `api` | `added` is an array of descriptions. `changed` records `crate`, `item` and `replacement`. `removed` also includes `deprecated_in`. |
| `behavior` | `prices`, `tax`, `stock`, `orders` and `reports`. Each contains a boolean `changed` and a text `review`. |
| `config` | Settings, dependencies, features and environment changes. |
| `migrations` | Ordered objects containing `crate`, `file` and `effect`. Empty array when none apply. |
| `rollback` | Boolean `safe_after_migration` and text `limits`. |
| `actions` | Ordered steps for the consuming store. |

## Shared records

A shared note keeps its path, original `from`, released status, existing migration order, changed and removed APIs, positive change warnings and unsafe rollback warnings. Corrections can clarify warnings in the review. A canonical file cannot be a symlink.

A migration number is unique within its crate. `2_example.sql` and `0002_other.sql` collide. A version consists of one plain SQL file or a matching up/down pair. Both files of a pair appear in the note. The effect explains that the down file is excluded from upgrade execution.

## Checker coverage

[check-release.py](https://github.com/baskrel/baskrel/blob/main/scripts/check-release.py) checks the current tree against the merge base and release history. It includes uncommitted work and untracked non-ignored files. The root manifest and shipped files under `crates/` trigger a note, including internal changes and inline tests. Crate Markdown and separate tests, examples and benches are excluded. A lockfile change alone does not trigger this rule.

A shallow clone fails. A missing base requires the relevant history or another explicit base. Shared note protections still apply to a documentation-only change. The checker cannot infer a missing API declaration from Rust, prove SQL behaviour or judge the accuracy of review prose.

See [Write an upgrade note](../../how-to/development/upgrade-notes.md) and [Compare revisions](../../how-to/development/store-check.md).
