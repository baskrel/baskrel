# Fix a problem with an order or payment

Start with what the customer or staff member sees. Each section gives the likely cause and the first check. This guide is for a store built with Core. For the starter shop, [resolve a cart or pickup problem](../storefront/cart.md).

| What you see | Go to |
| --- | --- |
| The customer was charged, but the order shows a balance due | [Charged but unpaid](#the-customer-was-charged-but-the-order-shows-a-balance) |
| The order won’t take another payment | [Payment blocked](#a-new-payment-is-refused) |
| The order won’t load, or a save fails | [Load and save errors](#the-order-wont-load-or-save) |
| A return is refused | [Returns](#a-return-is-refused) |
| The order won’t complete | [Completion blocked](#the-order-wont-complete) |
| An edit fails with `Stale` | [Outdated order](#an-edit-fails-because-the-order-changed) |
| A change fails with `Audit`, `Line`, `Quantity`, `Amount` or `Empty` | [Rejected values](#a-change-is-rejected-for-its-values) |
| The order won’t cancel, or the last item won’t come off | [Cancellation blocked](#the-order-wont-cancel) |
| A refund is refused, or the customer hasn’t received it | [Refunds](#a-refund-is-refused-or-missing) |
| Two orders exist for one checkout | [Duplicate orders](#one-checkout-created-two-orders) |
| Stock didn’t change after the sale | [Stock](#stock-didnt-change-after-the-order) |
| The total is a cent different from another system | [Rounding](#the-total-is-a-cent-off) |
| The customer didn’t get an email | [Email](#the-customer-didnt-get-an-email) |

## Ask your assistant

With [guide search](../guide.md) connected, your assistant can find the advice on interrupted payments. Guide search reads public guides only. It can’t see your orders.

```text
Search the Baskrel guide for what to check after a lost connection during payment, before I ask a customer to pay again.
```

## Before you change anything

Load the current order and write down four things: its ID, its revision, `order.status()` and `order.balance()`. Then check `order.pending_capture()` and `order.pending_refund()`. A result from either one means a payment is still waiting for an answer.

This prints all of them. `Cad` is your currency type, as in [create an order](manual-order.md#save-the-order-and-hold-its-stock). Call it inside a transaction.

```rust
use baskrel_orders::Order;
use baskrel_orders_postgres::{Error, load};
use sqlx::{Postgres, Transaction};

pub async fn describe(tx: &mut Transaction<'_, Postgres>, id: i64) -> Result<(), Error> {
    let order: Order<Cad, i64> = load(tx, id, Cad).await?;
    println!("order {id}");
    println!("revision {}", order.history().len());
    println!("status {:?}", order.status());
    println!("balance {:?}", order.balance());
    println!("pending capture {:?}", order.pending_capture().map(|a| a.id));
    println!("pending refund {:?}", order.pending_refund().map(|(_, a)| a.id));
    Ok(())
}
```

`load` locks the order until the transaction ends, so keep the transaction short.

**Never charge again to test a payment.** Until you know what happened to the first attempt, a second one can charge the customer twice.

## The customer was charged but the order shows a balance

The provider may have taken the payment without the store hearing back. If `pending_capture()` returns an attempt, [recover the payment](payment-recovery.md) by looking up that attempt with the provider.

If nothing is pending, check the order’s payment history. A charge on the customer’s statement can also be an authorization, which holds money without collecting it. [Compare the authorization](payments.md) before asking for payment.

## A new payment is refused

Core wraps ledger errors, so you’ll see `Error::Payment(PaymentError::ExcessCapture)`. Through the PostgreSQL adapter it arrives as `Error::Order(..)` around that.

| Error | Meaning | What to do |
| --- | --- | --- |
| `State` | Another payment is pending, a request reused a payment ID, or a capture was requested on an order that isn’t open. | Resolve the pending attempt first. After a confirmed decline, use a new payment ID. |
| `PaymentError::Conflict` | The payment ID is recorded with different details, or the result doesn’t match the pending attempt. | Compare the ID, account and amount with the stored attempt. |
| `PaymentError::ExcessCapture` | The amount is more than the order still owes. | Reload the order and use its current balance. |
| `PaymentError::Currency` | The payment and the order use different currencies. | Correct the request. Core doesn’t convert currencies. |

## The order won’t complete

`Outstanding` means the balance isn’t settled or a payment is still pending.

- **Balance due.** Collect the remaining amount, or correct the order if the total is wrong.
- **Balance to refund.** [Refund the difference](refunds.md), then complete the order.
- **Payment pending.** [Find out what happened to it](payment-recovery.md).

## An edit fails because the order changed

`Stale` means someone else changed the order after you loaded it. Reload it, show the staff member the new version and ask them to confirm the edit again. Repeating the edit with a new revision number, without that check, can apply a decision nobody made about the current order.

## The order won’t cancel

- **The order is completed or already cancelled.** Cancelling returns `State`. For a completed order, [take the goods back as a return](returns.md).
- **The stock has already left the shelf.** The adapter returns `Error::Stock(..)`. Roll back the whole cancellation and check whether the parcel was handed over.
- **The reason is `OutOfStock` and no shortage is recorded.** The adapter returns `Error::Stock(..)`. [Record the missing units](cancellations.md#account-for-missing-units-first) first.
- **The reservation changed.** `Error::Stock(baskrel_inventory_postgres::Error::Stale)` means your stock revision is old. Reload the reservation and review it again.
- **You’re removing the last item.** Reducing it returns `LastItem`. [Cancel the order](cancellations.md) instead.

## A refund is refused or missing

| `PaymentError` | Meaning |
| --- | --- |
| `ExcessRefund` | The amount is more than the order currently owes the customer. Record the return or correction first. |
| `ExhaustedCapture` | The amount is more than that payment has left to refund. Request less, or check the order’s other payments. |
| `UnknownCapture` | No confirmed payment on this order matches the ID and provider account. |

If no error appeared but the customer has no money, check whether anyone requested the refund. A return or cancellation only creates a balance to refund. Sending the money is [a separate step](refunds.md). If `pending_refund()` returns an attempt, look it up with the provider before sending another.

## A return is refused

| What you get | Likely cause |
| --- | --- |
| `State` | The order isn’t completed, or the custom line was sold as not returnable. |
| `Line` | The line ID isn’t on this order, or it’s a shipping or fee line. Use `CreditCharge` for those. |
| `Quantity` | The quantity is zero, uses another unit, or is more than what’s left on the line. |
| Adapter `Invalid` | The line isn’t stocked, the location or variant doesn’t match the sale, or the sale didn’t record whether the line was a [bundle](returns.md#resolve-an-unknown-classification). |
| `Error::Stock(..)` | The reservation was never captured, or your stock revision is old. |

## A change is rejected for its values

| Error | Likely cause | First check |
| --- | --- | --- |
| `Audit` | The actor is `0`, or the timestamp is earlier than the order’s last change. | Compare the clocks on your servers. |
| `Line` | An unknown line ID, or an added line that reuses an ID. | List the IDs on the original quote and on each addition. |
| `Quantity` | Wrong unit, zero, or more than remains. | Call `order.remaining(line_id)`. |
| `Amount` | A charge credit is zero, in another currency or more than remains. | Call `order.remaining_charge(line_id)`. |
| `baskrel_cart::Error::Empty` | The quote has only shipping or fees. | A quote needs a product or custom line. You can’t add a charge on its own to an accepted order. |

## The order won’t load or save

These come from `baskrel_orders_postgres::Error`.

| Error | Likely cause |
| --- | --- |
| `Database(sqlx::Error::RowNotFound)` from `load` | No order has that ID in this database. |
| `Invalid` | The currency doesn’t match the order. A note was added to an unknown order. The order has payment history and the adapter was built without the `payments` feature. A projected summary column drifted from replay (repair with `rebuild_order_summary`). Or a pre-0.45 legacy row (`summary_revision = -1`) has not been backfilled yet. |
| `Invalid` from `accept` | The order ID is not positive, `OrderMeta` is invalid, or the order already has changes. Accept it before applying any. |
| `Conflict` from `accept` | The order ID belongs to different terms, `OrderMeta` or acceptance stamp, or `(store_id, order_number)` is already used by another order in the same store. |
| `Conflict` from a command | The command ID was used for something else, or the payment is already recorded under another command ID. |
| `Stale` | The order changed after the employee reviewed it. |

## One checkout created two orders

Compare the two order IDs and the time each was accepted. Calling `accept` again with the **same** order ID, `OrderMeta`, terms and acceptance stamp returns `Ok(false)` and creates nothing (changing valid metadata on the same order ID returns `Error::Conflict`). A second order means the application created a new ID for the retry.

Decide with the customer which order to keep, then cancel the other and refund any payment on it. To prevent it happening again, [finalize the checkout and order together](checkout.md#finalize-the-order-and-session-together).

## Stock didn’t change after the order

Accepting an order doesn’t reserve stock by itself. The store must reserve it in the same transaction. Look for a reservation linked to the order.

If there is one, check which count you’re reading. A reservation lowers **available** stock straight away. **On-hand** stock falls only when the goods are [recorded as leaving](../products/reservations.md). See [investigate unavailable stock](../products/availability.md) for the full calculation.

## The total is a cent off

The two systems probably round tax at different points. Rounding each line and rounding the subtotal can both be valid and still differ by a cent. [Compare the two methods](../../explanation/money.md), then check which one each system uses. Don’t adjust the order by hand to make it match.

## The customer didn’t get an email

Changing an order doesn’t send mail. Check that the store queued a message for this event. If it did, [find its delivery state](../operations/mail.md) before sending another copy.

## If you still can’t explain it

Pause changes to the order and give the investigator:

- the order ID, revision, status and balance
- each payment ID, its provider account, amount and time
- the exact error and the action that caused it
- what the provider’s own records show

Leave out card details, tokens and full provider responses. To report a fault in Core, reproduce it with fictional data and [open an issue](https://github.com/baskrel/baskrel/issues).
