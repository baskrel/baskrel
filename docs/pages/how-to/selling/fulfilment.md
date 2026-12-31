# Track picking, inspection and handover

Use `baskrel-order-workflow` to track a store’s packing queue separately from its [commercial order status](../../reference/selling/order-actions.md). The store defines the stages, grants and persistence. This guide uses a custom pickup workflow. The starter Storefront does not expose a staff queue.

## Advance a staff ticket

Ask to move a ticket from stage 1 to stage 2. Preview [`orders.advance`](../../reference/operations/staff-tools.md#orders-and-payments) with the order revision, workflow version, progress revision and destination stage. Check `ReadOrder`, `AdvanceFulfilment` and the exact transition grant. After a move from progress revision 0 to 1 the commercial revision can still be 0. Reload if another picker moved it first.

Request `orders.complete` separately with `CompleteOrder`, `ReadOrder` and `ReadBalance`. Verify the balance is settled and there are no pending operations or open authorizations. Completion does not collect payment or deduct stock.

## Describe the permitted route

Give each stage and permission a stable identity. Construct `Workflow::new` with a positive policy version, initial stage `Requested` and one tuple per allowed movement.

| From | To | Required grant | Operator check |
| --- | --- | --- | --- |
| Requested | Picking | Prepare | Confirm the order and current allocation. |
| Picking | Ready | Inspect | Compare packed quantities to the accepted order. |
| Ready | Picking | Inspect | Record a discrepancy and send the parcel back. |
| Ready | Collected | Handover | Confirm the recipient and physical handover. |

Call `require_terminal(Collected)` to check that every branch has a route to collection and the final stage has no outgoing edge. Rework is possible. A duplicated edge, self-loop or unreachable branch is a policy error.

## Advance a ticket once

1. Call `start` with a trusted actor and timestamp. Save the starting stamp, policy version and progress revision zero against the correct store and order.
2. Lock that progress record. Check `permission(from, to)` and verify the actor’s actual grant for this order. A listed permission alone does not authorize the operator.
3. Call `advance` with the reviewed progress revision, destination, verified grant and server stamp. Persist the transition and updated revision atomically.
4. When the ticket reaches Ready, verify payment and stock separately. A stage transition cannot deduct inventory, charge a card or apply `Action::Complete`. Coordinate those operations through the store’s checkout and order services.

If a picker moves Requested to Picking, revision becomes one. A second worker still viewing revision zero receives `Stale`. Reload before continuing. A picker with only Prepare cannot mark an item Ready. If inspection finds a missing item, use [an approved substitution or reduction](edits.md) before marking the revised order Ready.

This program builds that route, moves a ticket to Ready and shows two refusals.

```rust
use baskrel_order_workflow::{Error, Workflow};
use baskrel_orders::Stamp;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Stage {
    Requested,
    Picking,
    Ready,
    Collected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Grant {
    Prepare,
    Inspect,
    Handover,
}

fn main() -> Result<(), Error> {
    use {Grant::*, Stage::*};
    let route = Workflow::new(
        1,
        Requested,
        [
            (Requested, Picking, Prepare),
            (Picking, Ready, Inspect),
            (Ready, Picking, Inspect),
            (Ready, Collected, Handover),
        ],
    )?
    .require_terminal(Collected)?;

    let at = |actor, at_ms| Stamp { actor, at_ms };
    let mut ticket = route.start(at(17, 1))?;
    route.advance(&mut ticket, 0, Picking, Prepare, at(21, 2))?;

    println!("{:?}", route.advance(&mut ticket, 0, Ready, Inspect, at(22, 3)));
    println!("{:?}", route.advance(&mut ticket, 1, Ready, Prepare, at(21, 3)));
    route.advance(&mut ticket, 1, Ready, Inspect, at(22, 4))?;
    println!("{:?} at revision {}", ticket.stage(), ticket.revision());
    Ok(())
}
```

```text
Err(Stale)
Err(Permission)
Ready at revision 2
```

Core has no database adapter for progress. Your application stores the policy, the starting stamp and each transition.

## Resume after a restart

Load the original immutable policy version and use `restore(version, started, history)`. Compare the restored revision with the store’s locked record. A missing tail can otherwise resemble a shorter valid history. Stop on a gap, a mismatched stage or a changed policy. Keep old policy versions available for active orders.

Run the [progress tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-order-workflow/tests/progress.rs) to verify permission denial, concurrent revisions and a rework cycle.

```sh
cargo +stable test --locked -p baskrel-order-workflow --test progress
```

## Record a parcel and queue one notice

For a delivery, use `baskrel-orders-postgres` to record what left in each parcel. Run its migrations through `0020_shipments_scrub.sql` on a dedicated connection. Give the runtime role SELECT and INSERT on `baskrel_orders.shipments` and `baskrel_orders.shipment_items`. The order lock also needs UPDATE on the order row. For notifications, set up the [mail outbox](../operations/mail.md) in the same store database.

Suppose order 820 has three mugs on line 10. Two leave today. After checking staff access, payment, physical allocation and the carrier handover, build a `Shipment` with a positive ID unique within this order. Use the reviewed order revision and a trusted actor and time. Here the store uses unit code 3 for individual mugs.

```rust
use baskrel_orders::Stamp;
use baskrel_orders_postgres::Shipment;
use baskrel_values::Quantity;

let parcel = Shipment {
    id: 1,
    expected: 0,
    stamp: Stamp { actor: 17, at_ms: 1_800_000_000_000 },
    carrier: "Test Express".into(),
    tracking_number: "PKG-1".into(),
    items: [(10, Quantity::from_thousandths(2000, 3))].into(),
};
```

1. Inside `baskrel_postgres::transaction`, call `record_shipment(tx, 820, currency, &parcel).await?` with the order currency. The adapter locks the order. Each line must have a positive quantity in its stored unit. Core subtracts earlier parcels from the current uncredited quantity. Another parcel of two mugs now fails. One mug fits.
2. On `true`, queue a transactional `OutboundMessage` with `baskrel_mail_postgres::enqueue(tx, store, now_ms, &notice).await?`. Verify the recipient against the order. Put carrier and tracking details in the body, use a redacted audit and reserve a stable key such as `shipment-820-1` for this notice. A new parcel needs a new notice. If the enqueue receipt has `replayed == true`, return a conflict and investigate the key. Propagate every error to roll back the transaction. Run the mail worker after commit.
3. If the response is lost, recheck permission and repeat the exact parcel, including its stamp. A matching retry returns `false`. Skip enqueue. A changed parcel under the same ID returns `Conflict`, and so does a retry with the original number after erasure has redacted it. Submitting `[redacted]` as the number always returns `Invalid`, even as an exact retry. For a new parcel with a stale revision, reload the order and check the allocation again.

**Which parcels have left for order 820?** Check the caller’s access to this order before calling `list_shipments(tx, 820).await?`. Results are in parcel ID order. Show the buyer only their tracking details and packed items. Keep staff IDs private. Order [export, erasure and retention sweeps](../operations/profile-retention.md#export-erase-and-retain-personal-data-across-adapters) cover tracking numbers. Erasure replaces the number with `[redacted]` and keeps the carrier and quantities. A parcel recorded before migration 0020 could already hold that value. To confirm erasure, check that `scrubbed_at_ms` is set in `baskrel_orders.shipments` or in `ExportedShipment` from `export_order_personal_data`. `list_shipments` omits it. The [transaction tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders-postgres/tests/orders/shipments.rs) demonstrate a split shipment, a failed notice and competing dispatches.

Recording a parcel leaves the order revision, payment, stock and workflow stage unchanged. Coordinate later edits and cancellations under the same order lock. Commercial actions do not check parcel history. A return reduces the uncredited quantity and leaves the original dispatch on record. Reconcile returns before sending further goods.
