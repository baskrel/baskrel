# Store check

Before moving to a new Core revision, run the same made-up stores on the current one and the new one, and see what changed. Every difference fails until someone has reviewed its exact old and new values.

```sh
scripts/check-store.sh [--repo DIR] [--cases DIR]... [--expected FILE] OLD_REVISION NEW_REVISION
```

You need Bash, Git, stable Rust and PostgreSQL 15+ server tools on `PATH`, and a non-root user. `DIR` for `--repo` is a clone that holds both revisions; it defaults to this checkout. The probe and the default cases come from this checkout, including any uncommitted edits. Only committed code is compared.

## Result

Standard output is one JSON object. Standard error has plain words and diagnostics, for example:

```text
UNEXPECTED new-data/counter-shop/sales: old {...}, new {...}
Compared 95 observations: unexpected changes. Do not upgrade.
```

| Exit | Meaning | JSON |
| --- | --- | --- |
| `0` | Nothing unexpected changed | `ok: true` |
| `1` | Something did | `ok: false`, `differences: [{observation, old, new, expected}]`, `unused_expectations` |
| `2` | The check could not run, including a probe that no longer builds | `ok: false`, `error` |

A comparison also reports `schema: 1`, `compared` and `old` and `new`, each with `revision` and `version`. An observation seen on one side only is a difference and can never be expected; that side is absent from its entry.

## What it observes

- `new-data/…`: each revision runs every case on an empty database. Quoted prices with quantity tiers, spend discount, shipping and tax; order acceptance and its replay; reservations, overselling, cancellation and their replays; stock corrections; units and money sold. A corrected count is not a sale.
- `existing-data/…`: the old revision fills a database, including a table of its own with a foreign key to Core's orders. The new revision migrates it in place, reads it and replays the orders.

Revisions without `correct` have their balance edited directly, as a store had to. Later revisions call `correct`, and only the resulting counts and sales are compared.

## Add your own cases

Keep `*.json` files in your own repository and pass `--cases DIR`. They run in addition to Core's [cases](cases). Copy one to start: money is in cents, quantities are whole units, tax is in parts per million and `discount_tiers` holds `[minimum spend, basis points]` pairs. `finish` is `sold`, `cancelled` or `held`. Names must be unique. Never use real customer data.

## Accept a reviewed change

Copy the `old` and `new` values from the report into a file of your own:

```json
{
  "schema": 1,
  "note": "docs/upgrades/0.44.0.json",
  "changes": [
    {"observation": "new-data/my-shop/order/1/quote", "area": "tax", "old": {}, "new": {}}
  ]
}
```

`note` is an upgrade note inside `NEW_REVISION`. Its `from` and `version` must be the two compared versions and `behavior.<area>.changed` must be true. The flag alone excuses nothing: each entry matches one observation with exactly those values. An entry that no longer happens also fails.

## Trust and limits

- **This is not a sandbox.** It compiles and runs both revisions, including their build scripts, as you. Compare only revisions you trust. Your Cargo configuration in `HOME` applies, and Cargo may download locked dependencies.
- It starts from a nearly empty environment, so database URLs and `PG*` settings never reach it. The database is a new cluster on a private Unix socket with TCP off, which the probe verifies before writing. Both are removed on exit.
- A pass covers only the cases and observations above. It does not cover payments, refunds, returns, invoices, receipts, access control, your own code or your real data and reports. Rehearse on a copy of your database too.
- Corrections before and after `correct` exists are different code, so its history rows and replay receipts are not compared.
- One probe must build against both revisions. A breaking change to an interface it uses stops the check with exit `2`.
- Error text is compared as observed, so a renamed refusal shows as a difference.
- Builds are cached in `target/store-check/`, one directory per revision. Delete it to reclaim space.

## Test the check

```sh
cargo test --locked -p baskrel-store-check
tools/store-check/prove.sh OLD_REVISION CANDIDATE_REVISION
```

The second command commits wrong tax rounding, tax charged before the discount and a correction recorded as a sale to a throwaway clone, and requires the check to catch each. It builds every variant, so it takes several minutes and CI does not run it.
