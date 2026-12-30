# Transactions and retries

A local order command can change several records in one PostgreSQL transaction. The store owns the connection, command IDs, clock and authorization checks. All participating adapters receive the same borrowed transaction.

## Transaction result

[`baskrel_postgres::transaction`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-postgres/src/lib.rs) takes a mutable `PgConnection` and an async closure. The error type must implement `From<sqlx::Error>`. The helper sets `READ COMMITTED` before calling the closure.

| Closure result | Helper behavior |
| --- | --- |
| `Ok(value)` | Commits before returning the value. This also applies to `Ok(false)` and `Ok(None)`. |
| `Err(error)` | Awaits rollback and returns the error if rollback succeeds. |

A failed commit or rollback returns a database error. The helper never retries. A lost acknowledgment leaves the outcome uncertain. A local retry requires current authorization and the original command identity.

## Order adapter features

The [orders adapter](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders-postgres/Cargo.toml) has two optional features. Each selected adapter has its own embedded migrations.

| Feature selection | Available operations |
| --- | --- |
| Neither | `accept`, `load` and `apply` for orders without payment history or coupled inventory changes. |
| `inventory` | Adds `increase`, `substitute`, `cancel`, `return_line` and `return_bundle_line`. |
| `payments` | Adds `request_authorize`, `request_capture_from_authorization`, `reconcile` and `reconcile_refund`. Required for reading payment history. |
| `inventory` and `payments` together | Also adds `unpaid_candidates` and `cancel_if_unpaid` for [timed cancellation](../how-to/selling/cancellations.md#cancel-unpaid-orders-after-a-timeout). |

## Acceptance and revisions

`accept(tx, id, &order)` requires an order with empty history. A new order stores its original quote at revision zero and returns `true`. Repeating the same order ID, original quote and full acceptance stamp returns `false`, even after later edits. A different quote or stamp for that ID and currency produces `Error::Conflict`.

For both `accept` and `Action::Add`, a retry must supply every saved tax code unchanged. Changing or omitting one returns `Error::Conflict`. Where a component has no saved code, the adapter ignores an incoming code and leaves the snapshot unnamed. All other quote terms must match.

`load(tx, id, currency)` locks the order, reads the original quote and replays revisions. The currency must match its stored code.

`apply(tx, id, currency, command)` checks a [command](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders-postgres/src/revisions.rs) against that order. The command contains `id`, `expected`, `stamp` and `action`.

| Condition | Result |
| --- | --- |
| New command, current revision and valid action that advances history | Receipt with the new revision and `replayed: false`. |
| Prior command ID, same actor, expected revision and action | Original revision and `replayed: true`. The first recording time remains in history. |
| Prior command ID with conflicting terms | `Error::Conflict`. |
| New command ID with an outdated expected revision | `Error::Stale`. |

For example, a retry of command 41 that moved revision 2 to 3 still returns revision 3 when the order has reached revision 6. A new command based on revision 2 at that point is stale.

## Locks and composed changes

The lock order is order header, inventory reservation through the adapter, then balances by location and variant. Directly locking a reservation row first can deadlock with the adapter’s advisory lock. In a command that pairs order and stock receipts, mismatched replay flags require rollback.

The [stable interfaces list](https://github.com/baskrel/baskrel/blob/main/docs/guide/public/stable-interfaces.md) defines supported report columns and foreign key targets. Writes to `baskrel_` schemas go through Rust adapters. Store-specific tables belong in a separate schema.

## Provider calls

A new committed capture or refund request permits initial dispatch outside the transaction. A timeout or replay calls for a status lookup using the original payment identity. `baskrel_payments_postgres::unresolved` lists pending IDs by account. Verified outcomes go through `reconcile` for captures or `reconcile_refund` for refunds. Repeated matching evidence returns the original receipt.

The [capture](https://github.com/baskrel/baskrel/blob/main/docs/decisions/0003-payment-recovery.md) and [refund](https://github.com/baskrel/baskrel/blob/main/docs/decisions/0004-refund-recovery.md) decisions specify which evidence the store must verify.
