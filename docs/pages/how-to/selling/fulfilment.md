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
