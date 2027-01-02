# Which report answers which question

You want last month's revenue, the best seller or the tax you collected. WooCommerce opens a finished report for each. Baskrel gives you a report engine and leaves the rows to your store. This page shows what exists today and where each WooCommerce report would come from.

## Why do sales differ from receipts?

A deposit increases receipts before the sale. A credit reduces sales before the refund. Subtracting that refund from sales would count the return twice.

Use [order reconciliation](../how-to/operations/reports.md#reconcile-one-order) for one order. Choose **activity** to explain what changed this month or **original order** to see what last month’s sales are worth after later returns. Both count receipts on the order revision’s recording date. If a provider captures money in December but the store records confirmation in January, the receipt counts in January.

## How reports work in Core

A report has three parts.

1. A **schema** names the columns of one kind of row, such as one row per sale.
2. **Facts** are the rows. Your application selects them, checks who may see them and supplies them.
3. A **definition** picks columns, groups, filters, sorts and calculations. It holds no database query.

`Schema::run` returns a table that you can show as HTML or export as CSV. It never joins datasets. Two facts with the same ID are an error, so build the ID from the sale. The same sale under two IDs still counts twice.

Core has **one built-in dataset**, `register_close_reconciliation`, which compares register closes with the day's completed orders. For other datasets you write the schema and build the facts. The separate `metrics` calculator reconciles one order without a schema. The starter Storefront has no reports.

## Why a saved report can become unavailable

Suppose yesterday’s sales report shows net sales by region. Even with access to the region and gross amount, a reader could infer the hidden discount by subtraction. The [staff tools](../reference/operations/staff-tools.md#reporting-and-exports) check the task grant, source access and every input, including filters, grouping, sorting and both calculation operands. The store restricts records before aggregation. Staff notes and payment history stay out of general reports.

A revoked source field blocks preview, results and CSV before the fact query. A scheduled email could deliver the same information later, so the store [checks again at run and delivery](../reference/operations/reporting.md#staff-digest-authority). A schedule never supplies a future interactive approval.

## Find the WooCommerce report you know

| WooCommerce report | In Baskrel | What you still supply or lack |
| --- | --- | --- |
| Revenue | Your own dataset, one fact per order. Core orders give `Order::summary()`, `totals()` (net, tax, gross), `net_captured()` and a history of credits, and `baskrel_orders_postgres::list_orders` pages a store's orders by acceptance-date range, status and balance. | No built-in revenue report dataset (and the starter Storefront has no reports). |
| Orders | Same facts, shown without grouping. `baskrel_orders_postgres::list_orders`, `get_order_summary` and `get_order_summary_by_number` support store-scoped listing, filtering, number search and keyset pagination. | No built-in orders report dataset or staff export UI. |
| Products | Your own dataset, one fact per order line. See the [worked example](../how-to/operations/reports.md#report-on-products-and-tax-from-accepted-orders). | No ready dataset. Use [saved classifications](../reference/operations/reporting.md#product-classification) or a recorded line SKU. |
| Variations | Same line facts, keyed by variant SKU. | Same as Products. |
| Categories | Use historical primary categories or explicitly compare current assignments. | A product in two categories appears twice if you emit two facts, and totals then count it twice. |
| Coupons | Your own dataset over orders that used a coupon. | No ready dataset. An order's quote records the discount, not the coupon code. |
| Taxes | One fact per line and tax component, grouped by rate revision. | No ready dataset. Use the [saved code](../how-to/selling/tax.md#show-each-tax-on-an-order) when available. Older records may have only the revision ID. |
| Stock | `location_availability` returns every stock balance at one location. | Use [`low_stock`](../how-to/products/availability.md#find-items-to-reorder) for the reorder list. Add SKUs and names from the catalogue. |
| Customers | Your own dataset over orders filtered by optional opaque `customer_id` (`OrderMeta` and `list_orders`), with saved account addresses in `baskrel-customer-accounts-postgres` and per-order contact snapshots stored separately in `baskrel_orders.order_contacts` (`load_order_contact`). | No built-in customer spend dataset; exclude or redact `order_contacts` and saved account addresses from financial reports unless authorized, and the starter Storefront has no customer accounts or reports. |
| Downloads | None. | Core has no downloadable products. |
| Order attribution | Optional opaque sales `channel` (such as `"web"` or `"pos"`) on `OrderMeta`, filterable via `list_orders`. | Orders record no marketing source, medium or campaign. `AnalyticsEvent` has a path but no source fields. |
| Register and tender totals | `register_close_reconciliation`. | Your store supplies the day's completed-order totals. |

## Choose a report

- **"Did the drawer balance?"** Use [register reconciliation](../how-to/operations/reports.md#reconcile-registers).
- **"What sold, and what tax did we charge?"** Build [line and tax facts](../how-to/operations/reports.md#report-on-products-and-tax-from-accepted-orders).
- **"How much stock is left?"** Read [availability](../how-to/products/availability.md).
- **"Send me the numbers every morning."** Schedule a [digest](../how-to/operations/reports.md#schedule-a-digest-and-handle-retries).
- **"Where did this visitor come from?"** Core can't tell you. Use an analytics service and [send events only with consent](../how-to/operations/analytics.md).

## Decide what a row means before you build

Settle these questions once and write them down.

- **Which date?** Accepted, paid and completed can fall on different days. `order.accepted()` gives the first. The first history entry with status `Completed` gives the completion time.
- **Which money?** Order totals include returns and corrections made later. An original quote does not. Captured money follows payments, not totals.
- **Which currency?** Give each report one currency. Core does not convert. In a report you define, it adds the numbers without checking their currency.
- **Cancelled orders?** WooCommerce lets you exclude statuses. Here you decide which orders become facts.
- **Who can see it?** The field allowlist hides columns. Your application must choose the rows.

[Report inputs and limits](../reference/operations/reporting.md) lists the exact rules.
