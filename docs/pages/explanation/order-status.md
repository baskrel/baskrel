# What an order’s status tells you

A [private guest link](../reference/transactions.md#guest-tracking) shows the original items, current totals and balance, payments and refunds, sale status and number of recorded shipments. A shipment count does not mean every item shipped or a pickup is ready. The link excludes contacts, addresses, references and all notes.

A customer calls to ask about an order. It’s paid for, half packed and marked `Open`. Someone used to WooCommerce might look for **Processing** and wonder what went wrong. Nothing did. Baskrel answers three separate questions where WooCommerce uses one status.

| Question | Where Core keeps the answer | Possible answers |
| --- | --- | --- |
| Is the sale still open to change? | `order.status()` | `Open`, `Completed` or `Cancelled` |
| Does anyone owe money? | `order.balance()` | `Due`, `Settled` or `Refund` |
| Where are the goods? | A [fulfilment workflow](../how-to/selling/fulfilment.md) and the stock reservation | Stages the store defines, such as Picking and Ready |

The customer’s order is `Open`, `Settled` and in Picking. Each answer can change without the others.

This describes a store built with Core. The starter Storefront takes a simulated pickup order and has no order screen for staff.

## What can the buyer check?

**Is my order ready for pickup, and what do I still owe?** Enable `buyers` on `baskrel-orders-postgres` and use a [verified personal session](../how-to/operations/accounts.md#find-a-personal-order). In a fresh read-committed transaction, call `buyer_status(tx, session, PurchaseRef::Number("A12"))`. You can also use `PurchaseRef::Id(820)`. Both reads below lock the order and recheck access. Commit before displaying the result. Give the same not-found response for every `Ok(None)`.

- `order.status` describes the sale. A positive `order.balance_minor` is due, zero is settled and a negative amount is refundable. `captured_minor` and `refunded_minor` count confirmed money only. Check `pending_capture` and `pending_refund` separately.
- `parcels` lists actual dispatches with line quantities, carrier and any retained tracking number. A partial shipment says nothing about the rest. For pickup, record a customer-visible note when the store’s workflow reaches Ready or Collected. `notes` contains the recorded times and messages, not the staff workflow. Never infer collection from payment or completion.

For an itemized receipt call `buyer_detail(tx, session, reference, currency)` instead. Supply the order currency and enable `payments` for stores with payment history. The result includes the same status plus the original quote and changes in revision order. Show the saved names and choices, not today’s catalogue. The fixed coupon amount is already included in the discount. The quote does not record a coupon code. Use the stored line taxes, signed credits and revised totals rather than rounding again. A substitution credits the old line and adds a new quote.

Only publish messages and tracking details intended for the buyer. Keep internal notes, addresses and payment evidence out of the response. These personal reads do not grant guest or assistant access.

## Follow one order

A shopper buys two mugs for $37.80 including tax, collects them and returns one.

| Event | Status | Total | Paid | Balance |
| --- | --- | ---: | ---: | --- |
| Order accepted | `Open` | $37.80 | $0.00 | $37.80 due |
| Card charge requested | `Open` | $37.80 | $0.00 | $37.80 due |
| Provider confirms the charge | `Open` | $37.80 | $37.80 | Settled |
| Shopper collects the mugs | `Completed` | $37.80 | $37.80 | Settled |
| One mug comes back | `Completed` | $18.90 | $37.80 | $18.90 to refund |
| Provider confirms the refund | `Completed` | $18.90 | $18.90 | Settled |

Two rows often surprise people. Asking for a charge doesn’t change the balance, because the provider hasn’t confirmed it yet. Taking a mug back doesn’t pay the shopper, because a return and a refund are separate decisions. You can [run a shorter version of this order](../tutorials/refund.md) yourself.

## Find the WooCommerce status you expect

There’s no exact conversion. This table shows the closest state for each [WooCommerce status](https://woocommerce.com/document/managing-orders/order-statuses/).

| WooCommerce | Closest state in Core |
| --- | --- |
| Draft | No order yet. The buyer has a cart or a [saved checkout](../how-to/selling/checkout.md). |
| Pending payment | `Open` with a balance due. |
| On hold | `Open` with a payment request waiting for confirmation. |
| Failed | `Open` with a balance due and a declined payment in the history. |
| Processing | `Open` and settled. A fulfilment stage shows how far packing has gone. |
| Completed | `Completed`. |
| Cancelled | `Cancelled`. Money already collected shows as a balance to refund. |
| Refunded | No separate status. A refund leaves the status as it was, and the history records it. |

## Why the status doesn’t do more

One status has to stand for payment, packing and paperwork at once. Those don’t always move together. A card charge can be confirmed after the customer cancels. A paid order can lose an item because the shelf was empty. With separate answers, staff can see that a cancelled order still owes the customer money.

It also means that changing a status doesn’t trigger work outside the order. Cancelling does credit the remaining items and charges on the order itself. Completing an order doesn’t remove stock or send an email. The store does each of those as its own step, often in the same database transaction. If you expect an email when an order completes, [queue it](../how-to/operations/mail.md).

## When an order can complete or cancel

An order can complete once its balance is settled and no payment is waiting for an answer. Only an open order can be cancelled. After completion, use a [return](../how-to/selling/returns.md) instead. Both `Completed` and `Cancelled` are final. You can’t set an order back to `Open`.

For every permitted change, see [order actions](../reference/selling/order-actions.md). If an order is refusing a change, [work from the symptom](../how-to/selling/troubleshoot.md).
