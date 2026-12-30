# Update Baskrel

These steps are for store owners, developers and their coding agents. Choose a published release with a matching upgrade note marked released. Stay on your reviewed commit if the note is missing or marked candidate.

## Which version do I install?

Choose a release tag, then resolve it to one full commit. Run `git ls-remote https://github.com/baskrel/baskrel 'refs/tags/vX.Y.Z' 'refs/tags/vX.Y.Z^{}'` with your version. If a line ending in `^{}` appears, use its commit. Otherwise use the other line. No output means the tag does not exist.

Set `rev` to that commit on every Baskrel Core dependency. Update the lockfile and commit it with the manifest. Leave your own crates, forks, rules, templates and data alone. Propose changes to them separately.

## What can a new version break?

During 0.x, a new minor version such as 0.44.0 may break your build or need a migration. A patch such as 0.43.1 removes or changes no public API and adds no migration. A patch can still fix behaviour, so test it. A public API is deprecated for at least one full minor version before removal.

## What must I read before updating?

Read the upgrade note for every version after yours, up to the target. Notes are JSON files in `docs/upgrades` at the target commit. Do not skip any of these:

- Removed and changed APIs, with their replacements.
- Behaviour of prices, tax, stock, orders and reports. A build can pass while a report total changes.
- Configuration.
- Migrations, in the order given.
- Rollback limits.

A coding agent should show you the behaviour review and rollback limits, and get your approval before it applies a migration to real data. If a note is missing, stop.

## How do I try the update safely?

1. Back up your database and keep the current manifest and lockfile.
2. Update and test on a disposable copy that has existing orders.
3. Compare prices, tax, stock, orders and your own report totals before and after.
4. Deploy after the results match what the notes describe.

## Can I go back?

Before a migration, restore the previous manifest and lockfile. After a migration, follow the rollback limits in the note. Older code can refuse an upgraded database. Restoring a backup loses later writes unless you carry them over separately.
