# AGENTS.md

Baskrel Core is a workspace of Rust commerce libraries. Read [CONTRIBUTING.md](CONTRIBUTING.md) before changing it, and the relevant record in [docs/decisions](docs/decisions).

## Updating a store that uses Core

Follow [Update Baskrel](docs/guide/public/update-baskrel.md). In short:

- Resolve the release tag to one full commit and use it for every Core crate. Commit the lockfile.
- Leave the store's own crates, rules, templates and data alone.
- Read every intervening upgrade note. Report behaviour changes and rollback limits, and get approval before migrating real data.
- Do not install a note marked `candidate`.

## Changing Core

- Write the failing test first, then the smallest change that passes. Keep diffs focused.
- A change to shipped source, a crate manifest, a migration or the version updates `docs/upgrades/X.Y.Z.json` in the same pull request. Follow the [format](docs/upgrades/README.md) and [release rules](docs/decisions/0012-compatibility.md).
- Compare the diff with each behaviour area: prices, tax, stock, orders and reports. Include views and columns that store reports read.
- Never edit a shared migration. A removal, API change or migration needs a new minor version.
- Publishing, tagging and releasing need an explicit request. Keep Cargo publishing disabled.
- Use Conventional Commits.

## Checks

- Keep the full test suite, including disposable PostgreSQL tests, within three minutes. Bound generated cases and make failures reproducible.
- Maintain at least 90% workspace line coverage using the [CI badge calculation](.github/workflows/ci.yml) (`cargo llvm-cov`, excluding `tools/`). Check the unrounded percentage.

```sh
python3 -I -B scripts/test_check_release.py
python3 -I -B scripts/check-release.py --base origin/main
```

Then run the [workspace checks](README.md#verify-changes).

## Agent skills

### Issue tracker

Track specs, issues and dependencies in GitHub Issues for `baskrel/baskrel`. See [issue tracker](docs/agents/issue-tracker.md).

### Triage labels

Use separate workflow and scope labels. See [triage labels](docs/agents/triage-labels.md).

### Domain docs

Before exploring Core, read the single-context glossary and relevant decisions. See [domain docs](docs/agents/domain.md).
