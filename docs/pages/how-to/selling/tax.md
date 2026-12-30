# Change a tax rate without rewriting past orders

Use an effective date to replace the rate for one product class in one region. A store integrating `baskrel-tax-postgres` supplies the destination, product classifications, approved rates and activation instant. The starter CSV cannot configure these schedules. These examples use fictional rates and jurisdictions.

## Define where the change applies

Consider a store with the following active schedules for the `standard` class.

| Country | Region | Postal prefix | Ordinary rates |
| --- | --- | --- | --- |
| C1 | Any | Any | 5% |
| C1 | R1 | Any | 13% |
| C1 | R1 | ABC | 7% |

An order to R1 with postal code ABC123 selects 7%. The 5% country fallback is **not added**. If R1 should charge two components, both must be in its schedule. Use `RateInput` entries with codes, parts per million, compound flags and priorities. For example, 13% uses `130_000`.

## Replace the regional schedule

1. In staging, run the adapter migrations. Resolve a known address in R1 outside ABC, using `resolve(db, &destination, "standard", as_of_ms)`. Check the returned `schedule_id` before changing anything.
2. Choose a UTC cutover instant `t` in milliseconds. In one transaction call `retire_schedule` on the open-ended regional schedule with end `t`. Create its successor with `define_schedule` using the same `Jurisdiction` and tax class, `effective_from_ms: t`, `effective_to_ms: None` and the approved rate. For this exercise use `140_000`.
3. Roll back if either operation fails. Overlapping windows for the same scope and class conflict. A schedule already closed cannot be retired again. Inspect its dates before proposing another interval.
4. Re-resolve the address and pass `ResolvedTax::as_treatment()` to the [tax calculation](../../reference/selling/tax-calculation.md). Preserve the schedule ID, component revision IDs and settled amounts with the accepted quote.

Use `RoundAt::Subtotal` as the default for new quotes. Check a multi-line basket with fractional tax before switching an established store. Keep the original policy on accepted orders. See [how the extra cent is allocated](../../explanation/money.md).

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
