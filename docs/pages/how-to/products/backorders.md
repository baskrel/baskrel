# Accept backorders and allocate a delivery

A customer wants five boxes. Two can ship now and the customer agrees to wait for three. Use **Core inventory** to maintain separate claims for the two physical boxes and the three still owed. Decide when the store will charge and what delivery promise it can make before enabling this option.

## Enable only the intended channel

The default policy is `OversellPolicy::Strict`. For the chosen location and variant, authorize `set_backorder_allowed(tx, key, "web", true)`. Read `oversell_policy` for the same key and channel. A block on that channel still prevents a new obligation. The counter retains its own setting.

## Record only the shortage

1. Use the current stock commitments and `baskrel_inventory::split_demand` to calculate the split. For 5,000 requested and 2,000 available thousandths, expect 2,000 to reserve and 3,000 unmet.
2. [Reserve the available part](reservations.md) when it is positive. If the locked quantity changed, roll back and recalculate. Confirm any changed delivery commitment with the shopper.
3. For the positive unmet part call `record_obligation(tx, "order-910-later", "web", unmet)`. Bind the obligation and the immediate reservation to the order in one transaction. The adapter accepts the quantity the application supplies. Sending the full five here would overstate what is owed.

Retain the original keys for retries. An ordinary reservation still requires enough physical stock. Turning off new backorders later leaves existing promises to resolve.

This fragment runs in the order transaction for one channel. `key` is the stock key, `channel_stock` is its current `Balance` and `expires_ms` is saved with the attempt.

```rust
use baskrel_inventory::{OversellPolicy, split_demand};
use baskrel_inventory_postgres::{record_obligation, reserve};
use baskrel_values::Quantity;

let wanted = Quantity::from_thousandths(5000, key);
let split = split_demand(channel_stock, wanted, OversellPolicy::AllowBackorder)?;
if split.reserve.thousandths > 0 {
    reserve(tx, "order-910-now", "web", expires_ms, &[split.reserve]).await?;
}
if split.unmet.thousandths > 0 {
    record_obligation(tx, "order-910-later", "web", split.unmet).await?;
}
```

If the channel doesn't allow backorders, a new claim returns `Inventory(Shortage)`. A blocked channel returns `ChannelBlocked`. An exact retry returns the claim already recorded.

## Receive and assign a shipment

Record physical stock first. For a counted delivery use a [checked correction](counts.md) with the verified new total. In the same transaction call `allocate_restock_to_obligations(tx, delivery_key, received)` for this stock key. The allocation requires enough free physical stock and does not increase on-hand by itself.

Suppose order 910 needs three boxes and a later order 911 needs two. Four new boxes arrive. The adapter orders open obligations by insertion sequence, including ties in the same millisecond.

| Order | Previously unmet | Assigned now | Still waiting |
| --- | ---: | ---: | ---: |
| 910 | 3 | 3 | 0 |
| 911 | 2 | 1 | 1 |

The four assigned boxes now count as held. A repeated delivery key with the same stock key and amount returns the recorded allocation list. An empty allocation also has a receipt. Do not reuse that key for a later delivery.

```rust
use baskrel_inventory_postgres::allocate_restock_to_obligations;

let delivery = Quantity::from_thousandths(4000, key);
let receipt = allocate_restock_to_obligations(tx, "delivery-77", delivery).await?;
for (obligation, quantity) in receipt.value {
    println!("{obligation} gets {}", quantity.thousandths);
}
```

## Dispatch or cancel

On dispatch call `capture_fulfilled_obligation` with the original obligation key, stable capture command key, stock key and allocated quantity. Capturing order 910 removes three boxes from physical stock and clears their allocated hold. Verify the movement in stock history.

If order 911 cancels the last unallocated box, call `cancel_obligation` with its original request key, a positive command ID, key and quantity of 1,000 thousandths. The next delivery should skip that cancelled demand. A captured item follows the returns process. An unallocated cancellation cannot reverse a capture.

Run [the backorder suite](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-inventory-postgres/tests/backorders.rs) with disposable data.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-inventory-postgres --test backorders
```
