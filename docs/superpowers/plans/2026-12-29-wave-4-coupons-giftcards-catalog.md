# Wave 4 — Persisted Coupons, Multi-Card Gift Cards, Media Store & Catalog Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver Wave 4 of Baskrel Core's Full-Year Omnichannel Commerce Program: persisted coupons and auto-apply tier schedules (`baskrel-coupons`, `baskrel-coupons-postgres`), multi-unit/multi-card gift card persistence implementing `GiftCardAllocator` with optional redacted claim-link mail delivery (`baskrel-gift-cards-postgres`), content-addressed private media storage (`baskrel-media-store`), catalog/Pick-N bundle/option add-on domain and persistence (`baskrel-catalog`, `baskrel-catalog-postgres`), and atomic whole-bundle multi-component returns (`baskrel-inventory-postgres`, `baskrel-orders-postgres`).

**Architecture:** Pure domain rules and sans-IO storage/S3 codecs live in SQLx-free crates (`baskrel-coupons`, `baskrel-catalog`, `baskrel-media-store`) with `#![forbid(unsafe_code)]`. Persistence adapters (`baskrel-coupons-postgres`, `baskrel-gift-cards-postgres`, `baskrel-catalog-postgres`) each own an isolated PostgreSQL schema and embedded migration ledger, enforce `READ COMMITTED` inside caller-owned `baskrel_postgres::transaction` calls, and have zero cross-schema foreign keys. Cross-crate Wave 4 composition is verified via `[dev-dependencies]` in `baskrel-pos-postgres` so production dependency graphs stay minimal and opt-in.

**Tech Stack:** Rust 1.101.0 (edition 2024, Cargo resolver 3, `rust-version = "1.101"`, MIT, `publish = false`), PostgreSQL 15+ (tested on 18), SQLx 0.9, Tokio 1, existing workspace-locked crates only (`sha2`, `hmac`, `hex`, `http`, `url`, `serde`, `serde_json`).

**Spec:** `docs/superpowers/specs/2026-12-29-full-year-commerce-program-design.md` (§2, §3, §5, §6 Wave 4)

## Global Constraints

- **Toolchain & manifest:** `rust-version = "1.101"`, edition `2024`, resolver `3`, MIT license, workspace version `0.44.0`, `publish = false`, zero new external crates added to `Cargo.lock`.
- **Purity & safety:** Domain and codec crates (`baskrel-coupons`, `baskrel-catalog`, `baskrel-media-store`) have zero `sqlx` dependency; all new crates and modified libraries carry `#![forbid(unsafe_code)]`.
- **Database isolation & discipline:** Each `baskrel-*-postgres` crate owns its own schema (`baskrel_coupons`, `baskrel_gift_cards`, `baskrel_catalog`) and embedded migration ledger (`_baskrel_coupons_migrations`, `_baskrel_gift_cards_migrations`, `_baskrel_catalog_migrations`), zero triggers/stored procedures, zero cross-schema foreign keys, caller-owned `READ COMMITTED` transactions.
- **Migration immutability:** Never edit existing base migrations (`baskrel-gift-cards-postgres/migrations/0001_ledger.sql`, `0002_refunds.sql`, `baskrel-orders-postgres/migrations/0001`–`0010`). Use higher-numbered additive migrations only.
- **Canonical lock ordering (Spec §3):** `staff authority` → `orders` → `inventory` reservation & sorted balances → `pos.sessions` → `pos.baskets` → `coupon usage` → sorted `gift cards` (ascending `digest`) → `payment` (sorted by `payment_id`) → `evidence`/`mail outbox`.
- **Optionality:** Preserve `baskrel-orders-postgres --no-default-features`, `baskrel-gift-cards-postgres --no-default-features` (no mail crates), `baskrel-coupons-postgres --no-default-features` (no MCP crates), and `baskrel-catalog-postgres --no-default-features` (no MCP crates).
- **Security & redaction:** Plaintext gift-card bearer codes and raw media paths never enter durable mail audit logs, `Debug` output, or error messages.
- **Hygiene:** Zero merchant-specific names, private repo links, real SKUs/customers/codes, credentials, or machine-local home paths anywhere in code, SQL, tests, docs, or commits.
- **Compatibility:** Extensible error/input enums use `#[non_exhaustive]`; preserve existing Wave 0–3 APIs and `docs/upgrades/0.44.0.json` entries.

## Review Focus

1. **Coupon usage replay after rule edit/expiry or altered replay fields:** Retrying an already-accepted order's `reserve_usage` after the rule's revision increments or `expires_at` passes must succeed with `replayed: true`; retrying with a changed `customer_id`, `coupon_id`, or `expected_rule_revision` must return `UsageError::Conflict` without reusing the hold (pinned in Task 2).
2. **Gift-card batch rollback & post-reserve expiry:** In a multi-card `reserve_allocations` batch where card 2 is expired or insufficient, card 1 must remain unheld and unmodified on rollback; a card expiring after reserve must still allow `capture_allocations`, `release_allocations`, and exact `refund_allocation` retries while blocking new reserves and new refunds with `AllocationError::Expired` (pinned in Task 4).
3. **Media MIME spoofing, oversized uploads & token/path bypass:** Bytes with spoofed `Content-Type` (e.g. HTML/JPEG claimed as `image/png`), empty or `max_bytes + 1` payloads, `..`/symlink paths in `LocalMediaStore`, and expired/tampered/wrong-store/wrong-scope `RetrievalToken` values must fail closed without storing bytes or leaking filesystem paths (pinned in Task 5).
4. **Pick-N bundle concurrent contention & partial return rejection:** Two concurrent orders whose Pick-N bundles overlap on a scarce child SKU must yield exactly one winner with zero partial child holds; partial bundle returns (`quantity < original`) and replayed returns with altered component `command_id` or `disposition` must fail with `Error::Invalid`/`Error::Conflict` without mutating order or inventory (pinned in Tasks 7 and 9).
5. **Expired single-use coupon cleanup & equal-discount tier-vs-manual tie:** Cleanup must delete unreferenced expired single-use coupons while retaining referenced ones (never breaking FKs or audit history); when an auto-apply tier schedule and a manual coupon yield the exact same `ExactAmount` discount, the manual coupon strictly wins (pinned in Tasks 1 and 2).

## File Structure

- Modify: `Cargo.toml` (add `"crates/baskrel-media-store"`; `"crates/baskrel-*-postgres"` glob picks up `baskrel-coupons-postgres` and `baskrel-catalog-postgres` → 51 workspace crates)
- Modify: `crates/baskrel-coupons/src/lib.rs`, create: `crates/baskrel-coupons/src/tier.rs`, test: `crates/baskrel-coupons/tests/tier_selection.rs`
- Create: `crates/baskrel-coupons-postgres/` (`Cargo.toml`, `migrations/0001_coupons.sql`, `src/{lib,rules,usage_store,tier_store,cleanup,mcp}.rs`, `tests/{usage,tiers_and_cleanup,mcp}.rs`)
- Modify: `crates/baskrel-gift-cards-postgres/` (`Cargo.toml`, `src/lib.rs`), create: `migrations/0003_multi_card_and_metadata.sql`, `src/{allocator,mail_delivery}.rs`, `tests/{multi_card,allocator,mail_delivery}.rs`
- Create: `crates/baskrel-media-store/` (`Cargo.toml`, `src/{lib,validate,token,memory,local,s3}.rs`, `tests/{media_store,s3_codec}.rs`)
- Modify: `crates/baskrel-catalog/src/lib.rs`, create: `crates/baskrel-catalog/src/{pricing,units,bundle,options}.rs`, `tests/{pricing_units,bundles,options}.rs`
- Modify: `crates/baskrel-inventory-postgres/src/{lib,edits}.rs`, test: `crates/baskrel-inventory-postgres/tests/returns.rs`
- Modify: `crates/baskrel-orders-postgres/src/{lib,returns}.rs`, create: `migrations/0011_bundle_returns.sql`, `tests/wave4_bundle_returns.rs`
- Create: `crates/baskrel-catalog-postgres/` (`Cargo.toml`, `migrations/0001_catalog.sql`, `src/{lib,products,gallery_store,bundles,options_store,mcp}.rs`, `tests/{catalog,bundles_and_options,mcp}.rs`)
- Modify: `crates/baskrel-pos-postgres/Cargo.toml` (`[dev-dependencies]` only), create: `crates/baskrel-pos-postgres/tests/wave4_ports.rs`
- Modify: `docs/upgrades/0.44.0.json`, `README.md`

---

### Task 1: `baskrel-coupons` — Auto-apply tier schedules & best-single-discount selector

**Files:**
- Modify: `crates/baskrel-coupons/src/lib.rs` (add `#![forbid(unsafe_code)]` and `pub mod tier;`)
- Create: `crates/baskrel-coupons/src/tier.rs`
- Test: `crates/baskrel-coupons/tests/tier_selection.rs`

**Interfaces:**
- Consumes: `baskrel_pricing::{Schedule, Tier}`, `baskrel_coupons::{Error, Line, Quote}`, `baskrel_values::{ExactAmount, Money}`
- Produces:
  - `pub struct TierDiscountRule<C> { pub id: u64, pub revision: u64, pub company_id: u64, pub currency: C, pub priority: i32, pub tiers: Vec<Tier>, pub exclude_sale_items: bool }`
  - `impl<C: Copy + Eq> TierDiscountRule<C> { pub fn validate(&self) -> Result<(), Error>; pub fn quote(&self, spend: ExactAmount<C>, lines: &[Line<'_, C>]) -> Result<Option<TierDiscountQuote<C>>, Error>; }`
  - `pub struct TierDiscountQuote<C> { pub schedule_id: u64, pub revision: u64, pub company_id: u64, pub priority: i32, pub tier: Tier, pub reductions: Vec<ExactAmount<C>>, pub total: ExactAmount<C> }`
  - `pub enum WinningDiscount<C> { Manual(Quote<C>), Tier(TierDiscountQuote<C>) }`
  - `pub fn select_best_tier<C: Copy + Eq>(rules: &[TierDiscountRule<C>], active_company_ids: &[u64], spend: ExactAmount<C>, lines: &[Line<'_, C>]) -> Result<Option<TierDiscountQuote<C>>, Error>`
  - `pub fn select_winning_discount<C: Copy + Eq>(tier: Option<TierDiscountQuote<C>>, manual: Option<Quote<C>>) -> Result<Option<WinningDiscount<C>>, Error>`

**Selection rules:**
- `active_company_ids` come from trusted `baskrel-companies` membership resolution; rules whose `company_id` is absent or `0` are skipped/rejected.
- Higher `priority` integer wins across matching active tiers whose quoted `total.scaled() > 0`; equal `priority` breaks ties by strictly larger `total.scaled()`, then lowest `schedule_id` (deterministic).
- `exclude_sale_items = true` requires `line.on_sale` to be `Some(_)` (`Error::InvalidEvidence` otherwise) and skips lines where `on_sale == Some(true)`.
- `select_winning_discount`: returns `Err(Error::InvalidEvidence)` on currency mismatch; returns `Manual` when `manual.total.scaled() >= tier.total.scaled()` (exact tie-break to manual coupon), otherwise `Tier`.

- [ ] **Step 1: Write failing tests in `crates/baskrel-coupons/tests/tier_selection.rs`**
  - `higher_priority_tier_beats_lower_priority_even_with_smaller_rate`: priority `20` (5%) beats priority `10` (15%); equal priority `20` picks larger discount, then lowest `schedule_id`.
  - `best_single_discount_and_tie_break_to_manual`: manual > tier picks `Manual`; tier > manual picks `Tier`; manual == tier (including exact fractional-minor-unit totals) picks `Manual`; `None, None` returns `Ok(None)`.
  - `exclude_sale_items_and_validation_edges`: rejects `id == 0`, `company_id == 0`, `revision == 0`, invalid `baskrel_pricing::Schedule` (no zero floor / descending thresholds / `> 10_000` bps), currency mismatch, and `on_sale: None` when `exclude_sale_items = true`; excludes `on_sale: Some(true)` lines from reduction.
  - `inactive_company_rules_ignored`: only rules matching `active_company_ids` compete.
- [ ] **Step 2: Run test to verify it fails**
  - Run: `cargo +stable test --locked -p baskrel-coupons --test tier_selection`
  - Expected: FAIL (`tier` module not found)
- [ ] **Step 3: Implement `crates/baskrel-coupons/src/tier.rs` and export in `src/lib.rs`**
  - Reuse `baskrel_pricing::Schedule::quote_exact` and `ExactAmount::checked_add`; keep zero new dependencies in `baskrel-coupons/Cargo.toml`.
- [ ] **Step 4: Run tests**
  - Run: `cargo +stable test --locked -p baskrel-coupons`
  - Expected: PASS (all unit & integration tests)
- [ ] **Step 5: Commit**
  - `git add crates/baskrel-coupons && git commit -m "feat(coupons): add auto-apply tier schedules and best-discount selector"`

---

### Task 2: `baskrel-coupons-postgres` — Persisted rules, atomic `CouponUsageStore<Tx>`, tier store, cleanup & MCP CRUD

**Files:**
- Create: `crates/baskrel-coupons-postgres/Cargo.toml`
- Create: `crates/baskrel-coupons-postgres/migrations/0001_coupons.sql`
- Create: `crates/baskrel-coupons-postgres/src/lib.rs`
- Create: `crates/baskrel-coupons-postgres/src/rules.rs`
- Create: `crates/baskrel-coupons-postgres/src/usage_store.rs`
- Create: `crates/baskrel-coupons-postgres/src/tier_store.rs`
- Create: `crates/baskrel-coupons-postgres/src/cleanup.rs`
- Create: `crates/baskrel-coupons-postgres/src/mcp.rs` (`#[cfg(feature = "mcp")]`)
- Test: `crates/baskrel-coupons-postgres/tests/usage.rs`, `tests/tiers_and_cleanup.rs`, `tests/mcp.rs`

**Interfaces:**
- Consumes: `baskrel-coupons::{Rule, tier::TierDiscountRule, usage::{CouponUsageStore, CouponUsageRequest, CouponUsageTransition, CouponUsageReceipt, UsageError, UsageState}}`, `baskrel-companies::Purchase`, `baskrel-pricing::Tier`, `baskrel-values::Money`, optional `baskrel-access` + `baskrel-mcp` (`feature = "mcp"`).
- Features: `default = []`, `mcp = ["dep:baskrel-access", "dep:baskrel-mcp"]`.
- Produces:
  - `pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError>` (table `_baskrel_coupons_migrations`, schema `baskrel_coupons`)
  - `#[non_exhaustive] pub enum Error { Invalid, Conflict, Missing, Isolation, Coupon(baskrel_coupons::Error), Usage(UsageError), Storage(sqlx::Error) }`
  - `pub struct StoredRule { pub store: u64, pub code: String, pub rule: Rule<[u8; 3]>, pub active: bool, pub revision: u64, pub updated_by: u64, pub updated_at_ms: i64 }`
  - `pub async fn upsert_rule(tx: &mut Tx<'_>, store: u64, code: &str, rule: &Rule<[u8; 3]>, active: bool, expected_revision: Option<u64>, actor: u64, now_ms: i64) -> Result<StoredRule, Error>` (strictly optimistic: `None` requires new `(store, id)` and normalized unique code; `Some(r)` requires current `revision == r` and increments to `r + 1`)
  - `pub async fn load_rule_by_code(tx: &mut Tx<'_>, store: u64, code: &str) -> Result<Option<StoredRule>, Error>` (trim + ASCII uppercase lookup; rejects control chars / `> 64` bytes)
  - `pub async fn load_rule_by_id(tx: &mut Tx<'_>, store: u64, coupon_id: u64) -> Result<Option<StoredRule>, Error>`
  - `pub async fn count_active_usage(tx: &mut Tx<'_>, store: u64, coupon_id: u64, customer_id: Option<u64>) -> Result<(u64, Option<u64>), Error>` (counts `'reserved'` + `'committed'`)
  - `pub struct PgCouponUsageStore;` implementing `CouponUsageStore<Transaction<'_, Postgres>>`
  - `pub async fn upsert_tier_schedule(tx: &mut Tx<'_>, store: u64, schedule: &TierDiscountRule<[u8; 3]>, active: bool, expected_revision: Option<u64>, actor: u64, now_ms: i64) -> Result<StoredTierSchedule, Error>`
  - `pub async fn list_tier_schedules_for_companies(tx: &mut Tx<'_>, store: u64, company_ids: &[u64]) -> Result<Vec<TierDiscountRule<[u8; 3]>>, Error>`
  - `pub async fn select_buyer_tier_discount(tx: &mut Tx<'_>, store: u64, purchase: &baskrel_companies::Purchase, spend: ExactAmount<[u8; 3]>, lines: &[baskrel_coupons::Line<'_, [u8; 3]>]) -> Result<Option<TierDiscountQuote<[u8; 3]>>, Error>` (extracts `Choice::Company(id)` from `purchase.scope()`, returns `Ok(None)` for `Personal`)
  - `pub struct CleanupReport { pub deleted_ids: Vec<u64>, pub retained_referenced: u64 }`
  - `pub async fn cleanup_expired_single_use(tx: &mut Tx<'_>, store: u64, now_sec: i64, limit: i64) -> Result<CleanupReport, Error>`
  - `#[cfg(feature = "mcp")] pub mod mcp` with `CouponPermission`, `CouponCommand`, `CouponSnapshot`, and `pub fn tools() -> Vec<baskrel_mcp::Tool<CouponCommand, CouponSnapshot>>` (optimistic-revision rule/tier upsert, deactivate, lookup, expired single-use cleanup; `Confirm` on rule deactivation/deletion or high-impact edits per `baskrel-access::Permission`).

**Schema invariants (`0001_coupons.sql`):**
- Typed columns for `usage_limit`, `per_customer_limit`, `expires_at`, `active`, `single_use` (`CHECK (single_use = (usage_limit = 1))`) so SQL checks never drift from JSON rule payload; `rules` uses internal DTO (never adds `serde` to `baskrel-coupons`).
- `usage_reservations`: `PRIMARY KEY (store, order_id)`, FK `(store, coupon_id) REFERENCES baskrel_coupons.rules`, `UNIQUE (store, reserve_request_key)`, partial unique indexes on `commit_request_key` and `release_request_key`, `CHECK` constraints coupling `state` to non-null transition key/timestamp.
- Every mutation enforces `current_setting('transaction_isolation') = 'read committed'` (`Error::Isolation` / `UsageError::Invalid`).
- Lock order across `usage_store`: `pg_advisory_xact_lock(hashtextextended(store:order_id, 741))` → `rules FOR UPDATE` → `usage_reservations FOR UPDATE`.
- `reserve_usage` checks existing `(store, order_id)` replay FIRST (so exact replay succeeds even after rule edits or expiry!), validates ALL 6 replay-identity fields (`store`, `order_id`, `coupon_id`, `customer_id`, `expected_rule_revision`, `reserve_request_key`), rejects reused `reserve_request_key` on another order (`UsageError::Conflict`), then checks `active` (`Conflict`), `expires_at` (`Expired`), `expected_rule_revision` (`RuleChanged`), `customer_id` requirement (`CustomerRequired`), and global/per-customer active counts (`UsageLimitExceeded`).

- [ ] **Step 1: Scaffold crate and write failing PostgreSQL tests**
  - `tests/usage.rs`: reserve → commit → release lifecycle, concurrent `usage_limit = 1` race (exactly 1 `Ok`, 1 `UsageLimitExceeded`), concurrent `per_customer_limit = 1` race, concurrent conflicting `coupon_id` on same `(store, order_id)` (1 `Ok`, 1 `Conflict`), replay after rule edit and after expiry returns `replayed: true`, replay with changed `customer_id`/`expected_rule_revision`/`coupon_id`/`request_key` returns `UsageError::Conflict`, `commit` after `release` and `release` after `commit` return `Conflict`, cross-store isolation, `REPEATABLE READ` rejected.
  - `tests/tiers_and_cleanup.rs`: optimistic-revision `upsert_rule` and `upsert_tier_schedule` conflict on stale revision, `load_rule_by_code` case-folding and whitespace trimming, `select_buyer_tier_discount` with `Choice::Personal` vs `Choice::Company(id)`, `cleanup_expired_single_use` deletes unreferenced expired single-use coupons while retaining referenced expired single-use coupons and unexpired/multi-use coupons.
  - `tests/mcp.rs` (`#![cfg(feature = "mcp")]`): authorized grant discovery, optimistic-revision rule/tier MCP tool prepare+execute, denied unauthorized profile, stale-revision rejection.
- [ ] **Step 2: Run tests to verify they fail**
  - Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-coupons-postgres --all-features`
  - Expected: FAIL (unimplemented stubs)
- [ ] **Step 3: Implement `0001_coupons.sql` and modules (`lib`, `rules`, `usage_store`, `tier_store`, `cleanup`, `mcp`)**
- [ ] **Step 4: Verify both default and `mcp` feature matrices**
  - Run: `cargo +stable test --locked -p baskrel-coupons-postgres --no-default-features && RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-coupons-postgres --all-features && RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-coupons-postgres --no-default-features`
  - Expected: PASS
- [ ] **Step 5: Commit**
  - `git add crates/baskrel-coupons-postgres && git commit -m "feat(coupons-postgres): persist coupon rules, usage reservations, tier schedules, and cleanup"`

---

### Task 3: `baskrel-gift-cards-postgres` — Additive migration `0003`, multi-unit issuance, expiry & redacted `Debug`

**Files:**
- Create: `crates/baskrel-gift-cards-postgres/migrations/0003_multi_card_and_metadata.sql`
- Modify: `crates/baskrel-gift-cards-postgres/src/lib.rs`
- Test: `crates/baskrel-gift-cards-postgres/tests/multi_card.rs`

**Interfaces:**
- Consumes: existing `0001_ledger.sql` and `0002_refunds.sql` (MUST remain untouched), `baskrel_coupons::GiftCard`
- Produces (additive alongside all existing public functions/types):
  - `impl fmt::Debug for Card` (redacts `digest` as `"<redacted>"`)
  - `#[non_exhaustive] pub enum Error` (add `Expired`, `CurrencyMismatch` — check existing `Invalid`, `Conflict`, `Insufficient`, `Missing`, `Storage`)
  - `pub struct IssuanceItem { pub card: Card, pub cents: i64, pub expires_at: Option<i64>, pub recipient_claim_ref: Option<String> }`
  - `pub async fn issue_batch(tx: &mut Tx<'_>, paid_reference: &str, items: &[IssuanceItem]) -> Result<Vec<Balance>, Error>` (multi-unit issuance under one `paid_reference`; enforces `store` consistency, unique digests, `cents > 0`, `expires_at` positive if `Some`, non-secret `recipient_claim_ref` length `<= 128`, `issuance_index = 0..len`, `issued_count = len`; exact retry returns current balances; mismatched count/card/amount/expiry returns `Error::Conflict`)
  - `pub async fn card_metadata(db: &mut PgConnection, card: Card) -> Result<Option<CardMetadata>, Error>` exposing `tax_exempt: bool`, `post_tax_tender: bool`, `expires_at: Option<i64>`, `issued_count: i32`, `issuance_index: i32`
  - `pub async fn redeemed_all(tx: &mut Tx<'_>, store: i64, order: i64) -> Result<Vec<(Card, i64, State)>, Error>` (sorted ascending by `digest`)

**Migration `0003_multi_card_and_metadata.sql` details:**
- `cards`: drop `cards_store_paid_reference_key`; add `issuance_index integer NOT NULL DEFAULT 0 CHECK (issuance_index >= 0)`, `issued_count integer NOT NULL DEFAULT 1 CHECK (issued_count >= 1 AND issuance_index < issued_count)`, `tax_exempt boolean NOT NULL DEFAULT true CHECK (tax_exempt = true)`, `post_tax_tender boolean NOT NULL DEFAULT true CHECK (post_tax_tender = true)`, `expires_at bigint NULL CHECK (expires_at IS NULL OR expires_at > 0)`, `recipient_claim_ref text NULL CHECK (recipient_claim_ref IS NULL OR length(recipient_claim_ref) BETWEEN 1 AND 128)`; add `UNIQUE (store, paid_reference, issuance_index)`.
- `reservations`: add `reserve_request_key text NULL`; drop PK `(store, order_id)` after dropping dependent FKs; add PK `(store, order_id, card_id)`; add index on `(store, card_id)` if missing.
- `completions`: add `card_id bigint`, backfill from `reservations`, set `NOT NULL`, add `transition_request_key text NULL`, change PK to `(store, order_id, card_id)`, add FK `(store, order_id, card_id) REFERENCES baskrel_gift_cards.reservations (store, order_id, card_id)`.
- `refunds`: add `card_id bigint`, backfill from `reservations`, set `NOT NULL`, add `refund_request_key text NULL`, add FK `(store, order_id, card_id) REFERENCES baskrel_gift_cards.completions (store, order_id, card_id)`, add index `(store, order_id, card_id)`.
- Update `replay()` query to join `completions` and `refunds` with `USING (store, order_id, card_id)` (never `USING (store, order_id)`!) and instantiate `GiftCard::new(..., expires_at)` with `now_sec` parameter.
- Preserve legacy `issue`/`reserve`/`capture`/`release`/`redeemed`/`refund` contracts verbatim: legacy `issue` writes `issuance_index = 0, issued_count = 1`; legacy `reserve` acquires `pg_advisory_xact_lock(hashtextextended(store:order, 742))` before `lock_card` and rejects a second card on the same order with `Error::Conflict`; legacy `redeemed` returns `Error::Conflict` if `> 1` card exists on `order`.

- [ ] **Step 1: Write failing tests in `crates/baskrel-gift-cards-postgres/tests/multi_card.rs`**
  - `upgrade_from_0002_preserves_legacy_rows_and_enforces_tax_exempt_post_tax`: apply `0001` + `0002`, insert legacy card/reservation/completion/refund, run `migrate()` (`0003`), assert `card_id` backfilled, `tax_exempt == true`, `post_tax_tender == true`, and legacy `balance()`/`redeemed()` match.
  - `issue_batch_supports_multi_unit_and_exact_retry_only`: issue 3 cards on one `paid_reference`; verify exact retry matches, single `issue()` on same ref returns `Conflict`, altered count/amount/digest/expiry returns `Conflict`, and concurrent `issue_batch` vs `issue` lets strictly one win.
  - `card_debug_redacts_digest`: assert `format!("{card:?}")` contains `"<redacted>"` and zero hex bytes of `digest`.
- [ ] **Step 2: Run test to verify it fails**
  - Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-gift-cards-postgres`
  - Expected: FAIL (`issue_batch`, `card_metadata`, `0003` missing)
- [ ] **Step 3: Implement `migrations/0003_multi_card_and_metadata.sql` and update `src/lib.rs`**
- [ ] **Step 4: Run all `baskrel-gift-cards-postgres` tests (including legacy `ledger` and `refunds`)**
  - Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-gift-cards-postgres`
  - Expected: PASS (all existing `ledger.rs`, `refunds.rs`, and new `multi_card.rs` pass)
- [ ] **Step 5: Commit**
  - `git add crates/baskrel-gift-cards-postgres && git commit -m "feat(gift-cards-postgres): add additive migration for multi-card issuance, redemption, and metadata"`

---

### Task 4: `baskrel-gift-cards-postgres` — `GiftCardAllocator<Tx>` & optional `mail` claim-link delivery

**Files:**
- Modify: `crates/baskrel-gift-cards-postgres/Cargo.toml` (add optional `mail = ["dep:baskrel-mail", "dep:baskrel-mail-postgres"]`)
- Modify: `crates/baskrel-gift-cards-postgres/src/lib.rs` (export `allocator` and `#[cfg(feature = "mail")] mail_delivery`)
- Create: `crates/baskrel-gift-cards-postgres/src/allocator.rs`
- Create: `crates/baskrel-gift-cards-postgres/src/mail_delivery.rs` (`#[cfg(feature = "mail")]`)
- Test: `crates/baskrel-gift-cards-postgres/tests/allocator.rs`, `tests/mail_delivery.rs`

**Interfaces:**
- Consumes: `baskrel_coupons::allocation::{GiftCardAllocator, GiftCardAllocationRequest, GiftCardAllocationTransition, GiftCardAllocationReceipt, GiftCardItemReceipt, GiftCardRefundRequest, GiftCardRefundReceipt, AllocationError}`, optional `baskrel_mail::{ClaimTokenLink, MailCategory, OutboundMessage, Sensitivity}` + `baskrel_mail_postgres::{EnqueueReceipt, enqueue}`.
- Produces:
  - `pub struct PgGiftCardAllocator;` implementing `GiftCardAllocator<Transaction<'_, Postgres>>`
  - `#[cfg(feature = "mail")] pub struct GiftCardDeliveryRequest { pub idempotency_key: String, pub event_key: String, pub from_email: String, pub to_email: String, pub subject: String, pub claim_link: ClaimTokenLink, pub amount_minor: i64, pub currency: [u8; 3], pub expires_at: Option<i64>, pub message_note: Option<String> }`
  - `#[cfg(feature = "mail")] pub async fn enqueue_gift_card_delivery(tx: &mut Tx<'_>, store: u64, now_ms: i64, req: &GiftCardDeliveryRequest) -> Result<EnqueueReceipt, Error>`

**Contract invariants:**
- `reserve_allocations` validates via `request.sorted_items()?`, acquires `advisory(store, order_id)` then locks cards in ascending `digest` order (resolving `(store, digest)` first to distinguish `AllocationError::Missing` from `AllocationError::CurrencyMismatch`), enforces all-or-nothing batch replay parity across `(digest, amount_minor, currency, reserve_request_key, state, replayed)`, passes `at_ms.div_euclid(1_000)` for expiry checks, and rolls back every card if any card fails.
- `capture_allocations` and `release_allocations` allow settling existing holds even after `expires_at` passes; enforce all-or-nothing state and `transition_request_key` replay parity (`AllocationError::Conflict` on partial mismatch or opposite terminal state).
- `refund_allocation` locks the single card (no order advisory lock, avoiding inversion), enforces `refund_request_key` match on replay, allows exact replay after expiry while rejecting new post-expiry refunds with `AllocationError::Expired`, and returns cumulative `refunded_minor` restored against that card's allocation on `order_id`.
- `load_allocations` returns `Ok(None)` when absent or `Ok(Some(receipt))` sorted ascending by `digest` with `replayed: false`.
- `enqueue_gift_card_delivery` has no plaintext bearer-code field by construction, sets `MailCategory::Transactional` + `Sensitivity::RedactedAudit`, validates `amount_minor > 0` and currency code, builds body using `claim_link.as_str()` only in transient body (never subject/audit), and delegates to `baskrel_mail_postgres::enqueue`.

- [ ] **Step 1: Write failing tests in `tests/allocator.rs` and `tests/mail_delivery.rs`**
  - `tests/allocator.rs`: multi-card reserve/capture/release on one order (unsorted input order), concurrent reverse-order multi-card batches (deadlock-free), partial-batch failure (card 2 expired or insufficient rolls back card 1 completely), post-reserve expiry still allows capture/release and exact refund retry while blocking new reserve and new refund, cumulative `refunded_minor` across 2 partial refunds + retry of refund #1, `CurrencyMismatch` vs `Missing`, mismatched replay `request_key`/subset/amount returns `Conflict`, `load_allocations` sorted by digest, `Debug` output redacts digest.
  - `tests/mail_delivery.rs` (`#![cfg(feature = "mail")]`): enqueue succeeds with `Sensitivity::RedactedAudit` and `ClaimTokenLink`, idempotent replay works, URL in subject rejected, post-send worker delivery scrubs outbox body/subject and stores `subject_preview = NULL` in `delivery_audit` so claim URL token never persists in durable audit rows.
- [ ] **Step 2: Run tests to verify they fail**
  - Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-gift-cards-postgres --all-features`
  - Expected: FAIL (`PgGiftCardAllocator`, `enqueue_gift_card_delivery` missing)
- [ ] **Step 3: Implement `src/allocator.rs` and `src/mail_delivery.rs` and update `Cargo.toml`/`src/lib.rs`**
- [ ] **Step 4: Verify both `--all-features` and `--no-default-features`**
  - Run: `cargo +stable test --locked -p baskrel-gift-cards-postgres --no-default-features && RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-gift-cards-postgres --all-features && RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-gift-cards-postgres --no-default-features`
  - Expected: PASS
- [ ] **Step 5: Commit**
  - `git add crates/baskrel-gift-cards-postgres && git commit -m "feat(gift-cards-postgres): implement GiftCardAllocator and optional redacted mail delivery"`

---

### Task 5: `baskrel-media-store` — SQLx-free content-addressed storage, validation, keyed retrieval & sans-IO S3 codec

**Files:**
- Modify: `Cargo.toml` (add `"crates/baskrel-media-store"` before `"crates/baskrel-*-postgres"`)
- Create: `crates/baskrel-media-store/Cargo.toml` (deps: `hex`, `hmac`, `http`, `serde`, `sha2`, `url` — all already locked)
- Create: `crates/baskrel-media-store/src/lib.rs`
- Create: `crates/baskrel-media-store/src/validate.rs`
- Create: `crates/baskrel-media-store/src/token.rs`
- Create: `crates/baskrel-media-store/src/memory.rs`
- Create: `crates/baskrel-media-store/src/local.rs`
- Create: `crates/baskrel-media-store/src/s3.rs`
- Test: `crates/baskrel-media-store/tests/media_store.rs`, `tests/s3_codec.rs`

**Interfaces:**
- Consumes: none (standalone SQLx-free crate, `#![forbid(unsafe_code)]`)
- Produces:
  - `#[non_exhaustive] pub enum Error { InvalidPolicy, InvalidFilename, Empty, TooLarge, UnsupportedMediaType, MimeMismatch, InvalidDigest, InvalidToken, ExpiredToken, ScopeMismatch, InvalidPath, Storage(String), Http }`
  - `pub struct MediaDigest([u8; 32]);` (`from_bytes`, `as_bytes`, `to_hex`, `from_hex`)
  - `#[non_exhaustive] pub enum MediaType { Png, Jpeg, Webp, Gif, Pdf }` (`mime_str`, `extension`)
  - `pub struct UploadPolicy { pub max_bytes: usize, pub allowed_types: Vec<MediaType> }`
  - `pub struct ValidatedMedia` (`validate_upload(policy: &UploadPolicy, filename: &str, claimed_mime: Option<&str>, bytes: Vec<u8>) -> Result<ValidatedMedia, Error>`; read-only accessors `digest`, `media_type`, `byte_len`, `bytes`, `filename`)
  - `pub enum RetrievalScope { CatalogPublic, OrderAttachment { order_id: u64 } }`
  - `pub struct SigningKey` (requires `>= 32` bytes; redacted `Debug`) & `pub struct RetrievalToken` (HMAC-SHA256 over `(store, digest, scope, expires_at_sec)`; `issue`, `verify`, redacted `Debug`)
  - `pub struct StoredObject { pub digest: MediaDigest, pub media_type: MediaType, pub byte_len: u64, pub deduplicated: bool }`
  - `pub trait MediaStore { fn put(&self, media: &ValidatedMedia) -> Result<StoredObject, Error>; fn get(&self, key: &SigningKey, store: u64, token: &RetrievalToken, expected_scope: &RetrievalScope, now_sec: i64) -> Result<Option<ValidatedMedia>, Error>; fn exists(&self, digest: MediaDigest) -> Result<bool, Error>; fn delete(&self, digest: MediaDigest) -> Result<bool, Error>; }`
  - `pub struct MemoryMediaStore` (deterministic `BTreeMap` behind `Mutex`)
  - `pub struct LocalMediaStore` (`new(root: PathBuf, policy: UploadPolicy)`; stores at `<root>/sha256/<hh>/<64-hex>` using atomic temp-file write + rename; rejects symlinks/path escape; never leaks `root` path in errors or `StoredObject`)
  - `pub mod s3`: `S3Config` (bucket, region, endpoint URL, access key, secret key with redacted `Debug`), `S3Codec` (`build_put`, `build_get`, `build_head`, `build_delete` returning `http::Request<Vec<u8>>` signed with AWS SigV4; `parse_put`, `parse_get`, `parse_head`, `parse_delete` over `http::Response<Vec<u8>>`; verifies SHA-256 digest on `parse_get`!).

- [ ] **Step 1: Write failing tests in `tests/media_store.rs` and `tests/s3_codec.rs`**
  - `tests/media_store.rs`: valid PNG/JPEG/WebP/GIF/PDF magic-byte detection, HTML/SVG/arbitrary bytes rejected (`UnsupportedMediaType`), `image/png` claim with JPEG bytes rejected (`MimeMismatch`), empty and `max_bytes + 1` rejected, `../escape.png` and NUL/slash filename rejected, content-addressed dedup returns `deduplicated: true`, valid `RetrievalToken` retrieves bytes, expired/tampered/wrong-store/wrong-scope tokens fail closed, `SigningKey`/`RetrievalToken` `Debug` redacted, `LocalMediaStore` rejects symlinked target/parent and never leaks absolute `root` path in `Error`.
  - `tests/s3_codec.rs`: deterministic SigV4 `Authorization`, `x-amz-content-sha256`, `x-amz-date` headers for PUT/GET/HEAD/DELETE golden vectors, `parse_get` rejects tampered body whose SHA-256 differs from object digest, `S3Config` `Debug` redacts secret key.
- [ ] **Step 2: Run tests to verify they fail**
  - Run: `cargo +stable test --locked -p baskrel-media-store`
  - Expected: FAIL (crate/modules missing)
- [ ] **Step 3: Implement `baskrel-media-store` and register in root `Cargo.toml`**
- [ ] **Step 4: Run tests**
  - Run: `cargo +stable test --locked -p baskrel-media-store`
  - Expected: PASS
- [ ] **Step 5: Commit**
  - `git add Cargo.toml crates/baskrel-media-store && git commit -m "feat(media-store): add SQLx-free content-addressed storage, token retrieval, and sans-IO S3 codec"`

---

### Task 6: `baskrel-catalog` — Pure domain extensions for pricing, selling-unit bounds, Pick-N bundles & option add-ons

**Files:**
- Modify: `crates/baskrel-catalog/Cargo.toml` (add `baskrel-pricing`, `baskrel-values` — zero SQLx)
- Modify: `crates/baskrel-catalog/src/lib.rs` (add `#![forbid(unsafe_code)]`, declare `pricing`, `units`, `bundle`, `options`)
- Create: `crates/baskrel-catalog/src/pricing.rs`
- Create: `crates/baskrel-catalog/src/units.rs`
- Create: `crates/baskrel-catalog/src/bundle.rs`
- Create: `crates/baskrel-catalog/src/options.rs`
- Test: `crates/baskrel-catalog/tests/{pricing_units,bundles,options}.rs`

**Interfaces:**
- Consumes: `baskrel_pricing::SellingUnit`, `baskrel_values::{Money, Quantity}`
- Produces:
  - `#[non_exhaustive] pub enum CatalogError { InvalidPrice, CurrencyMismatch, InvalidBounds, InvalidQuantity, InvalidOverride, InvalidBundle, BundleSlotCount, DisallowedChild, ChildLimitExceeded, PartialBundleReturn, InvalidOptionGroup, MissingRequiredOption, InvalidOptionSelection, MissingAttachment, UnexpectedAttachment, DisallowedMediaType, Arithmetic }`
  - `pricing::OfferPrice<C>`: `new(regular: Money<C>, sale: Option<Money<C>>) -> Result<Self, CatalogError>`, `is_on_sale(&self) -> bool` (strictly `sale < regular`), `effective_price(&self) -> Money<C>`.
  - `units::OrderBounds<U>`: `new(selling_unit: SellingUnit<U>, min_thousandths: i64, max_thousandths: Option<i64>) -> Result<Self, CatalogError>`, `StaffOverride { pub actor: u64, pub reason: String, pub at_ms: i64 }`, `check_quantity(&self, qty: Quantity<U>, override_info: Option<&StaffOverride>) -> Result<CheckedQuantity<U>, CatalogError>`.
  - `bundle::{AllowedChild, BundleDefinition<C>, BundlePick, BundleSelection, BundleStockComponent, ExpandedBundle<C>}`: `expand_bundle(def, selection) -> Result<ExpandedBundle<C>, CatalogError>` (components sorted by `(location_id, variant_id)`), `validate_whole_bundle_return(original_thousandths: i64, remaining_thousandths: i64, requested_thousandths: i64) -> Result<(), CatalogError>`.
  - `options::{OptionScope, SelectionMode, OptionChoice, OptionGroup, ProductFeeOverride, AttachmentBinding, OptionSelection, ResolvedFeeAddon<C>, ResolvedOptions<C>}`: `resolve_options(groups, overrides, product_id, currency, selections) -> Result<ResolvedOptions<C>, CatalogError>` (only positive `fee_minor > 0` emitted in `fee_addons: Vec<ResolvedFeeAddon<C>>` for `baskrel-cart::Kind::Fee`).

- [ ] **Step 1: Write failing tests in `tests/{pricing_units,bundles,options}.rs`**
  - `pricing_units.rs`: `sale == regular` and `sale > regular` rejected; `sale < regular` reports `is_on_sale() == true` and returns sale price; `sale == None` returns regular price; `OrderBounds` enforces min/max/step; `StaffOverride` with empty reason or `actor == 0` rejected; valid override bypasses min/max/step while still rejecting wrong unit or `<= 0`.
  - `bundles.rs`: valid Pick-N with `min..=max` slots across multiple children expands sorted stock components scaled by `bundle_quantity`; below `min`, above `max`, disallowed child, self-referential parent child, duplicate pick, and `max_per_bundle` violations rejected; `validate_whole_bundle_return` accepts full return and rejects partial return or already-reduced remaining quantity.
  - `options.rs`: category group + per-product fee override (including overriding to `0` omits fee line); missing required group, single-vs-multi cardinality violations, duplicate choice IDs rejected; `requires_attachment = true` enforces non-zero digest and `allowed_media_types`; `requires_attachment = false` with attachment returns `UnexpectedAttachment`.
- [ ] **Step 2: Run tests to verify they fail**
  - Run: `cargo +stable test --locked -p baskrel-catalog`
  - Expected: FAIL (new modules missing)
- [ ] **Step 3: Implement `pricing.rs`, `units.rs`, `bundle.rs`, `options.rs` and update `Cargo.toml`/`src/lib.rs`**
  - Preserve existing `StockStatus`, `Availability`, `gallery`, and `recommendations` APIs unchanged.
- [ ] **Step 4: Run tests and example**
  - Run: `cargo +stable test --locked -p baskrel-catalog --all-targets && cargo +stable test --locked -p baskrel-catalog --example channel_availability`
  - Expected: PASS
- [ ] **Step 5: Commit**
  - `git add crates/baskrel-catalog && git commit -m "feat(catalog): add pricing, selling-unit bounds, pick-N bundle, and option add-on domain logic"`

---

### Task 7: `baskrel-inventory-postgres` & `baskrel-orders-postgres` — Atomic whole-bundle multi-component returns

**Files:**
- Modify: `crates/baskrel-inventory-postgres/src/edits.rs`, `src/lib.rs` (export `record_returns`)
- Create: `crates/baskrel-orders-postgres/migrations/0011_bundle_returns.sql`
- Modify: `crates/baskrel-orders-postgres/src/returns.rs`, `src/lib.rs` (export `BundleReturnReceipt`, `return_bundle_line`)
- Test: `crates/baskrel-inventory-postgres/tests/returns.rs`, `crates/baskrel-orders-postgres/tests/wave4_bundle_returns.rs`

**Interfaces:**
- Consumes: `baskrel_inventory::ReturnDisposition`, `baskrel_inventory_postgres::{Key, ReturnEdit, Receipt}`, `baskrel_orders_postgres::{Command, Currency, Error, load, load_stock_components, revisions::apply_locked}`
- Produces:
  - `baskrel_inventory_postgres::record_returns(tx: &mut Transaction<'_, Postgres>, key: &str, edits: &[ReturnEdit]) -> Result<Vec<Receipt<i64>>, Error>`
  - `baskrel_orders_postgres::BundleReturnReceipt { pub order_revision: i64, pub stock_revisions: Vec<(Key, i64)>, pub replayed: bool }`
  - `baskrel_orders_postgres::return_bundle_line<C, U>(tx: &mut Tx<'_>, id: i64, currency: C, key: &str, stock_revision: i64, disposition: ReturnDisposition, command: Command<C, U>, component_commands: &[(Key, i64)]) -> Result<BundleReturnReceipt, Error>`

**Contract invariants:**
- Existing Wave 1 `return_line` keeps its exact one-to-one contract and test untouched (preserving `0012-compatibility`).
- `baskrel_inventory_postgres::record_returns` rejects empty `edits` or duplicate `Key` or duplicate `command` IDs; acquires `lock_request(tx, key)` once and locks all component balances once in canonical sorted `Key` order; verifies `replayed` agrees across every edit (`Error::KeyConflict` on partial replay mismatch) and advances revisions sequentially `expected + 1 ..= expected + edits.len()`; transitions reservation to `State::Restocked` only when the final component leaves `remaining == None` with no discrepancy.
- `0011_bundle_returns.sql` adds `baskrel_orders.return_components (order_id, revision, request_key, location_id, variant_id, stock_revision, command_id, quantity_thousandths, disposition, PRIMARY KEY (order_id, revision, location_id, variant_id), UNIQUE (request_key, stock_revision))` referencing `baskrel_orders.returns (order_id, revision)`.
- `return_bundle_line` requires `Action::Return`, `stock_bearing == true`, `components.len() >= 1`, `quantity == original_line_quantity` and `order.remaining(line_id)? == original_line_quantity` (whole-bundle return only; partial rejected with `Error::Invalid` before mutation), exact `component_commands` match (every component `Key` present once, positive unique `command_id`), applies sorted `stock::record_returns`, records `baskrel_orders.returns` (with final `stock_revision`) + all `return_components` rows atomically, and checks full component-by-component replay equality (`request_key`, `disposition`, initial `stock_revision`, `command_id`, `quantity_thousandths`).

- [ ] **Step 1: Write failing tests**
  - `baskrel-inventory-postgres/tests/returns.rs`: `record_returns_applies_sorted_multi_component_atomically_and_replays`, `record_returns_rejects_partial_replay_and_rolls_back_all_on_bad_component`, `concurrent_bundle_returns_do_not_deadlock`.
  - `baskrel-orders-postgres/tests/wave4_bundle_returns.rs`: whole-bundle `Restock` (transitions to `Restocked` when last line), whole-bundle `Discard` and `Quarantine` (verify `blocks_reversal` and quarantined balance), standalone SKU + bundle sharing a child SKU returns cleanly leaving standalone unit captured, partial bundle return rejected before mutation, replay with altered `command_id` or `disposition` returns `Conflict`, Wave 1 `return_line` still rejects multi-component line.
- [ ] **Step 2: Run tests to verify they fail**
  - Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-inventory-postgres && RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --all-features`
  - Expected: FAIL (`record_returns`, `return_bundle_line` missing)
- [ ] **Step 3: Implement `record_returns`, `0011_bundle_returns.sql`, and `return_bundle_line`**
- [ ] **Step 4: Verify inventory + orders PG matrices (including `--no-default-features`)**
  - Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-inventory-postgres && RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --all-features && RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features`
  - Expected: PASS
- [ ] **Step 5: Commit**
  - `git add crates/baskrel-inventory-postgres crates/baskrel-orders-postgres && git commit -m "feat(orders-postgres): support atomic whole-bundle multi-component returns"`

---

### Task 8: `baskrel-catalog-postgres` — Catalog persistence, Pick-N bundles, option add-ons, attachment records & staff MCP CRUD

**Files:**
- Create: `crates/baskrel-catalog-postgres/Cargo.toml`
- Create: `crates/baskrel-catalog-postgres/migrations/0001_catalog.sql`
- Create: `crates/baskrel-catalog-postgres/src/lib.rs`
- Create: `crates/baskrel-catalog-postgres/src/products.rs`
- Create: `crates/baskrel-catalog-postgres/src/gallery_store.rs`
- Create: `crates/baskrel-catalog-postgres/src/bundles.rs`
- Create: `crates/baskrel-catalog-postgres/src/options_store.rs`
- Create: `crates/baskrel-catalog-postgres/src/mcp.rs` (`#[cfg(feature = "mcp")]`)
- Test: `crates/baskrel-catalog-postgres/tests/{catalog,bundles_and_options,mcp}.rs`

**Interfaces:**
- Consumes: `baskrel-catalog::{gallery::{Gallery, Edit, Photo}, pricing::OfferPrice, units::{OrderBounds, StaffOverride}, bundle::{BundleDefinition, BundleSelection, ExpandedBundle}, options::{OptionGroup, ProductFeeOverride, OptionSelection, ResolvedOptions}}`, `baskrel-media-store::MediaDigest`, `baskrel-pricing::SellingUnit`, `baskrel-values::{Money, Quantity}`, optional `baskrel-access` + `baskrel-mcp` (`feature = "mcp"`).
- Features: `default = []`, `mcp = ["dep:baskrel-access", "dep:baskrel-mcp"]`.
- Schema `baskrel_catalog`, ledger `_baskrel_catalog_migrations`, `#![forbid(unsafe_code)]`, `READ COMMITTED`, zero cross-schema FKs:
  - Tables: `products`, `variants` (enforcing `CHECK (sale_price_minor IS NULL OR (sale_price_minor >= 0 AND sale_price_minor < regular_price_minor))`), `taxonomy_terms`, `product_terms`, `product_upsells`, `product_galleries`, `product_gallery_photos`, `bundles`, `bundle_children`, `option_groups`, `option_choices`, `product_option_fee_overrides`, `order_line_attachments`, `unit_override_audit`.
- Produces:
  - `migrate`, `Error` (`#[non_exhaustive]`)
  - Optimistic-revision CRUD for products, variants (prices, shipping classes, selling-unit bounds), taxonomy terms/assignments, ordered upsell links (`load_upsell_links` feeding `baskrel_catalog::recommendations::upsells`), and galleries (`apply_gallery_edit` delegating straight to `baskrel_catalog::gallery::Gallery::apply`).
  - `check_and_audit_variant_quantity(tx, store, order_id, line_id, variant_id, qty, staff_override) -> Result<CheckedQuantity<String>, Error>` (persists append-only row in `unit_override_audit` only when override bypasses bounds!).
  - `upsert_bundle`, `load_bundle`, `expand_bundle_from_db`.
  - `upsert_option_group`, `upsert_product_fee_override`, `resolve_and_bind_options(tx, store, order_id, line_id, product_id, currency, selections, now_ms) -> Result<ResolvedOptions<[u8; 3]>, Error>` (stores conditional attachment metadata in `order_line_attachments` idempotently; conflict on altered digest/choice!).
  - `#[cfg(feature = "mcp")] pub mod mcp` with `CatalogPermission`, `CatalogCommand`, `CatalogSnapshot`, and `pub fn tools() -> Vec<baskrel_mcp::Tool<CatalogCommand, CatalogSnapshot>>`.

- [ ] **Step 1: Scaffold crate and write failing PostgreSQL tests**
  - `tests/catalog.rs`: product/variant optimistic-revision CRUD, `sale_price >= regular_price` rejected by DB check and API, `on_sale` strictly `<`, hidden/archived filtering, taxonomy attributes, ordered upsell selection, `apply_gallery_edit` optimistic revision and variant photo transfer, selling-unit override writes append-only `unit_override_audit`.
  - `tests/bundles_and_options.rs`: Pick-N bundle upsert/load/expand, option group category + product fee override (including zero override), conditional attachment binding persisted idempotently and rejected on conflict or missing attachment, `REPEATABLE READ` rejected, cross-store isolation.
  - `tests/mcp.rs` (`#![cfg(feature = "mcp")]`): grant-scoped discovery, product/bundle/option MCP tool execution, stale revision rejection, denied unauthorized profile.
- [ ] **Step 2: Run tests to verify they fail**
  - Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-catalog-postgres --all-features`
  - Expected: FAIL (unimplemented)
- [ ] **Step 3: Implement `0001_catalog.sql` and modules**
- [ ] **Step 4: Verify default and `mcp` feature matrices**
  - Run: `cargo +stable test --locked -p baskrel-catalog-postgres --no-default-features && RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-catalog-postgres --all-features && RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-catalog-postgres --no-default-features`
  - Expected: PASS
- [ ] **Step 5: Commit**
  - `git add crates/baskrel-catalog-postgres && git commit -m "feat(catalog-postgres): persist catalog, galleries, pick-N bundles, option add-ons, and MCP CRUD"`

---

### Task 9: Cross-crate Wave 4 integration proofs (`baskrel-pos-postgres` dev-dependencies only)

**Files:**
- Modify: `crates/baskrel-pos-postgres/Cargo.toml` (add `baskrel-coupons-postgres`, `baskrel-gift-cards-postgres`, `baskrel-catalog`, `baskrel-catalog-postgres`, `baskrel-media-store` strictly under `[dev-dependencies]`)
- Create: `crates/baskrel-pos-postgres/tests/wave4_ports.rs`

**Interfaces:**
- Consumes: `PgCouponUsageStore`, `PgGiftCardAllocator`, `baskrel-pos-postgres::checkout::{commit_sale, complete_partial_sale, abort_partial_sale, return_pos_line}`, `baskrel-catalog-postgres::{expand_bundle_from_db, resolve_and_bind_options}`, `baskrel-media-store::{MemoryMediaStore, RetrievalScope, SigningKey, RetrievalToken}`, `baskrel-orders-postgres::{save_stock_components, return_bundle_line}`.
- Produces: permanent automated proof that all Wave 4 crates compose with zero production coupling.

- [ ] **Step 1: Write comprehensive end-to-end tests in `crates/baskrel-pos-postgres/tests/wave4_ports.rs`**
  - `pos_checkout_with_persisted_coupon_and_parked_cart`: parked cart reserves 0 coupon usage slots; `commit_sale` with `PgCouponUsageStore` commits usage on full settlement, holds on partial settlement, releases on `abort_partial_sale`; concurrent usage-limit race across two registers lets strictly 1 sale win; tier-vs-manual precedence with `baskrel-coupons-postgres` chooses best single discount and tie-breaks to manual.
  - `pos_checkout_with_multi_card_gift_card_allocator`: 2-card split tender through `PgGiftCardAllocator` (`commit_sale` → `complete_partial_sale` → `return_pos_line` partial refund + retry verifying cumulative `refunded_minor` and replay parity; `abort_partial_sale` releases held multi-card holds cleanly).
  - `pick_n_bundle_web_and_pos_contention_and_whole_return`: Pick-N bundle expanded from `baskrel-catalog-postgres` yields 1 parent order line taxed under parent tax class with child SKUs in `line_stock_components`; concurrent web (`baskrel-orders-postgres`) and POS (`baskrel-pos-postgres`) checkouts competing for scarce child stock yield strictly 1 winner with zero partial holds; whole-bundle return via `return_bundle_line` atomically restocks all children while partial return is rejected.
  - `option_fee_addon_and_conditional_attachment_flow`: category option choice with product fee override emits `baskrel-cart::Kind::Fee` taxed under parent product treatment, validates upload through `MemoryMediaStore` + `RetrievalToken`, binds digest in `baskrel-catalog-postgres`, and quotes/persists cleanly in `baskrel-orders-postgres`.
- [ ] **Step 2: Run the Wave 4 integration test suite**
  - Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-pos-postgres --test wave4_ports`
  - Expected: PASS (debug any contract mismatch at the root cause if discovered)
- [ ] **Step 3: Commit**
  - `git add crates/baskrel-pos-postgres/Cargo.toml crates/baskrel-pos-postgres/tests/wave4_ports.rs && git commit -m "test(pos-postgres): prove Wave 4 coupon, gift-card, bundle, and option add-on composition"`

---

### Task 10: Release metadata (`docs/upgrades/0.44.0.json`, `README.md`), full verification gates & hygiene audit

**Files:**
- Modify: `docs/upgrades/0.44.0.json` (preserve every Wave 0–3 entry intact; append Wave 4 crates, added APIs, changed enums/structs, migrations, and update `summary` and `behavior.{prices,tax,stock,orders,reports}`)
- Modify: `README.md` (update crate count `48` → `51` in both locations; add rows/links for `baskrel-coupons-postgres`, `baskrel-catalog-postgres`, `baskrel-media-store`)

- [ ] **Step 1: Update `docs/upgrades/0.44.0.json` and `README.md`**
  - Document every new crate, additive migration (`baskrel-gift-cards-postgres` `0003`, `baskrel-orders-postgres` `0011`), new `#[non_exhaustive]` enums, `Card` redacted `Debug`, `return_bundle_line` vs one-to-one `return_line`, `PgCouponUsageStore`, `PgGiftCardAllocator`, `enqueue_gift_card_delivery`, and rollback limits (additive migrations cannot be automatically rolled back once multi-card/bundle rows exist).
- [ ] **Step 2: Run full CI-parity verification gates**
  - `python3 -I -B scripts/test_check_release.py`
  - `python3 -I -B scripts/check-release.py --base origin/main`
  - `python3 -I -B tools/guide-mcp/test_guide.py`
  - `python3 -I -B tools/guide-mcp/guide.py --export-public > /dev/null`
  - `python3 -I -B tools/guide-mcp/guide.py --internal < /dev/null`
  - `cargo +stable fmt --all -- --check`
  - `cargo +stable clippy --workspace --all-targets --locked -- -D warnings`
  - `cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings`
  - `cargo +stable test --workspace --locked`
  - `cargo +stable test --locked -p baskrel-gift-cards-postgres --no-default-features`
  - `cargo +stable test --locked -p baskrel-coupons-postgres --no-default-features`
  - `cargo +stable test --locked -p baskrel-catalog-postgres --no-default-features`
  - `cargo +stable test --locked -p baskrel-mcp --all-features`
  - `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh --workspace --all-features`
  - `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features`
  - `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-gift-cards-postgres --no-default-features`
  - `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-coupons-postgres --no-default-features`
  - `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-catalog-postgres --no-default-features`
  - `scripts/check-store.sh origin/main HEAD` (or exact Wave 3 baseline SHA if different)
  - Expected: ALL PASS (every PG matrix run completes within `< 180s`).
- [ ] **Step 3: Run zero-leakage hygiene scan across the Wave 4 diff**
  - Verify zero merchant-specific names, private repo links, real SKUs/customers/codes, credentials, plaintext bearer tokens in audit fixtures, or machine-local absolute paths anywhere in `git diff main...HEAD`.
- [ ] **Step 4: Commit**
  - `git add docs/upgrades/0.44.0.json README.md && git commit -m "docs(release): record Wave 4 crates, migrations, and APIs in 0.44.0"`
