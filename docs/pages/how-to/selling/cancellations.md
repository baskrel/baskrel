# Cancel an order and release its hold

Use `baskrel_orders_postgres::cancel` for one open order backed by one complete reservation. This operation requires the `inventory` feature. A store that splits an order over independent reservations must coordinate those holds separately. Cancelling just one would strand the others.

## Choose the staff cancellation

Ask “Preview cancelling order number 820. Show the stock release, credit and any unresolved payment.” Both [cancellation tools](../../reference/operations/staff-tools.md#orders-and-payments) require order, totals and balance access. Enable `mcp`, `payments` and `inventory` in the order adapter. Check the locked evidence before choosing a grant.

- Use `orders.cancel_unpaid` with `CancelUnpaid` for an eligible open order without a previous payment, live payment authorization or pending operation. It starts at Routine in a new policy.
- Use `orders.cancel_committed` with `CancelCommitted` for any previous payment, even if refunded, an open authorization or an unresolved payment. It always requires Passkey.

In the example, order number 820 has ID 230820, CAD 45.00 total and CAD 20.00 collected. Preview the committed cancellation.

```json
{"id":"230820","revision":"2","stock_revision":"0","reason":"customer_request","preview":true,"request_key":""}
```

Check the CAD 20.00 refundable amount and the whole reservation. Submit with a new key and `preview` false. The reservation stays held until independent approval commits. If a new authorization appears even at the same order revision, stop. Recheck the terms and required grant. Never switch tools automatically. Missing allocation evidence or physical capture also blocks cancellation. Use a separate coordinated workflow for multiple holds, bundles or deferred obligations. Arrange any [void](voids.md), [refund](refunds.md) or notification separately.

## Identify what has moved

Load the order and resolve the reservation from the store’s own allocation records. Compare its remaining items, order revision, inventory edit revision and current payment status. A customer-supplied reservation key cannot establish ownership.

| Observation | Next step |
| --- | --- |
| Order open, goods held | Preview cancellation and release below. |
| Physical stock already captured | Stop cancellation. Verify fulfilment and use the [returns workflow](returns.md) for received goods on a completed order. |
| Payment captured, physical stock held | Cancel the hold, then review the refundable balance. |
| Payment result unknown | Keep the attempt pending and [reconcile it](payment-recovery.md) even after cancellation. |

## Cancel unpaid orders after a timeout

“Which unpaid orders will be cancelled today?” A store that allows 30 minutes to pay can check at 10:30 for orders accepted at or before 10:00. An open order with a positive total and no payments is a candidate. The check skips orders with any confirmed payment history, including partial payments and fully refunded captures. It also skips unresolved attempts, pending authorizations or voids, open authorizations, and orders with a saved [offline method](payments.md#take-a-bank-transfer-or-cheque) such as a bank transfer. Staff cancel those themselves. Reconcile unknown results before acting.

The store schedules this sweep. Enable both `inventory` and `payments` on `baskrel-orders-postgres` and run the orders, inventory and payments migrations. Use the [transaction helper](../../reference/transactions.md) and route payment requests through the order adapter so they take the same order lock.

1. Call `unpaid_candidates(tx, store_id, Cad, now_ms, 1_800_000, after_id, 100)` with a positive `store_id` and trusted Unix milliseconds. Start at ID zero. Advance to the last returned ID on every page, including when you skip orders. Stop on an empty page and start the next sweep at zero. The page limit is 1–1,000 and the timeout must be positive. Both `unpaid_candidates` and `cancel_if_unpaid` fail closed with `Error::Invalid` if any pre-0.45 legacy row (`summary_revision = -1`) has not yet been backfilled via `rebuild_order_summary`.
2. For each ID, start a separate transaction. Lock the order with `load`. Check the store’s approval for automatic cancellation and confirm this is an eligible online order. Exclude orders with deferred terms, unrecorded payments or multiple reservations. Resolve the full reservation and stock revision from trusted allocation records.
3. Build a `Command` using a stable ID, the locked order revision, a trusted worker stamp and `Action::Cancel(Reason::Correction)`. Call `cancel_if_unpaid(tx, store_id, id, Cad, key, stock_revision, 1_800_000, command)`. It checks store ownership, backfill readiness, the deadline against the command stamp and payment state again under lock; missing or cross-store order IDs return `Error::Invalid`.
4. For `Ok(Some(receipt))`, record the timeout reason and paired receipt in the same transaction. Follow the replay and rollback rules below. For `Ok(None)`, leave the order and stock alone. A payment or an offline method may have arrived since discovery. On error, roll back, investigate that order and continue the page.

The deadline runs from order acceptance. Clearing an offline method from an order older than the timeout makes it eligible at the next sweep. A pending payment does not extend the inventory lease. If stock expires first, a later cancellation preserves that expiry.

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
