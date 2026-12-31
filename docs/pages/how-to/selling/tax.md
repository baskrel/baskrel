# Change a tax rate without rewriting past orders

Use an effective date to replace the rate for one product class in one region. A store integrating `baskrel-tax-postgres` supplies the destination, product classifications, approved rates and activation instant. The starter CSV cannot configure these schedules. These examples use fictional rates and jurisdictions. To see how the pieces fit first, read [how taxes work](../../explanation/tax.md). If a quote already looks wrong, [work from the symptom](tax-troubleshoot.md).

## Ask your assistant

These prompts need [staff catalogue tools](../operations/staff-mcp.md) to read or set a product’s tax class. Use the separate tax tools below for rates.

```text
Show me product 41 and the tax class it uses.
```

```text
Prepare a change of product 41 to the zero_rated tax class and show it to me before you save it.
```

## Review a replacement through staff tools

Ask “Which rate applies to this destination and class now? Preview changing 5% to 8% at the cutover.” Register the [tax tools](../../reference/operations/staff-tools.md#tax-and-shipping) only for an isolated store database. The schedules have no store key. Shared storage exposes no tax tools.

1. With `Read`, use `tax.list` and `tax.resolve` to find the current schedule ID and effective window. Check the normalized destination and tax class.
2. Preview `tax.replace` with `Read`, `Retire` and `Define`. Verify the original rate of 50,000 ppm, the proposed 80,000 ppm, codes, priority, compounding and the exact cutover. The original end is exclusive. Replacement retires and defines together.
3. Submit under the strongest applicable tier. If the owner set Define to Ask, review that prompt. A competing retirement invalidates the proposal. Reload before proceeding. Accepted orders retain their original tax snapshots.

To exchange schedules use `tax.export_csv` and preview `tax.import_csv`. Each page contains complete schedules and at most 50 data rows excluding the header. Continue after the last complete schedule ID. Raise a too-small page limit up to 50. Use the original Rust CSV export for a larger historical schedule. Only `tax.delete_future` can remove an eligible future schedule before its start.

## Define where the change applies

Consider a store with the following active schedules for the `standard` class.

| Country | Region | Postal prefix | Ordinary rates |
| --- | --- | --- | --- |
| C1 | Any | Any | 5% |
| C1 | R1 | Any | 13% |
| C1 | R1 | ABC | 7% |

An order to R1 with postal code ABC123 selects 7%. The 5% country fallback is **not added**. If R1 should charge two components, both must be in its schedule. Use `RateInput` entries with codes, parts per million, compound flags and priorities. For example, 13% uses `130_000`.

## List and transfer schedules

**Which tax rates start next month?** In your Core integration, call `list_schedules(db, "standard").await?` for each class you want to check. The result includes past, current and future schedules in ID order. Convert the start of next month and the following month in the store’s time zone to UTC milliseconds. Keep rows whose `input.effective_from_ms` falls at or after the first boundary and before the second. Inspect `input.rates` for each place.

1. Pass the selected rows to `export_schedules_csv(&rows)?`. Save the bytes as UTF-8. The file contains normalized definitions. Schedule and revision IDs stay in the source database. Treat text cells as data and disable spreadsheet formula evaluation.
2. Check the file against the example below. Limit file size in your application before reading the whole batch. Authorize every affected class and jurisdiction.
3. In a `READ COMMITTED` transaction, call `import_schedules_csv(&mut tx, &bytes).await?`. It inserts new schedules and returns one new ID per schedule in file order. Any invalid row or overlapping window rejects the whole file. Reimporting into the same windows will overlap.
4. List the class again inside the transaction. Compare the export and resolve addresses on each side of the cutover before committing. Roll back on any error. After a lost reply, check the saved definitions before retrying.

This example uses a new class. The two component rows form one schedule. At millisecond 200 the zero-rated schedule takes over.

```csv
country,region,postal_prefix,tax_class,kind,effective_from_ms,effective_to_ms,code,ppm,compound,priority
CX,R1,A1,seasonal,taxable,100,200,"A,B",50000,false,-1
CX,R1,A1,seasonal,taxable,100,200,SECOND,100000,true,2
CX,R1,A1,seasonal,zero_rated,200,,,,,
CX,,,seasonal,exempt,100,,,,,
```

Use this exact header. Keep components together with identical first seven fields and distinct codes. Supply integer parts per million from 1 through 1,000,000, `true` or `false` and a signed integer priority. Leave the last four fields empty for `zero_rated` and `exempt`. A blank end keeps the window open. Resolution applies ordinary rates first, then compound rates, using lower priorities first and file order for ties.

## Remove a future schedule

Use the listed `schedule_id` and your store’s trusted current time in milliseconds. In a `READ COMMITTED` transaction, call `delete_schedule(&mut tx, schedule_id, now_ms).await?` to remove the entire schedule and its rates before its start. To correct one component, insert the complete replacement in the same transaction. Check the resulting coverage before committing. A broader fallback may now apply, or the address may have no rate. Deletion never reopens an earlier window.

## Replace the regional schedule

1. In staging, run the adapter migrations. Resolve a known address in R1 outside ABC, using `resolve(db, &destination, "standard", as_of_ms)`. Check the returned `schedule_id` before changing anything.
2. Choose a UTC cutover instant `t` in milliseconds. In one transaction call `retire_schedule` on the open-ended regional schedule with end `t`. Create its successor with `define_schedule` using the same `Jurisdiction` and tax class, `effective_from_ms: t`, `effective_to_ms: None` and the approved rate. For this exercise use `140_000`.
3. Roll back if either operation fails. Overlapping windows for the same scope and class conflict. A schedule already closed cannot be retired again. Inspect its dates before proposing another interval.
4. Re-resolve the address and pass `ResolvedTax::as_treatment()` to the [tax calculation](../../reference/selling/tax-calculation.md). Keep the schedule ID in your own records. The accepted quote carries each rate revision, code and settled amount.

Use `RoundAt::Subtotal` as the default for new quotes. Check a multi-line basket with fractional tax before switching an established store. Keep the original policy on accepted orders. See [how the extra cent is allocated](../../explanation/money.md).

This function does steps 2 and 3 in one transaction. Your program supplies the connection, the old schedule ID and the cutover time.

```rust
use baskrel_tax_postgres::{
    Error, Jurisdiction, RateInput, RuleKind, ScheduleInput, define_schedule, retire_schedule,
};
use sqlx::{Connection, PgConnection};

pub async fn replace_rate(
    db: &mut PgConnection,
    old_schedule_id: i64,
    cutover_ms: i64,
) -> Result<i64, Error> {
    let mut tx = db.begin().await?;
    retire_schedule(&mut tx, old_schedule_id, cutover_ms).await?;
    let successor = ScheduleInput {
        jurisdiction: Jurisdiction {
            country: "C1".into(),
            region: Some("R1".into()),
            postal_prefix: None,
        },
        tax_class: "standard".into(),
        kind: RuleKind::Taxable,
        effective_from_ms: cutover_ms,
        effective_to_ms: None,
        rates: vec![RateInput {
            code: "REGIONAL".into(),
            ppm: 140_000,
            compound: false,
            priority: 0,
        }],
    };
    let id = define_schedule(&mut tx, &successor).await?;
    tx.commit().await?;
    Ok(id)
}
```

If `define_schedule` fails, the function returns early and the dropped transaction rolls back the retirement. The transaction must use the `READ COMMITTED` isolation level. Both functions return `Error::Invalid` otherwise.

## Calculate with the new rate

To check the numbers without a database, supply the treatment yourself. This program uses `baskrel-tax` and `baskrel-values`.

```rust
use baskrel_tax::{Line, Mode, Rate, RoundAt, Treatment, calculate};
use baskrel_values::Money;

fn main() {
    let cents = |minor| Money::from_minor(minor, "XTS");
    let regional = [Rate {
        revision_id: 41,
        code: Some("REGIONAL".into()),
        ppm: 140_000,
        compound: false,
    }];
    let line = |treatment| Line {
        amount: cents(10_000),
        discount: cents(0),
        mode: Mode::Exclusive,
        treatment,
    };
    let lines = [line(Treatment::Taxable(&regional)), line(Treatment::ZeroRated)];
    let invoice = calculate(&lines, RoundAt::Subtotal).unwrap();

    for assessment in &invoice.lines {
        println!(
            "{:?}: net {}, tax {}, gross {}",
            assessment.status, assessment.net.minor, assessment.tax.minor, assessment.gross.minor
        );
    }
    println!("total {}", invoice.gross.minor);
}
```

```text
Taxable: net 10000, tax 1400, gross 11400
ZeroRated: net 10000, tax 0, gross 10000
total 21400
```

In a store, pass `resolved.as_treatment()` in place of the hand-written treatment.

## Show each tax on an order

**Which taxes were charged on order 820?** After checking access, load the order with `baskrel_orders_postgres::load`. For each line in `order.original().lines`, read `line.assessment.components`. Pair each `component.rate.code.as_deref()` with `component.amount.minor`. For example, two components on a $100.00 line might show FED $5.00 and PROV $9.98. The tax total is $14.98.

If you grant access by column, allow the resolver to read `baskrel_tax.schedule_rates.code` and the order adapter to read and insert `baskrel_orders.quote_components.rate_code`.

`resolve` returns rates in calculation order with trimmed, uppercase codes. A replacement schedule can rename PROV to LOCAL without changing order 820. The orders migration `0012_rate_code.sql` leaves older rows unlabeled. For `None`, show the saved rate revision ID or consult the issued document. Never infer a historical code from today's schedule.

For a [report after edits](../operations/reports.md#report-on-products-and-tax-from-accepted-orders), include later additions and signed credits. Credit components retain the original rate codes. Group by rate revision ID within each currency. Different revisions can share a code.

## Verify the instant and exceptions

Use a $100.00 **tax-exclusive** product with no discount.

| Destination | At `t - 1` millisecond | At `t` |
| --- | ---: | ---: |
| R1 outside ABC | $113.00 | $114.00 |
| R1 inside ABC | $107.00 | $107.00 |
| Another region with only the country fallback | $105.00 | $105.00 |

Check an unknown class too. `Error::NotFound` means no applicable schedule. Stop the quote until the class is resolved. Use explicit zero-rated or exempt schedules for those outcomes.

Run the [schedule tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-tax-postgres/tests/schedules.rs) with [PostgreSQL tools](../postgres.md).

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-tax-postgres --test schedules
```

Reopen an accepted order from before the change. Its invoice lines and any [return credits](returns.md) should still use the old components.
