# Inventory quantities, states and receipts

The [inventory adapter](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-inventory-postgres/src/lib.rs) uses one store database. A `Key` pairs a location ID with a variant ID. Quantities are signed integers in thousandths of the stock unit. Time fields ending in `_ms` use milliseconds.

## Availability fields

| Field | Meaning |
| --- | --- |
| `on_hand` | Physical ledger balance, including committed stock. |
| `held` | Active remaining holds plus allocated, uncaptured backorder quantities. |
| `quarantined` | Recorded discrepancies and returned units held aside. |
| `blocked` | Whether the selected channel is blocked for this key. |
| `available` | Zero if blocked. Otherwise on-hand less held and quarantined, floored at zero. |
| `observed_ms` | Database observation time. |
| `next_expiry_ms` | Earliest expiry among live nonempty holds, if any. |

`availability` collapses duplicate keys and omits absent balances. `location_availability` returns every balance at one location. A channel policy can restrict the shopper’s offer further.

## Low-stock alerts

[`set_low_stock_threshold`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-inventory-postgres/src/low_stock.rs) takes an optional positive variant ID and an optional nonnegative threshold. [Set a default or override](../../how-to/products/counts.md#set-a-low-stock-threshold) only after running inventory migration 0008 and checking runtime grants.

`low_stock` returns `LowStock` rows in variant order for one location. Free stock is on-hand less live holds, allocated uncaptured obligations and quarantine, floored at zero. Channel blocks affect selling, independent of replenishment. The read is advisory. It reads balances first and then thresholds, so concurrent changes can make a result stale.

An inventory write queues a `LowStockAlert` in the same transaction when free stock moves from above to at or below the threshold under the balance lock. A new hold, increase, replacement, downward correction, backorder allocation or counter sale can do this. Capturing an existing hold or retrying a command adds no duplicate. Restocking, cancelling or letting a hold expire can bring stock back above the threshold. Alerts describe the crossing even if stock recovers before delivery.

1. In a worker transaction, call `take_low_stock_alert(tx)`. It takes one pending alert, skipping locked entries. If it returns `None`, poll again later.
2. Use `alert.stock.available` and `alert.stock.threshold` to prepare a staff notice. Key it by store and `alert.id`. Save the notice to your durable outbox in the same transaction. Roll back on any error to restore the pending alert.
3. Commit before sending. The application owns recipients, delivery and retries. Use the same dispatch key for every attempt.

## Reservation transitions

The [lifecycle](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-inventory/src/lifecycle.rs) treats a held reservation as expired at or after its deadline. These rows describe a valid request after authorization and stock checks.

| Effective state | Action | Result | New movement |
| --- | --- | --- | --- |
| Held | Capture | Captured | Sale of remaining claim |
| Held | Release | Released | None |
| Held | Expire | `TooEarly` | None |
| Captured, no reversal block | Restock | Restocked | Restock remaining claim |
| Captured, reversal blocked in PostgreSQL | Restock | `Conflict`, stays Captured | None |
| Captured | Capture | Captured | None |
| Released | Release | Released | None |
| Restocked | Restock | Restocked | None |
| Expired | Capture, release or expire | Expired | None |

Other state and action pairs conflict. The PostgreSQL adapter checks the whole reservation for an adjustment with `blocks_reversal = true` before applying a restock. A missing quantity recorded after capture, a discard or a quarantine return sets this flag. A later return of a sellable unit can still add that unit to stock. The earlier block persists.

A stock capture is separate from provider payment confirmation. Bound orders can impose additional checks. See [Reserve stock](../../how-to/products/reservations.md).

## Returned quantity

`ReturnEdit` carries a command, expected stock revision, quantity and `ReturnDisposition`. For a captured line with 1,000 thousandths returned, these are the physical effects before any other movements.

| Disposition | On-hand change | Quarantine change | Available change on an otherwise unrestricted balance |
| --- | ---: | ---: | ---: |
| `Restock` | +1000 | 0 | +1000 |
| `Discard` | 0 | 0 | 0 |
| `Quarantine` | +1000 | +1000 | 0 |

### Why a completed return can still show Captured

The [return tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-inventory-postgres/tests/returns.rs) start with three units and capture all three. Staff then discard one, quarantine one and restock the last one. With no other activity, the final balance has two units on hand, one in quarantine and one available. The reservation stays `Captured` with **zero remaining claim**. A single quarantine return that exhausts a claim also leaves it `Captured`.

| Evidence | What it establishes |
| --- | --- |
| `reservation_snapshot` | Original demand and remaining claim. An empty `remaining` vector means no more units can be returned against this claim. |
| `baskrel_inventory.adjustments` | Each command, stock revision, disposition, remaining quantity and reversal block. This includes discards. |
| `baskrel_inventory.stock_history` | Changes to physical quantity. A quarantine return appears as `return_quarantine`, a sellable return as `return`. A discard contributes no row. |

A monetary refund alone establishes no physical disposition. See [Process a return](../../how-to/selling/returns.md) for the order and payment steps.

### Return commands and revisions

`record_return` returns the recorded stock revision. [`record_returns`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-inventory-postgres/src/edits.rs) applies a nonempty batch under one reservation lock and savepoint. Each edit has a distinct positive command ID, a distinct stock key and the same initial nonnegative expected revision. Receipts follow stock key order. For three components starting at revision 7, the results are 8, 9 and 10.

An exact batch retry returns the original revisions. A mix of old and new commands fails with `KeyConflict`. Changing the disposition under the same command also conflicts. Legacy `adjust` calls with `Adjustment::Return` store a null disposition. Replaying one as an explicit `Restock` conflicts even though both put sellable stock back.

## Counter shortfall records

[`capture_counter_shortfall`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-inventory-postgres/src/backorders.rs) takes a transaction, reservation request key, channel, one positive quantity and a nonblank reason. It checks the channel and locks the balance for a new sale. Protected quantity includes other live holds, allocated uncaptured backorders and quarantine.

For a valid balance, `free = on_hand − protected`. The [counter plan](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-inventory/src/backorder.rs) computes `found_delta = max(0, requested − free)` and `closing_on_hand = on_hand + found_delta − requested`. A balance already below its commitments fails validation.

| Record in `baskrel_inventory` | Stored result |
| --- | --- |
| `reservations` and `lines` | A captured sale for the full quantity. |
| `counter_shortfalls` | Stock key, reason and original `found_delta`, including zero. |
| `shortfall_counts` | Only for a positive delta. `expected` is the opening balance for this operation and `on_hand` is the corrected balance **before** the sale. |
| `stock_history` | A positive `shortfall_found` when needed and a separate negative `capture` for the full sale. |

See [Sell a verified extra unit at the counter](../../how-to/products/shortfalls.md) for POS eligibility, evidence and retry steps.

## Errors

The adapter returns [`Error`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-inventory-postgres/src/lib.rs). The enum is non-exhaustive.

| Variant | Meaning |
| --- | --- |
| `Inventory(_)` | A domain rule failed, such as `Shortage`, `Quantity`, `UnitMismatch` or `Conflict`. |
| `KeyConflict` | A request key or command was reused with different terms, or a batch of returns mixes new commands with ones already recorded. |
| `Stale` | The expected count or revision no longer matches, or a new return names a reservation that isn't currently `Captured`. |
| `ChannelBlocked` | The sales channel is blocked for the stock key. |
| `Isolation` | The transaction isn't read committed. |
| `InvalidRecord` | A required stored record is missing or unreadable, or a batch of returns is empty, repeats a command or is otherwise malformed. |
| `Database(_)` | The database call failed. A reservation or correction naming a missing balance gives `RowNotFound`. |

For what to do next, see [fix a product or stock problem](../../how-to/products/troubleshoot.md).

## Receipt semantics

| Operation | Meaning of the returned value |
| --- | --- |
| `load_opening` | Number of newly created balances. |
| `correct` | Signed quantity change from the original correction. |
| `reserve` | Current effective state, including on exact retry. |
| `transition_receipt` | Resulting state. The replay flag compares the prior stored state with the result. |
| `allocate_restock_to_obligations` | Recorded obligation keys and allocation amounts. |
| `capture_counter_shortfall` | Original found quantity in thousandths, including on replay after a restock. |

The [opening and correction guide](../../how-to/products/counts.md) and [backorder guide](../../how-to/products/backorders.md) cover the corresponding request identities and retry rules.
