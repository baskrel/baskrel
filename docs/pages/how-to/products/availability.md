# Investigate stock that is missing online

A shop counts six boxes, but the website offers only three. Use **Core’s inventory projection** to reconcile the numbers before changing a count. For a local Storefront preview, start with [Check stock after a restart](../storage.md).

## Ask your assistant

For a Core shop with [staff stock access](staff-tools.md#check-variants-and-stock), ask “How many units of variant 4101 are on hand and available at location 4?” Check which channel the host selected.

For a starter shop, an assistant with the [read-only stock connector](../storefront/stock-agent.md) can report one SKU's counts. It can't read a Core inventory database.

```text
How many woo-beanie are on hand, how many can be ordered online and how many are held for walk-ins?
```

## Read the affected channel

Map the SKU to its physical location and variant. For a trusted store connection `db`, query the same channel the customer used. In this store the channel identifier is `web`.

```rust
use baskrel_inventory_postgres::{Key, availability};

let key = Key { location: 4, variant: 4101 };
let positions = availability(&mut db, "web", &[key]).await?;
let position = positions.get(&key);
```

An absent map entry means the database returned no balance for that key. Check the mapping and [opening load](counts.md). Withhold the offer until it is verified. For an aisle-wide discrepancy use `location_availability(&mut db, "web", 4)` to read the location in one statement.

## Account for every box

The API returns thousandths. Here the shop counts whole boxes.

| Reading | Thousandths | Meaning |
| --- | ---: | --- |
| `on_hand` | 6000 | Six recorded boxes |
| `held` | 2000 | One live checkout hold and one allocated backorder |
| `quarantined` | 1000 | One box unavailable pending review |
| `available` | 3000 | Three boxes remain for an unblocked channel |

Check `blocked` independently. A block reduces availability to zero for that channel while the recorded counts stay intact. Review the [reservation](reservations.md) and [backorder](backorders.md) records before releasing any commitment.

If inventory says three but checkout offers fewer, inspect the store’s channel rules and [selling limits](variants.md). A minimum of four boxes would prevent the sale. The demo’s walk-in allocation is a separate store rule. The adapter’s channel block stops the entire offer on that channel.

## Find items to reorder

After [setting thresholds](counts.md#set-a-low-stock-threshold), call `low_stock(&mut db, 4)` to list variants at or below their threshold at location 4. Compare each row’s `available.thousandths` with its `threshold`. Use `available.unit.variant` to look up the SKU. A blocked channel alone never puts an item on the list.

With [staff inventory access](../../reference/operations/staff-tools.md#inventory), ask “What do I need to reorder this week at location 4?” The tool shows current shortages against your settings. It does not forecast demand.

## Pause or resume a channel

To suspend new web sales for a damaged batch, authorize the change and call `set_channel_blocked(tx, key, "web", true)` inside a transaction. Repeat the query after commit. Expect zero available online. Compare the counter channel against its own policy.

A block can also prevent capture of an existing hold on that channel. Review open orders, arrange an alternative or release as appropriate. Existing holds do not disappear merely because sales stopped. When cleared, call the same function with `false`. Repeating either setting is safe.

## Check the time of the answer

Use `observed_ms` to [reject stale readings](freshness.md). A nonempty `next_expiry_ms` gives the earliest live hold deadline. A sale can change the answer sooner. Refresh at the deadline and reserve under lock at checkout.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-inventory-postgres --test availability
```

The [projection tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-inventory-postgres/tests/availability.rs) cover edits, blocked channels and lapsed holds.
