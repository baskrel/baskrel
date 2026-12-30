# Store check

Before moving to a new Core revision, run synthetic stores on both the old and new revisions and compare every observation. Any unexpected difference or replay effect fails until reviewed against an upgrade note.

This directory provides two independent tracks:

- **Track 1 (`scripts/check-store.sh`)** — fast `0.43.0`-compatible baseline covering prices, tax, stock, orders, corrections, and sales across compact JSON cases.
- **Track 2 (`scripts/check-store-full-year.sh`)** — full-year synthetic Boreal Pantry Goods (`borealpantry.example`) capstone replay declaring **54 Core crate dependencies**. It supplies shipping rules in memory. Run the [shipping adapter tests](../../crates/baskrel-shipping-postgres/tests/settings.rs) separately for database storage. The harness makes no direct calls to `baskrel-emails` or `baskrel-previews` and covers some adapters through migrations or indirect dependencies. It covers leap-day and `America/Toronto` DST boundaries, web checkout, back-office deferred-transfer orders/documents/12-month digests, POS multi-shift/Z-close reconciliation, fault-injected external effects, and seven cross-cutting invariants.

## Track 1: Baseline store check

```sh
scripts/check-store.sh [--repo DIR] [--cases DIR]... [--expected FILE] OLD_REVISION NEW_REVISION
```

You need Bash, Git, stable Rust and PostgreSQL 15+ server tools on `PATH`, and a non-root user. `DIR` for `--repo` is a clone that holds both revisions; it defaults to this checkout. The probe and the default cases come from this checkout, including any uncommitted edits. Only committed code is compared.

### Result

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

### What Track 1 observes

- `new-data/…`: each revision runs every case on an empty database. Quoted prices with quantity tiers, spend discount, shipping and tax; order acceptance and its replay; reservations, overselling, cancellation and their replays; stock corrections; units and money sold. A corrected count is not a sale.
- `existing-data/…`: the old revision fills a database, including a table of its own with a foreign key to Core's orders. The new revision restores a dump of it, migrates that copy, reads it and sends every accept, reservation, capture and cancellation again.
- `…/replayed/…`: stored orders, reservations, stock and sales observed again after those replays, so a duplicated effect shows even when the replay claims success. Every case is observed, then every case is replayed, then every case is observed again, so a replay that reaches into another case shows too. In `NEW_REVISION` the two observations must be equal. A change there fails even if both revisions share it, and cannot be expected.

What Core stores, for every case, is also compared just before and after each retry, immediate or later. A change fails even if a later retry puts it back. It is reported under `…/replayed/…_state` with the changed tables and cannot be expected.

A replay also retries a refused command. If your case has an order refused for lack of stock that a later correction would allow, the retry succeeds and the check fails. Give the case enough stock or remove the correction.

A correction is replayed only where `correct` recorded the first one.

Revisions without `correct` have their balance edited directly, as a store had to. Later revisions call `correct`, and only the resulting counts and sales are compared.

### Add your own Track 1 cases

Keep `*.json` files in your own repository and pass `--cases DIR`. They run in addition to Core's [cases](cases). Copy one to start: money is in cents, quantities are whole units, tax is in parts per million and `discount_tiers` holds `[minimum spend, basis points]` pairs. `finish` is `sold`, `cancelled` or `held`. Names must be unique. Never use real customer data.

### Accept a reviewed change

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

## Track 2: Full-year replay capstone

```sh
scripts/check-store-full-year.sh [--repo DIR] [--scenario FILE] OLD_REVISION NEW_REVISION
```

Track 2 lives in `tools/store-check/full-year/` (`baskrel-store-full-year` and binary `baskrel-store-full-year-probe`). It stays independent of Track 1's crate graph, runs `baskrel-store-full-year-probe verify-report OLD_JSON NEW_JSON --write-sanitized OLD_SAN NEW_SAN` first (enforcing strict closed-set schemas including the 19-field `invariants.summary`, rejecting unexpected metadata keys and shared semantic contradictions, and writing sanitized comparison projections that deterministically digest unknown data-namespace key suffixes and non-allowlisted scalar, array, or object values to `{null|bool|num|str|arr|obj}:sha256:<16-hex>` type-prefixed projections while keeping readable dates/enums limited to explicitly registered keys and closed `invariants.summary` integer metadata fields as readable integers), and only then passes those sanitized projections to `baskrel-store-compare` (`0` pass, `1` unexpected difference, replay effect, or semantic failure, `2` setup, build, or environment error). Track 2 rejects `--expected FILE` upfront with exit `2` because Track 1's immutable comparator only recognizes Track 1 observation shapes; Track 2 currently requires zero differences. The default scenario is `tools/store-check/full-year/scenarios/boreal-pantry-2024.json` (100% synthetic data under `.example`).

### What Track 2 exercises and checks

- **Workflows:** `web` (checkout, tax, shipping zones, options, Pick-N bundles, B2B/customer-account guards, Decision 011 OAuth exchange and revocation, gift-card claim links, Moneris preauth/lost-ack recovery, competing FIFO backorders, returns/credits, forms, marketing triggers with June abandoned-cart conversion and November unsubscribe suppression, search, SEO exact/pattern redirects, CMS schedules, IPv6 rate limiting, analytics, catalog feeds), `backoffice` (deferred bank-transfer manual orders with custom lines, sequential document numbers, invoices/packing slips, mail outbox dispatch, and interval-filtered digests across all 12 calendar months plus leap-day/DST days), and `pos` (multi-shift leap-day and `America/Toronto` DST sessions, split tenders, cross-transaction partial recovery, counter shortfall, tender reclassification, durable access receipt replay with revoked-operator denial, DB-backed gift receipts, bundle/line returns, Z-close reconciliation against independent daily DB totals).
- **Replay diffing:** `seed` runs `web -> backoffice -> pos` on an empty database, observes everything under `new-data/boreal-pantry/…`, replays each independently committed command through `StepRecorder` (redacting table diffs to counts, SHA-256 digests, and changed row counts without emitting raw row values) plus an explicit captured-reservation replay, and re-observes under `new-data/replayed/boreal-pantry/…`. `read` restores `old`'s dump, migrates, and repeats observation and replay with fresh `Effects` under `existing-data/boreal-pantry/…` and `existing-data/replayed/boreal-pantry/…`; unexpected new external effects on restored data are recorded and exit `1` (not `2`).
- **Invariants (`invariants::evaluate_all` / `verify_all`):**
  1. Every `baskrel_inventory.balances` row satisfies `on_hand >= 0` and `on_hand >= reserved` (held claims + quarantined + uncaptured fulfilled obligations).
  2. Every quote, quote line, and revision conserves integer net/tax/gross, cumulative net captured never exceeds gross at the time of each capture revision (while post-capture returns/credits cleanly transition orders into `OrderBalance::Refund`), and order balances match `gross - net_captured`.
  3. Zero plaintext gift-card claim secrets appear in `baskrel_mail.delivery_audit`, `baskrel_mail.outbox` (including identity, address, consent, and body columns), or `baskrel_mail.attachments` (filenames, content types, and retained bytes), and terminal `redacted_audit` rows are scrubbed.
  4. `baskrel_sequences.counters` and `allocations` stay monotonic, contiguous, and non-reused.
  5. Zero duplicate `register_close` Z-close evidence rows exist in `baskrel_evidence.records`, with intact checksums and documents.
  6. Zero negative gift-card balances, broken tax-exempt/post-tax constraints, or coupon usage/per-customer over-limits exist.
  7. Full external `EffectsCheckpoint` ledgers (including `http_calls`, `inquiries`, `transport_attempts`, unique charges/deliveries, keys, and analytics events) match exactly across replay.

### Core-owned adapter boundaries (no `crates/` changes in Track 2)

- **Wall-clock fields in Core adapters:** All caller-supplied lease expiries in `web`, `backoffice`, and `pos` use deterministic scenario-derived horizons. Core adapters themselves still populate reservation creation timestamps, backorder obligation timestamps, shortfall timestamps, and OAuth issuance/redemption timestamps via PostgreSQL `clock_timestamp()` and generate random OAuth authorization-code and bearer-token digests, so literal cross-cluster byte-for-byte DB equality excludes those Core-owned operational fields.
- **Gift-card claim mail lifecycle:** Core's `baskrel-gift-cards-postgres::mail_delivery` stores claim-link URLs in pending `baskrel_mail.outbox` rows and scrubs them on terminal delivery under `Sensitivity::RedactedAudit`. Track 2 verifies terminal redaction across outbox, delivery audit, and attachment fields; dispatch-time opaque claim-token resolution or envelope encryption would require a Core adapter change.

Track 2 caches builds separately under `target/store-check-full-year/`.

## Trust and limits

- **This is not a sandbox.** Both runners compile and execute both revisions, including their build scripts, as you. Compare only revisions you trust. Your Cargo configuration in `HOME` applies, and Cargo may download locked dependencies.
- Both scripts unconditionally clear caller functions and environment variables except `PATH`, `HOME`, `CARGO_HOME`, `RUSTUP_HOME`, and `RUSTUP_TOOLCHAIN`. PostgreSQL and the probes get an empty home.
- No probe takes a socket, address, data directory or connection string, and each refuses inherited `PG*` variables. Track 1 creates `/tmp/baskrel-check.*`; Track 2 creates `/tmp/baskrel-fy.*` (both mode `0700`, TCP off, removed on exit). A dump given to `probe new` is only read; hand it only a dump you trust.
- If a probe is killed, a directory or server may remain in `/tmp`; it holds only synthetic data.
- This covers the store checks only. Core's ignored PostgreSQL tests connect to whatever `BASKREL_TEST_DATABASE_URL` names; run them through `scripts/check-postgres.sh`.
- Track 1 covers `0.43.0`-compatible revisions; Track 2 requires revisions containing the 54 declared Core workspace crate dependencies used by `tools/store-check/full-year`.
- One probe must build against each compared revision. A breaking change to an interface it uses stops the check with exit `2`.
- Track 1 error text is compared as observed, so a renamed refusal shows as a difference.
- Delete `target/store-check/` or `target/store-check-full-year/` to reclaim space.

## Test the checks

Track 1:

```sh
cargo test --locked -p baskrel-store-check
scripts/check-postgres.sh -p baskrel-store-check
tools/store-check/prove.sh OLD_REVISION CANDIDATE_REVISION
```

Track 2:

```sh
cargo test --locked -p baskrel-store-full-year
scripts/check-postgres.sh -p baskrel-store-full-year
scripts/check-store-full-year.sh HEAD HEAD
tools/store-check/full-year/prove.sh CANDIDATE_REVISION
```

Track 1's `prove.sh` commits wrong tax rounding, tax charged before the discount, a correction recorded as a sale, a capture replay that takes stock twice, and a correction retry that sets an old count again to a throwaway clone. Track 2's `prove.sh` verifies a clean control run under hostile env vars plus four injected defects: tax rounding truncation, replayed inventory capture mutating stock twice (including shared replay effects), marketing mail skipping consent checks, and counter shortfall failing to protect reserved web stock. Both scripts build every variant and take several minutes; CI does not run them.
