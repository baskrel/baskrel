# Order actions and revisions

[`baskrel-orders`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders/src/lib.rs) preserves the accepted quote and applies changes through an ordered history. An accepted order starts at revision zero with `Status::Open`. Status, payment balance and physical inventory state are independent.

## Commercial actions

| Action | Applicable status | Effect or restriction |
| --- | --- | --- |
| `Add` | Open | Freshly quoted rows with unused IDs. Optional `replace` credits an existing quantity in the same revision. |
| `Reduce` | Open | Credits a positive quantity. Removing the final remaining quantity fails with `LastItem`. |
| `CreditCharge` | Open or completed | Credits a positive net amount on shipping or a fee and its associated tax share. |
| `Cancel` | Open | Credits remaining sale amounts and charges. Status becomes `Cancelled`. |
| `Complete` | Open | Requires a settled balance and no pending payment. Status becomes `Completed(stamp)`. |
| `Return` | Completed | Credits eligible remaining quantity and preserves completed status. |

`remaining(id)` returns quantity. `remaining_charge(id)` returns remaining net money for a charge. On $5.00 shipping plus 10% tax, crediting $2.00 net reverses $0.20 tax and leaves $3.00 net. Cancellation can credit the remaining charge without duplicating the first adjustment.

## Payment actions

| Action | Result |
| --- | --- |
| `Payment` | Records an already confirmed capture or refund subject to ledger limits. |
| `RequestCapture` | Starts a pending collection on an open order. |
| `RequestRefund` | Starts a pending refund against the selected capture and existing credit. |
| `ResolveCapture`, `ResolveRefund` | Apply verified outcomes against matching requests, including after edits. |

A pending payment prevents another payment and completion. It can coexist with a permitted order change. See [payment states](payment-states.md).

## Revision checks

`Order::preview` applies an action to an isolated copy. `Order::apply` compares the expected revision to history length. The stamp requires a nonzero actor and a time no earlier than the previous stamp. `Stale` indicates a version mismatch. `Audit` indicates invalid actor or chronology. `Outstanding` prevents completion while payment remains unresolved or the balance is unsettled.

The [PostgreSQL command](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders-postgres/src/revisions.rs) adds a command ID unique within the order. Identical retries return the recorded revision with `replayed: true`. A changed command needs a new decision. An order-only action cannot change physical stock.

Related operations include [substitution and increase](../../how-to/selling/edits.md), [cancellation](../../how-to/selling/cancellations.md), [returns](../../how-to/selling/returns.md) and [fulfilment stages](../../how-to/selling/fulfilment.md).
