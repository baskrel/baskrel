# Keep checkout totals clear when a cart changes

A customer adds another item and qualifies for a lower unit price. That change can also affect a coupon or a free delivery threshold. Baskrel gives stores the calculations to update the quote before the customer commits.

## Explain the total

A quote can show merchandise, reductions, delivery, fees and tax. The store chooses the eligible products and the rules for its destination. A discount can reduce taxable merchandise. When a gift card pays part of the bill, the remaining balance due changes while the merchandise prices stay the same.

## Which taxes were charged on order 820?

Ask an authorized operator to open the accepted order and check each tax code and amount. For example, an order might show $5.00 for FED and $9.98 for PROV. A later rename leaves those codes in place. Older orders may have only rate IDs. Check the original invoice for missing labels and list later credits separately.

## Which tax rates start next month?

A store using Core tax schedules can list schedules for each known tax class and check start times against next month’s boundaries in the store’s time zone. Ask the operator for the affected regions, postal prefixes and rate codes. The store can export the definitions as CSV. An import adds new schedules and rejects the whole file if any window overlaps another for the same place and class. Only future schedules can be deleted. Accepted orders keep their original tax amounts.

## Which delivery rates apply to Quebec?

Check the postal code as well as the province. For example, a store may offer a local courier for codes beginning with H2X and a provincial service elsewhere in Quebec. Only the most specific matching zone supplies rates. Check the basket after discounts, any bulky items excluded from free delivery and the buyer’s account restrictions. Ask the store to confirm the current offers at checkout.

Stores can save zones, rates, pickup location IDs and free delivery exclusions together in PostgreSQL. If two operators edit the same revision, the second must reload and review the first change before saving again.

## Review coupons

Which coupons expire this month? If the store registers the coupons.list staff tool and grants your profile List, ask your assistant to check every page of the store’s coupons. Compare expiry times in the store’s time zone and flag inactive codes. Usage includes reserved and committed uses. Released holds do not count. Looking up a known code requires a separate permission.

## Hold the order together

Stores can save a customer’s selections and check current prices when the customer returns. At checkout, the store can confirm the reviewed terms and reserve the stock in one database transaction. If another buyer takes the last unit, the customer can review what changed.

## Will changing the default size change a saved cart?

For product 41, the shopper saves red S and red M on separate lines. Changing the default to M leaves both sizes intact. Adding another red S increases only the small line. Both quantities count towards the same variant’s order limit. If a size disappears or moves to another variant, ask the shopper to choose again. Older carts may need a size before checkout.

## Can I return just the medium shirt?

Yes. In a Core checkout that saves choices, one red S and one red M can share one hold for two shirts. If only one remains, the whole sale fails under strict stock rules. A shop that allows backorders can ask the buyer to agree which size will arrive later.

After a lost response, the store can check the original submission and recover its receipt without taking stock twice. The receipt still shows both sizes after a rename. Staff should verify delivery, then return the medium by its original line. The small stays on the order. If an older receipt has no recorded size, check the original sales documents.

## Can a parked basket keep two sizes of one shirt?

Yes. A register using Core selections can park small and medium on separate lines even when they share one SKU. The cashier can check each size after resuming. The register rechecks both lines before sale. Use the size on the original receipt to choose the line to return.

## Handle an interruption

A lost connection after payment can leave a shopper unsure whether to try again. A store using Baskrel’s payment records can look up the original attempt and reconcile it with its payment provider before asking for another payment.

## Which unpaid orders will be cancelled today?

Your store can schedule a store-scoped check for unpaid orders. With a 30-minute limit, an order accepted at 10:00 becomes eligible at 10:30. The store chooses which orders the policy covers. The check skips partial payments, unresolved payment attempts and open authorizations. Cancellation releases the remaining stock hold. An expired hold stays expired.

## Which orders are still open from last week?

A store using Core’s PostgreSQL order adapter can list and filter its orders and counter sales by store, status, date range, customer ID, channel, balance state, pending payment flag, order ID or order number prefix with keyset pagination. To find open orders from last week, query the store’s open status over last week’s UTC millisecond boundaries and step through each page cursor until none remains. Orders store no buyer name, email or address in Core; join those from the store application by order or customer ID.

## Correct an order

A replacement, quantity change or cancellation leaves a history of what changed. Staff can compare the revised order with confirmed payments and see whether a balance remains to collect or refund.
