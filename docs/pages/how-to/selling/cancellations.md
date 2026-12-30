# Cancel an order and release its hold

Use `baskrel_orders_postgres::cancel` for one open order backed by one complete reservation. This operation requires the `inventory` feature. A store that splits an order over independent reservations must coordinate those holds separately. Cancelling just one would strand the others.

## Identify what has moved

Load the order and resolve the reservation from the store’s own allocation records. Compare its remaining items, order revision, inventory edit revision and current payment status. A customer-supplied reservation key cannot establish ownership.

| Observation | Next step |
| --- | --- |
| Order open, goods held | Preview cancellation and release below. |
| Physical stock already captured | Stop cancellation. Verify fulfilment and use the [returns workflow](returns.md) for received goods on a completed order. |
| Payment captured, physical stock held | Cancel the hold, then review the refundable balance. |
| Payment result unknown | Keep the attempt pending and [reconcile it](payment-recovery.md) even after cancellation. |

## Account for missing units first

If a customer changes their mind, use `Reason::CustomerRequest`. If staff cannot locate stock, count the actual missing quantities. Under the order lock use `baskrel_inventory_postgres::adjust` with `Adjustment::Missing` and the affected physical keys. Preserve the returned stock revision for cancellation.

For example, the shelf record shows three units and the order holds two. Staff find that one of the three is missing. If that unit was part of the hold, record one missing and release the remaining one. With no other holds, two units can be offered again. Simply releasing both would advertise a unit staff could not find.

## Confirm cancellation

Preview `Action::Cancel(reason)` and verify the remaining merchandise, fees and shipping credits. Obtain approval for the order and stock revisions. In one transaction call `cancel` with the order ID, currency, trusted reservation key, expected stock revision and authorized command. Save the paired receipt and audit facts.

This example cancels order 820. The employee reviewed order revision 2 and reservation revision 1. A reservation that has never been edited is at revision 0.

```rust
use baskrel_orders::{Action, Reason, Stamp};
use baskrel_orders_postgres::{CancellationReceipt, Command, Error, cancel};
use sqlx::{Postgres, Transaction};

pub async fn cancel_order_820(
    tx: &mut Transaction<'_, Postgres>,
    at_ms: i64,
) -> Result<CancellationReceipt, Error> {
    let command = Command {
        id: 9001,
        expected: 2, // the order revision the employee reviewed
        stamp: Stamp { actor: 17, at_ms },
        action: Action::<Cad, i64>::Cancel(Reason::CustomerRequest),
    };
    cancel(tx, 820, Cad, "order-820", 1, command).await
}
```

`Cad` is your currency type, as in [create an order](manual-order.md#save-the-order-and-hold-its-stock).

A released hold does not increase physical on-hand counts. A hold already expired remains expired. A physically captured reservation causes rejection. Roll back the whole command if the stock operation fails. Reuse the original approved identity on an uncertain commit and inspect `replayed`.

## Check money and stock separately

For a $45.00 order with $20.00 captured, full cancellation brings gross to zero and leaves $20.00 refundable. Verify stock availability, then follow [partial refunds](refunds.md) for the captured tender. An unresolved late payment can increase that credit.

Run the [cancellation scenarios](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders-postgres/tests/orders/cancellation.rs) on [disposable PostgreSQL](../postgres.md).

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --all-features --test orders cancellation
```

The tests include rollback, late settlement, shortage evidence and expiry.
