# Load opening stock and correct a count

Use **Core’s PostgreSQL inventory adapter** to enter a starting count or reconcile a shelf count with a saved balance. The local Storefront instead derives its counts from the [selected CSV and saved orders](../storage.md).

## Prepare a count sheet

Work in the correct store database. Map each SKU to a physical stock key consisting of a location and variant. Use the same base unit as checkout. A sealed box and twelve loose items can represent different stock depending on [how you sell them](variants.md).

Record the expected on-hand count before counting. Include held units and units under quarantine. The online quantity excludes commitments and will generally be too low for this comparison. Record the counter, time and source in your application’s audit record.

## Load new balances once

Run `baskrel_inventory_postgres::migrate` through the store’s migration connection first. In an authorized [runtime transaction](../../reference/transactions.md), load six boxes and an empty position for loose pieces.

```rust
use baskrel_inventory_postgres::{Key, load_opening};
use baskrel_values::Quantity;

let boxes = Key { location: 4, variant: 4101 };
let loose = Key { location: 4, variant: 4102 };
let created = load_opening(tx, &[
    Quantity::from_thousandths(6000, boxes),
    Quantity::from_thousandths(0, loose),
]).await?;
```

Expect `created == 2` for a new location. Repeating the same load creates zero balances. Existing positions keep their current quantities even when the input has changed. Deduplicate the count sheet by stock key before loading. A repeated key in the same batch or a negative opening quantity fails.

## Set a low-stock threshold

In the store database, set a default of three units and an override of one unit for variant 4102. The threshold applies separately at each location, in thousandths of the variant's stock unit.

```rust
use baskrel_inventory_postgres::set_low_stock_threshold;

set_low_stock_threshold(tx, None, Some(3000)).await?;
set_low_stock_threshold(tx, Some(4102), Some(1000)).await?;
```

Use `Some(0)` to alert only when free stock reaches zero. Pass `None` as the last argument to remove a setting. Removing an override restores the default. Without either setting the variant has no alert.

Check the [low-stock list](availability.md#find-items-to-reorder) after setup. An opening count or a threshold change can put a variant on the list without queuing an alert. After setup a drop from four free boxes to three queues one alert. A further drop to two queues none. Restock to four and the next drop to three queues a new alert. Connect a [notification worker](../../reference/products/inventory.md#low-stock-alerts) to reach staff.

## Correct an existing balance

Suppose the ledger still shows six boxes but a recount establishes five. Use a new stable correction key, separate from checkout reservation keys. This example reuses the `boxes` key and `Quantity` import above.

```rust
use baskrel_inventory_postgres::{Correction, correct};

let receipt = correct(tx, "count-4-2026-12-18", Correction {
    expected_on_hand: 6000,
    on_hand: Quantity::from_thousandths(5000, boxes),
    reason: "Recount after one damaged box was discarded",
}).await?;
```

The receipt value is **−1000**, the signed change. The resulting balance is 5,000 thousandths. Submit multiple corrections in location then variant order. Propagate every error if the batch must commit as a unit.

## Resolve a rejected count

- **Stale reading.** Another operation changed on-hand stock. Reconcile movements since the count and recount if necessary. Do not substitute the newer expected value without reviewing the discrepancy.
- **Shortage.** The decrease would consume committed units. Inspect [holds and quarantine](availability.md) and resolve the affected reservation or backorder before recounting.
- **Key conflict.** A request already used the same key for this balance with different terms. Check the original reason and quantities. A genuine later count needs its own key.

After a lost response, repeat the exact correction. Expect the original signed change and `replayed = true`, even if later sales occurred. Read [current stock](availability.md) separately. Check the opening and correction movements in the store’s stock history report.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-inventory-postgres --test counts
```

Run from Core using [disposable PostgreSQL](../postgres.md).
