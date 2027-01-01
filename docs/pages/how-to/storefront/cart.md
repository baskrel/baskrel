# Resolve a cart or pickup problem

In the default local shop, a browser has one cart and access to its latest receipt. Use a separate browser profile to simulate another customer. Two tabs in the same profile usually share a cart.

## Ask your assistant

This needs the [read-only stock connector](stock-agent.md), running against your local shop. It reads one SKU at a time.

```text
How many woo-beanie units are available online, and how many are held for walk-ins?
```

## Adjust an order before checkout

Open **Cart**. The minus control reduces the quantity, and reducing one to zero removes the line. **Remove** clears it directly. The plus control stops at the current online limit. Check the subtotal and the total before choosing **Checkout**.

For example, two demo beanies and one plain T-shirt total $54.00. Removing one beanie reduces the total to $36.00. The walk-in unit remains unavailable online.

## Restore checkout after a conflict

| What you see | What happened | What to do |
| --- | --- | --- |
| The cart changed | Another tab changed the revision, the session ended or the server restarted. | Open `/cart` in the current session. Recheck the lines before making the edit again. |
| Less stock available | Another shopper completed checkout while the first cart was open. | Return to the cart. Use **Update to** for the offered quantity or remove the line. |
| No Checkout link | A line exceeds availability or the cart is empty. | Resolve every flagged line, then review the total. |
| Order could not be saved | The storage operation failed. | Check the server log privately, restore storage health and verify whether an order exists before trying again. |
| Receipt unavailable | The receipt belongs to another session or is no longer the most recent one. | Check the original browser and [storage mode](../storage.md). A saved order does not restore the browser session. |

## Check a possible double submission

A confirmation includes the cart revision and pickup window. An exact repeat of the most recent confirmation in the same session returns that receipt number. A different window with the old revision is stale. Starting a fresh cart and placing another order creates a different sale.

Record the receipt number and compare the SKU’s live count before taking another action. The development shop has no order-history dashboard or refund button. For real adjustments the store must implement [order corrections](../selling/edits.md) and [refund handling](../selling/refunds.md).

To reproduce a conflict safely, use the [two-browser lesson](../../tutorials/last-unit.md).

## Check the upcoming Core checkout

In a shop that enables [guest tracking](../../reference/transactions.md#guest-tracking), use a fictional guest email and a local delivery double. Opt in, then open the delivered link in another browser. Expect just that order’s items, totals and progress, not the original session receipt. Registering later does not claim the purchase. Declining tracking must still show the immediate receipt.

The [reviewed version](../../reference/storefront.md#reviewed-version) uses the browser session alone. In the upcoming checkout you can still order as a guest. Retry a guest confirmation as a guest in the original session. If your shop supplies a signed-in buyer, retries and receipt views must also match the original store, account and account revision. Switching accounts does not transfer the receipt.

To add [staff-assisted counter enrollment](../operations/accounts.md#link-another-verified-account) to a custom shop, supply a counter directory and independent approval after checkout. Test email and SMS verification with fictional contacts and a local inbox. Offer a passkey for later sign-in. Don’t allow contact-only recovery for these accounts.

Proposed retry test for the [guest checkout plan](https://github.com/baskrel/baskrel/issues/66): in a fresh PostgreSQL sample preview, open the same checkout in two tabs. Order one beanie, then submit the unchanged form in the other tab with the same pickup window and guest email, such as `guest@example.test`. Repeat that email even when tracking is unavailable. If the shop offers tracking, repeat your original tracking choice too. Both submissions should show the same receipt number and leave two beanies on hand. Payment and pickup are simulated. [Restart and check stock](../storage.md) again: two should remain, but the old browser receipt should no longer open.

If saving fails, the cart stays intact. Check whether the order committed before retrying. If the shop could not verify a signed-in buyer, resolve that problem rather than resubmitting as a guest.
