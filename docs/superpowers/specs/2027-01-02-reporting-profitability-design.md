# Reporting and profitability in Baskrel Core

**Design, not a capability list.** The [report guide](../../pages/how-to/operations/reports.md) describes current workflows. Core has saved definitions, register reconciliation, exports and digests. The one-order calculator supplies financial measures, not a database reader. The broader datasets, historical cost records, comparisons and alerts below are design requirements, not promises of availability.

## Which question are we answering?

“What did we earn after returns and shipping?” needs more than a payment total. Use revenue to explain the price of goods and charges, receipts for cash movement, tax detail for collections, gross profit for the goods and contribution for order economics. Look at stock separately: money refunded is not evidence that an item can be resold.

The unit of evidence matters. Joining two payments to three lines would count six rows. Instead, reconcile each authorized order once. Build separate order, line, tax component, payment, expense and stock facts with stable source identities. Aggregate each at its own grain before comparing results. Store applications own presentation, local time, policy, provider integrations and dispatch. Core owns the calculations and validation. No dashboard implementation, accounting ledger, fixed overhead allocation, FIFO, multi-touch attribution, anomaly model or download report is implied.

## A sale, credit and return

An order accepted in December has $100 merchandise before discounts, $15 discount, $5 shipping, $1 fee and $9 tax. Net merchandise is $85; gross including tax is $100. A $20 December deposit and $80 January settlement give two captures but just one January sale. Completion in February changes only the completed basis. A March return credits $10 merchandise and $1 tax. April’s $11 refund moves cash only. Net merchandise is now $75, gross $89 and net receipts $89.

Use first full payment by default, or select acceptance or completion. Keep the first qualifying date through later edits. Show credits when issued in activity reports; in original-order reports assign later adjustments to the sale. Keep cash on its own dates. A cancellation can credit an existing sale but cannot turn a deposit into a sale. A late confirmed capture still counts as money received. Check [capture](../../decisions/0003-payment-recovery.md), [refund](../../decisions/0004-refund-recovery.md) and [physical release](../../decisions/0006-cancellations.md) independently.

## Integration and evidence

- Reconstruct accepted totals, additions, substitutions, credits, completion and confirmed allocations from full history, not a current header or a filter on acceptance alone. Verify store, contiguous revision, currency, component sums and stable payment and capture references. Exclude pending and declined attempts. Do not count a grouped return marker as a second credit. Fail conflicting or duplicate financial evidence rather than guessing. Keep retries of writes idempotent under [transaction boundaries](../../decisions/0002-postgres.md).
- Use [scaled integers and explicit rounding](../../decisions/0001-scaled-integers.md). Retain units, currency, original settlement and allocation bases. Check overflow and precision. Reject mixed currencies or incompatible units rather than summing them. Compute rates from aggregate numerators and denominators. Show undefined for zero denominators and unknown for missing evidence.
- Preserve product and variant identity, name, SKU, primary and other categories, composition and applied costs on each accepted or added line. A rename and move from Christmas to Clearance must still report Christmas historically. Offer a separate current-catalogue comparison. Missing history stays unknown. Reject conflicting retries and cross-store links.
- Reconcile revenue and order detail across three orders, two days and a return. Expose order count, average order value with its stated numerator, discounts, credits, charges, tax, refunds and payment activity. Check unpaid and partly paid orders, cancellation, January credits against December, filters, paging and CSV against the same authorized snapshot.
- Reconcile tax by historical rate, code and place, separating merchandise, shipping and other taxable charges. Reverse the original settled components on return. Test two rates and shipping after a rate change. Neither today’s address nor a current rate can fill a gap.

## Cost choices and profit

| Question | Decision and acceptance example |
| --- | --- |
| Which unit cost? | Store manual variant cost with unit and currency. Sell two, edit the standard cost, sell one and return one of the first two. Apply the original cost to that return. Support a distinct corrected view with prior value, reason and actor. Reject stale writes; retries must not duplicate corrections. |
| Which purchase cost? | Weight remaining on-hand value and received purchase value by combined quantity. Two receipts of 100 at $2 and 100 at $3 give $2.50. Sell 50 before the second receipt and the exact basis becomes $400/150. Check duplicate receipts, empty stock, unknown costs and unit mismatch. Never rewrite previous sales. |
| What was in the box? | Traverse accepted nested choices, repeated picks and measured quantities. Charge each physical component and additional parent cost once. Two $20 boxes with $6 and $11 contents plus $1 packaging cost $7 and $12. Trace partial credits to the original component; reconcile odd cents. |
| Can we trust the margin? | Gross profit is net merchandise less goods cost. Show covered profit, missing-cost detail and sales-value coverage. $8,000 covered out of $10,000 with $3,200 covered profit means 80% coverage, not $3,200 overall profit. Explicit zero is known. Do not infer coverage from a zero denominator. |
| Did we recover the goods? | Fully credit a $10 item costing $3. Verified saleable restock nets zero profit; discard or no recovery leaves a $3 loss. Keep quarantine distinct. Do not deduct a recorded loss twice. |
| What did fulfillment cost? | $100 less $10 discount and $50 goods cost gives $40 gross profit. Add $8 shipping income and subtract $12 postage, $3 processing and $2 packaging: $31 contribution. Divide each profit by net merchandise for its margin. Distinguish missing expected expenses, confirmed zero and not applicable. Reject duplicate, unauthorized or mismatched entries. |
| How do lines reconcile? | Assign direct charges first. Split shared processing by revenue ($3 over $70/$30 gives $2.10/$0.90). Use measured weight for shipping, with a disclosed revenue fallback; leave unallocatable amounts explicit if neither basis works. Apply related receipts consistently. Distribute residual minor units deterministically by remainder and stable line identity. Preserve the allocation for returns and protect the explanation like the inputs. |

## Merchandising, customers and campaigns

- Compare products, variants and categories by comparable net units, sales, gross profit, contribution and margins. Partly return one of two variants and check the grouped component credit. Count a configured sale once. A $20 sale may appear in two membership comparisons but contributes $20 overall to one primary financial category or an explicit unassigned bucket.
- Link accepted coupon uses to settled discount shares. Two qualifying orders and one cancellation count as two. Test a return, overlapping promotions and missing evidence. Label shared order audiences as non-additive. Never assign an unrelated discount or multiply profit across coupons.
- Group authorized customer orders and segments by count, spending, average, last activity, trends and permitted profit. Two orders by one customer and a guest purchase with matching contact details do not establish a shared identity. Respect corrections, erasure and store scope without exposing contacts.
- Keep operational channel independent of marketing source, medium, campaign and device. Freeze the last eligible touch at acceptance with consent. Two touches yield one campaign. Without consent store no marketing source. Show unknown explicitly, enforce eligibility on retry and exclude private browsing evidence from exports.
- Record campaign spend once per authorized campaign and period. State the revenue basis for return on ad spend and the new-customer basis for acquisition cost. Subtract spend once from contribution. Test reversed sales and contribution rankings, unattributed orders, unknown versus zero spend, no acquisitions, wrong currency and denied profit.

## Stock and operations

Filter product and SKU balances by authorized location, in-stock, out-of-stock and backorder status. For three variants with one empty balance the zero-stock filter returns one. Holds reduce availability, not on-hand value. Show cost value separately from potential revenue and potential gross profit. Suppress protected costs and incompatible unit totals.

Explain the window and valuation behind turnover and sell-through. Show age, slow and dead stock thresholds, damaged, expired and discarded losses, and estimated days remaining separately from realized results. Exercise idle goods, recent receipts, missing history, zero sales and a discard. Do not invent a forecast or infer physical recovery from a refund.

## Staff permissions, comparisons and delivery

Use [one active staff profile](../../decisions/0007-staff-access.md) and [owner approval policy](../../decisions/0013-staff-mcp-policy.md). Check task, source, record, input and derived fields before aggregation. Protect hidden filters, sort keys, explanations and inferred costs. Require separate catalogue cost read and write grants. Keep costs out of shopper views, feeds and public search. Recheck drill-down, export, scheduled author and recipient permissions. Denial, reassignment or revocation must not leak previous rows.

Compare store-local hourly through yearly series with prior periods, prior years or custom ranges. Preserve basis, filters, currency and authority. Show absolute and percentage changes; flag unequal windows and unavailable baselines. Test local midnight, daylight saving, zero baseline and drill-down totals. Overview indicators, series and leaderboards use the same filtered evidence. Rank by sales, comparable units or permitted profit with stable ties. Check empty ranges, channel filters and a viewer without profit access.

An assistant should translate a request into constrained definitions, never SQL. Save the top 20 by contribution for online sales in Quebec excluding clearance over 90 days versus the preceding 90. Rerun with permitted fields, calculations, filters, groups, sorting and limits. Reconcile pages, detail and CSV. Revoke a hidden input and block the report, including cross-store attempts.

Reuse daily, weekly and monthly schedules for summaries and deterministic alerts: margin drops, loss-making products, refund spikes, negative promotion contribution, aged stock and missing costs. Exercise margin below 30%, refund rate at least double baseline and missing costs above 5%. Verify equality, unknown values and absent baselines explicitly. Do not send on indeterminate results or revoked authority. Deduplicate retries by scheduled occurrence and recipient.

Verify with synthetic public Rust workflows, disposable PostgreSQL, staff tools and delivery tests. Require workspace verification, independent documentation review and [compatibility notes](../../decisions/0012-compatibility.md). No live-data migration or release is part of this design.
