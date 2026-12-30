# Keep checkout totals clear when a cart changes

A customer adds another item and qualifies for a lower unit price. That change can also affect a coupon or a free delivery threshold. Baskrel gives stores the calculations to update the quote before the customer commits.

## Explain the total

A quote can show merchandise, reductions, delivery, fees and tax. The store chooses the eligible products and the rules for its destination. A discount can reduce taxable merchandise. When a gift card pays part of the bill, the remaining balance due changes while the merchandise prices stay the same.

## Which tax rates start next month?

A store using Core tax schedules can list schedules for each known tax class and check start times against next month’s boundaries in the store’s time zone. Ask the operator for the affected regions, postal prefixes and rate codes. The store can export the definitions as CSV. An import adds new schedules and rejects the whole file if any window overlaps another for the same place and class. Only future schedules can be deleted. Accepted orders keep their original tax amounts.

## Review coupons

Which coupons expire this month? If the store registers the coupons.list staff tool and grants your profile List, ask your assistant to check every page of the store’s coupons. Compare expiry times in the store’s time zone and flag inactive codes. Usage includes reserved and committed uses. Released holds do not count. Looking up a known code requires a separate permission.

## Hold the order together

Stores can save a customer’s selections and check current prices when the customer returns. At checkout, the store can confirm the reviewed terms and reserve the stock in one database transaction. If another buyer takes the last unit, the customer can review what changed.

## Will changing the default size change a saved cart?

A shop using Core’s cart review keeps the complete selection. If a shopper saved a small red shirt, a new default of medium leaves that shirt small. If small disappears or now points to another variant, ask the shopper to choose again. Review also checks the combined order limit when two sizes share a variant.

## Can a parked basket keep two sizes of one shirt?

Yes. A register using Core selections can park small and medium on separate lines even when they share one SKU. The cashier can check each size after resuming. The register rechecks both lines before sale. Use the size on the original receipt to choose the line to return.

## Handle an interruption

A lost connection after payment can leave a shopper unsure whether to try again. A store using Baskrel’s payment records can look up the original attempt and reconcile it with its payment provider before asking for another payment.

## Which unpaid orders will be cancelled today?

Your store can schedule a check for unpaid orders. With a 30-minute limit, an order accepted at 10:00 becomes eligible at 10:30. The store chooses which orders the policy covers. The check skips partial payments, unresolved payment attempts and open authorizations. Cancellation releases the remaining stock hold. An expired hold stays expired.

## Correct an order

A replacement, quantity change or cancellation leaves a history of what changed. Staff can compare the revised order with confirmed payments and see whether a balance remains to collect or refund.
