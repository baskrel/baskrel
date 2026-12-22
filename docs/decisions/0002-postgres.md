# Decision 002 · Optional PostgreSQL adapters

The [transaction helper](../../crates/baskrel-postgres/src/lib.rs) lets an application combine writes from several adapters in one transaction.

**One database per store and one transaction per local command.** A store chooses its domain crates and adapters at build time. The application owns the pool, credentials, grants, customer data, external integrations and the mapping between order lines and physical stock. The domain crates can run without SQLx. There is no runtime plugin system.

## Installation

Run each selected adapter's embedded migrations on a dedicated migration connection. Each owns its schema and migration ledger. Run the store's linking migrations last. A store using only orders can omit inventory and payments. A store recording confirmed payment allocations enables the orders adapter's `payments` feature and also runs the payments migrations. Keep that feature enabled when reading orders with payment history. The migrations create new tables. They do not import or transfer older store data.

## Command protocol

1. Authenticate and authorize in the application. Supply stable internal IDs, a verified currency code, integer stock units and trusted timestamps. Order and command IDs are positive signed 64-bit integers. Order line IDs and payment references retain the full unsigned 64-bit range. Use the same acceptance stamp on retry.
2. Call `baskrel_postgres::transaction`. Pass its borrowed transaction to the selected adapters. Propagate every error. Lock the order first, then the reservation, then the affected balances in key order. Use a fresh statement after lock acquisition under read committed isolation. Wait for explicit rollback before returning a rejection.
3. Store the accepted quote and immutable charge snapshots. Exact amounts use scaled integers, including decimal integer columns for values beyond bigint. Append ordered commands and resulting totals. To load, replay the original terms and committed actions through Rust and verify sequence and monetary totals. Preserve the original components and rounding policy when changing the domain in future releases.
4. Commands are unique within their order or reservation. Check the exact actor, action and expected order version before returning an old receipt. The first recording time stays in history. The application must check that all participating receipts agree on whether this was a retry. After a lost acknowledgement, retry the same command under current permissions.
5. Payment events describe confirmed facts only. The store maps each provider reference into a unique local ID. The order ledger checks the current balance. The payment adapter locks the original capture and verifies the remaining refundable amount in Rust. Keep gateway calls outside transactions and reconcile uncertain outcomes before retrying them.

## Execution boundary

Keep business decisions in Rust. PostgreSQL stores facts and supplies relational constraints, atomicity and locking. Do not implement business workflows in triggers or stored procedures. Use a restricted non-owner runtime role. Keep migrations and schema ownership separate from runtime grants.

There is no message bus. Local consistency uses direct Rust calls. For future external delivery, consider a transactional outbox written with the command and consumed after commit by an idempotent Rust worker. No publisher, worker or broker is part of this release.

## Verification

Run `scripts/check-postgres.sh --workspace --all-features` and `scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features` with local PostgreSQL server binaries. Both create fresh clusters on private Unix sockets. See the [order recovery](../../crates/baskrel-orders-postgres/tests/orders.rs), [inventory](../../crates/baskrel-inventory-postgres/tests/stock.rs) and [payment](../../crates/baskrel-payments-postgres/tests/confirmed.rs) tests.
