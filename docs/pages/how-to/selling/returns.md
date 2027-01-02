# Receive returned goods and decide what to restock

Use this Core workflow once an order is completed and the store has deducted the physical inventory. Enable `inventory` on `baskrel-orders-postgres` and `payments` when loading payment history. For an open order still on hold, [edit the held items](edits.md) or [cancel](cancellations.md). For a register sale use the [POS return workflow](pos-returns.md) so tender and drawer records agree.

## Record a staff return

Ask to preview a return on the completed order. Use [`orders.return`](../../reference/operations/staff-tools.md#orders-and-payments) with `ReturnOrder` plus order, totals and balance access. Verify the original line and allocation, received quantity in thousandths, unit, stock revision and disposition. The store must match an unused physical receipt and check every component of a whole bundle. Choose restock, quarantine or discard only from that evidence.

Submit once under the owner’s tier. A credit leaves any [refund](refunds.md) for independent approval. For a register-linked sale, stop and use the [register return](pos-returns.md).

## Identify the original sale

1. Check the employee’s return authority, locate the receipt and match the goods to the exact order and line ID. Two lines for the same SKU can have different discounts or belong to different sets.
2. Load the order and its linked reservation. Check for `Status::Completed`, a returnable quantity-bearing line and the captured stock claim. Record the order revision and the reservation’s separate edit revision.
3. Locate the quote that introduced the line. Use revision 0 for the [original quote](checkout.md#preserve-the-original-sale) or the [order revision of the addition](edits.md#save-the-new-line-at-its-own-revision) for an `Action::Add`. Load the stock components and bundle IDs for that quote.
4. Check `order.remaining(line_id)` against the original quantity, past reductions and past returns. Record the positive quantity received in the original selling unit. A payment reversal alone cannot establish physical receipt.

| Original sale | Operation |
| --- | --- |
| Loose product with one physical key | Use `return_line` for some or all of the remaining units. Check the standalone classification below. |
| Grouped web purchase | [Credit the original kit, unit or part](grouped-returns.md) with `return_grouped`, not the ordinary staff tool. |
| Pick-N bundle, even with one component | Use `return_bundle_line` for the entire untouched line. |
| Returnable custom line with no stock | Apply `Action::Return` through the order adapter alone. |
| Shipping or service fee | Use a net `CreditCharge` as described in [order actions](../../reference/selling/order-actions.md). |

## Return the medium shirt

For the [product 41 checkout](checkout.md#try-two-sizes-on-one-stock-balance), load `line_history(tx, 94102, 2)` after completing the order. Both shirts have the same SKU. Find red M on line 11 by its stored labels, even after the SKU changes. Check the revision 0 allocation and the delivery record.

For an order using `reserve_reviewed`, call `load_promises(tx, id)` before completion and again before a return. **The host must verify fulfilment for each line.** A shared capture cannot prove that the medium shipped. Match deferred quantities to their obligations, cancellations and actual deliveries. Stop if evidence is missing. The example refuses mixed deliveries without those records.

With both shirts delivered, call `return_line` for 1,000 thousandths on line 11 using its original key. On restock, one shirt goes back. Expect zero remaining on 11, one on 10 and CAD 10.50 gross remaining. Both purchases still appear at revision 3. An exact retry must leave those figures unchanged.

## Choose the physical outcome

Supply a `ReturnDisposition` for the quantity received. Assuming no other movements, returning one mug has these effects.

| Condition | Disposition | On hand | Quarantined | Available |
| --- | --- | ---: | ---: | ---: |
| Checked and saleable | `Restock` | +1 | 0 | +1 |
| Broken and discarded | `Discard` | 0 | 0 | 0 |
| Needs inspection | `Quarantine` | +1 | +1 | 0 |

If two loose mugs arrive in different conditions, use separate commands for the saleable and damaged quantities. Refresh the revisions between them. A bundle return uses a single disposition for all its components.

## Credit part of a product line

Suppose a customer bought two loose mugs for $24.20 net with one tax component of $1.21. The settled gross was $25.41. The first mug comes back intact today and the second comes back broken next week.

| Event | Quantity returned in thousandths | Net credit | Tax credit | Gross credit | Units left to return |
| --- | ---: | ---: | ---: | ---: | ---: |
| Restock first mug | 1,000 | $12.10 | $0.61 | $12.71 | 1 |
| Discard second mug | 1,000 | $12.10 | $0.60 | $12.70 | 0 |

These are positive amounts owed to the buyer. Core records negative adjustments to order totals. It calculates the difference between [cumulative shares](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-tax/src/credit.rs) of the original net and each settled tax component. Crediting $12.71 twice would overpay by a cent.

1. Preview `Action::Return { line_id, quantity }` with `order.preview(expected, stamp, action)`. Inspect the newest revision’s `credits` and the proposed balance. Use the saved assessment even if today’s retail price changed.
2. After approval, call `return_line` inside the transaction. Supply the order ID, currency, trusted reservation key, expected stock revision, disposition, approved `Command` and a function mapping the line ID and selling unit to the original inventory `Key`.
3. Verify the returned `order_revision`, `stock_revision` and `replayed`. Commit the transaction before initiating the [refund](refunds.md). If this is the first mug, check for one remaining unit and one extra available mug.
4. For the second mug, reload both histories and create a fresh command with the new expected revisions. After committing, confirm that availability stayed unchanged and remaining quantity reached zero. Reject a third return.

This takes back one mug from line 11 of order 820 and puts it back on the shelf. The employee reviewed order revision 3. The reservation was captured when the goods left and has had no edits since it was made, so its revision is 0.

```rust
use baskrel_inventory::ReturnDisposition;
use baskrel_inventory_postgres::Key;
use baskrel_orders::{Action, Stamp};
use baskrel_orders_postgres::{Command, Error, ReturnReceipt, return_line};
use baskrel_values::Quantity;
use sqlx::{Postgres, Transaction};

pub async fn take_back_one_mug(
    tx: &mut Transaction<'_, Postgres>,
    at_ms: i64,
) -> Result<ReturnReceipt, Error> {
    let command = Command {
        id: 9003,
        expected: 3,
        stamp: Stamp { actor: 17, at_ms },
        action: Action::<Cad, i64>::Return {
            line_id: 11,
            quantity: Quantity::from_thousandths(1_000, 1),
        },
    };
    return_line(
        tx, 820, Cad, "order-820", 0,
        ReturnDisposition::Restock, command,
        |_line, _unit| Key { location: 3, variant: 71 },
    )
    .await
}
```

`Cad` is your currency type, as in [create an order](manual-order.md#save-the-order-and-hold-its-stock).

## Receive a complete set

In the [checkout example](checkout.md#preserve-the-original-sale), line 12 contains a mug and two coasters. Check that all three pieces arrived. The two loose mugs on line 11 share the mug variant and remain a separate claim.

1. Verify that the requested quantity and `order.remaining(12)` both equal the **original** set quantity. If the customer bought two sets on one line, both sets must return together. A prior reduction also blocks this operation.
2. Preview the return of line 12. For `return_bundle_line`, supply the order command and one distinct positive command ID per original stock key. For example, pair location 3, variant 71 with command 601 and location 3, variant 96 with command 602. The two coasters share one key and one command.
3. Pass the initial stock revision once. For a starting revision of 8, expect the sorted `stock_revisions` receipt to show revision 9 for the mug and 10 for the coasters. The order advances once. With `Restock`, availability increases by one mug and two coasters.
4. Verify the remaining loose mugs still count as sold. If only part of a set arrived or components require different handling, isolate the goods and record an [internal note](notes.md) for review. Avoid crediting the complete set or routing the shared mug through the loose line.

## Resolve an unknown classification

For a mapped product, a fresh ordinary return requires an explicit bundle declaration for the quote, a line outside its bundle list and exactly one component with the original line quantity. The mapped key must match that component. A pack multiplier fails this check. For a historical line with no component rows, verify the application’s original allocation independently before supplying a key.

An empty result from `load_bundle_lines` can mean either an explicit empty declaration or no declaration at all. A genuine one-component bundle can have exactly the same quantity as a loose product. **Never infer standalone status from the component count and quantity alone.**

If an older integration saved only components, check the archived sale and import records for the entire quote revision. When those records independently establish a pre-bundle sale of standalone items, use `backfill_standalone_declaration(tx, order_id, revision)` in a reviewed transaction. This writes an immutable empty declaration. Repeating it for an already empty declaration succeeds. Existing bundle IDs conflict. Multiple components per line, mismatched quantities or non-product mappings prevent a fresh backfill.

If the evidence is inconclusive, stop and preserve the records for review. Calling the order adapter’s `apply` directly also enforces classification checks and cannot update inventory.

## Recover and reconcile

Roll back on any error, including stale stock or conflicting replay evidence. For a lost acknowledgement retry the **original** command, stamp, expected revisions, reservation, quantities, disposition and component command IDs. A matching historical ordinary return can replay even when a fresh return would fail the classification checks. A retry must never credit the line twice.

Check the credited gross against the new balance and previous refunds. The order remains completed. Discarded or quarantined goods can leave the reservation in `Captured` even when nothing remains to return. Check the physical movements before deciding anything is missing. Never restock the whole reservation to force a state change.

A successful return does not send money to the buyer. [Refund the original tender](refunds.md) up to the remaining refundable amount.

Run the [ordinary return](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders-postgres/tests/wave1.rs) and [bundle return](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders-postgres/tests/wave4_bundle_returns.rs) scenarios with [disposable PostgreSQL](../postgres.md).

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --all-features --test wave1 --test wave4_bundle_returns
```
