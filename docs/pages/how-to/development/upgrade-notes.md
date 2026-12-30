# Document a Core change for the next upgrade

Write an upgrade note when changing shipped source, a crate manifest, a migration or the workspace version. A store maintainer uses it to decide whether to install a version and how to recover if the upgrade fails. To consume an existing release, follow [Upgrade Core](../upgrade.md).

## Identify the version and base

From a full Core clone with tags, compare the branch, staged edits and untracked files.

```sh
base="$(git merge-base origin/main HEAD)"
git diff --stat "$base"
git status --short
git tag --list 'v*' --sort=-v:refname
```

Read the workspace version in `Cargo.toml` and the existing files in [docs/upgrades](https://github.com/baskrel/baskrel/tree/main/docs/upgrades). A tagged version is closed. During 0.x, a migration, public API change or removal needs a new minor version. Check [deprecation timing and shared notes](../../reference/development/compatibility.md) before choosing a target.

## Write one cumulative note

Open `docs/upgrades/X.Y.Z.json` for the workspace version. Add to the existing note if one is already in progress. For a new version, use the previous version as `from`. Use `unreleased` during preparation. Keep illustrative candidates outside the canonical note directory. A file in `examples/` is a format example and cannot authorize installation.

Complete every field in the [note schema](../../reference/development/compatibility.md#required-note-fields). Describe the replacement a store should call, which features it should enable and what to do before restarting workers. Give a reason for each unchanged behaviour area.

## Make the review reproducible

For a hypothetical fix that stops a shelf correction being counted as a sale, compare the [pickup-box case](store-check.md#add-a-shop-specific-case) with both revisions.

| Area | Evidence to record |
| --- | --- |
| Prices | Does the two-box merchandise total still equal $18.00? |
| Tax | Does its 5% test rate still yield $0.90? |
| Stock | Does the correction leave one box on hand with one held? |
| Orders | Do accepted order IDs and saved amounts survive a retry? |
| Reports | Do sales now show exactly two units? Which report view and columns do store queries read? |

Mark each observed behaviour change explicitly. If the correction was already recorded correctly, explain that evidence instead of declaring a change. A new column used by store reports warrants review even if the resulting total is unchanged.

## State migration order and recovery limits

List each new migration file in execution order and explain cross-crate prerequisites. Use a higher sequence number for a new change. Keep shared files byte-for-byte intact. Rehearse on a disposable restored copy and check [both store comparisons](full-year.md) where supported.

Describe whether old binaries can open the upgraded schema. If recovery requires a backup, specify how to pause writers, retain new transactions and reconcile payment activity after the backup point. A down migration alone cannot establish safe rollback. Store owners must approve real-data migrations separately.

## Verify the note

```sh
python3 -I -B scripts/test_check_release.py
python3 -I -B scripts/check-release.py --base origin/main
```

A passing result confirms structural checks. Have a reviewer compare the actual Rust signatures, migration effects, report queries and recorded test outcomes with the note. Keep the note and source change in the same pull request. Release status, tagging and publication require separate authorization.

## Sign an approved release

After release approval, set `tag` to the approved `vX.Y.Z` and `reviewed_commit` to the full reviewed commit ID. Use your configured release signing key. Share its public fingerprint with store maintainers through a trusted channel.

```sh
git tag -s "$tag" "$reviewed_commit" -m "Release $tag"
git verify-tag "$tag"
git rev-parse --verify "$tag^{commit}"
```

Stop if verification fails or the resolved commit differs from the approved ID. Never replace a published tag. Pushing the tag requires release authorization.
