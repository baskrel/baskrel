# Fix a tax problem

Start with what the quote or receipt shows. This guide is for a store built with Core. The starter Storefront does not use tax schedules.

## Ask your assistant

Use [staff catalogue tools](../operations/staff-mcp.md) to check the product class. For an isolated store with `Read`, [resolve the rate](tax.md#review-a-replacement-through-staff-tools) with `tax.resolve` for the original destination, class and timestamp. Compare the result with `tax.list` and the accepted tax codes. A future cutover or more specific postal rule may explain a difference. Do not rewrite the order or delete an active schedule. Shared unscoped schedules are unavailable through staff tools.

```text
Show me product 41 and tell me which tax class it uses.
```

## Find your symptom

| What you see | Go to |
| --- | --- |
| `tax schedule not found` | [No schedule](#no-schedule-is-found) |
| The wrong rate | [Wrong rate](#the-wrong-rate-applies) |
| Tax added to a price that already includes it | [Inclusive prices](#tax-is-added-on-top-of-an-inclusive-price) |
| No tax | [Zero tax](#a-line-has-no-tax) |
| Delivery taxed wrongly | [Shipping tax](#shipping-tax-is-wrong) |
| A rate change is refused | [Schedule errors](#a-rate-change-is-refused) |
| The calculation returns an error | [Calculation errors](#the-calculation-returns-an-error) |
| A total is a cent off | [Rounding](#the-total-is-a-cent-off) |

Before you change anything, note the address, tax class, quote time and returned `schedule_id`. Test with those same values.

## No schedule is found

`resolve` returned `Error::NotFound`. Check these in order.

1. **Country code.** The destination must use the same text as the schedule. Core trims it and changes it to capitals, but cannot match `CANADA` to `CA`.
2. **Tax class.** Compare the product’s class with the class on the schedule. Case does not matter.
3. **Time.** `as_of_ms` is in milliseconds. A schedule includes its start and excludes its end.
4. **Coverage.** A country needs its own country-wide schedule to act as a fallback. Regional schedules do not cover other regions.

Do not sell the line at zero tax while you look.

## The wrong rate applies

The longest matching postal prefix wins, then the region, then the country. Rates from broader schedules are **not added**.

- If one component is missing, define a new schedule with every rate. Saved rates can’t be edited, so retire the winning schedule first if it is open-ended, or start the new one when it ends.
- If a regional rate is ignored, check that the destination has a `region`. Without one, only the country-wide schedule can match. A postal code without a region is refused as `Invalid`.
- Pass the buyer’s full postal code in the `postal_prefix` field of the destination.
- Check that your application passed the address you meant: delivery, billing or shop.

## Tax is added on top of an inclusive price

`baskrel-cart` treats every price as excluding tax. [`baskrel-tax` can extract tax](../../reference/selling/tax-calculation.md#price-modes) from an inclusive price, but an order cannot be built from that result. Use tax-exclusive prices in carts and orders.

## A line has no tax

Read the line’s status.

| Status | Where it comes from |
| --- | --- |
| `ZeroRated` or `Exempt` | The schedule, or the treatment your application chose. |
| `CustomerExempt` | Your application. No schedule returns it. |
| `Taxable` with zero tax | The amount after discount was so small that tax rounded to zero. |

## Shipping tax is wrong

The shipping line has its own treatment. Core does not take it from the goods in the basket. Check which tax class your application passed to `resolve` for the service. A service rate holds a numeric `tax_class`, while schedules use text, so your application maps one to the other.

Shipping is also [rounded at a different precision](../../reference/selling/tax-calculation.md#price-modes), which can change a cent.

## A rate change is refused

| Message | Cause | What to do |
| --- | --- | --- |
| `tax schedule effective window overlaps existing schedule` | Another schedule with the same place and class covers part of the period. | Retire an open schedule first, in the same transaction. If the other schedule already has an end date, choose dates that don’t overlap it. |
| `invalid tax schedule argument or transaction state` | A malformed field, a postal prefix without a region, a taxable schedule with no rates, repeated rate codes, a schedule already closed, or an isolation level other than `READ COMMITTED`. | Correct the input. |
| `tax schedule not found` | The requested schedule is missing or the database declined to delete it. | Call `list_schedules` for the class. Verify the original ID, jurisdiction and effective window. Stop if the intended schedule is gone. Never substitute the ID from `resolve` for a deletion. It may identify a broader fallback. |
| `database error: …` | PostgreSQL failed, or the migrations have not run. | Read the database message. |

For a [CSV import](tax.md#list-and-transfer-schedules), compare `list_schedules` with every window in the file. Check the header, number of fields and component grouping. A single overlap or invalid component rejects the file. Correct the source and retry the whole batch.

For a [deletion](tax.md#remove-a-future-schedule), `Invalid` also covers a schedule that has already started, including the start instant itself. Retire an active open-ended schedule and define its replacement. A closed schedule cannot be reopened.

## The calculation returns an error

The [error table](../../reference/selling/tax-calculation.md#errors) lists each `baskrel_tax::Error`. From a cart it arrives as, for example, `Error::Tax(MissingRate)`.

## The total is a cent off

Compare the rounding policy on both sides, `RoundAt::Subtotal` or `RoundAt::Line`. See [why the totals differ](../../explanation/money.md). Do not edit an accepted order to match another system.

## If the rate change did not reach an old order

That is intended. Accepted orders keep their amounts and rate IDs. Correct a real mistake with a [charge credit, return or reduction](edits.md) first. Then [refund](refunds.md) what the order owes the buyer.
