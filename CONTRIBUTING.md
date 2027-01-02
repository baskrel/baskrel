# Contributing to Baskrel Core

Start with a concrete workflow and the smallest crate that can support it. Describe the expected result, a failure case and how you will verify both. Use fictional examples. For confidential reports, follow [the security policy](SECURITY.md).

For a pull request, fork [baskrel/baskrel](https://github.com/baskrel/baskrel), create a branch from the latest `main` and submit the change against `main`. CI runs for pull requests.

1. Reproduce the behaviour in a failing test. Cover a meaningful boundary such as a duplicate command, a stale observation or a denied action. Run the focused test first.
2. Make the smallest change that passes. Keep pricing and business rules in Rust. Separate transport and persistence from domain decisions. Keep store policies, credentials, data and provider integrations in the application.
3. Run the [workspace checks](README.md#verify-changes). Exercise the consuming workflow with synthetic inputs. Use disposable databases. Never attach real receipts, exports, logs, private links or access tokens.
4. Update the relevant guide, examples and tool descriptions. For a new public workflow, include a question a user can ask and verify it through [guide search and read](tools/guide-mcp/README.md). Document migration steps and compatibility risks. Changes to shipped source, manifests, migrations or the version also need an [upgrade note](docs/upgrades/README.md).
5. Use Conventional Commits and open a pull request describing the workflow, tests and remaining limitations. Link the issue and explain any changes to rounding, permissions or replay handling.

Keep Cargo registry publishing disabled. Source contributions should exclude build artifacts and bundled third-party code.

For grouped catalogue or credit arithmetic changes, see the isolated [fuzz checks](fuzz/README.md) for bounded runs and failure replay.

## Verify a committed change

Before review, use a clean, trusted, non-shallow Core checkout with the base history and release tags available. Run as a non-root Unix user with Git, tar, Bash, Python 3.11+, PostgreSQL 15+ server tools and the activated [documentation environment](#preview-the-documentation). Put `initdb` and `pg_ctl` on PATH or provide `pg_config`. Install stable and nightly with rustup, then prepare the checks:

```sh
rustup component add --toolchain stable clippy rustfmt llvm-tools-preview
cargo +stable install --locked cargo-llvm-cov cargo-nextest
cargo +nightly install --locked cargo-fuzz --version 0.13.2
python3 -I -B scripts/verify.py --full --base origin/main
```

Run from the Core root. `origin/main` is the default; pass `--base` with a reviewed full commit to repeat a comparison. Allow dependency downloads or populate Cargo's cache first. Set `TMPDIR` outside both checkouts on a volume with space for several clean builds. Stop other test and coverage jobs first. The command locks this runner against concurrent invocations, not other clones or manual jobs.

For a change spanning the [picker and Core](#compare-the-grouped-product-picker-with-core), append **all four** options from the example below to `--full`. Use this checkout and its reviewed HEAD for `--core` and `--core-commit`, not the older standalone example pin. Without those options, `picker` is null and no consumer checkout is read.

Expect progress and a private directory path on stderr, and JSON on stdout and in that directory's `report.json`. Check `passed`, `revision`, resolved `base` and each step's status and seconds. A successful run includes release and guide checks, runner tests, formatting, Clippy, the catalogue example, MCP, the timed suite, coverage, strict site and API checks and four seeded [10,000-run fuzz checks](fuzz/README.md).

- `suite.seconds` sums the warm workspace and two successive disposable PostgreSQL runs (all features, then orders without defaults). Exactly 180 seconds passes. Compilation warm-up, instrumentation and fuzzing are separate. Retry on an idle machine if the suite exceeds its budget.
- `coverage` gives covered lines, total `count` and percentage from the separate CI-style nextest and PostgreSQL run excluding `tools/`. The counts must reach 90% without rounding. Check for missing tests rather than relying on the badge display.
- Invalid command syntax prints usage instead of JSON. An unresolved base, mismatched Core pin, busy lock or `TMPDIR` resolving inside either selected checkout fails before directory creation: read JSON from stdout only. The runner ignores inherited `GIT_*` variables and checks the checkout containing the script. Use `git status --short --untracked-files=all` to see untracked files even if your settings hide them.
- On a reported failure, inspect `failed_step`, `error` and the matching `.log` if present. Later checks did not run. Resolve missing tools, dirty inputs or stale pins and rerun. Failed runs retain the archived Core builds and any fuzz artifacts for replay; remove only that run's directory when finished. Successful runs keep reports and logs but discard builds. Treat logs as private.
- The optional picker builds against both live checkouts in its own temporary workspace, which it removes even on failure. Inspect `picker.log` and rerun `scripts/check-picker.py` as below with the same paths and pins.

This checks contributor tooling and synthetic scenarios, not a running store, Storefront CLI tutorials, release approval or deployment. CI remains authoritative.

## Compare the Grouped Product picker with Core

Run this extra comparison when a change crosses the optional Storefront picker and Core's composition, cart or checkout interfaces. For Core alone, start with the [workspace checks](README.md#verify-changes) and [grouped regression tests](fuzz/README.md).

Use a non-root Unix account, Python 3.9+, Git, stable Rust through rustup and PostgreSQL 15+ server tools (`initdb` and `pg_ctl` on PATH or available through `pg_config`). Cargo needs the locked registry dependencies in its cache or access to fetch them. Use two trusted, clean checkout roots. Storefront must include `custom/grouped-picker` with independent occurrences; Core must include the grouped checkout example and test seed. Keep both checkouts unchanged throughout the run.

From the Core checkout containing the runner, replace the paths and expected commits below with the pair under review. The example pins identify one compatible pair; the Core input can predate the runner. Use full IDs from the review, not branch names or IDs calculated from whatever is currently checked out.

```sh
python3 -I -B scripts/check-picker.py \
  --core /absolute/path/to/core \
  --core-commit c0dbf85d34c94adbadbd767a5faa161d38d420da \
  --storefront /absolute/path/to/storefront \
  --storefront-commit b9659e3551a85072cc587f329acad96ab2548947
```

Expect both IDs, a picker result, a PostgreSQL result and `Picker comparison passed`. Record the runner revision too. The [fixture](scripts/picker/main.rs) sends forms through Axum in process. It checks two sessions, edits that swap nested finishes, a changed offer revision at 100 CAD cents and a rise to 110. Neither stale acceptance may edit the cart. After fresh acceptance, two different recipes and a loose item total 270 cents. A competing hold forces a shortage; releasing it permits checkout. A retry after the catalogue entry is paused must preserve both recipes without a second hold.

The runner uses a temporary Cargo workspace and target outside both inputs, a fresh database and a private Unix socket under `/tmp`. Set `TMPDIR` outside the checkouts with space for a clean build. Do not supply a database URL. The synthetic host uses in-memory sessions, single-use review tokens and fictional stock. It does not exercise browser JavaScript, authentication, payments, production wiring or concurrent store updates.

- For a pin or dirty-checkout error, inspect `git status --short` and `git rev-parse HEAD` in each input. Use a separate clean checkout rather than discarding local work.
- For a lock or source error, check the selected revisions against [the fixture manifest](scripts/picker/manifest.in) and its [lock](scripts/picker/lock.in). A dependency or Core version change may require a reviewed fixture lock update. Never change a store pin to make the comparison pass.
- Run `python3 -I -B scripts/test_check_picker.py` to check rejected IDs and cluster cleanup on a failed comparison. For a failing scenario, rerun the same pair and inspect the first failing assertion. See the [design](docs/superpowers/specs/2027-01-02-contributor-verification-design.md) for the boundaries of these checks.

## Keep Storefront instructions current

Use [Start here](docs/pages/how-to/storefront/start.md) for setup choices and the [CLI reference](docs/pages/reference/storefront.md) for defaults. Link to those pages from shorter guides. When a workflow changes, review the Storefront README and agent instructions, the landing page, the public MCP guide and the affected tutorials together.

The [reviewed version](docs/pages/reference/storefront.md#reviewed-version) pins the source and agent guides for the published examples. For a sibling checkout, inspect the reviewed files directly without switching branches.

```sh
revision=14d0cdca3d2410244bca402a3636b121f2af8047
git -C ../baskrel-storefront show "${revision}:AGENTS.md"
git -C ../baskrel-storefront show "${revision}:cli/shop-AGENTS.md"
git -C ../baskrel-storefront show "${revision}:cli/src/project.rs"
git -C ../baskrel-storefront show "${revision}:src/web.rs"
git -C ../baskrel-storefront show "${revision}:compose.yaml"
git -C ../baskrel-storefront show "${revision}:mcp/assistant.mjs"
```

Update the pinned links together after verifying a new revision. With the Storefront CLI on your path, run `python3 -I -B scripts/check-storefront-docs.py`. The check uses CLI examples from the README, Getting Started, and the pickup and import tutorials to create temporary shops, verify checkout and confirm a dry run leaves the shop empty. It opens no HTTP port. For coordinated changes, build the sibling Storefront CLI and put its `cli/target/debug` directory first on your path. Merge the Storefront change first so the documented Git install works.

The Storefront tutorials workflow checks changes to these guides and runs weekly against the current public CLI. It covers the creation and import steps. Review prose, container commands and browser steps separately.

## Review documentation on local commits

The optional [Git hook](scripts/reference-transaction) runs a read-only Codex subagent for each newly reachable commit on a local branch or detached HEAD. It needs Python 3, a signed-in Codex CLI with subagent support and the skill at `~/.codex/skills/documentation-writer/SKILL.md`. The review sends repository context to Codex. Use it only in a checkout approved for that service.

From the Core root, check `git config --get core.hooksPath` first. If you use custom hooks or already have a reference transaction hook, integrate the script with that setup. For a standard clone with no existing hook, run

```sh
python3 -I -B scripts/test_doc_hook.py
hook="$(git rev-parse --git-path hooks/reference-transaction)"
test ! -e "$hook" && install -m 755 scripts/reference-transaction "$hook"
```

To cover a sibling Storefront clone, repeat the installation from Core using `git -C ../baskrel-storefront rev-parse --path-format=absolute --git-path hooks/reference-transaction` for the destination. Each installation is a local copy. Review changes to the script before replacing an installed copy.

A missing reviewer, a timeout after five minutes per commit or a requested change blocks the reference update. Address the findings and retry the commit. Approvals appear in `git rev-parse --git-path documentation-reviews.jsonl`’s output path with the commit ID, skill digest, Codex session and verdict. The hook skips commits already reachable through other refs, including fetched branches. It runs locally and does not enforce server policy.

## Preview the documentation

Write public pages in [docs/pages](docs/pages/index.md) and register them in [zensical.toml](zensical.toml). Use a tutorial for a guided lesson, a how-to guide for a task, reference for exact contracts and explanation for design decisions. Keep private notes outside the published directory. The [MCP guide](tools/guide-mcp/README.md) has its own reviewed collection.

You need Bash, Python 3.11+ and stable Rust installed through rustup. From the repository root, build the site and check its links in a separate Python environment.

```sh
python3 -m venv target/docs-env
target/docs-env/bin/python -m pip install -r docs/requirements.txt
source target/docs-env/bin/activate
scripts/build-docs.sh
python3 -m http.server 8000 --bind 127.0.0.1 --directory target/docs-pages
```

Open `http://127.0.0.1:8000/`. The full build includes all Core libraries with every feature enabled. Add each new crate to the [API directory](docs/pages/reference/crates.md). For live Markdown edits alone, use `zensical serve` and rerun the full build before checking Rustdoc links. Check the changed page in the navigation and search, then follow its steps with disposable data. The [Pages workflow](.github/workflows/pages.yml) builds documentation pull requests and deploys the generated site from `main`. The separate `site/` directory belongs to baskrel.com.
