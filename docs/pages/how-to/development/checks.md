# Run the Core checks locally

Run these commands from a Baskrel Core checkout as a non-root user. Use a full Git history with the pull request base and release tags, Python 3.9 or newer for the release and guide scripts, stable Rust through rustup, Bash and PostgreSQL 15 or newer with server tools. The documentation build requires Python 3.11 or newer.

## Check release rules and public guides

```sh
python3 -I -B scripts/test_check_release.py
python3 -I -B scripts/check-release.py --base origin/main
python3 -I -B tools/guide-mcp/test_guide.py
python3 -I -B tools/guide-mcp/guide.py --export-public > /dev/null
python3 -I -B tools/guide-mcp/guide.py --internal < /dev/null
```

Run each step only after the previous one succeeds. Replace `origin/main` with the trusted base commit when reproducing a specific CI run. The release checker reports whether it found a matching note or a docs-only change. An unresolved base or missing note needs investigation before continuing. See [the compatibility contract](../../reference/development/compatibility.md).

The export check validates the reviewed public collection. The internal command opens a separate snapshot and exits on end of input. Keep its content private.

## Check Rust and optional features

```sh
rustup toolchain install stable --profile minimal --component clippy,rustfmt
cargo +stable fmt --all -- --check
cargo +stable clippy --workspace --all-targets --locked -- -D warnings
cargo +stable clippy --locked --lib -p baskrel-values -p baskrel-pricing -p baskrel-tax \
  -p baskrel-cart -p baskrel-coupons -p baskrel-orders -- -D clippy::float_arithmetic -D clippy::float_cmp
cargo +stable test --workspace --locked
cargo +stable test --locked -p baskrel-catalog --example channel_availability
cargo +stable test --locked -p baskrel-mcp --all-features
cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings
```

If the lockfile is out of date, check whether your manifest change was intentional. Resolve and inspect the resulting lockfile before repeating the locked commands. A passing default build alone leaves optional features unchecked.

The monetary crates also reject floating-point arithmetic and comparisons flagged by Clippy. For tax or value changes, [run the partial credit check](https://github.com/baskrel/baskrel/blob/main/fuzz/README.md) with the same settings as CI. The weekly job and relevant pull requests use 10,000 libFuzzer runs with seed 42. Short inputs may skip the assertions, and an existing local corpus can change the cases. Replay a saved input to reproduce a specific failure.

For grouped catalogue changes, run the [grouped catalogue fuzz check](https://github.com/baskrel/baskrel/blob/main/fuzz/README.md#grouped-catalogue). Relevant pull requests use 10,000 runs; weekly and manual campaigns use 1,000,000. Both use seed 9159 and an eight-byte input limit. The ordinary grouped property test runs separately on stable Rust. Replay and minimize any failing artifact before retaining it as a regression test.

For grouped return changes, run the [grouped credit checks](https://github.com/baskrel/baskrel/blob/main/fuzz/README.md#grouped-credits) with seed 1652027. The isolated target checks allocation decisions. The disposable PostgreSQL tests also check retries, competing returns and rollback.

## Exercise the database paths

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh --workspace --all-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features
```

Expect a temporary cluster to start, ignored database tests to run and the server to stop. The second command covers orders without the optional inventory or payment connections. Use [the database runner](../postgres.md) for focused failures. Running ignored tests directly risks writing to a configured database.

## Check a documentation change

With a Python 3.11+ interpreter available as `python3`, create a dedicated environment. Use a clean checkout for a release build so the generated API directory contains only the intended workspace docs.

```sh
python3 -m venv target/docs-env
target/docs-env/bin/python -m pip install --require-hashes -r docs/requirements.txt
PATH="$PWD/target/docs-env/bin:$PATH" scripts/build-docs.sh
```

The script runs a strict Zensical build, generates Rustdoc for the workspace libraries and checks package links from the [crate index](../../reference/crates.md). Inspect the generated `target/docs-pages/` output. The [Pages workflow](https://github.com/baskrel/baskrel/blob/main/.github/workflows/pages.yml) handles publication separately.

## Check an MCP upload integration

For a change to the upload example, use a trusted local Codex executable supporting the app-server calls in the [optional probe](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mcp/UPLOADS.md#optional-offline-verification-with-codex). Set `CODEX_BIN` to its absolute path first.

```sh
cargo +stable build --locked -p baskrel-mcp --features uploads --example codex-upload
python3 -I -B scripts/check-codex-upload.py --codex "$CODEX_BIN" \
  --server "${CARGO_TARGET_DIR:-target}/debug/examples/codex-upload"
```

The probe uses a temporary home and a synthetic PNG. Expect one staged asset and a rejected second use of the same handle. An unsupported app-server call means this integration remains unverified.

## Interpret CI coverage

The [coverage job](https://github.com/baskrel/baskrel/blob/main/.github/workflows/ci.yml) separately runs Nextest and the database suites with LLVM coverage. It excludes the tools directory from the report and requires at least 90% line coverage. A local unit-test pass does not measure that threshold.

For cross-version changes, also run the [baseline comparison](store-check.md) and [full-year replay](full-year.md). They build committed revisions, so run them after committing the work you want to compare.
