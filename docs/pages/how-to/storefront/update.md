# Update a customized Storefront

Installing a newer CLI changes what it generates. Existing shops keep their catalogue. New projects start empty. Add `--demo` to any `baskrel new` script that needs sample products. Use a fresh project to compare shared files before merging changes. A [Core update](../upgrade.md) is a separate decision.

## Ask your assistant

This needs [guide search](../guide.md). The guide covers Core updates, not the starter's own files.

```text
Search the Baskrel guide for how to update Baskrel. What should I check before changing the Core revision my shop uses?
```

## Record the starting point

1. Check `git status` and commit the shop work you intend to keep. Exclude private exports and `local/`. Record the current branch and commit.
2. Run `baskrel doctor --json`, `cargo +stable test --locked --workspace` and a preview. Record the product count, storage mode and live counts for several SKUs. Include a custom stock rule and a sold-out item. For Compose, record the engine, project name and orders volume. The native preview opens a different history.
3. Stop the server. For Compose, stop the service and back up the PostgreSQL volume separately from the project folder. For native shops, [back up and rehearse recovery](../backup.md). Version control omits the private database.

## Compare a fresh project

Review the new CLI source. From the parent directory use a unique project name.

```sh
cargo +stable install --locked --git https://github.com/baskrel/baskrel-storefront.git baskrel
baskrel new fresh-comparison
```

In your original project, compare shared files in small groups.

```sh
git diff --no-index src ../fresh-comparison/src
git diff --no-index migrations ../fresh-comparison/migrations
git diff --no-index Cargo.toml ../fresh-comparison/Cargo.toml
```

Exit code 1 reports a difference. Investigate errors above 1. Compare tests, fixtures, connector files, the container build and Compose files, and the [ownership table](../../reference/storefront/project.md#file-ownership) too.

## Merge the reviewed changes

Preserve settings, templates, assets, features and private files. Keep the same Compose engine, project name and volume for existing orders. Apply shared changes on a working branch. Check every [custom call site](custom.md). If an applied migration changed, stop and resolve the conflict before running it.

Take compatible Core pins and the matching lockfile together. Check [the upgrade notes](../upgrade.md#review-every-intervening-note) for any Core change. Reapply local path dependencies. Run `cargo +stable check --workspace` after all wiring is in place and inspect the resulting lockfile.

## Compare outcomes

Run the [project checks](https://github.com/baskrel/baskrel-storefront#verify-changes). On a restored development copy, compare counts and custom features using the exact original CSV. Check form fields, receipt rendering and the next restart. If orders appear to be missing, check the catalogue bytes before accepting more orders.

Keep the backup until these checks pass. For rollback, restore source and lockfile together and observe any database limits in the upgrade notes.
