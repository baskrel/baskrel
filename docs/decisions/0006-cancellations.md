# Decision 006 · Cancellation and physical fulfillment

[Transaction protocol](0002-postgres.md)

## Scope

The [cancellation command](../../crates/baskrel-orders-postgres/src/cancellation.rs) coordinates one open order with its full reservation. Enable the optional `inventory` feature of `baskrel-orders-postgres`. The reservation may contain several products and stock locations. A store using multiple independent reservations for one order needs a separate coordinated workflow. Never cancel one of those reservations as if it covered the entire order.

The store owns authorization, approval, allocation records and evidence of physical receipt. Derive the reservation key from trusted allocation data under the order lock. Core checks recorded substitution links and cancellation receipts. On an order without prior links, Core has no independent record of the store's mapping. Never accept a reservation key directly from a client.

## Command protocol

1. Authenticate the caller and preview the cancellation of the remaining sale including shipping and fees. Verify current permission, approval, order version, remaining allocation and inventory edit revision. Use a stable command ID, server actor and timestamp.
2. Run `baskrel_orders_postgres::cancel` inside `baskrel_postgres::transaction`. Supply an `Action::Cancel` command and propagate all errors. The order, reservation and stock keys are locked in that order. Staff tools and checkout must use the same transaction protocol. Calling the standalone order API cannot release a hold.
3. For a shortage, first record the actual missing quantities with `Adjustment::Missing`. Include the final missing item if necessary. Use the resulting stock revision. If recording the discrepancy in the same transaction, lock the order before the inventory adjustment. The out-of-stock reason requires existing quarantine. A reason alone cannot identify missing quantities.
4. The [inventory operation](../../crates/baskrel-inventory-postgres/src/lib.rs) releases only a still-held claim. A hold exhausted by adjustments may already be released. An unrelated release with an outstanding quantity is a conflict. An expired hold stays expired. Release does not change physical counts. Existing quarantine continues to reduce availability.
5. If physical capture wins, cancellation fails and the transaction rolls back. Keep the sale and order history intact. Verify the goods were received and are saleable before recording a separate return. A partial return restores only the verified quantity. Never infer physical receipt from a cancellation, credit or payment reversal.
6. Save any store audit records in the same transaction. An exact retry returns the original order revision, stock edit revision and terminal stock state. Release changes reservation state without incrementing the adjustment counter. A changed actor, reason, expected version or reservation cannot reuse the original receipt. The [receipt table](../../crates/baskrel-orders-postgres/migrations/0007_cancellations.sql) is independent of the inventory schema.

## Financial recovery

Physical capture deducts stock. Payment capture records money received. The two operations have independent outcomes. A paid cancellation makes the remaining net payment refundable. An unresolved payment stays pending. Reconcile late evidence against the original attempt even if the order is cancelled. A late settlement never reopens the hold. Only a separately approved and confirmed refund moves the ledger. See [capture recovery](0003-payment-recovery.md) and [refund recovery](0004-refund-recovery.md).

## Adoption and verification

Update selected crates together and run the orders migration before using the combined operation. Earlier standalone cancellations have no paired receipt. Investigate them individually instead of retrying them through the new API. Stores using payments must also apply the payment and inventory upgrade steps in Decisions 004 and 005.

The [race and return tests](../../crates/baskrel-orders-postgres/tests/substitutions.rs) cover contention, each winner, a later buyer and a substituted order. [Cancellation tests](../../crates/baskrel-orders-postgres/tests/orders/cancellation.rs) cover forced rollback, concurrent retries, expiry, shortages and late settlement. [Inventory tests](../../crates/baskrel-inventory-postgres/tests/stock.rs) verify fractional availability and exhausted holds.
