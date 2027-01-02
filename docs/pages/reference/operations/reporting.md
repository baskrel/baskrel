# Report inputs, calculations and scheduled digests

The `baskrel-reports` engine consumes one `Schema`, one `Definition`, field authorization and a collection of `Fact` rows. A report definition contains no database query or permission grant.

## Revenue and orders

`baskrel_orders_postgres::revenue::read` (feature `revenue`, includes `payments`) returns `Snapshot { revenue, orders }`. Use a connection outside a transaction with read access to order and payment evidence. `Query::new(store, start..end, scale)` takes a positive store ID, nonempty half-open recording times in milliseconds and trusted currency precision. Only scale 2 is supported. Stored amounts carry the order currency code, not separate precision metadata. Keep the code-to-scale mapping stable. Mismatched currencies fail the report.

- `basis`: `Basis::Paid` by default, or `Accepted` or `Completed`. `view`: `View::Activity` by default or `OriginalOrder`. See [date rules](#order-history-metrics). `channel` optionally matches one exact channel. The read-only snapshot replays all matching histories, including orders accepted before the period.
- `allow(store, None, key)` checks the store before querying. `Some(order_id)` checks each matching record before history loads. Require every `metrics::REQUIRED` group plus `channel` and `aov` from the same active profile. Denial blocks the report. Reauthorize before releasing each page or export; discard stale snapshots.
- `orders` has one row per contributing order, up to 10,000 rows. `snapshot.page(offset, limit)?` slices these rows in ascending order ID with a zero-based offset and positive limit. `revenue` has one aggregate row without the order ID. Use `baskrel_reports::render::csv(&snapshot.orders)` or `csv(&snapshot.revenue)` for complete filtered exports.
- `sales` counts recognized orders. `aov` divides aggregate net merchandise by sales, rounded to cents with halves away from zero, blank for zero sales. Merchandise precedes discounts. Credit columns are positive reductions; shipping, fees and tax already reflect credits. `payments` counts captures. Receipts equal captures minus refunds. Amounts are minor units in tables and decimal amounts in CSV.

## Assortment costs

Enable `line-costs` on `baskrel-reports-postgres` and `payments` on `baskrel-orders-postgres` for paid histories. Apply reports migration `0005_composition.sql` after `0004` and install the order schema. Restrict `composition_costs` to trusted insert and read roles. Both operations lock the order; allow row locking and use a short transaction.

- **Record.** After `accept_grouped`, call `composition::snapshot(tx, Basket { store, order }, currency, resolve)` in the same transaction. Resolve each `Source::Stock(stock_variant_id)` from locked, store-scoped cost evidence in the physical unit, not the displayed offer. The host must verify the stock unit mapping: grouped demand stores thousandths, not unit labels. `Source::Parent(parent_variant_id)` means additional cost per `each`, including at nested levels. Never pass a rolled-up kit cost or repeat a component as an extra. Supply `Rate` in nonnegative minor units of the order currency, explicit zero for no extra, or `None` for unknown. Retry with the same evidence. Conflicting rates and late backfills fail.
- **Read.** Call `composition::read(tx, basket, currency, allow)` under one active profile. Check the store, assigned order and all locations, then `Field::Report`, `Composition`, `Cost`, `Returns` and each `Variant(source)` including private cost access. Deny the entire request on any missing grant. Check again before export or drill-down. The application owns display and any staff integration. Existing MCP report and catalogue tools do not retrieve these costs.
- **Interpret.** `Report.total` covers only grouped goods at acceptance. Missing evidence leaves the total unknown. Group `parts` by basket line and zero-based unit. Within each unit, round known costs once to nearest minor unit, halves up. Allocate residual cents by descending remainder, breaking ties by canonical path then occurrence. Don’t join parts to charge rows. Handle loose items separately.
- **Trace.** `Part.returned` links the physical occurrence to the replayed return revision and recorded stock disposition. Match location, stock variant and quantity; use the original settled part cost, not a new allocation. A credit alone does not establish recovery. Parent extras stay separate. See the [two-box example](../../how-to/operations/reports.md#what-did-this-assortment-cost).

Run `RUSTUP_TOOLCHAIN=stable RUST_TEST_THREADS=1 scripts/check-postgres.sh -p baskrel-orders-postgres --all-features --test grouped` against disposable data. `assortment_cost_at_acceptance` checks the $7 and $12 costs on separate $20 orders using half a stock unit at a rate per `each`, not tea by weight. `shared_nested_halves_keep_their_cent_and_missing_cost` checks repeated picks under a shared charge. `generated_interleaved_returns_and_racing_completion` traces partial returns to the original occurrence.

## Variant costs

Use `baskrel_reports_postgres::costs` in one store database. Apply reports migration `0004_costs.sql` after `0003`, plus the catalogue and [classification](#product-classification) migrations before recording sales. Keep `cost_edits` and `sale_costs` private. Give readers `SELECT`, writers the necessary `INSERT` and row-lock privileges. Do not grant shopper, feed or public search roles access.

- **Authority.** Under the store authority lock, check one active profile and owner policy on every call, including retries. Derive actor and `allow(Target, Grant)` from trusted staff context, not client arguments. Check store and record on each target. `standard` requires variant `Read`; `set` requires independent `Write` and returns no amount. Neither is ordinary catalogue browse access.
- **Writes.** Supply `Edit` with nonnegative minor units, exact variant currency and selling unit, authenticated actor, nonblank reason (up to 512 bytes), positive request ID and expected revision (zero initially). Serialize edits with catalogue changes. A request ID belongs to one variant or one correction line. Retry identical terms only. After a conflict reload and review before submitting a new request. Roll back on failure.
- **Order history.** Call `snapshot(tx, key, resolve_unit)` after `classification::record` in the transaction introducing each product at acceptance, addition or substitution. Resolve the stored numeric order unit to the catalogue selling unit using a trusted, stable mapping. The writer locks the variant, checks currency and unit and saves the amount and standard revision, including an explicit unknown when unset. Replay does not reprice. Never attach today’s cost to a legacy sale.
- **Corrections.** `sale` needs line `Report`, `OrderLine` and `Read` plus variant `Read`. Choose `View::Original` or `View::Corrected`. `correct` also requires line `Correct` and variant `Write`. Use the snapshot currency and unit and the corrected view’s correction count as `expected`. `corrections` adds line `Audit` and returns each previous and replacement amount, actor and reason. Treat reasons as untrusted text.
- **Comparison.** Enable `line-costs` for `compare` and enable `payments` on `baskrel-orders-postgres` for paid histories. Use a consistent transaction snapshot. Require line `Merchandise` and `Profit` as well as sale permissions, including access to the order history used. For a simple product, replay settled credits against the original discounted net, excluding tax. Multiply remaining thousandths by the selected unit cost and round once to minor units, halves up. Missing evidence gives no cost or profit. The `profit` field is a retained-quantity comparison, not realized profit. It is not a grouped component valuation, restock decision or payment report.

See the [worked return](../../how-to/operations/reports.md#check-what-goods-cost-when-sold). The application supplies the dataset, presentation and approval workflow.

## Historical tax

Enable `revenue` on `baskrel-orders-postgres`. Install the payments schema and orders through `0030_tax_places.sql`. Grant readers `SELECT` on `baskrel_orders.tax_places` in addition to the revenue sources. Writers need `SELECT` on orders, quotes and tax places and `INSERT` on tax places.

After accepting an order or adding a quote, call `tax::record(tx, store, order_id, revision, "CA-QC").await?` in that same transaction. Use revision zero for acceptance and the introducing revision for additions and substitutions. Supply the trusted jurisdiction used for the whole quote, not a street address or customer input. Keys are case-sensitive, 1–64 ASCII letters, digits or `._:-`. Omit the call if unknown. Repeat the same key on retry. Propagate errors: conflicting evidence, another store and late first writes fail.

`tax::read(db, currency, &query, allow).await?` uses the [revenue query](#revenue-and-orders) and returns `Vec<tax::Row>`. Require `metrics::REQUIRED`, `channel` and `tax::REQUIRED` for the store and each matching order before replay. The latter covers `tax_detail`, `ppm`, `compound`, `code`, `place`, `goods`, `goods_credit`, `shipping_credit`, `fee_credit` and `net`. Deny unknown keys. Recheck before export or delivery. No saved dataset or staff MCP tool is installed.

Rows group and sort by parts per million, compound flag, historical code and place. `None` means unknown. Goods include custom lines. `net` is goods, shipping and fee tax (`goods + shipping + fees`) less their positive credits, in minor units. Credits follow the original line’s place and settled components. `metrics::reconcile_with_sale` supplies the recognized sale time, if any, and `View::adjustment_dates` dates additions and credits. Core checks each order against revenue tax and rejects currency mismatches. See the [worked return](../../how-to/operations/reports.md#reconcile-tax-by-rate-and-place).

## Comparison periods

`baskrel_reports::comparisons::plan(zone, period, grain, baseline)` takes a trusted IANA zone and half-open Unix millisecond bounds. `Grain` supports `Hour`, `Day`, `Week` (Monday), `Month`, `Quarter` (January, April, July, October) and `Year`. The first and last buckets clip to the requested range. Label repeated hours with their UTC offsets. A spring day can have 23 hours and an autumn day 25.

- `Baseline::Previous` ends at the current start. For whole local days it goes back the same number of calendar days; otherwise it uses elapsed time.
- `PriorYear` shifts both local bounds back one year, clamping February 29 to February 28. Use `Custom(start..end)` for other dates. Empty ranges, unknown zones, unsupported dates and more than 10,000 buckets per side fail.
- `unequal` flags different elapsed lengths or bucket counts. Compare whole totals without rescaling. Don’t pair unmatched buckets or treat a missing bucket as zero.

For compatible reports, call `series` on each window with a closure that reads the same authorized snapshot for each range, including the whole window. Keep store, filters, date rules, currency and units fixed. `Change::between(current, baseline)` returns the signed difference and its ratio to the absolute baseline in basis points (100 = 1%, nearest with halves away from zero). Zero baseline gives `None` for the percentage.

`baskrel_orders_postgres::revenue::compare` applies this to revenue and orders in one read. It requires the [reader grants](#revenue-and-orders) plus `comparison` for the store and each matching order, covering derived changes. `changes` includes numeric totals present on both sides, not missing averages. Each bucket includes the same `Snapshot` detail and paging as the whole window. Limit the requested detail: every bucket reconciles the matching histories. Rerun with current authority on every new drill-down request and check again before release.

## Product classification

Use `baskrel_reports_postgres::classification` with the orders and catalogue schemas in the same store database. Apply orders migration `0029_line_classifications.sql` after `0028`. These functions do not require the reports schema.

1. Under the store’s authorization and sale locks, verify the sale mapping and serialize catalogue edits through commit. After saving each new product line and any choices or metadata, call `record(tx, key, link)` before committing the order. Propagate errors. `LineKey` identifies the store, order, introducing revision and line. `Link` supplies the trusted store, product ID, variant ID and optional primary category ID. Never accept this association from a client.
2. Core checks the store, accepted product line, variant ownership, available choice and metadata SKU evidence and primary membership. It saves the product title, SKU, identities and direct category IDs and labels. Retry with the same link even after edits. A conflicting link or first write after the quote transaction fails.
3. Call `read(tx, key, Grouping::Historical, allow)` for each authorized line. `allow(LineKey, Field)` must check the active profile’s report task, store, source, record, product, variant, name, SKU, categories and primary access. Deny unknown fields. A denial or invalid association stops the report. Recheck at export and delivery.
4. For comparison only, use `Grouping::Current { primary }` with the store’s current primary policy and `CurrentCatalogue` access. Core looks up the saved IDs, not the old SKU. `Ok(None)` means missing history or, for comparison, a missing current match. `Some` with `primary: None` means unassigned. `categories` includes the primary if set. Count a line only once in financial totals.

Grant readers `SELECT` on `baskrel_orders.orders`, `quote_lines`, `revisions` and `line_classifications`. Writers also need `INSERT` on `line_classifications` and `SELECT` on `quotes`, `line_choices` and `line_metadata`. Writers and current readers need `SELECT` on `baskrel_catalog.products`, `variants`, `product_terms` and `taxonomy_terms`. No snapshot update or delete grant is needed. Keep staff report grants separate from database privileges.

## Order history metrics

`baskrel_reports::metrics::reconcile` takes a store, currency code, one `History`, a nonempty half-open millisecond range, `Basis`, `View` and a predicate. It returns a `Report`, not a saved dataset. `allow(store, order, key)` must authorize the current record and **every** `metrics::REQUIRED` key, including revenue, orders, payments, credit components and derived values. Deny unknown keys. Check before reading, again at calculation and again before export or delivery. These keys are application checks, not new MCP grants.

| Input | Map from trusted order evidence |
| --- | --- |
| `History` | Positive store and order IDs, `accepted().at_ms`, `original().totals` including gross. Map discount to `discounts`. Verify every amount has the requested currency and scale **before** stripping currency tags. |
| `Revision` | Each `history()` entry in order starting at 1, including equal timestamps. Use `stamp.at_ms` and the post-action `totals.gross`. Check the source revision count; a missing suffix cannot be detected from a slice. |
| `Adjust` or `Cancel` | Sum `Revision::credits` once: net by original product/custom, shipping or fee kind, plus settled tax. Do not add a second return marker. For additions use the new quote’s totals alongside replacement credits in one adjustment. Use zero for absent components. |
| `Capture` or `Refund` | Confirmed manual payments or successful resolutions only. Preserve positive payment IDs, positive minor amounts and the refund’s original capture ID. Use `Unchanged` for requests and declines, `Complete` for completion. Never use a provider notification as an extra payment. |

Amounts are signed integer minor units. `merchandise − discounts − credit.merchandise = net_merchandise`. Add shipping, fees and tax (each already net of credits) to get tax-inclusive `gross`. `payments` counts captures; `receipts = captures − refunds`. No new rounding or exchange rate applies.

`Paid` recognizes one sale at the first non-cancelled revision where net payments cover gross (at acceptance for zero due). Later edits do not reset it. `Accepted` and `Completed` use their respective stamps. Without the selected milestone only money movements appear. Cancellation credits a recognized sale; cancellation itself and late payment after cancellation never establish a paid date.

For a recognized order, `Activity` counts credits at issue and new charges at the later of addition and recognition. `OriginalOrder` assigns both to the sale, using all supplied revisions. Neither view moves cash. Keep the same history cutoff when comparing periods.

`Denied` precedes financial validation. `Currency` rejects a blank or mismatched code. `Invalid` includes noncontiguous revisions, decreasing times, missing capture capacity, duplicate payment IDs and inconsistent gross. `Overflow` rejects unrepresentable totals. These checks do not replace order authorization or provider verification.

## Schema and permissions

`Schema::new` accepts a dataset name and 1–64 fields with unique keys. Dataset names, field keys and calculation keys start with a lowercase ASCII letter and contain up to 64 lowercase ASCII letters, digits or underscores. Labels are nonblank, contain no control characters and occupy at most 160 bytes.

| Method | What the field allowlist controls |
| --- | --- |
| `discover(allow)` | Returns permitted source columns in schema order. |
| `validate(definition, allow)` | Checks the definition, including filters, grouping and both source operands of every calculation. |
| `run(definition, allow, facts)` | Repeats validation before reading facts and returns a `Table` with columns, rows and totals. |

The predicate receives source keys. For example, an average of `amount` over `count` requires permission for both keys even if the only output column is `avg`. An unknown or denied source produces `Error::Invalid`. The application enforces store and row access before passing in facts. A user-editable region filter cannot enforce that boundary.

## Definition fields

Only `dataset` and `columns` are required. Collection fields default to empty and `sort` defaults to absent. Unknown fields in the definition, sort or calculation fail deserialization.

| Key | Meaning |
| --- | --- |
| `dataset` | Exact name of the source schema. |
| `columns` | 1–32 distinct output keys in display order. |
| `group_by` | Up to eight distinct text fields. In a grouped report every displayed text field must be a group key and every group key must appear in the output. |
| `labels` | Display overrides for output keys only. Final labels must be unique after trimming and lowercasing. |
| `filters` | Up to 16 text fields, each with 1–100 exact values of at most 512 bytes each. |
| `sort` | One displayed `key`. The optional `descending` flag defaults to `false`. |
| `calculations` | Up to eight entries with `key`, `op`, `left` and `right`. Each key must be new and displayed. Both operands refer directly to source fields. |

## Facts and evaluation order

1. Each `Fact` has a unique ID of 1–160 bytes and exactly one cell per source field in schema order, including fields omitted from the output. Text cells accept up to 512 bytes. Integer and cent fields take `Cell::Number(i64)`. Empty cells cannot be inputs.
2. Validation and duplicate detection precede filters. All input rows count toward the 100,000-fact limit. A repeated sale ID raises `Error::Duplicate` even when a filter would exclude the second row.
3. Filter values within a field use **OR**. Fields combine with **AND**. For example, `{"region":["East","West"],"channel":["web"]}` admits web sales from either listed region. The value `east` does not match `East`.
4. Without grouping, each accepted fact yields a row in input order. With grouping, numeric measures sum within each group and rows start in group-key order. A requested sort applies to projected rows. The output limit is 10,000 rows or groups. Exceeding either input or output limits returns `Error::Limit`.
5. Totals span every matching fact. Text totals are empty. With no matches the table has no rows, additive totals are zero and ratios with zero denominators are empty.

## Numeric scales

`Kind::Integer` displays whole numbers. `Kind::Cents` renders `103` as `1.03`. `Kind::BasisPoints` is an output type that renders `1250` as `12.50%`. `Kind::Text` is a label or dimension. The application selects a single currency for a monetary dataset.

| Operation | Inputs | Result |
| --- | --- | --- |
| `average` | Numeric left, integer right | Left divided by right, rounded to the left operand’s scale. |
| `percent` | Both numeric, same kind | Ratio multiplied by 10,000 and rounded to basis points. |
| `difference` | Both numeric, same kind | Left minus right, preserving the input kind. |

Division by zero yields `Cell::Empty`. Ties round away from zero. Totals recompute calculated values from the underlying sums. A sum, difference or result outside the signed 64-bit range raises `Error::Overflow`.

`render::csv` produces UTF-8 with a header, CRLF line endings and no totals row. It quotes headers and text, prefixes formula-like text with an apostrophe and preserves signed numbers. `render::html` escapes text and supports multiple labelled tables.

## Register reconciliation

`close::reconcile_day` compares session summaries with a daily completion summary. The application selects sessions and verifies coverage. The function checks that each interval has positive duration and that store, currency and local day match. It does not check that sessions fall within the daily interval.

| Input | Rule |
| --- | --- |
| Identity | Store, register and session IDs are positive. Each session ID appears once across the day. |
| Currency and day | Nonempty, at most 16 bytes each, without surrounding whitespace or control characters. |
| Tender | Code of 1–32 lowercase ASCII letters, digits, underscores or hyphens. Each code appears at most once per summary. Net equals captures minus refunds. |
| Drawer | Counted cash and variance are either both absent or both present. Variance equals counted minus expected cash. An absent pair contributes zero. |

The result uses **Z-close minus daily** for gross, refunds and each tender net. Tender rows cover the union of codes, with zero for a missing side. Any nonzero delta, individual drawer variance, individual post-close variance or true `has_post_close_variance` gives `Discrepancy`, even if the totals cancel. Cash rounding is reported separately. A day can be `Balanced` with a nonzero cash rounding delta or an uncounted drawer.

`ReconciliationDataset::report_schema()` creates `register_close_reconciliation`. The corresponding `dataset.to_report_facts()` emits one row per tender in code order. Its ID is `store:day:tender_code`, for example `1:2026-11-01:cash`.

| Field in schema order | Kind | Example value before formatting |
| --- | --- | ---: |
| `tender_code` | Text | `cash` |
| `z_close_net_minor` | Cents | 6503 |
| `daily_report_net_minor` | Cents | 6503 |
| `delta_minor` | Cents | 0 |

Status, session count, gross, refunds, cash rounding and variances remain on the full dataset. The fact ID omits currency. The table represents one store day in one currency.

## Staff report scope

Use `baskrel_reports_postgres::mcp::registry()` for saved reports and register `mcp::schedules::registry()` separately for staff schedules. Preserve `ReadSource` and all required grants in the [combined registry](staff-tools.md#reporting-and-exports). Supply store-local periods, currency, allowed report keys, field access and row assignments on every call. Check the current and proposed definitions before a save. Validate every input before loading facts and apply the same scope to preview, results and CSV.

A page has 1–50 rows. Start at offset `"0"` and pass `next` unchanged for subsequent pages. An exported page includes a header. The staff gateway expects empty `expected_revision` for creation. The underlying Rust publication function uses zero.

## Staff digest authority

Migrate mail through 0004 and reports through 0003 before using [staff schedules](../../how-to/operations/reports.md#schedule-a-digest-and-handle-retries). Stop old mail workers first. Check row-lock privileges on `digest_runs` for recorders replaying a run, including legacy recorders.

1. Under the store authority lock, bind the saved version to its author and profile, report and revision, authorized recipients, sender, zone and source scope. Keep a stable positive `record_scope` revision for the assignment rules. Change it when those rules change. New orders under unchanged rules need no new revision. Store no session or bearer with a schedule.
2. Before loading facts, rebuild `ScheduleScope` from current assignments, source grants, field access, records, permitted recipients and the strongest applicable tier. Pass `None` for missing authorization. Use `mcp::schedules::authorize_run` or, with `mail` enabled, `mcp::schedules::run` to check and queue guarded items. Commit a pause on loss of authority, including `Ok(None)` from `run`. Roll back errors.
3. Use `baskrel_mail_postgres::worker::process_outbox_checked`. For each guarded dispatch, use a separate connection to lock authority and resolve the original author, profile, report, recipient set, period and record scope again. Call `mcp::schedules::authorize_delivery` on that store and outbox ID. Commit either boolean before returning. False suppresses delivery. An error leaves the lease recoverable.
4. Keep provider calls outside locks. A later revocation cannot recall a message already handed off. The ordinary worker leaves guarded items queued. Order requeue and resend cannot bypass the guard. Review and save a fresh version before resuming a paused schedule.

## Publication and delivery

`baskrel-reports-postgres` uses caller-owned transactions. `Scope` pairs a positive store ID with a stable key of 1–80 lowercase ASCII letters, digits, dots, dashes or underscores. Digest keys follow the same syntax.

### Definition revisions

| Function | Behaviour |
| --- | --- |
| `append` | Takes a validation callback and an expected revision. Zero creates revision 1. An edit requires the latest revision. A stale or future revision causes `Conflict`. |
| `load` | Returns the requested revision or the latest for `None`. A missing revision returns `Ok(None)`. |
| `list` | Latest revision metadata per report in key order, after an exclusive key cursor. |
| `history` | Revision metadata for one report, newest first, before an exclusive revision cursor. |

Both listing functions accept limits of 1–100. A revision records the definition, actor and time. Running it later can produce different results as facts and access change.

### Schedules and periods

For non-staff schedules, `digests::upsert_schedule` creates revision 1 or increments the revision on every update. `load_schedule` reads one schedule. `list_schedules` returns schedules in digest-key order with an optional enabled-only filter.

`DigestScheduleInput` includes cadence, zone, sender, 1–100 recipients, `include_csv` and `enabled`. Addresses are lowercased and limited to 254 bytes. Recipients are sorted and duplicates after normalization cause `Invalid`. A zone is a nonblank string of at most 128 bytes with no control characters or surrounding whitespace.

`DigestPeriod` accepts a valid calendar key and a half-open interval `[start_ms, end_ms)` with increasing bounds. The host resolves the zone and supplies matching instants. The constructors check the date or ISO week independently of the supplied timestamps. `is_due(now_ms)` becomes true at `end_ms`.

| Constructor | Example period key |
| --- | --- |
| `daily` | `daily:2026-11-01` |
| `weekly` | `weekly:2026-W44` |
| `monthly` | `monthly:2026-11` |

### Run receipts and conflicts

`render_digest` accepts one or more labelled tables. It returns a subject, plain text, HTML, an optional CSV per table and a content fingerprint. Rendering alone leaves the database untouched.

Both run functions claim the same unique combination of store, digest key and period key. Both check the expected schedule revision under a lock. A replay must match the original cadence, zone, start, end, content hash and normalized recipients. A successful replay preserves the recording time and sets `replayed` to `true`.

| Function | Input and side effects | Receipt |
| --- | --- | --- |
| `record_digest_run` | Accepts the caller’s 32-byte content hash. Records a standalone run without enqueuing messages. | Period key, hash, recipient count, recording time and replay flag. |
| `enqueue_digest_emails` | Requires the `mail` feature. Verifies the rendered period, payload integrity and CSV setting. Enqueues one transactional message per recipient in the same transaction as the run. | Period key, hash, outbox IDs, recording time and replay flag. |

The mail event key is `report.digest.<cadence>`. Each recipient’s mail key is stable across changes to address case and recipient order. A mail replay also checks the sender and requires each message to replay against the corresponding stored outbox ID.

| Result | Cause |
| --- | --- |
| `Invalid` | Missing or disabled schedule, mismatched cadence or zone, premature run, invalid schedule revision zero, or a failed mail payload check. |
| `Conflict` on either path | Stale positive schedule revision or a claimed period with different bounds, content, cadence, zone or recipients. |
| `Conflict` on the mail path | Existing mail on a fresh claim, a changed sender on replay, or missing or mismatched outbox IDs. A standalone run has no outbox IDs and cannot become a mail run by replay. |

[Build a report](../../how-to/operations/reports.md) · [Calculation implementation](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-reports/src/plan.rs) · [Register reconciliation](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-reports/src/close/reconcile.rs) · [Digest persistence](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-reports-postgres/src/digests.rs)
