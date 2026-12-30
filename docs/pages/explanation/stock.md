# Why two channels see different stock

A customer standing at the counter can buy the last travel mug while the online shop says it’s sold out. Both answers can come from the same stock count. The difference is who the store will sell to.

## What the store can offer

A count of three mugs on the shelf says little about what a shopper can buy. One mug might already be held for pickup and another set aside for inspection. That leaves one available.

The PostgreSQL inventory adapter tracks a variant at a location. Its [availability query](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-inventory-postgres/src/availability.rs) accounts for holds and quarantine. A channel block makes the available quantity zero for that channel. The physical count stays the same.

A store can narrow the offer further. In the [stock tutorial](../tutorials/stock-decision.md), the shop keeps the last available mug for walk-ins. The catalogue keeps the observed `InStock` value and the reason for the online restriction. Its `effective_status()` gives the online customer `OutOfStock`. Staff can still explain where the mug went.

## A display rule creates no reservation

The rule in the tutorial changes the answer on screen. It creates no claim on that mug. An online checkout that relied only on the physical count could still sell it.

Even a fresh availability result can go stale between a click and order acceptance. Two customers can see the same mug, and an existing hold’s expiry time says nothing about when the next sale will happen. The store must recheck channel policy and available quantities under lock. With the PostgreSQL adapters, strict checkout rolls back the entire order and reservation on a shortage.

If the channel [allows backorders](../how-to/products/backorders.md#keep-the-reviewed-split-by-line), `reserve_reviewed` can accept the order when the available quantity matches the split the shopper approved. It holds the available units and records a separate obligation for each line with units still owed. If the shopper agreed to wait for every unit and none are available, the order has obligations and no physical hold.

## What happens at the deadline

A timed reservation protects stock while it is held. Releasing it frees the claim without moving any goods. Capturing it records a sale and reduces stock on hand.

At the exact expiry time a held reservation is already expired. A capture attempt can return a successful Rust result containing `State::Expired` and no movement. Only `State::Captured` confirms the sale. Repeating a capture on a captured reservation produces no second sale.

That distinction matters when [a payment response arrives late](recovery.md). A provider can confirm that money changed hands even after a stock hold expired. The store must account for both facts.

The [reservation tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-inventory/tests/lifecycle.rs) cover the deadline and repeated movements.
