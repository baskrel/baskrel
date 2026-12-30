# Sell a verified extra unit at the counter

A customer brings a box to the register. Your system shows one box on hand and a web order has claimed it. **Locate the web order’s box first.** If the customer has the only box, stop the sale and resolve the shortage. A counter override records extra physical stock and immediately sells it. It cannot tell whether the cashier actually found a second box.

This procedure is for a register integrated with Core’s PostgreSQL POS adapter. The sample Storefront handles pickup orders separately.

## Confirm the count

1. Check the location, variant and selling unit on the scan. Compare them with the web order. A carton barcode and a loose item can refer to different stock keys.
2. Read [availability](availability.md) for the stock key. Check holds, allocated backorders and quarantine. Keep the committed goods separate. If the register channel is blocked, resolve that restriction before proceeding.
3. Count sellable boxes. In this example, one is in the pickup bin and another is at the till. Record who checked both places and the reason for the override. If the count shows a wider discrepancy, [correct the count](counts.md) and retry ordinary checkout.

If the ledger already has enough free units, use [ordinary checkout](../selling/pos.md). If the extra goods are still on the way, review [backorders](backorders.md).

## Authorize one stock line

The [POS checkout adapter](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-pos-postgres/src/checkout.rs) requires full settlement, exactly one stock-bearing line and no bundle lines for this override. Additional custom lines without stock are allowed. Check eligibility before taking payment.

For an order with stock line 1, prepare the two slices below. Use the register’s verified location and variant in place of the example IDs.

```rust
use baskrel_inventory_postgres::Key;
use baskrel_pos_postgres::checkout::{ShortfallOverride, StockLine};
use baskrel_values::Quantity;

let key = Key { location: 4, variant: 4101 };
let stock_lines = [StockLine {
    line_id: 1,
    stock: Quantity::from_thousandths(1_000, key),
}];
let overrides = [ShortfallOverride {
    line_id: 1,
    reason: "Second box at till. Pickup box verified in bin 7.".into(),
}];
```

Set `stock_lines` to `&stock_lines`, `shortfall_overrides` to `&overrides`, `bundle_lines` to `&[]` and optional `order_number` (or `None`) in the reviewed `CommitSaleRequest`. Keep a stable sale request key, here `sale-70001`. Call `commit_sale` in a [READ COMMITTED transaction](../../reference/transactions.md) and propagate errors so the transaction rolls back.

POS calls `capture_counter_shortfall` internally for `sale-70001:line:1`. Calling it separately risks recording a second sale. Issue the receipt once the transaction commits.

## Verify the web hold survived

Check the [inventory records](../../reference/products/inventory.md#counter-shortfall-records) with the **line key**. This read-only query returns the found quantity alongside each movement for the line.

```sql
SELECT c.reason, c.found_delta, h.kind, h.delta
FROM baskrel_inventory.counter_shortfalls AS c
JOIN baskrel_inventory.stock_history AS h
  USING (request_key, location_id, variant_id)
WHERE c.request_key = 'sale-70001:line:1'
ORDER BY h.kind;
```

Expect `shortfall_found` of +1,000 and `capture` of −1,000. Both rows show the same `found_delta` of 1,000. Sum only `delta` when reconciling movements. The net change is zero, even though a sale occurred.

| Checkpoint with no other activity | On hand | Web hold | Available |
| --- | ---: | ---: | ---: |
| Before the sale | 1,000 | 1,000 | 0 |
| After counter checkout | 1,000 | 1,000 | 0 |
| After the web order collects its box | 0 | 0 | 0 |

Read `availability` again and check the web reservation with `reservation_snapshot`. The original deadline still applies. Leave capture of that order to the usual collection workflow.

If free stock increased before checkout acquired the lock, the found quantity can be smaller. With 500 free and 1,000 sold, expect +500 and −1,000. With 1,000 free, expect a zero `found_delta` and only the capture. Recount any unexplained surplus before posting a separate correction.

## Recover from an interrupted sale

| Symptom | Next action |
| --- | --- |
| The register lost the commit response | Reconcile the terminal reference and saved order before collecting again. Reauthorize and replay the complete original sale with the same payment IDs, stock mapping, reason and request key. |
| POS reports `Invalid` | Check full settlement, the number of stock lines and the absence of bundles. Match the override to one nonzero line ID and supply a nonblank reason. The generated key including `:line:1` must fit in 128 bytes. |
| Inventory reports `KeyConflict` | Compare the saved channel, stock key, quantity and exact reason. A normal reservation key cannot double as a counter shortfall key. Investigate the original sale before starting another. |
| A committed sale needs reversing | Use the [register return workflow](../selling/pos-returns.md). Record whether the box can be sold again. Preserve the original found-stock evidence. |

An exact inventory replay returns the **original** found quantity, even after a restock. Read today’s balance separately. A later discard or quarantine can leave a fully returned reservation [marked Captured](../../reference/products/inventory.md#why-a-completed-return-can-still-show-captured).

## Rehearse the recovery

From the Core checkout, run the [inventory scenarios](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-inventory-postgres/tests/backorders.rs) and [register scenarios](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-pos-postgres/tests/pos.rs) against [disposable PostgreSQL](../postgres.md).

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh \
  -p baskrel-inventory-postgres -p baskrel-pos-postgres \
  --test backorders --test returns --test pos
```

The inventory scenarios capture the web hold after the counter sale and check that a retry adds no movements. The register scenarios also cover a return after close and rejection of a two-stock-line override.
