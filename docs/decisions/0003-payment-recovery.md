# Decision 003 · Recover a payment after an uncertain response

[PostgreSQL transaction boundaries](0002-postgres.md)

## Responsibility

The store selects the provider and account. A provider adapter owns credentials, request mapping, authentication, status queries and how to recognize a final result. Reuse that adapter as a separate optional dependency if another store needs it. Each store decides which accounts to enable and who may collect, investigate or refund. Keep credentials, raw provider messages and card details outside Core.

The [Rust domain](../../crates/baskrel-orders/src/lib.rs) owns the pending request, the permitted amount, the balance and the effects of resolution. A payment ID is a positive store-wide integer that stays reserved even on a decline. An account key is a stable, nonsecret identifier unique to one provider, environment and merchant account. A capture reference identifies a settlement in that account. Use the stable transaction reference across notifications and status lookups, even when message IDs differ.

## Protocol

1. Authorize a fresh request for an open order. Assign its payment ID, account, currency and amount once. Use an order command ID and expected revision. Commit `RequestCapture` through the orders adapter. It consumes an order revision without changing stock or allocating money.
2. Only the first successful commit permits initial dispatch. Keep the same merchant correlation key across recovery. A replay, timeout, interruption or lost commit response calls for a status lookup. An authorization alone is insufficient evidence of capture. Keep the request pending until verified final evidence arrives. This also covers a crash between commit and dispatch. Escalate unresolved cases when the provider cannot establish the outcome. Never infer failure from elapsed time.
3. After a restart, find pending IDs per account with [unresolved](../../crates/baskrel-payments-postgres/src/recovery.rs). Recheck the order and its current permissions. Perform network calls outside the transaction. While pending, allow edits and cancellation but block other payments, completion and a second attempt on that order. Split tenders proceed sequentially.
4. Verify the provider evidence and match it to the original attempt and order. Supply the provider occurrence time consistently across deliveries, separately from the trusted recording stamp. Use [reconcile](../../crates/baskrel-orders-postgres/src/revisions.rs) under a transaction. It locks the order and records either a final decline or the exact requested capture. Exact repeats return the first receipt. Quarantine conflicts, partial captures and contradictory evidence for investigation. A final decline allows a new authorized request with a fresh ID.
5. A capture uses the terms validated at request time. The balance uses today's revised order. Any excess is refundable. Only a separate verified refund changes the ledger. No automatic stock, fulfillment or refund action follows.

The local transaction guarantees a single allocation for matching evidence. External delivery and charging depend on the provider's idempotency and reconciliation guarantees. There is no broker, background job, SQL trigger or provider SDK here.

## Adoption

Handle both new action variants in exhaustive matches. For PostgreSQL, stop older writers first. The payments migration reserves every existing payment ID and makes new allocations reference that registry. Older writers cannot populate it. Run the embedded migrations of the selected modules before resuming. The orders adapter can still omit payments.

The [order race](../../crates/baskrel-orders-postgres/tests/orders.rs) exercises concurrent resolutions and rollback. The [allocation tests](../../crates/baskrel-payments-postgres/tests/confirmed.rs) check account scope and contradictory records. The [domain tests](../../crates/baskrel-orders/tests/edits.rs) cover late capture, rejection, partial payment and cancellation.
