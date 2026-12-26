# Decision 012 · What a release promises

A store should learn what an update changes before it deploys, from the compiler and from the upgrade notes.

## One revision

- A release is a `vX.Y.Z` tag. A store resolves it to one full commit and pins every Core crate it uses to that commit.
- The store commits its manifest and lockfile together. Updating Core never edits the store's own crates.
- All Core crates share the workspace version.

## Versions

- During 0.x, a new minor version may break a store. A patch may not: it removes or changes no public API and adds no migration, because older code rejects a database with a migration it does not know.
- A patch may still fix behaviour. Its notes review behaviour like any other release.
- A public API is deprecated for at least one full minor before removal. Deprecated in 0.44.0, it can go in 0.45.0. Deprecated in 0.44.1, it can go in 0.46.0. Mark it `#[deprecated]` and name the replacement. The version a removal updates `from` must already carry the deprecation.
- A shared migration never changes. This covers migrations in a tag and on the base branch, since stores may pin a revision before a tag exists. Add a higher-numbered migration.
- A tagged version is closed. Further source changes need a new version.

## Upgrade notes

Every change to shipped source, crate manifests, migrations or the version updates `docs/upgrades/X.Y.Z.json` in the same pull request. The [format](../upgrades/README.md) requires removed and changed APIs with replacements, a review of prices, tax, stock, orders and reports, configuration, migrations in order, and rollback limits. A store reads every note between its version and the new one.

## What the check does and does not do

`python3 -I -B scripts/check-release.py --base origin/main` compares the working tree with the common ancestor of the base, and with release tags. CI runs it against the pull request base, or the previous commit on a push to `main`. It works with no tags. See its [limits](../upgrades/README.md#limits-of-the-check).
