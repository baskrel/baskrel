# Fix a problem at the counter

Start with what the cashier sees. This guide is for a register built with Core. The starter Storefront has no register. For web orders, [fix an order or payment](troubleshoot.md).

Database calls return `baskrel_pos_postgres::Error`. Rule failures from `baskrel_pos` appear inside it as `Pos(...)`, so a stale drawer can show as `Pos(Stale)`.

| What you see | Go to |
| --- | --- |
| The drawer won't open, count or close | [Drawer](#the-drawer-wont-open-count-or-close) |
| A scan finds nothing | [Scanning](#a-scan-finds-nothing) |
| A discount is refused | [Discounts](#a-discount-is-refused) |
| The payment split is refused | [Payments](#a-payment-split-is-refused) |
| The sale won't commit | [Sale](#the-sale-wont-commit) |
| A return is refused | [Returns](#a-return-is-refused) |

**Don't collect money again to test.** If a terminal charged and the commit failed, check that terminal reference first. A rolled-back database does not reverse a card charge.

## The drawer won't open, count or close

| Result | Likely cause |
| --- | --- |
| `NotFound` on `open_session` | The device was never registered with `register_device`. |
| `Conflict` on `open_session` | The register already has an open session, the currency differs, or the request key was used with other details. Close an open session first. Otherwise use the register's currency and the original details. |
| `Stale` or `Pos(Stale)` | The session changed after you loaded it. Reload it and count again if cash moved. |
| `Pos(Invalid)` on close | A count was given but no opening float was recorded, or the time is earlier than the last event. |
| `Pos(InvalidState)` on a movement or close | The session is closed, or a second `FloatOpen` was recorded. |
| `Pos(InvalidState)` on `prepare_z_close` | The session is still open. |
| `Conflict` on `build_reconciliation` | A saved close and its archived evidence disagree. Withhold the result and [check the archive](../operations/evidence.md#investigate-an-interrupted-issue). |

If the count is off, recount, then check for a sale or refund also entered as a movement. See [count the drawer](register-close.md#reconcile-the-cash-before-closing).

## A scan finds nothing

`lookup` is your code. `Ok(None)` means your mapping has no entry for that code in this store. An error means the lookup itself failed. Check the store ID, leading zeros and whether the scanner adds a prefix. If you use the [PostgreSQL catalogue](../../reference/products/catalogue.md#barcodes), compare the scan with the code returned by `load_barcode` for the target product or variant. Publishing a product does not assign a barcode.

## A discount is refused

| Error | Meaning |
| --- | --- |
| `DiscountConflict` | The basket already has a coupon or a manual discount. Call `clear_promotion` first. |
| `NotDiscountable` | The line or basket allows no discount. |
| `Invalid` | The amount is zero or larger than what can be discounted, or the reason is blank. |

A committed manual discount also needs a confirmed `ManualDiscountOverride` permit.

## A payment split is refused

| Error | Meaning |
| --- | --- |
| `OverTender` | A non-cash amount exceeds the total, change is due on a method that gives none, or cash was added after the total was covered. |
| `InsufficientTender` | The cash is more than the exact amount but less than the rounded amount. For $5.03 rounded to $5.05, $5.04 is refused. Exactly $5.03 is accepted. |
| `InvalidTender` | Unknown or disabled tender code, repeated payment ID, a zero amount (unless rounding brings the cash due to zero), or a reference Core rejects. |

A terminal reference holds letters, digits and `:._-`, up to 64 bytes. Core refuses 13 or more digits in all, so that a card number can't be stored. It also refuses any part of 24 or more characters between separators. Cash that leaves part of the total unpaid is not an error. The plan reports `remaining_due_minor` and the sale is `OpenPartial`. When you finish that sale with `complete_partial_sale`, the new payments must cover the rest, or it returns `Pos(InsufficientTender)`.

## The sale won't commit

| Result | Likely cause |
| --- | --- |
| `Pos(InvalidState)` | The session is closed, or the basket is parked, committed or discarded. Open a session, resume a parked basket or start a new one. |
| `Stale` | The basket changed after you reviewed it. Reload and confirm with the customer. |
| `Invalid` | A stock line names a location other than the register's, or a coupon and its rule weren't supplied together. |
| `Conflict` | The request key was reused with different details, or a coupon, company price or bundle was sent without a basket. |
| `Isolation` | The transaction is not `READ COMMITTED`. |

Retry an uncertain commit with the **same** request key and inputs.

## A return is refused

| Result | Likely cause |
| --- | --- |
| `Pos(InvalidState)` | The line can't be returned, such as a fee, or the sale record isn't completed. |
| `Pos(Unauthorized)` | The permit doesn't match this operation, currency or register. |
| `Invalid` | The order isn't completed, so use [partial-sale recovery](pos.md#commit-or-recover-the-sale). Or a bundle line was sent to `return_pos_line`, or the reverse. |
| `NotFound` | Check whether the order is a counter sale. If it isn't, use the [web return](returns.md). If it is, a linked record is missing, such as its stock hold, session or original payment. Stop and investigate. |
| `Pos(InsufficientRefundable)` | The amount exceeds what the original payments can still return. |

## If you still can't explain it

Stop using that register and write down the session ID and revision, the order ID, the request key, the exact error and the terminal reference. Leave out card numbers and tokens. To report a fault in Core, reproduce it with fictional data and [open an issue](https://github.com/baskrel/baskrel/issues).
