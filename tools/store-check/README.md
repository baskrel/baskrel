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
| `1` | Something did | `ok: false`, `differences: [{observation, old, new, expected}]`, `unused_expectations`, `replay_effects: [{observation, before, after}]` |
| `2` | The check could not run, including a probe that no longer builds | `ok: false`, `error` |

A comparison also reports `schema: 1`, `compared` and `old` and `new`, each with `revision` and `version`. An observation seen on one side only is a difference and can never be expected; that side is absent from its entry.

## What it observes

- `new-data/…`: each revision runs every case on an empty database. Quoted prices with quantity tiers, spend discount, shipping and tax; order acceptance and its replay; reservations, overselling, cancellation and their replays; stock corrections; units and money sold. A corrected count is not a sale.
- `existing-data/…`: the old revision fills a database, including a table of its own with a foreign key to Core's orders. The new revision restores a dump of it, migrates that copy, reads it and sends every accept, reservation, capture and cancellation again.
- `…/replayed/…`: stored orders, reservations, stock and sales observed again after those replays, so a duplicated effect shows even when the replay claims success. Every case is observed, then every case is replayed, then every case is observed again, so a replay that reaches into another case shows too. In `NEW_REVISION` the two observations must be equal. A change there fails even if both revisions share it, and cannot be expected.

What Core stores, for every case, is also compared just before and after each retry, immediate or later. A change fails even if a later retry puts it back. It is reported under `…/replayed/…_state` with the changed tables and cannot be expected.

A replay also retries a refused command. If your case has an order refused for lack of stock that a later correction would allow, the retry succeeds and the check fails. Give the case enough stock or remove the correction.

A correction is replayed only where `correct` recorded the first one.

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

`OLD_REVISION` must be an ancestor of `NEW_REVISION`, and `NEW_REVISION` must pass this checkout's `scripts/check-release.py` against it, which needs Python 3.9+. `note` must be `docs/upgrades/<new version>.json` inside `NEW_REVISION`: a regular file, not a link, complete in the [Decision 012](https://github.com/baskrel/baskrel/pull/1) format and not a `candidate`. Its `from` and `version` must be the two compared versions, so a change skipping several releases cannot be accepted in one run.

The area must suit the observation and be marked `changed` in the note:

| Observation ending | Areas |
| --- | --- |
| `quote` | `prices`, `tax` |
| `stored` | `prices`, `tax`, `stock`, `orders` |
| `accept`, `accept_replay`, `replay`, `copies`, `store-table/…` | `orders` |
| `reserve…`, `reservations`, `product/…` | `stock` |
| `order_ids` | `orders` |
| `finish…` | `stock`, `orders` |
| `sales` | `reports` |

The flag alone excuses nothing: each entry matches one observation with exactly those values. An entry that no longer happens also fails.

## Trust and limits

- **This is not a sandbox.** It compiles and runs both revisions, including their build scripts, as you. Compare only revisions you trust. Your Cargo configuration in `HOME` applies, and Cargo may download locked dependencies.
- The script always clears its environment except `PATH`, `HOME` and the Cargo and rustup locations. PostgreSQL and the probes get an empty home.
- No probe takes a socket, address, data directory or connection string, and it refuses `PG*` variables. Each run creates a new mode `0700` directory `/tmp/baskrel-check.*`, initializes a cluster in it, starts `postgres` there as its own child with TCP off, and connects only to that. So it cannot write to a database it did not make, whether run by the script or by hand. A dump given to `probe new` is only read; hand it only a dump you trust.
- The probe stops its server and removes the directory when it finishes or fails. If it is killed, a directory or server may remain in `/tmp`; it holds only made-up data.
- This covers the store check only. Core's ignored PostgreSQL tests connect to whatever `BASKREL_TEST_DATABASE_URL` names; run them through `scripts/check-postgres.sh`.
- A pass covers only the cases and observations above. It does not cover payments, refunds, returns, invoices, receipts, access control, your own code or your real data and reports. Rehearse on a copy of your database too.
- Corrections before and after `correct` exists are different code, so its history rows and replay receipts are not compared.
- One probe must build against both revisions. A breaking change to an interface it uses stops the check with exit `2`.
- Error text is compared as observed, so a renamed refusal shows as a difference.
- Builds are cached in `target/store-check/`, one directory per revision. Delete it to reclaim space.

## Test the check

```sh
cargo test --locked -p baskrel-store-check
scripts/check-postgres.sh -p baskrel-store-check
tools/store-check/prove.sh OLD_REVISION CANDIDATE_REVISION
```

The third command commits wrong tax rounding, tax charged before the discount, a correction recorded as a sale, a capture replay that takes stock twice and a correction retry that sets an old count again to a throwaway clone, and requires the check to catch each. `OLD_REVISION` must be an ancestor of `CANDIDATE_REVISION`, which must be correction-capable: it has `correct` and the `0005_counts.sql` migration, which some of these defects edit. For example, `tools/store-check/prove.sh a33e900 1ae6cf0` is a tested pair, but it works only in a clone that already has `1ae6cf0`, which is not publicly fetchable. It builds every variant, so it takes several minutes and CI does not run it.
