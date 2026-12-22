# Decision 005 · Swap a product on a live hold

[Transaction protocol](0002-postgres.md)

## Scope

Enable `inventory` on `baskrel-orders-postgres` for the [combined operation](../../crates/baskrel-orders-postgres/src/substitution.rs). It replaces a positive quantity on one open order line with one freshly quoted product on the same live reservation. It supports fractional quantities and a different price. Other lines retain their accepted terms. A shortage can affect the only product. Physical capture, payment, refund and notification are separate operations.

The store must authorize the exact change and verify the order owns the reservation. Supply a trusted mapping from each line ID and unit to a physical stock key. The quantities use the same thousandths scale on both sides. Handle any pack conversion and approval before choosing an operation. Multi-product bundles, same-key repricing and exchanges after physical capture are outside this API.

## How to commit

1. Prepare an `Action::Add` with a fresh line ID and server quote. Set `replace` to the old line ID and quantity. Preview the revised price, taxes and balance. Bind approval to the quote, stock identities, reason and both expected revisions.
2. Use `baskrel_postgres::transaction` and propagate every error. Check current grants. Load the store's order and allocation mapping under the order lock. Call `baskrel_orders_postgres::substitute` with a command ID unique to both histories. The order and stock revisions may differ.
3. The [inventory adapter](../../crates/baskrel-inventory-postgres/src/substitution.rs) locks the reservation and the sorted union of old and proposed stock keys. It checks the time after waiting, preserves the deadline and checks channel eligibility for the resulting basket. Other live claims and quarantines consume capacity. The original claim is excluded from its own availability check.
4. `Reason::OutOfStock` quarantines the missing quantity. Use `CustomerRequest` or `Correction` only for verified releases. A successful swap changes held quantities without changing physical stock. A later capture or return uses the revised quantities. If the swap fails, the original claim remains intact. Record an unresolved physical shortage independently if necessary.
5. Save the new order line's store allocation in the same transaction on first acceptance. Preserve the original mapping for replay. A matching retry returns the original pair of revisions even after another edit. Changed inputs, mismatched receipts or a different reservation fail. Propagate failures to roll back the entire operation. After a lost response, retry the same approved command under current grants.

## History and adoption

The [inventory migration](../../crates/baskrel-inventory-postgres/migrations/0002_replacements.sql) pairs the destination with a source adjustment under one command and revision. Each key's original quantity remains unchanged. A key introduced by substitution has zero original demand. Read `baskrel_inventory.claim_lines.remaining` for current quantities. The [order migration](../../crates/baskrel-orders-postgres/migrations/0006_substitutions.sql) links both receipts without requiring an inventory schema for orders-only installations.

Run both embedded migrations before enabling this operation. Stop older inventory clients before writing replacements. They expect every stored key to have positive original demand. Stores using payments must also follow the [payment migration notes](0004-refund-recovery.md). Before accepting substitutions, verify that your allocation records can link a replacement line to its new quote revision.

The [transaction tests](../../crates/baskrel-orders-postgres/tests/substitutions.rs) race two claims on the last unit, force failure after both writes and replay across connections. The [inventory tests](../../crates/baskrel-inventory-postgres/tests/stock.rs) cover fractional merges, restrictions, expiry, command conflicts and physical returns.
