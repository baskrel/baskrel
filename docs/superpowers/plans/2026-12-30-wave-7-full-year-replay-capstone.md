# Wave 7 — Full-Year Synthetic Replay Capstone Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver Wave 7's two-track `tools/store-check` capstone: keep the `0.43.0`-compatible historical upgrade track untouched and add a feature-complete 12-month synthetic specialty-retail replay baseline (`tools/store-check/full-year`) composing all participating Wave 0–6 opt-in crates with controlled leap-year/DST clocks, fault-injected external effects, crash-between-dispatch-and-ack recovery, full replay idempotency verification, and defect-injection proof.

**Architecture:** Track 1 (`tools/store-check/Cargo.toml`, `build.rs`, `src/`, `cases/`, `tests/`, `prove.sh`, and `scripts/check-store.sh`) stays 100% compatible with `0.43.0` (`origin/main`) and untouched in code. Track 2 lives in its own isolated workspace member crate `tools/store-check/full-year` (`baskrel-store-full-year`), compiled and compared against two revisions via `scripts/check-store-full-year.sh` feeding the existing `baskrel-store-compare` binary, using a private mode-`0700` PostgreSQL cluster per probe run and an invented Canadian specialty pantry retailer (**Boreal Pantry Goods**, `borealpantry.example`).

**Tech Stack:** Rust 1.101.0 (edition 2024, resolver 3), PostgreSQL 18 (local Unix socket, TCP off), SQLx 0.9, Tokio 1, existing locked crates (`http`, `serde`, `serde_json`, `sha2`), Bash, Python 3.9+.

**Spec:** `docs/superpowers/specs/2026-12-29-full-year-commerce-program-design.md` (§2, §3, §5, §6 Wave 7)

## Global Constraints

- Base branch commit: `b69e29a` (`0.44.0`, 62 crates) on branch `wave-7/full-year-replay-capstone`.
- Toolchain: `cargo +stable` (`1.101.0`, `edition = "2024"`, `resolver = "3"`, `rust-version = "1.101"`, `publish = false`, `license = "MIT"`).
- **Hygiene:** Zero merchant-specific names, private repo links, real SKUs/customers/codes, credentials, legacy platform names, or local absolute user-home paths anywhere in code, fixtures, plans, docs, or commit messages. Use only the synthetic merchant **Boreal Pantry Goods** (`borealpantry.example`) and invented SKUs (`BP-*`), postal codes, and `@borealpantry.example` addresses.
- **Zero new external crates in `Cargo.lock`:** Only local workspace path dependencies (`../../../crates/...`) and existing locked external crates (`http = "1"`, `serde = { version = "1", features = ["derive"] }`, `serde_json = "1"`, `sha2 = "0.11"`, `sqlx = { version = "0.9", default-features = false, features = ["postgres", "runtime-tokio", "macros"] }`, `tokio = { version = "1", features = ["macros", "rt", "sync"] }`).
- **Track 1 immutability:** Never break or alter `0.43.0`-compatible `tools/store-check/Cargo.toml`, `tools/store-check/build.rs`, `tools/store-check/src/`, `tools/store-check/cases/`, `tools/store-check/tests/entrypoints.rs`, `tools/store-check/prove.sh`, or `scripts/check-store.sh`. Both `scripts/check-store.sh origin/main HEAD` and `tools/store-check/prove.sh origin/main HEAD` must stay green.
- **Runtime budget:** Total workspace + PostgreSQL feature-matrix + capstone replay test runtime must stay strictly `< 180s`.
- **Database safety:** Every probe rejects inherited `PG*` environment variables, creates a private mode-`0700` `/tmp/baskrel-fy.*` cluster with TCP off, clears child tool environments, stops its child `postgres` and removes the cluster on `Drop`. `scripts/check-store-full-year.sh` scrubs the caller environment identically to `scripts/check-store.sh`.
- **External I/O outside transactions:** Simulated Moneris XML gateway calls, `SimulatedMailTransport` sends, and analytics dispatches execute strictly outside PostgreSQL transactions.
- **Compatibility:** Root `Cargo.toml` changes require updating `docs/upgrades/0.44.0.json` honestly (noting Wave 7 Track 2 test harness addition and zero crate API/migration/behavior changes); `python3 -I -B scripts/check-release.py --base origin/main` must pass.
- **No production crate edits unless a real integration bug is exposed:** If composing Wave 0–6 crates exposes a genuine defect in a crate, pause and record a ruling or fix only with a failing regression test and exact `0.44.0.json` note. Prefer zero `crates/` edits.

## Review Focus

1. **External-effect duplication invisible to DB snapshots:** A replay could leave database rows unchanged while invoking the simulated Moneris gateway or `SimulatedMailTransport` a second time; observations and invariants must assert exact gateway HTTP call counts and mail transport send counts alongside table snapshots.
2. **Crash-between-dispatch-and-ack recovery:** Fault injection must record provider-side acceptance *before* returning a simulated transport error/timeout so status-inquiry reconciliation (`inquire_status` / `reconcile_pending_authorization_ops`) and mail idempotency-key retries finish cleanly without double-charging or duplicating emails.
3. **Leap-day, DST, month-end, and year-end clock accuracy:** The 2024 calendar must exercise `2024-02-29` (leap day), `2024-03-10` (America/Toronto spring-forward, 23-hour day), `2024-11-03` (America/Toronto fall-back, 25-hour day), month-ends, and `2024-12-31 → 2025-01-01` using exact epoch-ms arithmetic so POS overnight/overdue checks and report digests align cleanly without overlapping or missing intervals.
4. **Silent Track 1 or `Cargo.lock` regressions:** Track 2 must never add an external crate to `Cargo.lock` or touch `tools/store-check/Cargo.toml`, and `scripts/check-store-full-year.sh` must unconditionally scrub `PG*`, `DATABASE_URL`, `BASKREL_TEST_DATABASE_URL`, `GIT_DIR`, and `CARGO_TARGET_DIR`.
5. **Sensitive audit leakage and reservation protection:** Gift-card claim-link deliveries must be scrubbed in `baskrel_mail.delivery_audit` (zero plaintext bearer tokens); `Pending` checkout-signup must persist the account while blocking order acceptance before stock reservation or payment capture; `capture_counter_shortfall` must protect already-reserved web stock (`on_hand >= reserved >= 0`).

---

## File Structure

- Modify: `Cargo.toml` — add `"tools/store-check/full-year"` to workspace `members`.
- Modify: `Cargo.lock` — workspace package entry for `baskrel-store-full-year` only (zero external crate changes).
- Modify: `tools/store-check/README.md` — document Track 1 (continuous historical upgrade track) and Track 2 (12-month synthetic replay baseline).
- Modify: `docs/upgrades/0.44.0.json` — record Wave 7 Track 2 capstone harness addition (zero crate API, migration, or behavior changes).
- Create: `tools/store-check/full-year/Cargo.toml` — standalone manifest (works both inside workspace and copied into `$tree/probe/full-year` with `[workspace]` appended).
- Create: `tools/store-check/full-year/scenarios/boreal-pantry-2024.json` — 100% synthetic 12-month specialty-retail calendar.
- Create: `tools/store-check/full-year/src/lib.rs` — module exports and shared `Currency` (`Cad`), `Outcome<T>`, `Seen`, `record`, and `RunContext`.
- Create: `tools/store-check/full-year/src/clock.rs` — exact UTC / `America/Toronto` epoch-ms arithmetic covering leap day 2024-02-29, DST transitions (2024-03-10, 2024-11-03), month-ends, and year-end.
- Create: `tools/store-check/full-year/src/cluster.rs` — private mode-`0700` `/tmp/baskrel-fy.*` cluster lifecycle (`initdb`, child `postgres`, `pg_dump -Fc`, `pg_restore --exit-on-error`, `Drop` cleanup) and ordered `migrate_all`.
- Create: `tools/store-check/full-year/src/scenario.rs` — validated JSON scenario schema for Boreal Pantry Goods.
- Create: `tools/store-check/full-year/src/effects.rs` — deterministic fault-injectable simulated external effects (`SimulatedMonerisExchange`, `SimulatedMailTransport`, `MemoryMediaStore` wrapper, `SimulatedAnalyticsSink`) with call counters and crash-after-accept injection.
- Create: `tools/store-check/full-year/src/web.rs` — 12-month web checkout and storefront operations (`run`, `observe`, `replay`).
- Create: `tools/store-check/full-year/src/backoffice.rs` — back-office manual orders, sequences, extended invoices, packing slips, mail outbox PDF dispatch, and report digests (`run`, `observe`, `replay`).
- Create: `tools/store-check/full-year/src/pos.rs` — in-store POS multi-shift/DST/overnight sessions, split tenders, partial failure recovery & abort, cash rounding, counter shortfall, tender reclassification, gift receipts, immutable Z-close, variance detection, and daily report reconciliation (`run`, `observe`, `replay`).
- Create: `tools/store-check/full-year/src/invariants.rs` — cross-crate conservation, privacy, lock/stock, sequence, Z-close immutability, and external-effect invariants.
- Create: `tools/store-check/full-year/src/replay.rs` — `seed`, `read`, cross-domain `replay`, per-retry DB snapshot diffing (`*_state`), and `baskrel-store-compare`-compatible observation maps (`new-data/boreal-pantry/...`, `new-data/replayed/boreal-pantry/...`, `existing-data/boreal-pantry/...`, `existing-data/replayed/boreal-pantry/...`).
- Create: `tools/store-check/full-year/src/bin/probe.rs` — `old|new DUMP SCENARIO_FILE` CLI entrypoint rejecting `PG*` env vars.
- Create: `tools/store-check/full-year/tests/full_year_replay.rs` — PG-free env-scrub/unit tests plus `#[ignore]` end-to-end PG replay & double-run determinism test.
- Create: `scripts/check-store-full-year.sh` — Track 2 comparison runner mirroring `scripts/check-store.sh`.
- Create: `tools/store-check/full-year/prove.sh` — Track 2 defect-injection proof script.

---

### Task 1: Crate Scaffold, Controlled Leap-Year/DST Clock, Private PG Cluster & Synthetic Scenario

**Files:**
- Modify: `Cargo.toml`
- Modify: `Cargo.lock` (workspace member entry only — zero new external crates)
- Create: `tools/store-check/full-year/Cargo.toml`
- Create: `tools/store-check/full-year/src/lib.rs`
- Create: `tools/store-check/full-year/src/clock.rs`
- Create: `tools/store-check/full-year/src/cluster.rs`
- Create: `tools/store-check/full-year/src/scenario.rs`
- Create: `tools/store-check/full-year/scenarios/boreal-pantry-2024.json`

**Interfaces:**
- Consumes: Workspace crates `baskrel-access`, `baskrel-access-postgres`, `baskrel-cart`, `baskrel-carts-postgres`, `baskrel-catalog`, `baskrel-catalog-postgres`, `baskrel-companies`, `baskrel-companies-postgres`, `baskrel-coupons`, `baskrel-coupons-postgres`, `baskrel-customer-accounts-postgres` (features `["customer"]`), `baskrel-customer-postgres`, `baskrel-emails`, `baskrel-evidence-postgres`, `baskrel-feeds`, `baskrel-forms`, `baskrel-forms-postgres` (features `["mail"]`), `baskrel-gift-cards-postgres` (features `["mail"]`), `baskrel-inventory`, `baskrel-inventory-postgres`, `baskrel-invoices`, `baskrel-mail`, `baskrel-mail-postgres`, `baskrel-marketing`, `baskrel-marketing-postgres` (features `["mail", "coupons"]`), `baskrel-media-store`, `baskrel-oauth`, `baskrel-orders`, `baskrel-orders-postgres` (features `["inventory", "payments"]`), `baskrel-passkeys`, `baskrel-passkeys-postgres`, `baskrel-payments`, `baskrel-payments-moneris`, `baskrel-payments-postgres`, `baskrel-pos`, `baskrel-pos-postgres`, `baskrel-postgres`, `baskrel-previews`, `baskrel-pricing`, `baskrel-rate-limit`, `baskrel-receipts`, `baskrel-reports`, `baskrel-reports-postgres` (features `["mail"]`), `baskrel-search`, `baskrel-search-postgres`, `baskrel-seo`, `baskrel-seo-postgres`, `baskrel-sequences-postgres`, `baskrel-shipping`, `baskrel-tax`, `baskrel-tax-postgres`, `baskrel-template-mcp`, `baskrel-templates-postgres`, `baskrel-values`. (Only add crates actually imported, or include all participating crates above; verify exact crate dependency names match `crates/*/Cargo.toml`!)
- Produces:
  - `baskrel_store_full_year::{Cad, Seen, Outcome, record, record_all, text}`
  - `Cad`: `#[derive(Debug, Clone, Copy, PartialEq, Eq)]`, implements `baskrel_orders_postgres::Currency` (`"CAD"`), helper `pub fn cad(minor: i64) -> baskrel_values::Money<Cad>` and `pub fn cad_bytes() -> [u8; 3]` (`*b"CAD"`), `pub fn units(n: i64) -> i64` (`n * 1000`).
  - `clock::toronto_offset_minutes(utc_ms: i64) -> i32` (`-300` EST, `-240` EDT; transitions 2024-03-10 07:00:00Z and 2024-11-03 06:00:00Z).
  - `clock::utc_ms(year: i32, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> i64` (exact civil-from/to-days Hinnant algorithm).
  - `clock::local_day_toronto(utc_ms: i64) -> String` (`"YYYY-MM-DD"`).
  - `clock::local_day_bounds_toronto(year: i32, month: u8, day: u8) -> (i64, i64)` (exact UTC `[start_ms, end_ms)` spanning 23h on 2024-03-10 and 25h on 2024-11-03).
  - `clock::calendar_milestones_2024() -> Milestones` (named UTC ms timestamps: `jan_open`, `feb_leap_day`, `mar_dst_spring`, `jun_midyear`, `nov_dst_fall`, `dec_yearend`, `next_year_open`, plus all 12 month-end `(year, month, day)` tuples).
  - `cluster::Cluster::start() -> Outcome<Cluster>`, `cluster.database(create_sql: &'static str, name: &str) -> Outcome<PgConnection>`, `cluster.pool(name: &str) -> Outcome<PgPool>`, `cluster.dump_to(db_name: &str, file: std::fs::File) -> Outcome<()>`, `cluster.restore_from(db_name: &str, file: std::fs::File) -> Outcome<()>`, `cluster::migrate_all(db: &mut PgConnection, pool: &PgPool) -> Outcome<()>` (calls `migrate()` for every adopted PostgreSQL crate and installs `baskrel-search-postgres` extensions in `"baskrel_search_ext"`).
  - `scenario::Scenario` loaded via `Scenario::load(path: &Path) -> Outcome<Scenario>` and `Scenario::validate(&self) -> Outcome<()>`. Contains `store_id: u64`, `location_id: i64`, `merchant_name`, `merchant_domain`, `provinces`, `products`, `bundles`, `option_groups`, `coupons`, `tier_schedules`, `buyers`, `staff`, `register_id`, `milestones`.

- [ ] **Step 1: Write failing unit tests in `src/clock.rs` and `src/scenario.rs`**

  - `clock::tests::leap_day_and_dst_day_lengths_are_exact`: assert `utc_ms(2024, 2, 29, 12, 0, 0) - utc_ms(2024, 2, 28, 12, 0, 0) == 86_400_000`; `local_day_bounds_toronto(2024, 3, 10)` has length `23 * 3_600_000`; `local_day_bounds_toronto(2024, 11, 3)` has length `25 * 3_600_000`; `local_day_bounds_toronto(2024, 12, 31).1 == local_day_bounds_toronto(2025, 1, 1).0`; `local_day_toronto(utc_ms(2024, 3, 10, 6, 59, 59)) == "2024-03-10"` with offset `-300` and `local_day_toronto(utc_ms(2024, 3, 10, 7, 0, 0))` has offset `-240`; `2024-11-03 05:59:59Z` offset `-240` and `06:00:00Z` offset `-300`.
  - `scenario::tests::loads_and_validates_boreal_pantry_2024_and_rejects_bad_input`: loads `scenarios/boreal-pantry-2024.json`, asserts `merchant_domain == "borealpantry.example"`, `provinces.len() >= 3`, `products` contains regular items + bundle parent + gift card, `bundles` has Pick-N slot bounds `min <= max`, rejects duplicate SKUs or non-`.example` domains.
  - `tests::record_refuses_duplicate_keys`: asserts second `record` for same key returns `Err`.

- [ ] **Step 2: Run tests to verify they fail**

  Run: `cargo +stable test -p baskrel-store-full-year --lib`
  Expected: FAIL (crate/modules missing).

- [ ] **Step 3: Implement Task 1 files**

  - Add `"tools/store-check/full-year"` to root `Cargo.toml` `members`.
  - Create `tools/store-check/full-year/Cargo.toml` using strictly existing locked external crate versions and `path = "../../../crates/..."` dependencies (note: copy-friendly so appending `[workspace]` works when archived into `$tree/probe/full-year`).
  - Implement `src/lib.rs`, `src/clock.rs`, `src/cluster.rs`, `src/scenario.rs`, and `scenarios/boreal-pantry-2024.json` (100% synthetic Boreal Pantry Goods catalog, ON/QC/BC/AB/NS jurisdictions, postal codes `M5V 2T6`, `H2Y 1C6`, `V6B 2W9`, `T2P 1J9`, `B3H 3C3`, invented buyers & staff).
  - Verify `cluster::migrate_all` migrates all participating PG crates cleanly in dependency-safe order (including `baskrel_customer_postgres::migrate(pool)`, `baskrel_search_postgres::install_extensions(db, "baskrel_search_ext")` with a non-public schema — and verify whether `baskrel_search_postgres` runs cleanly if `unaccent`/`pg_trgm` are available, or falls back gracefully if needed).
  - Confirm `git diff Cargo.lock` adds ONLY `baskrel-store-full-year` and zero external packages.

- [ ] **Step 4: Run tests to verify they pass**

  Run: `cargo +stable test --locked -p baskrel-store-full-year --lib`
  Expected: PASS; `git diff Cargo.lock` shows only the new workspace member entry.

- [ ] **Step 5: Commit**

  ```bash
  git add Cargo.toml Cargo.lock tools/store-check/full-year/Cargo.toml tools/store-check/full-year/src/{lib,clock,cluster,scenario}.rs tools/store-check/full-year/scenarios/boreal-pantry-2024.json
  git commit -m "feat(store-check): scaffold full-year synthetic replay crate, clock, cluster, and scenario"
  ```

---

### Task 2: Deterministic Fault-Injectable External Effects

**Files:**
- Create: `tools/store-check/full-year/src/effects.rs`
- Modify: `tools/store-check/full-year/src/lib.rs` (export `pub mod effects`)

**Interfaces:**
- Consumes: `baskrel_payments_moneris::{Credentials, Environment, HttpExchange, MonerisCodec, MonerisGateway}`, `baskrel_mail::{ConsentDecision, DispatchMessage, DeliveryReceipt, MailTransport, TransportError}`, `baskrel_media_store::{MediaDigest, MediaStore, MemoryMediaStore, UploadPolicy, ValidatedMedia}`, `baskrel_feeds::analytics::{AnalyticsEvent, AnalyticsSink}`.
- Produces:
  - `effects::Effects` holding:
    - `pub moneris: SimulatedMonerisExchange` (interior mutability via `Arc<Mutex<...>>` so clones share one authoritative ledger and counter set across gateway + status inquiry calls).
    - `pub mail: SimulatedMailTransport` (shared `Arc<Mutex<...>>` ledger keyed by `idempotency_key`, recording accepted sends, raw payload digests, and claim-link token substrings for audit-scrubbing checks).
    - `pub media: MemoryMediaStore` (stores validated conditional option attachments).
    - `pub analytics: SimulatedAnalyticsSink` (shared `Arc<Mutex<Vec<AnalyticsEvent>>>` recording consent-gated events).
  - Fault injection methods:
    - `moneris.arm_lost_ack_once(operation_kind: &str)` — records the transaction in the simulated gateway ledger with a deterministic `txn_number` and `order_id`, then returns `Err` (simulating a crash/timeout between gateway acceptance and caller ack!). A subsequent status inquiry finds the accepted transaction without charging a second time.
    - `mail.arm_lost_ack_once(idempotency_key: &str)` — records the message in the simulated mail provider ledger, then returns `TransportError::Transient(...)`. A subsequent retry with the same `idempotency_key` deduplicates at the provider and returns the original `DeliveryReceipt` without incrementing `unique_sends`.
  - Accounting / invariant snapshot methods:
    - `moneris.snapshot() -> MonerisSnapshot` (`http_calls`, `unique_charges`, `captures_by_order`, `voids_by_order`, `refunds_by_order`, `inquiries`).
    - `mail.snapshot() -> MailSnapshot` (`transport_attempts`, `unique_deliveries`, `delivered_idempotency_keys`, `recorded_secret_substrings`).
    - `analytics.snapshot() -> Vec<String>` (event kinds/order tags).
    - `effects.reset_counters_snapshot()` (helper returning `(moneris_calls, mail_unique_deliveries, analytics_events)` so replay tests prove zero duplicated external effects!).

- [ ] **Step 1: Write failing unit tests in `src/effects.rs`**

  - `moneris_lost_ack_records_txn_once_and_does_not_double_charge_on_replay`: arms `arm_lost_ack_once("completion")`, sends a `MonerisCodec::build_completion` request (returns simulated error), verifies `snapshot().captures_by_order` contains the completion once, verifies status inquiry finds it approved and replaying the same `order_id` does not create a second capture!
  - `mail_lost_ack_deduplicates_by_idempotency_key`: arms `arm_lost_ack_once("idem-1")`, sends `DispatchMessage` twice with `"idem-1"`, verifies first call fails transiently after provider acceptance, second call succeeds with the original receipt, `transport_attempts == 2`, `unique_deliveries == 1`.
  - `analytics_sink_records_only_dispatched_events`: verifies `SimulatedAnalyticsSink` appends events deterministically.

- [ ] **Step 2: Run tests to verify they fail**

  Run: `cargo +stable test --locked -p baskrel-store-full-year --lib effects::tests`
  Expected: FAIL (`effects` module missing).

- [ ] **Step 3: Implement `src/effects.rs`**

  - Inspect `crates/baskrel-payments-moneris/src/codec.rs` XML request/response formats (tags, fields, receipt verification rules) and `crates/baskrel-mail/src/transport.rs` trait signature so `SimulatedMonerisExchange` implements `HttpExchange` accurately and `SimulatedMailTransport` implements `MailTransport` accurately.
  - Keep everything deterministic: sequential `txn_number`s (`"BP-TXN-000001"`, ...), deterministic timestamps derived from caller-supplied controlled clock (never `SystemTime::now()`!).
  - Implement `Send + Sync` cleanly using `std::sync::Mutex` (never held across `.await`).

- [ ] **Step 4: Run tests to verify they pass**

  Run: `cargo +stable test --locked -p baskrel-store-full-year --lib`
  Expected: PASS.

- [ ] **Step 5: Commit**

  ```bash
  git add tools/store-check/full-year/src/lib.rs tools/store-check/full-year/src/effects.rs
  git commit -m "feat(store-check): add fault-injectable simulated external effects for full-year replay"
  ```

---

### Task 3: Web Checkout & Storefront Operations 12-Month Workflow

**Files:**
- Create: `tools/store-check/full-year/src/web.rs`
- Modify: `tools/store-check/full-year/src/lib.rs` (export `pub mod web`)

**Interfaces:**
- Consumes: `Cad`, `cad`, `units`, `clock`, `scenario::Scenario`, `effects::Effects`, `Seen`, `Outcome`, `record`, plus all web/storefront Wave 0–6 crates.
- Produces:
  - `web::WebState` (records IDs, idempotency keys, request specs, gift-card secret claim tokens for scrub assertions, and created search/SEO/CMS/form/marketing/order handles needed by `observe` and `replay`).
  - `web::run(db: &mut PgConnection, pool: &PgPool, scenario: &Scenario, effects: &Effects) -> Outcome<WebState>`
  - `web::observe(db: &mut PgConnection, pool: &PgPool, scenario: &Scenario, state: &WebState, effects: &Effects, seen: &mut Seen) -> Outcome<()>`
  - `web::replay(db: &mut PgConnection, pool: &PgPool, scenario: &Scenario, state: &WebState, effects: &Effects) -> Outcome<Vec<(String, Value)>>` (replays idempotent commands, payment status reconciliation, mail worker polls, marketing lifecycle runners, coupon cleanup, and form submission retries — returning per-retry results while caller snapshots DB + effects!).

- [ ] **Step 1: Write failing PostgreSQL integration test in `src/web.rs`** (`#[ignore = "needs PostgreSQL server tools; run through scripts/check-postgres.sh"]`)

  - `web_workflow_composes_all_web_crates_and_replays_cleanly`: starts a private `Cluster`, calls `migrate_all`, loads `scenarios/boreal-pantry-2024.json`, runs `web::run`, `web::observe`, `web::replay`, re-observes into a second `Seen`, asserts:
    - Exact equality of observations before and after replay;
    - Zero extra unique Moneris charges or unique mail deliveries after replay;
    - Checkout-signup `Pending` buyer persisted in `baskrel_customer_accounts` while order acceptance was rejected (zero inventory reservation, zero payment capture);
    - Blocked buyer revision bumped and Decision 011 OAuth/company delegations revoked;
    - Unsubscribe-before-dispatch suppressed the marketing email (not sent by `SimulatedMailTransport`);
    - Gift-card claim-link raw bearer token does NOT appear anywhere in `baskrel_mail.delivery_audit`;
    - Uncertain Moneris capture recovered via status inquiry without double-charge;
    - Standalone shipping credit + `Discard`/`Quarantine` return + atomic whole-bundle return (`return_bundle_line`) all succeeded with exact balances;
    - Backorder obligation recorded and fulfilled FIFO on restock;
    - Search FTS/facets, pattern 301/302/410 redirects + split XML sitemap index, scheduled CMS banner/popup windows (`start_at`/`end_at`), IPv6 checkout rate limit block/retry, consent-gated analytics, and catalog feed export all produced expected deterministic observations.

- [ ] **Step 2: Run test to verify it fails**

  Run: `cargo +stable test -p baskrel-store-full-year --lib web::tests -- --ignored` (or via `scripts/check-postgres.sh -p baskrel-store-full-year`)
  Expected: FAIL (`web` module missing).

- [ ] **Step 3: Implement `src/web.rs` covering every Wave 0–6 web/storefront workflow**

  Exercise cleanly across the 2024 calendar (`jan_open`, `feb_leap_day`, `mar_dst_spring`, `jun_midyear`, `nov_dst_fall`, `dec_yearend`):
  1. Seed catalog (`baskrel-catalog-postgres`: products, variants, taxonomy terms, shipping classes, sale price `< regular`, Pick-N bundle, option group with `Kind::Fee` add-on & per-product override, conditional attachment stored in `effects.media` + signed `RetrievalToken`), opening stock (`load_opening`), backorder policy (`set_backorder_allowed`), multi-province tax schedules (`baskrel-tax-postgres`: ON, QC compound/dual, BC, AB, NS), shipping zones (`baskrel-shipping::zones` + `FreeShippingPolicy` class-excluded free shipping + fail-closed `ShippingEligibilityPolicy` & `PaymentEligibilityPolicy`).
  2. Customers & B2B (`baskrel-companies-postgres`, `baskrel-customer-accounts-postgres`, `baskrel-customer-postgres`, `baskrel-oauth`): guest checkout, approved B2B buyer with company membership, **checkout-signup `Pending` approval block** (commits `Pending` account, blocks order acceptance before reservation/capture), **block/unblock revision bump** revoking active Decision 011 OAuth delegation + company purchasing access.
  3. Promotions & gift cards (`baskrel-coupons-postgres`, `baskrel-gift-cards-postgres`): auto-apply tier schedule vs. manual coupon precedence (best single discount wins, tie breaks to manual), **multi-unit gift-card issuance** (`issue_batch` + `enqueue_gift_card_delivery` with `RedactedAudit` claim-link mail), and **multi-card gift-card redemption** on a single order.
  4. Orders, Moneris pre-auth/capture/recovery, bundles, returns & backorders (`baskrel-orders-postgres`, `baskrel-inventory-postgres`, `baskrel-payments`, `baskrel-payments-postgres`, `baskrel-payments-moneris`):
     - Pre-auth → delayed capture (exact + under-capture + policy-gated over-capture after order revision raises gross);
     - **Uncertain-capture crash-between-dispatch-and-ack** via `effects.moneris.arm_lost_ack_once("completion")` → recovered cleanly outside DB tx by `reconcile_pending_authorization_ops` / status inquiry;
     - Pick-N bundle sale + atomic whole-bundle return (`return_bundle_line`);
     - Option-choice `Kind::Fee` add-on order with conditional attachment bound via `resolve_and_bind_options`;
     - Partial refund with standalone shipping credit (`Action::CreditCharge`) + explicit `Restock`, `Discard`, and `Quarantine` returns;
     - Backorder obligation recorded under `AllowBackorder`, FIFO restock allocation, and `capture_fulfilled_obligation`.
  5. Storefront operations & lifecycle (`baskrel-forms-postgres`, `baskrel-marketing-postgres`, `baskrel-mail-postgres`, `baskrel-search-postgres`, `baskrel-seo-postgres`, `baskrel-template-mcp`, `baskrel-templates-postgres`, `baskrel-rate-limit`, `baskrel-feeds`):
     - Inquiry form (`submit_checked_with_mail`) with immediate email forwarding + mail lost-ack retry proving idempotency-key deduplication;
     - Marketing consent opt-in, abandoned-cart trigger (plus conversion attribution), win-back trigger, anniversary coupon minting + expired single-use cleanup, and **live unsubscribe-before-dispatch suppression**;
     - Decoupled FTS/facet search indexing (`baskrel-search-postgres` inside `baskrel_postgres::transaction` — verify `ExtensionConfig::with_schema("baskrel_search_ext")` or extension-free mode if `pg_trgm`/`unaccent` unavailable; prefer `install_extensions` when installed in PG 18);
     - Exact/prefix/safe-regex 301/302/410 redirects + hit count + editorial override + split XML `sitemap_index`;
     - Scheduled CMS page blocks/banners/popups checked inside and outside `start_at`/`end_at` windows (including leap day & year-end);
     - IPv6 sliding-window checkout rate limiter (burst rejection + `retry_after_ms` + prune);
     - Consent-gated analytics (`dispatch_analytics_event` granted vs. denied) and CSV/XML/JSON:API catalog feed generation (`FeedScheduler`).
  - Keep every external call (`SimulatedMonerisGateway`, `process_outbox`, `dispatch_analytics_event`) strictly OUTSIDE PostgreSQL transactions!

- [ ] **Step 4: Run test to verify it passes**

  Run: `scripts/check-postgres.sh -p baskrel-store-full-year --lib web::tests`
  Expected: PASS.

- [ ] **Step 5: Commit**

  ```bash
  git add tools/store-check/full-year/src/lib.rs tools/store-check/full-year/src/web.rs
  git commit -m "feat(store-check): implement 12-month web checkout and storefront workflow"
  ```

---

### Task 4: Back-Office Manual Orders, Documents, Mail Outbox PDF Dispatch & Report Digests

**Files:**
- Create: `tools/store-check/full-year/src/backoffice.rs`
- Modify: `tools/store-check/full-year/src/lib.rs` (export `pub mod backoffice`)

**Interfaces:**
- Consumes: `Cad`, `cad`, `units`, `clock`, `scenario::Scenario`, `effects::Effects`, `Seen`, `Outcome`, `record`, `baskrel-orders`, `baskrel-orders-postgres`, `baskrel-sequences-postgres`, `baskrel-invoices`, `baskrel-mail`, `baskrel-mail-postgres`, `baskrel-reports`, `baskrel-reports-postgres` (feature `mail`), `baskrel-inventory-postgres`.
- Produces:
  - `backoffice::BackOfficeState` (order IDs, allocated sequential numbers for `order`/`invoice`/`credit_note`, PDF SHA-256 hashes, outbox IDs, digest period keys).
  - `backoffice::run(db: &mut PgConnection, scenario: &Scenario, effects: &Effects) -> Outcome<BackOfficeState>`
  - `backoffice::observe(db: &mut PgConnection, scenario: &Scenario, state: &BackOfficeState, seen: &mut Seen) -> Outcome<()>`
  - `backoffice::replay(db: &mut PgConnection, scenario: &Scenario, state: &BackOfficeState, effects: &Effects) -> Outcome<Vec<(String, Value)>>`

- [ ] **Step 1: Write failing PostgreSQL integration test in `src/backoffice.rs`** (`#[ignore = "needs PostgreSQL server tools; run through scripts/check-postgres.sh"]`)

  - `backoffice_manual_orders_documents_and_digests_replay_cleanly`: starts `Cluster`, runs `migrate_all`, runs `backoffice::run`, `observe`, `replay`, re-observes, asserts:
    - Mixed catalog + `Kind::Custom` lines + manual freight + line metadata saved and loaded;
    - Append-only `Internal` and `CustomerVisible` order notes preserved in order;
    - Independent monotonic sequences (`order`, `invoice`, `credit_note`) formatted properly, never reused, unchanged on replay;
    - Extended invoice PDF (`shipping_phone`, `payment_summary`, `invoice_note`) validates, reconciles, starts with `%PDF-`, and produces deterministic SHA-256;
    - Price-free packing slip PDF validates, starts with `%PDF-`, and omits dollar/price strings;
    - Mail outbox invoice PDF dispatch triggers (`set_invoice_trigger` / `enqueue_invoice_on_status`) + `process_outbox` deliver once (zero duplicate sends on replay);
    - Daily (leap day `2024-02-29` + DST `2024-03-10` / `2024-11-03`), weekly, and monthly/year-end (`2024-12` → `2025-01`) report digests enqueue and deliver once via `baskrel-reports-postgres::digests`.

- [ ] **Step 2: Run test to verify it fails**

  Run: `scripts/check-postgres.sh -p baskrel-store-full-year --lib backoffice::tests`
  Expected: FAIL (`backoffice` module missing).

- [ ] **Step 3: Implement `src/backoffice.rs`**

  - Seed independent counters via `baskrel_sequences_postgres::initialize` (`"order"` `"ORD-"` width 6, `"invoice"` `"INV-"` width 6, `"credit_note"` `"CN-"` width 6) and allocate with idempotent request keys so replays return the exact prior `Allocation` without burning numbers.
  - Build a back-office manual order combining a catalog `Kind::Product`, a `Kind::Custom` tasting service line (with `LineMetadata`), and manual `Kind::Shipping` freight; attach `Internal` and `CustomerVisible` notes via `append_note`; capture stock & allocate `order`/`invoice`/`credit_note` numbers.
  - Render extended invoice (`Snapshot` with `shipping_phone`, `payment_summary`, `invoice_note`) and price-free `PackingSlipSnapshot` PDFs; verify `%PDF-` header, deterministic SHA-256, and absence of prices on packing slip text/metadata.
  - Enqueue invoice PDF through `baskrel_mail_postgres` triggers and dispatch outside DB tx with `process_outbox`.
  - Schedule and run report digests (`daily`, `weekly`, `monthly`) across leap day, DST transitions, and year-end using `baskrel_reports::digest::render_digest` and `baskrel_reports_postgres::digests::{upsert_schedule, record_digest_run, enqueue_digest_emails}`.

- [ ] **Step 4: Run test to verify it passes**

  Run: `scripts/check-postgres.sh -p baskrel-store-full-year --lib backoffice::tests`
  Expected: PASS.

- [ ] **Step 5: Commit**

  ```bash
  git add tools/store-check/full-year/src/lib.rs tools/store-check/full-year/src/backoffice.rs
  git commit -m "feat(store-check): implement back-office manual orders, PDFs, mail dispatch, and digests"
  ```

---

### Task 5: In-Store POS Multi-Shift, DST/Overnight Sessions, Split Tenders, Counter Shortfall & Z-Close Reconciliation

**Files:**
- Create: `tools/store-check/full-year/src/pos.rs`
- Modify: `tools/store-check/full-year/src/lib.rs` (export `pub mod pos`)

**Interfaces:**
- Consumes: `Cad`, `cad`, `units`, `clock`, `scenario::Scenario`, `effects::Effects`, `Seen`, `Outcome`, `record`, `baskrel-access`, `baskrel-access-postgres`, `baskrel-pos`, `baskrel-pos-postgres`, `baskrel-coupons`, `baskrel-coupons-postgres`, `baskrel-gift-cards-postgres`, `baskrel-catalog-postgres`, `baskrel-inventory-postgres`, `baskrel-orders-postgres`, `baskrel-payments-postgres`, `baskrel-receipts`, `baskrel-evidence-postgres`, `baskrel-reports::close`.
- Produces:
  - `pos::PosState` (register/session IDs, basket/order IDs, Z-close fingerprints, variance keys, daily reconciliation summaries, gift receipt HTML SHA-256).
  - `pos::run(db: &mut PgConnection, pool: &PgPool, scenario: &Scenario, effects: &Effects) -> Outcome<PosState>`
  - `pos::observe(db: &mut PgConnection, scenario: &Scenario, state: &PosState, seen: &mut Seen) -> Outcome<()>`
  - `pos::replay(db: &mut PgConnection, scenario: &Scenario, state: &PosState, effects: &Effects) -> Outcome<Vec<(String, Value)>>`

- [ ] **Step 1: Write failing PostgreSQL integration test in `src/pos.rs`** (`#[ignore = "needs PostgreSQL server tools; run through scripts/check-postgres.sh"]`)

  - `pos_multi_shift_dst_split_tenders_and_z_close_reconcile_and_replay_cleanly`: starts `Cluster`, runs `migrate_all`, runs `pos::run`, `observe`, `replay`, re-observes, asserts:
    - Multi-shift and overnight/DST sessions (`2024-03-10` spring-forward 23h day, `2024-11-03` fall-back 25h day, `2024-02-29` leap day, `2024-12-31 → 2025-01-01` year-end) open/close cleanly with overdue detection exercised;
    - Sale with barcode + `Kind::Custom` item + cashier/tier coupon + multi-card gift cards + Pick-N bundle + N-way split tenders + opt-in 5¢ cash rounding (cash portion only, leaving `order.totals().gross` exact pennies);
    - Partial split-tender failure (`Open` hold) followed by **both** a completion path (`complete_partial_sale`) AND an abort/refund path (`abort_partial_sale`);
    - Audited **counter shortfall** (`capture_counter_shortfall`) sells a physically present unit while keeping reserved web stock fully intact (`on_hand >= reserved >= 0`);
    - Append-only **tender reclassification** audit preserves original capture identity and refund capacity;
    - Price-free **gift receipt** (`Template.hide_prices = true`) omits prices/totals;
    - Immutable **Z-close archival** (`baskrel-evidence-postgres::Key::RegisterClose`) rejects duplicate overwrite and records post-close variance separately (`Key::RegisterVariance`);
    - **Z-close vs. daily completion reconciliation** (`baskrel-reports::close::reconcile_day`) reconciles with zero unexplained discrepancies;
    - Replay produces identical observations and zero duplicated sales/captures/reclassifications/evidence rows.

- [ ] **Step 2: Run test to verify it fails**

  Run: `scripts/check-postgres.sh -p baskrel-store-full-year --lib pos::tests`
  Expected: FAIL (`pos` module missing).

- [ ] **Step 3: Implement `src/pos.rs`**

  - Seed register config, operator authority profiles/grants/approvals in `baskrel-access-postgres` (following Decision 007–010 current-actor check on every protected POS command, zero passwords!). Note: verify exact `PosPermit` / `DurablePosPermission` setup from `crates/baskrel-pos-postgres/tests/` so we reuse the crate's real authority path cleanly!
  - Execute Shift 1 (leap day `2024-02-29`): barcode + custom item + cashier coupon + multi-card gift cards + Pick-N bundle + 3-way split tender (cash with 5¢ rounding + external card + gift card), plus a parked & resumed basket (asserting zero inventory reservation while parked).
  - Execute Shift 2 (overnight spring-forward DST `2024-03-09 → 2024-03-10`): partial split failure #1 completed via `complete_partial_sale`, partial split failure #2 aborted & refunded via `abort_partial_sale`, audited **counter shortfall** protecting an active web hold, append-only tender reclassification, price-free gift receipt HTML render (`baskrel-receipts`), close session, archive Z-close (`baskrel-evidence-postgres`), record post-close variance (`Key::RegisterVariance`), and reconcile via `baskrel_reports::close::reconcile_day`.
  - Execute Shift 3 (fall-back DST `2024-11-02 → 2024-11-03` & year-end `2024-12-31 → 2025-01-01`): POS return (`return_pos_line` / `return_pos_bundle_line`) after capture (strict Decision 006), Z-close archival, and reconciliation across DST/year-end boundary.

- [ ] **Step 4: Run test to verify it passes**

  Run: `scripts/check-postgres.sh -p baskrel-store-full-year --lib pos::tests`
  Expected: PASS.

- [ ] **Step 5: Commit**

  ```bash
  git add tools/store-check/full-year/src/lib.rs tools/store-check/full-year/src/pos.rs
  git commit -m "feat(store-check): implement full-year POS sessions, split tenders, and Z-close reconciliation"
  ```

---

### Task 6: Replay Engine, Invariants, Probe Binary, Runner Script, Defect-Injection Proof & Docs

**Files:**
- Create: `tools/store-check/full-year/src/invariants.rs`
- Create: `tools/store-check/full-year/src/replay.rs`
- Create: `tools/store-check/full-year/src/bin/probe.rs`
- Create: `tools/store-check/full-year/tests/full_year_replay.rs`
- Create: `scripts/check-store-full-year.sh`
- Create: `tools/store-check/full-year/prove.sh`
- Modify: `tools/store-check/full-year/src/lib.rs` (export `pub mod invariants; pub mod replay;`)
- Modify: `tools/store-check/README.md`
- Modify: `docs/upgrades/0.44.0.json`

**Interfaces:**
- Consumes: `clock`, `cluster`, `scenario`, `effects`, `web`, `backoffice`, `pos`, `baskrel_store_check::{compare, record}` (actually `probe.rs` outputs JSON matching `baskrel-store-compare`; `scripts/check-store-full-year.sh` invokes `baskrel-store-compare` directly so `full-year/Cargo.toml` stays independent of `tools/store-check/Cargo.toml`!).
- Produces:
  - `invariants::verify_all(db: &mut PgConnection, effects: &Effects, web: &WebState, backoffice: &BackOfficeState, pos: &PosState) -> Outcome<InvariantSummary>` — verifies:
    1. Every `baskrel_inventory.balances` row satisfies `on_hand >= 0` and `on_hand >= reserved` (sum of active reservations + uncaptured fulfilled obligations <= `on_hand`);
    2. Every `baskrel_orders.orders` / revisions row has exact integer net/tax/gross conservation and `net_captured <= gross`;
    3. Zero plaintext gift-card bearer tokens/claim secrets in `baskrel_mail.delivery_audit`;
    4. Independent monotonic non-reused `baskrel_sequences.counters` & history;
    5. Zero duplicate Z-close rows in `baskrel_evidence`;
    6. Zero negative gift-card balances or coupon usage over-limits;
    7. Exact match on `effects` snapshot across replay (zero duplicate unique charges, zero duplicate unique mail deliveries, zero duplicate analytics dispatches!).
  - `replay::run_probe(args: &[String]) -> Outcome<Seen>` — supports `old|new DUMP SCENARIO_FILE`:
    - Refuses any inherited `PG*` env var (exit `2`).
    - `old`: starts private `Cluster`, seeds fresh DB (`web::run`, `backoffice::run`, `pos::run`), verifies invariants, observes (`first`), replays (`web::replay`, `backoffice::replay`, `pos::replay` — snapshot-diffing all `baskrel_*` tables AND `effects` around every retry!), verifies invariants again, re-observes (`again`), records `new-data/boreal-pantry/...` and `new-data/replayed/boreal-pantry/...`, then runs `read` pass (for parity with Track 1), and `pg_dump -Fc` to `DUMP`.
    - `new`: restores `DUMP` into private `Cluster`, runs `migrate_all` + `read` (`existing-data/boreal-pantry/...`, `existing-data/replayed/boreal-pantry/...`), then creates a second fresh DB and runs `seed` (`new-data/boreal-pantry/...`, `new-data/replayed/boreal-pantry/...`).
  - `scripts/check-store-full-year.sh [--repo DIR] [--scenario FILE] [--expected FILE] OLD_REVISION NEW_REVISION` — unconditionally scrubs caller env (keeping only `PATH`, `HOME`, `CARGO_HOME`, `RUSTUP_HOME`, `RUSTUP_TOOLCHAIN`), archives both revisions, copies `tools/store-check/full-year` into `$tree/probe/full-year` (appending `[workspace]`), builds `baskrel-store-full-year-probe` against both revisions, checks `Cargo.lock` pin drift, builds `baskrel-store-compare`, runs `old` and `new` with `env -i PATH=... HOME=$work LC_ALL=C`, and runs `baskrel-store-compare`. (Exit `0` = pass, `1` = unexpected diff or replay effect, `2` = setup/build/env error.)
  - `tools/store-check/full-year/prove.sh CANDIDATE_REVISION` — commits deliberate defects to a throwaway clone and requires `scripts/check-store-full-year.sh` to catch each:
    1. Tax rounding truncation (`crates/baskrel-tax/src/lib.rs`);
    2. Replayed inventory capture mutating stock twice (`crates/baskrel-inventory-postgres/src/lib.rs`);
    3. Mail worker skipping consent check on marketing email (`crates/baskrel-mail-postgres/src/worker.rs` — verifies unsubscribe-before-dispatch suppression catches it!);
    4. Counter shortfall failing to protect reserved web stock (`crates/baskrel-inventory-postgres/src/backorders.rs` or `crates/baskrel-inventory/src/lib.rs` — check exact single-line mutation site!).
    5. Clean `HEAD` vs `HEAD` control exits `0` with zero differences and zero replay effects (and drops hostile `PGHOSTADDR`/`DATABASE_URL`).

- [ ] **Step 1: Write failing tests in `tests/full_year_replay.rs`**

  - `check_store_full_year_script_scrubs_ambient_env_and_rejects_bad_args` (no PG needed): runs `scripts/check-store-full-year.sh` with hostile `PGHOSTADDR`, `PGHOST`, `DATABASE_URL`, `BASKREL_TEST_DATABASE_URL`, `GIT_DIR`, `CARGO_TARGET_DIR` and stub `git`/`initdb` binaries, asserts none leak and bad flags return exit `2`.
  - `full_year_probe_refuses_pg_env_vars` (no PG needed): runs `baskrel-store-full-year-probe` with `PGHOST`, `PGHOSTADDR`, `PGDATA`, `PGSERVICE`, `PGOPTIONS` set, asserts exit `2` for every one.
  - `full_year_end_to_end_replay_is_deterministic_and_idempotent` (`#[ignore]` PG test): runs `probe old` then `probe new` against the real `scenarios/boreal-pantry-2024.json`, invokes `baskrel-store-compare` (or compares JSONs directly), asserts `ok == true`, `differences == []`, `replay_effects == []`, and observation count covers web + backoffice + pos + invariants!

- [ ] **Step 2: Run non-PG tests to verify they fail**

  Run: `cargo +stable test -p baskrel-store-full-year --test full_year_replay`
  Expected: FAIL (probe binary and script missing).

- [ ] **Step 3: Implement Task 6 files and docs**

  - Implement `src/invariants.rs`, `src/replay.rs`, `src/bin/probe.rs`, `tests/full_year_replay.rs`, `scripts/check-store-full-year.sh` (`chmod +x`), and `tools/store-check/full-year/prove.sh` (`chmod +x`).
  - Remember: in `replay.rs`, `read()` runs against a **restored populated DB** from `old` (`DUMP`), so `read()` must load/re-verify persisted state, run replay passes idempotently without assuming an empty DB, and check all invariants! (Wait: check how `effects` state relates across `old` and `new` restored DB: `old` writes its `effects` ledger summary to stdout observations; `new`'s `read()` starts with a fresh in-memory `Effects` pre-seeded OR clearly verifies DB idempotency on `existing-data` AND full DB+effects idempotency on `new-data`! Let's be explicit: `read()` passes `Effects::default()` pre-seeded with already-accepted Moneris/mail idempotency records via a deterministic snapshot file or simply serializes `EffectsSnapshot` into a sibling dump? Better: `probe.rs` accepts `old|new DUMP SCENARIO_FILE` without adding extra positional args — either keep `read()` focused on DB-level `observe` + idempotent replays + `new-data` full DB+effects replay, OR pass an in-memory `Effects` seeded deterministically from `State` during `old`'s `read()` and `new`'s `read()`! Even better: `Effects::seed_from_replay_baseline` or replaying idempotently against DB rows that already hold terminal `Sent`/`Captured` states asserts `effects` makes **0** new external sends/charges during `read()` replay! Let's verify that cleanly: during `read()` on an already-completed store, calling `web::replay` / `backoffice::replay` / `pos::replay` should trigger **0** new gateway calls and **0** new mail transport sends — and asserting that is an EVEN STRONGER idempotency guarantee!)
  - Update `tools/store-check/README.md` with Track 1 & Track 2 sections.
  - Update `docs/upgrades/0.44.0.json` to mention the Wave 7 Track 2 capstone harness (`tools/store-check/full-year`, `scripts/check-store-full-year.sh`) and root `Cargo.toml` member addition with zero crate API, migration, or behavior changes.

- [ ] **Step 4: Run Task 6 tests + Track 2 self-check + defect-injection proof**

  - `cargo +stable test --locked -p baskrel-store-full-year`
  - `scripts/check-postgres.sh -p baskrel-store-full-year`
  - `RUSTUP_TOOLCHAIN=stable scripts/check-store-full-year.sh HEAD HEAD`
  - `RUSTUP_TOOLCHAIN=stable tools/store-check/full-year/prove.sh HEAD`
  Expected: All PASS; `prove.sh` catches every deliberate defect!

- [ ] **Step 5: Commit**

  ```bash
  git add tools/store-check/full-year/src/{lib,invariants,replay}.rs tools/store-check/full-year/src/bin/probe.rs tools/store-check/full-year/tests/full_year_replay.rs scripts/check-store-full-year.sh tools/store-check/full-year/prove.sh tools/store-check/README.md docs/upgrades/0.44.0.json
  git commit -m "feat(store-check): add full-year replay probe, invariants, comparator runner, and defect proofs"
  ```

---

## Final Verification Gate (after all tasks and review fixes pass)

Run against the final committed `HEAD` in the worktree (and record exact wall-clock timing for workspace + PG + capstone replay `< 180s`):

1. `python3 -I -B scripts/test_check_release.py` — Expected: OK
2. `python3 -I -B scripts/check-release.py --base origin/main` — Expected: `docs/upgrades/0.44.0.json accompanies this change.`
3. `python3 -I -B tools/guide-mcp/test_guide.py` — Expected: OK
4. `python3 -I -B tools/guide-mcp/guide.py --export-public > /dev/null` — Expected: exit 0
5. `python3 -I -B tools/guide-mcp/guide.py --internal < /dev/null` — Expected: exit 0
6. `cargo +stable fmt --all -- --check` — Expected: exit 0
7. `cargo +stable clippy --workspace --all-targets --locked -- -D warnings` — Expected: exit 0
8. `cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings` — Expected: exit 0
9. `cargo +stable clippy --no-default-features --all-targets --locked -p baskrel-orders-postgres -p baskrel-reports-postgres -p baskrel-gift-cards-postgres -p baskrel-coupons-postgres -p baskrel-catalog-postgres -p baskrel-customer-accounts-postgres -p baskrel-forms-postgres -p baskrel-marketing-postgres -- -D warnings` — Expected: exit 0
10. Timed full workspace + PostgreSQL feature matrices + Track 2 capstone replay (`< 180s`):
    - `cargo +stable test --workspace --locked`
    - `scripts/check-postgres.sh --workspace --all-features`
    - `scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features`
    - `RUSTUP_TOOLCHAIN=stable scripts/check-store-full-year.sh HEAD HEAD`
11. Track 1 historical upgrade track:
    - `RUSTUP_TOOLCHAIN=stable scripts/check-store.sh origin/main HEAD` — Expected: exit 0 (`ok: true`)
    - `RUSTUP_TOOLCHAIN=stable tools/store-check/prove.sh origin/main HEAD` — Expected: `All defects were caught.`
12. Track 2 defect-injection proof:
    - `RUSTUP_TOOLCHAIN=stable tools/store-check/full-year/prove.sh HEAD` — Expected: all Track 2 defects caught.
13. Full hygiene scan across `git diff origin/main..HEAD`, `git log origin/main..HEAD`, and the full repo verifying zero merchant-specific names, private-repo links, real SKUs/customers/codes, credentials, legacy platform names, or local user-home paths.
