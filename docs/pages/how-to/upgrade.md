# Upgrade Baskrel Core safely

Use this procedure for a store that pins Core crates in Cargo. Keep a copy of the current manifest, lockfile and deployed revision. Work on a branch and keep store-specific crates, rules, templates and data unchanged.

## Ask your assistant

With [guide search](guide.md) connected, an assistant can read the upgrade instructions to you. It reads documentation only and cannot upgrade your store.

```text
Read the Baskrel guide page about updating and list what I must check before installing a release.
```

## Resolve the release tag

In a trusted Core clone, fetch the chosen tag from the official repository. Replace the example tag with your target.

```sh
tag=v0.44.0
git fetch https://github.com/baskrel/baskrel.git "refs/tags/$tag:refs/tags/$tag"
target=$(git rev-parse --verify "$tag^{commit}")
printf '%s\n' "$target"
git show "$target:docs/upgrades/${tag#v}.json"
```

Stop if fetching or resolving the tag fails. Keep the full commit ID. For `v0.44.0`, it is `6d394cfef7931199990e864eaaa8e14f0d8ed193`.

The historical `v0.44.0` tag is unsigned. For subsequent releases, run `git verify-tag "$tag"` and check the signer against the maintainer key you trust before updating Cargo. Stop if the signature is missing, invalid or from an unexpected key.

## Review every intervening note

Follow each note’s `from` field back to the installed version. Read the notes at the target commit in oldest-first order. Stop if a note is missing, the chain breaks or the release status is unclear. **Never install a candidate.**

Record the API replacements, required configuration, affected adapters, ordered migrations and rollback limits. Compare prices, tax, stock, orders and reports, including the views and columns your reports read. Even a patch can change results.

For example, the [0.44.0 release note](https://github.com/baskrel/baskrel/blob/v0.44.0/docs/upgrades/0.44.0.json) flags changes to stock, orders and reports. Stores with gift cards must drain older readers and writers before the multi-card migration. Older payment workers also need to stop before migration. The note marks rollback after migration unsafe.

## Compare both revisions

From a Core checkout containing both trusted commits, set `old` to the full Core commit in the store’s existing lockfile. Run the synthetic store comparison with stable Rust, Bash and PostgreSQL 15+ server tools available to a non-root user.

```sh
old=REPLACE_WITH_INSTALLED_COMMIT
scripts/check-store.sh "$old" "$target"
```

The [store check](https://github.com/baskrel/baskrel/blob/main/tools/store-check/README.md) executes both revisions. It compares fresh and migrated data and retries previously recorded commands. Exit code 0 means no unexpected differences. Investigate differences or replay effects on 1. On 2 the comparison could not run.

In the store’s manifest, set every Core `rev` to the same target commit. Keep the existing features. Resolve dependencies, inspect the diff and run the store’s tests in an isolated environment.

```sh
cargo +stable check
git diff -- Cargo.toml Cargo.lock
cargo +stable test --locked
```

Rehearse the listed migrations on a disposable copy with existing orders. Verify the store’s own reports and workflows against the pre-upgrade results. Commit the reviewed manifest and lockfile together.

## Plan deployment and rollback

Share the behaviour changes and rollback limits with the store owner. **Get approval before migrating real data.** Back up the database, verify that the backup can be restored and follow each note’s ordered actions for stopping workers, migrating and restarting compatible services.

Before migration, the old code and lockfile can be restored. After migration, check the applicable rollback limits first. Older binaries may reject the schema or misread new records. If rollback requires restoring a backup, account for every later write separately or those changes will be lost.

See the [compatibility rules](https://github.com/baskrel/baskrel/blob/main/docs/decisions/0012-compatibility.md).
