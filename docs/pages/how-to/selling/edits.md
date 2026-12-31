# Change a quantity or substitute a product

Use these Core operations while the order is open and the stock reservation is still live. If goods have already left the store, verify receipt and follow the [return process](returns.md). You can’t add only a shipping charge or a fee to an accepted order, because a quote needs a product or custom line. The store application must map each original line and selling unit to its physical stock key.

## Review a staff edit

Ask “Preview removing one unavailable unit from the paid order. Show stock, tax and the new balance.” Use [`orders.edit`](../../reference/operations/staff-tools.md#orders-and-payments) with `EditOrder`, order, totals and balance access. Check the line, unit and stock revision. Use a fresh server quote for additions and substitutions. For a shortage require matching physical evidence. Removing the last item needs a [cancellation](cancellations.md).

For example, reducing a paid CAD 45.00 order to CAD 30.00 creates CAD 15.00 refundable. A shipping or fee credit uses `orders.credit_charge` and `CreditCharge` with the original tax terms. Both actions follow the owner’s tier. When a protected balance requires a separate read decision, review the actual change afterwards. Only a [separate refund](refunds.md) returns money.

## Preview the exact change

Load the current order, its reservation key and the allocation records. Check the order revision and **separate** inventory edit revision. Determine the quantity still available on the line with `order.remaining(line_id)`. Check the original [component records](checkout.md#preserve-the-original-sale) before using a single-key operation. Stop for a bundle or a line split across locations. A single mapping cannot describe how to change several physical claims.

For an order with two $12.00 mugs, the customer wants one blue mug replaced by a $15.00 green one. With tax-exempt prices, the original total is $24.00. Credit $12.00 and add $15.00 for a new total of $27.00. If the original sale was fully paid, the new amount due is $3.00.

Construct `Action::Add` with the new quote and `replace: Some((old_line_id, quantity))`. Use a fresh line ID, quantity 1,000 thousandths for one mug and `Reason::CustomerRequest`. Run `order.preview(expected, stamp, action)` and show the revised total, tax and balance before approval.

## Choose the matching inventory operation

| Requested change | Order action | Adapter operation |
| --- | --- | --- |
| Add units to the same stocked SKU | `Add` with `replace: None` and exactly one new line for the increment | `baskrel_orders_postgres::increase` |
| Exchange one held SKU for another | `Add` with the old line and quantity in `replace` | `baskrel_orders_postgres::substitute` |
| Remove part of a held line | `Reduce` | Coordinate order `apply` and inventory `adjust` in the same transaction |
| Remove the final quantity on the order | `Cancel` | [Cancel the whole hold](cancellations.md) |

### Add more of the same item

For an increase from two mugs to three, quote **one** extra mug with a fresh line ID. Use `Reason::CustomerRequest` or `Reason::Correction`. Check that some original or previously added stock-bearing line has a positive remainder in the same unit and maps to the same location and variant. A fully credited line cannot establish this match.

If the additional mug costs $13.00, the three mugs now cost $37.00 before tax. The original two keep their $12.00 price. If the buyer later returns the extra mug, select the added line so the credit reflects $13.00.

### Swap two products

Supply exactly one new product on the replacement quote. Map the old and new lines to their distinct stock keys using the same physical scale as the held quantities. The mapping function receives a line ID and unit. Resolve every key before calling the adapter and reject unknown units. The function cannot report a failed lookup.

`Cad` is your currency type and `green` is the new quote. It holds one product line with ID 13.

```rust
use baskrel_cart::Quote;
use baskrel_inventory_postgres::Key;
use baskrel_orders::{Action, Reason, Stamp};
use baskrel_orders_postgres::{Command, Error, SubstitutionReceipt, substitute};
use baskrel_values::Quantity;
use sqlx::{Postgres, Transaction};

pub async fn swap_blue_for_green(
    tx: &mut Transaction<'_, Postgres>,
    green: Quote<Cad, i64>,
    at_ms: i64,
) -> Result<SubstitutionReceipt, Error> {
    let command = Command {
        id: 9004,
        expected: 4,
        stamp: Stamp { actor: 17, at_ms },
        action: Action::Add {
            quote: Box::new(green),
            replace: Some((11, Quantity::from_thousandths(1_000, 1))),
            reason: Reason::CustomerRequest,
        },
    };
    substitute(tx, 820, Cad, "order-820", 1, command, |line, _unit| Key {
        location: 3,
        variant: if line == 13 { 72 } else { 71 },
    })
    .await
}
```

For the green mug exchange above, `Reason::CustomerRequest` or `Reason::Correction` releases one blue mug for resale. Use `Reason::OutOfStock` when staff cannot locate it. The missing disposition quarantines that quantity. Both outcomes claim one green mug.

### Reduce the hold

1. Preview `Action::Reduce` with the original line ID, a positive quantity in the original unit and the actual reason. If Core returns `LastItem`, review [cancellation](cancellations.md) with the buyer.
2. In the transaction, call `baskrel_orders_postgres::apply` with the approved command. Then call `baskrel_inventory_postgres::adjust` on the linked reservation. Set `Edit.command` to that command ID, `expected` to the approved inventory revision, `state` to `State::Held` and `quantity` to the reduction expressed in the physical key.
3. Use `Adjustment::Release` for a normal reduction or `Adjustment::Missing` for a verified shortage. Compare the two replay flags. Propagate any error or mismatch to roll back. Store the paired receipts and the order-to-reservation link in your application.

This removes one of two mugs from line 11. Here the reservation has had one earlier edit. Use 0 if it has had none.

```rust
use baskrel_inventory::{Adjustment, State};
use baskrel_inventory_postgres::{Edit, Key, adjust};
use baskrel_orders::{Action, Reason, Stamp};
use baskrel_orders_postgres::{Command, Error, apply};
use baskrel_values::Quantity;
use sqlx::{Postgres, Transaction};

pub async fn remove_one_mug(
    tx: &mut Transaction<'_, Postgres>,
    at_ms: i64,
) -> Result<(), Error> {
    let order = apply(tx, 820, Cad, Command {
        id: 9002,
        expected: 2,
        stamp: Stamp { actor: 17, at_ms },
        action: Action::Reduce {
            line_id: 11,
            quantity: Quantity::from_thousandths(1_000, 1_i64),
            reason: Reason::CustomerRequest,
        },
    })
    .await?;
    let mug = Key { location: 3, variant: 71 };
    let stock = adjust(tx, "order-820", Edit {
        command: 9002,
        expected: 1,
        state: State::Held,
        kind: Adjustment::Release,
        quantity: Quantity::from_thousandths(1_000, mug),
    })
    .await
    .map_err(Error::Stock)?;
    if order.replayed != stock.replayed {
        return Err(Error::Conflict);
    }
    Ok(())
}
```

## Save the new line at its own revision

Enable `inventory` on the orders adapter. Recheck permissions and the trusted reservation. For an increase or substitution pass the approved `Command`, expected stock revision and mapping to the adapter in one transaction. The adapter locks the order first and pairs both histories using the command ID.

If the buyer chose options, use `increase_selected` or `substitute_selected`. Pass the same arguments and a final `&LineChoices` [classifying the new quote alone](../../reference/transactions.md#acceptance-and-revisions). The store must map each line to its physical stock key, which can differ from the catalogue variant. A selected substitution checks any saved source components for a single declared standalone allocation matching the original quantity and key. These operations save the new standalone allocation automatically. Retry with the same choices and labels. Omitting them through `increase` or `substitute` conflicts.

For plain `increase` and `substitute`, save the new allocation yourself. Suppose the green mug substitution starts at order revision 4 and inventory revision 1. The receipt gives `order_revision = 5` and `stock_revision = 2`. The replacement is line 13, variant 72 at location 3. On first acceptance, save this allocation **before committing**.

```rust
use baskrel_orders_postgres::{StockComponent, save_stock_components_classified};

if !receipt.replayed {
    let green = StockComponent {
        line_id: 13,
        location_id: 3,
        variant_id: 72,
        quantity_thousandths: 1_000,
    };
    save_stock_components_classified(
        tx, order_id, receipt.order_revision, &[green], &[],
    ).await?;
}
```

The empty bundle list applies to the new quote alone. Save any new `LineMetadata` at revision 5 as well. The blue mug mapping stays at its original quote revision, even after a partial reduction. The stock revision 2 belongs to the next inventory edit. A later [return](returns.md) of line 13 looks up the mapping at order revision 5 even if payment and completion have since advanced the order.

## Commit and recover

Propagate every error. If another buyer claimed the last green mug first, rollback keeps the blue mug held. A real physical shortage still needs recording. If either revision changed before approval, reload the order and stock, preview the updated terms and obtain a new decision.

After a lost response, retry the original command ID, expected revisions, actor, timestamp, action, reservation and key mapping. A successful replay of the example returns revisions 5 and 2 even after later edits. Skip any duplicate allocation or message. Reload current state before taking another action. Attach an [order note](notes.md) if staff need a handoff.

## Test competing edits

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --all-features --test substitutions --test orders
```

The [replacement tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders-postgres/tests/substitutions.rs) race two claims for the last unit. Check that only one replacement succeeds and a failed transaction leaves both histories intact.
