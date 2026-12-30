# What an order’s status tells you

A customer calls to ask about an order. It’s paid for, half packed and marked `Open`. Someone used to WooCommerce might look for **Processing** and wonder what went wrong. Nothing did. Baskrel answers three separate questions where WooCommerce uses one status.

| Question | Where Core keeps the answer | Possible answers |
| --- | --- | --- |
| Is the sale still open to change? | `order.status()` | `Open`, `Completed` or `Cancelled` |
| Does anyone owe money? | `order.balance()` | `Due`, `Settled` or `Refund` |
| Where are the goods? | A [fulfilment workflow](../how-to/selling/fulfilment.md) and the stock reservation | Stages the store defines, such as Picking and Ready |

The customer’s order is `Open`, `Settled` and in Picking. Each answer can change without the others.

This describes a store built with Core. The starter Storefront takes a simulated pickup order and has no order screen for staff.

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
