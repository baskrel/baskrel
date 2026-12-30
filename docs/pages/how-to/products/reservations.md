# Reserve stock and complete or release a hold

A pickup order needs the last two boxes. Two shoppers can see them simultaneously. Use **Core inventory** to accept one claim under lock and return a shortage to the other. A cart or search result alone cannot guarantee those boxes.

## Create one request for the basket

Authorize checkout in the application. Select the actual store database, sales channel and stock location. Map each order line to base units. Expand [assortments](bundles.md) to their components. Use a stable key for this attempt and a fixed future deadline in UTC milliseconds from a trusted clock.

In a read-committed transaction, reserve the lines together. The example assumes `expires_ms` has already been computed and saved with this attempt.

```rust
use baskrel_inventory_postgres::{Key, reserve};
use baskrel_values::Quantity;

let boxes = Key { location: 4, variant: 4101 };
let demand = [Quantity::from_thousandths(2000, boxes)];
let receipt = reserve(tx, "pickup-910-hold-1", "web", expires_ms, &demand).await?;
```

Core combines repeated stock keys and checks all quantities. A new successful hold returns `Held` with `replayed = false`. It reduces availability by two and leaves on-hand unchanged. Save the order binding in the same transaction. For an existing order lock the order before inventory. Propagate failures and await rollback before telling the shopper to try again.

## Recover a lost reply

After reauthorization, retry the same channel, expiry, key and demand. The receipt returns the **current** effective state. If a slow response arrives after expiry, an exact retry may already show `Expired`. Confirm that the other participating records agree about replay before committing.

A changed deadline under the same key causes `KeyConflict`. Check the original request before starting a genuinely new attempt. A new hold requires current stock and a fresh key.

## Change the order before collection

Read `reservation_snapshot` under lock to compare original demand with the remaining claim. Coordinate stock changes with the authorized order revision. Use a stable command ID and the expected stock revision.

- One additional box of the same held variant calls for `increase` with the positive delta.
- Reducing two boxes to one calls for `adjust` with `Adjustment::Release` if staff verified the freed unit is sellable.
- Replacing a missing box calls for `substitute` with `Disposition::Missing`. This protects the discrepancy from another sale while checking the replacement. Use `Disposition::Release` for a verified sellable original.

These changes preserve the original expiry. Confirm revised prices and shopper approval in the store.

## Complete the stock movement

Call `transition_receipt` with the reservation key and `Action::Capture` when the sale is authorized. Only `Captured` confirms the inventory movement. A late capture can return `Expired` successfully without moving a box. If a payment may have succeeded, follow [payment recovery](../../explanation/recovery.md) before taking another payment.

For an abandoned standalone hold use `Action::Release`. For a bound order use the [cancellation workflow](../selling/cancellations.md) so the order revision and inventory remain consistent. A captured sale requires a [return decision](../selling/returns.md). Review [states and return dispositions](../../reference/products/inventory.md).

Run the competition, retry and rollback checks with [disposable PostgreSQL](../postgres.md).

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-inventory-postgres --test stock
```
