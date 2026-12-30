# Synthetic store inputs and comparison reports

The [baseline runner](../../how-to/development/store-check.md) takes compact shop cases. The [annual runner](../../how-to/development/full-year.md) takes one linked 2024 scenario. Both execute committed revisions with the same probe from the current checkout.

## Baseline case

Each `*.json` file in a case directory contains one object. Unknown fields are rejected. Prices use cents, quantities use whole units and tax rates use parts per million. The probe converts quantities to thousandths internally.

| Field | Meaning |
| --- | --- |
| `name` | Unique across bundled and additional cases. Nonempty, without a slash. `replayed` and `store-table` are reserved. |
| `products` | Nonempty array of products with `id`, `on_hand`, `prices` and optional `tax_ppm`. Use distinct positive product IDs. |
| `prices` | Quantity tiers with inclusive `min`, optional `max` and unit `price`. An omitted maximum leaves the upper end open. |
| `tax_ppm` | Array of noncompounding rates. For example, `[50000]` applies a 5% fixture rate. Empty or absent means zero-rated. |
| `orders` | Nonempty array. Each has a unique integer `id` from 1 through 999999, `lines` containing pairs of product ID and units, and `finish` equal to `sold`, `cancelled` or `held`. |
| `discount_tiers` | Optional pairs of minimum spend in cents and basis points. Begin at zero spend. `[5000,1000]` represents 10% at $50.00. |
| `shipping` | Optional object with `fee`, optional `free_from` and optional `tax_ppm`. The eligibility calculation uses discounted merchandise. |
| `round_at_subtotal` | Optional boolean. Defaults to false for line rounding. |
| `corrections` | Optional array of `product`, replacement `on_hand` and `reason`. A correction affects the count separately from sales. |

See [counter-shop](https://github.com/baskrel/baskrel/blob/main/tools/store-check/cases/counter-shop.json) and [invoice-rounding](https://github.com/baskrel/baskrel/blob/main/tools/store-check/cases/invoice-rounding.json). A later correction can make a previously refused order succeed on retry. The check reports that change.

## Annual scenario

The [Boreal Pantry fixture](https://github.com/baskrel/baskrel/blob/main/tools/store-check/full-year/scenarios/boreal-pantry-2024.json) supplies the scenario for fixed web, back-office and register workflows. It is coupled to those workflows. Passing field validation alone does not establish that a modified fixture exercises the same operations.

| Field group | Key relationships |
| --- | --- |
| Store identity | Positive `store_id`, `location_id` and `register_id`, a merchant name and a reserved `.example` merchant domain. |
| `provinces` | Unique codes, postal codes and tax rate fixtures with revision IDs, rates and compounding flags. |
| `products` | Positive product and variant IDs, unique SKUs and variant IDs, English and French titles, tax class, positive unit price and nonnegative opening count. Includes regular, bundle and gift-card records. |
| `bundles`, `option_groups` | Parent and child SKUs must resolve to matching variants. Slots hold quantity and choice limits. Option groups carry localized choices with price adjustments. |
| `coupons`, `tier_schedules` | Coupon windows, usage and spend limits. Tier breaks refer to a product SKU. |
| `buyers`, `staff` | Synthetic people and roles. Buyer provinces refer to known codes. |
| `milestones` | Ordered 2024 dates through the next year opening, including leap day, Toronto clock changes and each calendar month end. |

The [scenario validator](https://github.com/baskrel/baskrel/blob/main/tools/store-check/full-year/src/scenario.rs) defines the complete field types and relationships.

## Exit codes and report fields

Standard output carries JSON. Standard error carries progress and diagnostics.

| Exit | Interpretation |
| --- | --- |
| 0 | No unexpected change. A baseline run can include reviewed differences. |
| 1 | Unexpected change, unused expectation, replay effect or annual semantic violation. |
| 2 | Setup, input, build or execution failure. A trustworthy comparison is unavailable. |

The regular schema-1 report includes `ok`, `compared`, `old` and `new` revision and version records, `differences`, `unused_expectations` and `replay_effects`. Annual semantic failures can instead return `semantic_violations` before comparison. Setup failures include an `error` message.

## Reviewed differences

Baseline `--expected FILE` takes `schema` 1, `note` pointing to the canonical upgrade note in the new commit, and a `changes` array. Each entry names one `observation`, a permitted `area` and the exact `old` and `new` JSON values. Both values must exist.

| Observation | Permitted areas |
| --- | --- |
| Quote | Prices or tax |
| Stored order | Prices, tax, stock or orders |
| Acceptance, replay, copies, order IDs or store table | Orders |
| Reservations, reserve outcomes or product balances | Stock |
| Finish outcomes | Stock or orders |
| Sales | Reports |

The old commit must be an ancestor of the new one. The new tree must pass the release checker, and its note must cover this single version step and mark the named area changed. A replay effect cannot be accepted. The annual runner rejects the flag.

## Isolation and retained files

The probes receive temporary homes and private PostgreSQL sockets. The baseline uses temporary directories beginning `/tmp/baskrel-check.` and the annual probe uses `/tmp/baskrel-fy.`. Normal exits clean up clusters. An interruption can leave a server running. Check process ownership and the exact data path before cleaning up an interrupted run.

Build caches persist separately in `target/store-check/` and `target/store-check-full-year/`. Cargo uses the caller’s trusted configuration and can fetch dependencies. Neither runner needs store credentials.
