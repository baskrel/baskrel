# Build a sales report and close the day

Use this guide to integrate `baskrel-reports` into a store. Your application selects authorized orders, compares register closes with completed orders, and decides who can approve the day or receive a summary. For saved reports and scheduled digests, apply the `baskrel-reports-postgres` migrations to your integration database.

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

1. Save a [digest schedule](../../reference/operations/reporting.md#publication-and-delivery) with `digests::upsert_schedule`. For example, use key `daily-sales`, daily cadence, the store’s zone and two authorized recipients. Keep the returned schedule revision separate from the report revision.
2. Have your scheduler load the enabled schedule, build the matching `DigestPeriod` and wait for `period.is_due(now_ms)`. Rerun the reports under permissions shared by all recipients. Call `render_digest` with the selected tables and the schedule’s `include_csv` setting. For a preview, stop here.
3. Choose **one** operation in a transaction. To record a standalone run, pass the content hash to `record_digest_run`. For email, enable the adapter’s `mail` feature, apply the mail migrations and pass the rendered digest directly to `enqueue_digest_emails`. Both calls need the reviewed schedule revision.
4. Commit on success. For email, expect two outbox IDs and check their [delivery state](mail.md). After an uncertain commit, retry with the same inputs. A matching replay returns the original IDs with `replayed: true`.

On `Conflict`, roll back and inspect the current schedule and recorded run before retrying. If a colleague changed the recipients before the first run, review their access and rebuild the digest using the new revision. If a standalone run already claimed this period, the email call conflicts because the run has no outbox IDs. Keep the existing record and handle any one-off distribution through your store’s approval process.

## Verify the integration

Run the engine and adapter checks from the Core workspace. The second command creates a temporary PostgreSQL cluster.

```sh
cargo +stable test --locked -p baskrel-reports
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-reports-postgres --all-features
```

Compare the worked totals with [the report fixture](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-reports/tests/engine.rs).
