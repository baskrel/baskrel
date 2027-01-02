# Build a sales report and close the day

Use this guide to integrate `baskrel-reports` into a store. Your application selects authorized orders, compares register closes with completed orders, and decides who can approve the day or receive a summary. For saved reports and scheduled digests, apply the `baskrel-reports-postgres` migrations to your integration database.

If you are looking for a particular WooCommerce report, start with [which report answers which question](../../explanation/reports.md).

## Compare trading periods

**Why did sales fall compared with last December?**

1. Compare December 1 up to, but not including, January 1 in store time with the prior year. For a month in progress, use custom dates through the same trading day. Check for unequal windows before interpreting the change.
2. Choose paid sales, activity and net merchandise. Keep currency and channel fixed. If sales fell from $1,000 to $800, the change is −$200 (−20%). With ten sales in both months, average order value fell from $100 to $80. Check discounts and credits before concluding that customers bought less.
3. Find the days with the biggest drops. Open each day’s contributing orders on both sides and reconcile all pages to that day’s total. Check the payment and credit history for those orders. If access changes, discard the old result and rerun. Never reuse an earlier assignment’s rows.

For the [revenue query below](#reconcile-revenue-and-orders), call `revenue::compare(db, currency, &query, "America/Toronto", Grain::Day, Baseline::PriorYear, allow).await?` with the store’s zone and [comparison grants](../../reference/operations/reporting.md#comparison-periods). Use `current.total` and `baseline.total` for the two summaries. Open `current.buckets[i].snapshot.orders` for detail, not a fresh search by order acceptance date.

## Reconcile revenue and orders

**What was our net revenue last week?** Choose last week’s boundaries in store time. Start with paid sales and activity. Read **net merchandise** for goods after discounts and merchandise credits. Use gross to include shipping, fees and tax, or receipts for confirmed money movement. None deducts product costs or shows profit.

1. Check currency and channel. Compare revenue with the whole orders table, not one page. Switch to accepted to include unpaid orders or completed to count finished orders.
2. Suppose one December sale has $13.75 goods and $0.69 tax. Another buyer pays a $5 deposit and a third pays nothing. December has one paid sale, $13.75 average order value and $19.44 receipts. A January return credits $5 goods and $0.25 tax. January activity shows −$5 net merchandise and no average if there are no sales. Choose original order to see December net merchandise of $8.75 instead. A January refund changes January receipts in either view.
3. Export the filtered orders with separate permission. Check that gross totals match revenue. Don’t add the summary to its detail or sum averages.

Enable `revenue` on `baskrel-orders-postgres` and apply the orders and payments migrations. Build `revenue::Query::new(store, start_ms..end_ms, 2)` from trusted settings. Set `query.channel = Some("web".into())` for web sales only. Call `revenue::read(db, currency, &query, allow).await?` with a dedicated connection and [current grants](../../reference/operations/reporting.md#revenue-and-orders). Core reads the histories. The application supplies time zone, presentation and delivery.

## Compare past and current categories

**Where was this product classified in December?** Choose December acceptance dates in store time and group by historical primary category. Check the revision date for additions and substitutions. A replacement on a December order might have been accepted in January.

Suppose a $20 tea sold as `OLD` in Christmas and Gifts, with Christmas primary. The shop changes the SKU to `NEW` and moves it from Christmas to Clearance. Historical grouping keeps `OLD` and $20 in Christmas. Choose current grouping with Clearance primary to see `NEW` and $20 in Clearance. Gifts can appear in a membership comparison but must not add another $20 to sales. Neither view changes settled amounts or supplies costs.

Ask staff for the date basis, grouping and number of unknown lines. Keep missing evidence distinct from known products without a primary category. The store must [save and read the classification](../../reference/operations/reporting.md#product-classification) to supply this report.

## What did this assortment cost?

Choose the accepted contents of the [Grouped Product](../products/grouped.md), not the current recipe or the amount paid. Your store must [save component costs at checkout](../../reference/operations/reporting.md#assortment-costs). This private report is a Core integration, not a built-in staff tool.

1. Compare two $20 boxes. The first contains 0.500 kg of tea at $12/kg and the second 0.500 kg at $22/kg. Add $1 for each box. The costs are **$7 and $12**, leaving $13 and $8 before other expenses. Even with one shared charge, sales are $40, not $40 per component.
2. Check each nested selection and repeat. Count packaging once: if it’s already a stock component, enter zero extra packaging on the parent. Leave a missing rate unknown. Don’t claim a total when any rate is missing.
3. Suppose the first box has two 0.250 kg packets. A permitted [component return](../selling/grouped-returns.md) identifies one $3 packet. Check its disposition separately from the credit. Restocking it for resale can recover $3; discarding it cannot. Quarantine is not saleable stock. The original $7 and the cost of the box don’t change.

## Check what goods cost when sold

**What did these mugs cost when sold?** Ask for the original unit cost in order history, not today’s catalogue cost. Use the corrected view to include approved fixes. Ask for the reason, previous amount and staff member if the figures differ.

1. Set the variant’s **standard cost** per selling unit in the sale currency. Leave an unknown cost unset. Enter zero only for goods known to cost nothing.
2. Sell two mugs at $10 each with a $3 standard cost. Change the standard to $4 and add another $10 mug. The first pair still costs $6. The new line costs $4.
3. Return one of the first pair for a $10 merchandise credit. The two mugs kept by the buyer account for $20 net merchandise and $7 cost, leaving $13. A refund alone does not establish that the returned mug is fit for resale. The $13 compares retained goods only. It is not realized profit and does not measure stock losses.
4. If the first pair was donated, correct that line to zero with a reason. The corrected comparison shows $16 left; the original still shows $13. Do not change the catalogue to fix a past sale.

Your store must [record costs at sale time](../../reference/operations/reporting.md#variant-costs) and provide the staff controls. If a cost is unknown, show the gap rather than claiming profit for that line.

## Reconcile one order

A buyer accepts an order in December. Goods cost $100 before a $15 discount. Shipping is $5, fees $1 and tax $9. Net merchandise is $85. The **gross** amount due is $100. Its match with the original merchandise price is a coincidence.

| Activity (USD) | Gross change | Net receipts |
| --- | ---: | ---: |
| December deposit | 0 | 20 |
| January settlement | 100 | 80 |
| February completion | 0 | 0 |
| March return: $10 merchandise and $1 tax credited | −11 | 0 |
| April refund | 0 | −11 |

On the default paid basis, January has one sale. Switch to accepted for December or completed for February. Original-order view puts the $11 credit against that sale: $75 net merchandise + $5 shipping + $1 fees + $8 tax = $89. Cash also totals $89, but in different periods. Check physical receipt separately before restocking.

1. Check the current store, order and all [required permissions](../../reference/operations/reporting.md#order-history-metrics) before loading the full history. Include orders accepted earlier than the period.
2. Map settled evidence to `baskrel_reports::metrics::History`. Convert store-local boundaries to milliseconds. Call `metrics::reconcile(store, "USD", &history, start..end, Basis::default(), View::Activity, allow)` with the types from `metrics`. Stop on any error.
3. Compare `gross` with `receipts`, then inspect `credit`, `captures` and `refunds`. Run `cargo +stable test --locked -p baskrel-reports --test metrics` to reproduce the [synthetic example](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-reports/tests/metrics.rs). Your app supplies the reader and presentation. To use saved reports, expose authorized rows through your own schema.

## Ask your assistant

Ask “Run yesterday’s sales report in the store’s time zone. Show the currency and total, then export the same rows if permitted.” Use the [authenticated staff tools](../../reference/operations/staff-tools.md#reporting-and-exports) with the reports adapter’s `mcp` feature.

1. List reports with `reports.list`. Check the authorized key and latest revision. For example, call `reports.run` with `{"key":"daily","revision":"1","period":"yesterday","offset":"0","limit":50}`. Follow `next` for additional pages.
2. Check the period and currency from store rules. For two permitted pickup sales, a result of `4500` in CAD minor units means CAD 45.00. With `ExportCsv`, request the same pages through `reports.export_csv`. Keep one header and verify the amounts.
3. To change the definition, preview `reports.save` with the current revision. Use an empty revision for creation. A hidden discount used in a calculation needs source access even when no discount column is shown. If access is missing, stop before reading any facts. Limit every export to the approved scope and lifetime.

In the starter Storefront, the [read-only stock connector](../storefront/stock-agent.md) can answer the stock part of a day-end check. It can't read sales or run reports.

```text
Use get_stock for woo-beanie. How many are on hand, how many can be ordered online and how many are held for walk-ins?
```

## Set up a checkable report

Select one store, currency and reporting period. Use one row per sale. Joining the order total to each line would count a three-line order three times. Give each row its sale ID so duplicate orders fail the run.

Create a `sales` schema with a text `region`, `amount` in cents and an integer `count` of one per sale, in that order. Use the same field policy when listing available columns, validating a saved report and running it. For example, a regional manager with access to all three fields could use this policy.

```rust
fn allow(field: &str) -> bool {
    matches!(field, "region" | "amount" | "count")
}
```

Use this definition to answer “Which region sold more and what was the average sale?”

```json
{
  "dataset": "sales",
  "columns": ["region", "amount", "avg"],
  "group_by": ["region"],
  "filters": {"region": ["East", "West"]},
  "sort": {"key": "amount", "descending": true},
  "calculations": [
    {"key": "avg", "op": "average", "left": "amount", "right": "count"}
  ]
}
```

1. Parse the JSON as a `Definition`. Check `schema.discover(allow)` and call `schema.validate(&definition, allow)`. Keep `count` in the allowed fields because the average needs it even when the report hides the column.
2. Supply East sales of 1 and 2 cents, West of 100 cents and South of 500 cents. Call `schema.run(&definition, allow, facts)`.
3. Check the two rows. West leads with 100 cents. East totals 3 cents and its average rounds to 2 cents. The region filter excludes South. The grand average is 103 divided by three, rounded to **34 cents**.
4. Preview with `render::html` and export the same table with `render::csv`. Expect a header and two data rows in the CSV. Read the grand average from `table.totals` because the CSV omits the footer.

## Save a reusable report

In a transaction, call `baskrel_reports_postgres::append` with a store-scoped key such as `regional-sales`, expected revision `0`, the actor ID, the definition and a validator such as `|d| schema.validate(d, allow).is_ok()`. Commit the returned revision with the audit record.

For an edit, pass the revision the editor actually read. If two people edit revision 3, the first successful publication creates revision 4. On `Conflict`, roll back, load revision 4 and compare both edits before publishing again. Recheck the reader’s grants and select fresh authorized rows whenever you run a saved definition.

## Reconcile tax by rate and place

**How much tax did we collect at each rate last month?** Ask for tax detail, not current tax schedules. Pick the previous calendar month in store time. Match the currency, channel and dates in revenue. Start with first full payment and activity. This shows tax on recognized sales, not cash received or a filing decision.

1. For each historical rate, code and place, add tax on goods, shipping and fees. Subtract the corresponding credits. Keep unknown codes and places separate. Compare the sum of net tax with revenue’s tax.
2. A December sale has $10 goods and $2 shipping. At 5%, tax is $0.50 and $0.10. A second, compound 10% rate adds $1.05 and $0.21. December tax is $1.86.
3. A January return of all goods credits $1.55 even if the second rate is now 12%. January activity shows −$1.55. Original-order view leaves December with $0.31 shipping tax. A cash refund has no further tax effect.

Your application calls [the tax reader](../../reference/operations/reporting.md#historical-tax) with the revenue query. It supplies the staff interface and checks permissions again before sharing results.

## Report on products and tax from accepted orders

For a custom in-memory report, turn each accepted order into facts, then run your own schema. This program takes one order through payment, completion and the return of one mug, then reports what is left.

Add `baskrel-cart`, `baskrel-orders`, `baskrel-reports`, `baskrel-tax` and `baskrel-values` to a new project.

```rust
use baskrel_cart::{Kind as LineKind, Line, Promotion, quote};
use baskrel_orders::payments::{Kind as Tender, Payment};
use baskrel_orders::{Action, Order, Stamp};
use baskrel_reports::{Cell, Column, Definition, Fact, Kind, Schema, Sort, render};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Dollar;

fn main() {
    let cents = |amount| Money::from_minor(amount, Dollar);
    let rates = [Rate { revision_id: 7, code: None, ppm: 50_000, compound: false }];
    let line = |id, price, count: i64| Line {
        id,
        kind: LineKind::Product {
            unit_price: cents(price).per("each"),
            quantity: Quantity::from_thousandths(count * 1_000, "each"),
            eligible: true,
        },
        treatment: Treatment::Taxable(&rates),
    };
    let lines = [line(1, 1_800, 2), line(2, 2_500, 1)];
    let basket = quote(&lines, Promotion::None, RoundAt::Subtotal).unwrap();
    let mut order = Order::new(basket, Stamp { actor: 11, at_ms: 1 }).unwrap();
    // Only a completed order can take a return, and this one must be paid first.
    let amount = order.totals().gross;
    let charge = Payment { id: 301, kind: Tender::Capture, amount };
    order.apply(0, Stamp { actor: 11, at_ms: 2 }, Action::Payment(charge)).unwrap();
    order.apply(1, Stamp { actor: 11, at_ms: 3 }, Action::Complete).unwrap();
    let one_mug = Quantity::from_thousandths(1_000, "each");
    let back = Action::Return { line_id: 1, quantity: one_mug };
    order.apply(2, Stamp { actor: 11, at_ms: 4 }, back).unwrap();

    // Your store knows which SKU each line ID stood for.
    let sku = |id| if id == 1 { "MUG" } else { "TEAPOT" };
    let mut sales = Vec::new();
    let mut taxes = Vec::new();
    // Lines added by a later edit live in Action::Add quotes. Add them too.
    for line in &order.original().lines {
        let mut net = line.assessment.net.minor;
        let mut parts: Vec<(i64, i64)> = line
            .assessment
            .components
            .iter()
            .map(|c| (c.rate.revision_id, c.amount.minor))
            .collect();
        // Credits from returns and corrections are negative amounts.
        for credit in order.history().iter().flat_map(|r| &r.credits) {
            if credit.line_id != line.id {
                continue;
            }
            net += credit.amount.net.minor;
            for c in &credit.amount.components {
                if let Some(p) = parts.iter_mut().find(|p| p.0 == c.rate.revision_id) {
                    p.1 += c.amount.minor;
                }
            }
        }
        sales.push(Fact {
            id: format!("order-1:{}", line.id),
            cells: vec![Cell::Text(sku(line.id).into()), Cell::Number(net)],
        });
        for (revision, tax) in parts {
            taxes.push(Fact {
                id: format!("order-1:{}:{revision}", line.id),
                cells: vec![Cell::Text(revision.to_string()), Cell::Number(tax)],
            });
        }
    }

    for (name, key, label, value, facts) in [
        ("products", "sku", "SKU", "net", sales),
        ("taxes", "rate", "Rate revision", "tax", taxes),
    ] {
        let schema = Schema::new(
            name,
            vec![
                Column::new(key, label, Kind::Text),
                Column::new(value, value, Kind::Cents),
            ],
        )
        .unwrap();
        let definition = Definition {
            dataset: name.into(),
            columns: vec![key.into(), value.into()],
            group_by: vec![key.into()],
            labels: Default::default(),
            filters: Default::default(),
            sort: Some(Sort { key: value.into(), descending: true }),
            calculations: vec![],
        };
        let table = schema.run(&definition, |_| true, facts).unwrap();
        print!("{}", render::csv(&table));
    }
}
```

`cargo run` prints two small CSV files.

```text
"SKU","net"
"TEAPOT",25.00
"MUG",18.00
"Rate revision","tax"
"7",2.15
```

Two mugs at $18.00 became one, so MUG shows $18.00. The tax is 5% of the $43.00 that remains. `|_| true` allows every field. In a store, pass the reader's real permissions.

## Reconcile registers

1. Resolve local midnight and the following midnight independently in the store’s time zone. Select completed orders from the first instant up to, but excluding, the second. Build a `DailyCompletionSummary`.
2. Collect the Z-close (`RegisterCloseSummary`) for each session assigned to that store, local day and currency. Compare the session IDs with your register log. A missing session with no sales can leave all amounts unchanged.
3. Call `close::reconcile_day(&closes, &daily)`. Check `status` before reading the totals. For `Discrepancy`, compare gross sales, refunds and each tender separately. A positive tender delta means the registers show more than the daily report.
4. Keep cash rounding separate. For example, cash captures of $70.03 less $5.00 in refunds give a ledger net of $65.03. A +$0.02 cash rounding adjustment can bring the physical amount to $65.05 while both reports still show $65.03.

### Investigate a discrepancy when totals agree

Pull the original session counts. In this example, card and cash sales match the daily ledger exactly.

| Register | Expected cash | Counted cash | Variance |
| --- | ---: | ---: | ---: |
| 1 | 20.00 | 20.25 | +0.25 |
| 2 | 20.00 | 19.75 | −0.25 |
| Combined | 40.00 | 40.00 | 0.00 |

The day still has status `Discrepancy`. Check both count sheets and document each difference. If the drawer counts agree, inspect each session’s post-close adjustments. A reversal of 8.00 followed by an adjustment of 8.00 can leave `post_close_variance_minor` at zero with `has_post_close_variance` set. Preserve the flag when building the summary.

### Export the tender comparison

Parse this definition and use the schema supplied by `ReconciliationDataset`. Grant the reviewer access to the four listed fields through your application’s field policy.

```json
{
  "dataset": "register_close_reconciliation",
  "columns": ["tender_code", "z_close_net_minor", "daily_report_net_minor", "delta_minor"],
  "sort": {"key": "tender_code"}
}
```

Call `ReconciliationDataset::report_schema()?`, then `schema.run(&definition, allow_tender, dataset.to_report_facts())?`. In the [close fixture](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-reports/tests/close.rs), the rows are card 50.00, cash 65.03 and gift card 30.00. Both net columns total 145.03. Include the full reconciliation status alongside the export because the tender rows omit drawer counts and adjustments.

## Freeze the reviewed result

Apply the store’s rules for unresolved discrepancies before requesting approval. Call `Review::prepare` with the exact period, full reconciliation statement, deterministically ordered source summaries and printable bytes. Save `review.fingerprint()` with the staff approval.

At confirmation, lock and reread the source, rebuild the review and call `finalize` with the approved fingerprint at or after period end. If it fails, check the clock and compare `source_digest()` with the first review. A changed period or source changes this digest. A changed statement or printable document alone can change the fingerprint while leaving the digest intact. Obtain fresh approval after a change. Archive the [frozen facts and document](evidence.md) together.

## Schedule a digest and handle retries

For **staff schedules**, use `reports.list_schedules` and preview `reports.save_schedule` with the current report revision, reviewed recipients and a daily, weekly or monthly cadence. Confirm the operator has run and source access plus export access for CSV. Check the owner’s tier for saving. A future run requiring Ask or Passkey cannot rely on this approval. Use [guarded runs and delivery](../../reference/operations/reporting.md#staff-digest-authority).

Try removing one recipient’s access between enqueue and send. The worker must withhold outstanding messages and pause that schedule version. Restoring a grant alone cannot restart it. Review and save a new version.

For **non-staff schedules** use the original workflow below. Adopting an existing schedule requires an explicit reviewed staff save.

1. Save a [digest schedule](../../reference/operations/reporting.md#publication-and-delivery) with `digests::upsert_schedule`. For example, use key `daily-sales`, daily cadence, the store’s zone and two authorized recipients. Keep the returned schedule revision separate from the report revision.
2. Have your scheduler load the enabled schedule, build the matching `DigestPeriod` and wait for `period.is_due(now_ms)`. Rerun the reports under permissions shared by all recipients. Call `render_digest` with the selected tables and the schedule’s `include_csv` setting. For a preview, stop here.
3. Choose **one** operation in a transaction. To record a standalone run, pass the content hash to `record_digest_run`. For email, enable the adapter’s `mail` feature, apply the mail migrations and pass the rendered digest directly to `enqueue_digest_emails`. Both calls need the reviewed schedule revision.
4. Commit on success. For email, expect two outbox IDs and check their [delivery state](mail.md). After an uncertain commit, retry with the same inputs. A matching replay returns the original IDs with `replayed: true`.

On `Conflict`, roll back and inspect the current schedule and recorded run before retrying. If a colleague changed the recipients before the first run, review their access and rebuild the digest using the new revision. If a standalone run already claimed this period, the email call conflicts because the run has no outbox IDs. Keep the existing record and handle any one-off distribution through your store’s approval process.

## Troubleshoot a report

| What you see | Likely cause | First check |
| --- | --- | --- |
| `Error::Invalid` from `validate` or `run` | An unknown or denied field, a wrong `dataset` name, a text column left out of a `group_by` that isn't empty, or facts whose cells don't match the schema. | Compare `schema.discover(allow)` with the fields in the definition, including both operands of each calculation. |
| `Error::Duplicate` | Two facts share an ID, even if a filter would drop one. | Make the ID cover the row's grain, such as order and line. |
| `Error::Limit` | More than 100,000 facts, or more than 10,000 rows or groups. | Select a shorter period. |
| `Error::Overflow` | A sum left the 64-bit range. | Check the units. Amounts are minor units. |
| A total is larger than the books | An order total was repeated on each line. | Use one fact per order for order totals. |
| A filter returns nothing | Filter values match exactly. `east` is not `East`. | Compare with the stored value. |
| The CSV has no total | CSV output omits the footer. | Read `table.totals` or use `render::html`. |
| A digest call returns `Invalid` | The schedule is missing or disabled, the period has not ended, or cadence or zone differ. | Reload the schedule and rebuild the period. |
| A digest call returns `Conflict` | The schedule changed, or the period was already recorded with other content. | Read the [conflict rules](../../reference/operations/reporting.md#run-receipts-and-conflicts). |

## Verify the integration

Run the engine and adapter checks from the Core workspace. The second command creates a temporary PostgreSQL cluster.

```sh
cargo +stable test --locked -p baskrel-reports
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-reports-postgres --all-features
```

Compare the worked totals with [the report fixture](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-reports/tests/engine.rs).
