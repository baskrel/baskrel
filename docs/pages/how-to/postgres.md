# Test PostgreSQL adapters

Run the database tests in a Core checkout to verify locking, rollback and retries against a fresh PostgreSQL cluster. You need Bash, stable Rust via rustup, PostgreSQL 15 or newer with server tools, and a non-root account on a Unix system.

## Run the stock workflow

From the Core repository root, run the [database test script](https://github.com/baskrel/baskrel/blob/main/scripts/check-postgres.sh).

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-inventory-postgres --test stock
```

The script starts a private cluster under `/tmp`, uses a Unix socket with TCP disabled, and shuts down and removes the cluster on exit. It clears inherited database settings and supplies its own test URL. **Keep the ignored tests inside this script.** Running them directly can write to whichever database `BASKREL_TEST_DATABASE_URL` names.

Look for these outcomes in the [stock tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-inventory-postgres/tests/stock.rs).

- `competing_checkout_tasks_can_sell_the_last_unit_only_once` passes. Two checkouts cannot both buy the last unit.
- `outer_failure_rolls_back_the_sale_and_allows_the_same_command_to_retry` passes. A failed outer transaction leaves the stock available for a retry.

Confirm that the test binary ran a nonzero number of tests, reported zero failures and exited successfully.

## Check order integration

Run the orders adapter with inventory and payments enabled. Then exercise stores that omit both features.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --all-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features
```

For a change that spans several adapters, run the complete database suite.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh --workspace --all-features
```

## Look up what an adapter creates

The [schema list](../reference/data.md) shows each adapter’s schema, tables and migration ledger.

## Resolve setup failures

If `initdb` or `pg_ctl` is missing, check that you installed the server tools as well as the client. When `pg_config` points to the correct installation, expose its binaries in the current shell.

```sh
export PATH="$(pg_config --bindir):$PATH"
initdb --version
pg_ctl --version
```

If `initdb` reports a shared memory permission error, use an environment that allows a local PostgreSQL server. Leave the test URL under the script’s control.

These tests cover Core’s adapters. Before deploying, exercise your store’s own transaction and retry paths against a disposable database using the [transaction reference](../reference/transactions.md).
