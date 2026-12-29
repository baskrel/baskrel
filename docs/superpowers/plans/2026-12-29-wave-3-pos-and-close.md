# Wave 3 — Point of Sale, Register Sessions & Daily Close Reconciliation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver shared Wave 3→4 coupon-usage reservation and gift-card allocation traits (`baskrel-coupons`), a SQLx-free POS domain crate (`baskrel-pos`), a schema-isolated PostgreSQL POS adapter (`baskrel-pos-postgres`), register-scoped Z-close and variance evidence keys (`baskrel-evidence-postgres`), price-free `hide_prices` gift receipts (`baskrel-receipts`), and a register Z-close vs. daily completion/payment report reconciliation dataset contract (`baskrel-reports::close`).

**Architecture:** Pure domain rules and cross-wave persistence traits stay SQLx-free (`baskrel-coupons`, `baskrel-pos`, `baskrel-receipts`, `baskrel-reports`), while PostgreSQL persistence lives in opt-in adapters (`baskrel-pos-postgres` owning schema `baskrel_pos`, and `baskrel-evidence-postgres` adding migration `0002_register_close.sql`). POS counter checkout binds to `baskrel_coupons::usage::CouponUsageStore<Tx>` and `baskrel_coupons::allocation::GiftCardAllocator<Tx>` so Wave 4's `baskrel-coupons-postgres` and `baskrel-gift-cards-postgres` plug in cleanly without depending on `baskrel-pos`. All multi-adapter writes execute inside caller-managed `baskrel_postgres::transaction` calls under the canonical lock order and verify replay parity across every participating receipt.

**Tech Stack:** Rust `1.101.0` (`edition = "2024"`, `resolver = "3"`, `rust-version = "1.101"`), `serde 1`, `serde_json 1`, `sha2 0.11`, `sqlx 0.9` (PostgreSQL), `tokio 1`, `baskrel-postgres`, `baskrel-access`, `baskrel-cart`, `baskrel-coupons`, `baskrel-orders`, `baskrel-orders-postgres`, `baskrel-inventory`, `baskrel-inventory-postgres`, `baskrel-payments-postgres`, `baskrel-evidence-postgres`, `baskrel-receipts`, `baskrel-reports`.

**Spec:** `docs/superpowers/specs/2026-12-29-full-year-commerce-program-design.md` (§2, §3, §5, §6 Wave 3)

## Global Constraints

- Target latest stable Rust: `cargo +stable` (`1.101.0`, `edition = "2024"`, `resolver = "3"`, `rust-version = "1.101"`), `publish = false`, `license = "MIT"`, shared workspace version `0.44.0`.
- Pure domain crates (`baskrel-coupons`, `baskrel-pos`, `baskrel-receipts`, `baskrel-reports`) MUST remain SQLx-free; new crates (`baskrel-pos`, `baskrel-pos-postgres`) and already-forbidding crates (`baskrel-receipts`, `baskrel-reports`, `baskrel-evidence-postgres`) MUST declare `#![forbid(unsafe_code)]`.
- `baskrel-pos-postgres` owns PostgreSQL schema `baskrel_pos` and embedded migration ledger `_baskrel_pos_migrations`, participates in caller-managed `baskrel_postgres::transaction` under `READ COMMITTED`, and uses zero database triggers or stored procedures.
- Preserve optionality feature matrices (`baskrel-orders-postgres --no-default-features` and `baskrel-reports-postgres --no-default-features` must remain unaffected and pass PostgreSQL tests).
- Canonical lock order for transactions spanning adapters:
  1. Staff authority / passkey locks (`baskrel_access_postgres::run`, Decision 009) when executing protected staff commands;
  2. Order row (`baskrel_orders.orders`);
  3. Inventory reservation row (`baskrel_inventory.reservations`);
  4. Affected stock balances in sorted `(location_id, variant_id)` key order (`baskrel_inventory.balances`);
  5. Register session row (`baskrel_pos.sessions`);
  6. Coupon usage reservation (`CouponUsageStore`);
  7. Gift card allocations sorted by ascending `digest` (`GiftCardAllocator`);
  8. Payment authorization/capture (`baskrel_payments.events`);
  9. Document sequence (`baskrel_sequences`) when requested by the host;
  10. Mail outbox / search index.
- Every participating adapter returns a replay indicator (`replayed: bool`); multi-adapter POS commands MUST return `Error::Conflict` if participating receipts disagree.
- Register unlock (`OperatorShift`) records operator attribution only and NEVER confers continuing staff authority across handovers; every protected command checks current identity, active grants, and (for `Protection::Confirm`) exact transaction-bound approval per Decisions 007–010.
- Cancellation after physical capture is prohibited across all channels (Decision 006); post-capture POS reversals execute as verified physical return (`Action::Return` + `ReturnDisposition`) + refund with configurable tender priority.
- Parked and active counter baskets hold zero inventory reservations and consume zero coupon usage limits until checkout commit.
- POS rejects weighed/fractional scanning (whole-unit positive integers only) and POS-originated shipping or fee lines per Spec §2 Non-Goals; cash-drawer float and cash movements remain optional metadata.
- Never edit previously released or base-branch (`origin/main`) migration files; add `crates/baskrel-evidence-postgres/migrations/0002_register_close.sql` and `crates/baskrel-pos-postgres/migrations/0001_pos.sql`. Do NOT modify `baskrel-gift-cards-postgres` migrations in Wave 3 (multi-card schema expansion lands in Wave 4).
- Extensible error and input enums use `#[non_exhaustive]`; state, permission, tender-kind, movement-kind, and reconciliation-status enums remain exhaustive.
- Never print, persist, or include raw gift-card bearer secrets or PANs in trait DTOs, `Debug` output, logs, `sale_tenders`, or evidence records; store SHA-256 `digest: [u8; 32]` only.
- Zero merchant-specific names, private repository links, real SKUs/customers/codes, credentials, or developer local paths anywhere in code, migrations, tests, docs, or commit messages.
- Use TDD (failing test first → minimal implementation → refactor) and Conventional Commits (`feat: ...`, `fix: ...`, `docs: ...`).
- Keep full Baskrel test runtime strictly under 3 minutes.

## Review Focus

1. **Cross-operator handover authority leakage:** Operator A unlocking a register, then Operator B attempting a manual discount override, tender reclassification, post-close variance, or return using Operator A's shift record must fail closed unless a fresh `baskrel_access::Authorized<PosCommand>` matches the current actor, store, active grants, and exact command target/revision/amount. (Pinned in Task 5 & Task 6.)
2. **Mixed-tender cash rounding & zero-collected cash edge case:** Under `CashRoundingPolicy::NearestIncrement { increment_minor: 5 }`, a mixed card (`500`) + cash sale on `1003` gross must keep `order.totals().gross == 1003`, apply exact `503` to the order ledger, collect `505` in the drawer with `cash_rounding_delta_minor == 2`; a card-only or gift-card-only `1002` sale must yield `cash_rounding_delta_minor == 0`; and a `2`¢ cash-only sale rounding to `0`¢ collected must still settle the order's exact `2`¢ without underflow, overflow, or phantom balance due. (Pinned in Task 5 & Task 6.)
3. **Partial split-tender failure recovery & cross-session attribution:** When tender #1 succeeds (`4000` cash/external) and tender #2 fails (`6000` declined) leaving the order `Open` with held inventory, held gift cards, and reserved coupon usage: (a) aborting must execute `Action::Cancel` before `Action::Payment(Refund)` (never hitting `PaymentError::ExcessRefund`) and release inventory/gift-card/coupon holds; (b) completing tender #2 in a subsequent session after session #1 closed must attribute tender #1 to session #1 and tender #2 to session #2 without mutating session #1's archived Z-close. (Pinned in Task 6.)
4. **DST/midnight rollover & immutable archived Z-close with post-close adjustments:** A session opened before a 23-hour spring-forward or 25-hour fall-back DST transition must flag `is_overdue == true` on local calendar day rollover (`opened_local_day != current_local_day`) even when `< 86_400_000` ms elapsed; a post-close return or variance against a closed session must append to `post_close_variances` (and `Key::RegisterVariance` in `baskrel-evidence-postgres`) without mutating the archived `Key::RegisterClose` bytes, causing `reconcile_day` to report `ReconciliationStatus::Discrepancy`. (Pinned in Task 3, Task 4, Task 5 & Task 6.)
5. **Bearer digest redaction, sorted multi-card locking & price-free gift receipts:** `Debug` formatting on `GiftCardAllocationItem`, `GiftCardRefundItem`, `GiftCardItemReceipt`, `GiftCardRefundReceipt`, and `TenderSplitEntry` must redact `digest` bytes; `GiftCardAllocationRequest::validate` must reject duplicate/zero digests and callers/adapters must lock cards in ascending `digest` order to prevent `[B, A]` vs `[A, B]` deadlocks; `baskrel-receipts` with `hide_prices: true` must still reject unbalanced snapshots and must emit zero currency symbols, unit prices, regular comparisons, line amounts, subtotals, adjustments, totals, tenders, or change. (Pinned in Task 1, Task 2 & Task 6.)

---

### Task 1: Shared Wave 3→4 Coupon-Usage Reservation & Gift-Card Allocation Traits (`baskrel-coupons`)

**Files:**
- Create: `crates/baskrel-coupons/src/usage.rs`
- Create: `crates/baskrel-coupons/src/allocation.rs`
- Modify: `crates/baskrel-coupons/src/lib.rs`
- Create: `crates/baskrel-coupons/tests/ports.rs`

**Interfaces:**
- Consumes: existing `baskrel_coupons::State` (`Held | Captured | Released`) and `std::future::Future` (Rust 2024 prelude; zero new dependencies in `crates/baskrel-coupons/Cargo.toml`).
- Produces:
  - `baskrel_coupons::usage`:
    - `pub enum UsageState { Reserved, Committed, Released }`
    - `#[non_exhaustive] pub enum UsageError { Invalid, Conflict, UsageLimitExceeded, CustomerRequired, Expired, RuleChanged, Missing, Unavailable, Storage(String) }` (`Display`, `std::error::Error`)
    - `pub struct CouponUsageRequest { pub store: u64, pub order_id: u64, pub coupon_id: u64, pub customer_id: Option<u64>, pub expected_rule_revision: Option<u64>, pub request_key: String, pub at_ms: i64 }` with `pub fn validate(&self) -> Result<(), UsageError>`
    - `pub struct CouponUsageTransition { pub store: u64, pub order_id: u64, pub coupon_id: u64, pub request_key: String, pub at_ms: i64 }` with `pub fn validate(&self) -> Result<(), UsageError>`
    - `pub struct CouponUsageReceipt { pub coupon_id: u64, pub state: UsageState, pub replayed: bool }`
    - `pub trait CouponUsageStore<Tx>`:
      - `fn reserve_usage(&self, tx: &mut Tx, request: &CouponUsageRequest) -> impl Future<Output = Result<CouponUsageReceipt, UsageError>> + Send;`
      - `fn commit_usage(&self, tx: &mut Tx, transition: &CouponUsageTransition) -> impl Future<Output = Result<CouponUsageReceipt, UsageError>> + Send;`
      - `fn release_usage(&self, tx: &mut Tx, transition: &CouponUsageTransition) -> impl Future<Output = Result<CouponUsageReceipt, UsageError>> + Send;`
      - `fn load_usage(&self, tx: &mut Tx, store: u64, order_id: u64) -> impl Future<Output = Result<Option<CouponUsageReceipt>, UsageError>> + Send;`
    - `pub struct DenyAllCouponUsage;` (fail-closed `impl<Tx: Send> CouponUsageStore<Tx>` returning `Err(UsageError::Unavailable)` for reserve/commit/release and `Ok(None)` for `load_usage` so unconfigured callers fail closed on coupon checkout).
  - `baskrel_coupons::allocation`:
    - `#[non_exhaustive] pub enum AllocationError { Invalid, Conflict, Insufficient, Expired, Missing, DuplicateCard, CurrencyMismatch, Unavailable, Storage(String) }` (`Display`, `std::error::Error`)
    - `pub struct GiftCardAllocationItem { pub digest: [u8; 32], pub amount_minor: i64 }` (custom `Debug` printing `"<redacted>"` for `digest`)
    - `pub struct GiftCardAllocationRequest { pub store: u64, pub order_id: u64, pub currency: [u8; 3], pub request_key: String, pub items: Vec<GiftCardAllocationItem>, pub at_ms: i64 }` with `pub fn validate(&self) -> Result<(), AllocationError>` and `pub fn sorted_items(&self) -> Result<Vec<GiftCardAllocationItem>, AllocationError>` (returns items sorted ascending by `digest`, rejecting empty list, duplicate/zero digests, non-positive amounts, overflow, zero `store`/`order_id`, invalid uppercase ASCII currency, blank/control/oversized `request_key`, `at_ms <= 0`)
    - `pub struct GiftCardAllocationTransition { pub store: u64, pub order_id: u64, pub currency: [u8; 3], pub request_key: String, pub items: Vec<GiftCardAllocationItem>, pub at_ms: i64 }` with `pub fn validate(&self) -> Result<(), AllocationError>`
    - `pub struct GiftCardRefundItem { pub digest: [u8; 32], pub refund_id: u64, pub amount_minor: i64 }` (custom `Debug` redacting `digest`)
    - `pub struct GiftCardRefundRequest { pub store: u64, pub order_id: u64, pub currency: [u8; 3], pub request_key: String, pub item: GiftCardRefundItem, pub at_ms: i64 }` with `pub fn validate(&self) -> Result<(), AllocationError>`
    - `pub struct GiftCardItemReceipt { pub card_id: u64, pub digest: [u8; 32], pub amount_minor: i64, pub state: State, pub balance_minor: i64, pub available_minor: i64, pub replayed: bool }` (custom `Debug` redacting `digest`)
    - `pub struct GiftCardAllocationReceipt { pub allocations: Vec<GiftCardItemReceipt>, pub replayed: bool }`
    - `pub struct GiftCardRefundReceipt { pub card_id: u64, pub digest: [u8; 32], pub refund_id: u64, pub refunded_minor: i64, pub balance_minor: i64, pub available_minor: i64, pub replayed: bool }` (custom `Debug` redacting `digest`)
    - `pub trait GiftCardAllocator<Tx>`:
      - `fn reserve_allocations(&self, tx: &mut Tx, request: &GiftCardAllocationRequest) -> impl Future<Output = Result<GiftCardAllocationReceipt, AllocationError>> + Send;`
      - `fn capture_allocations(&self, tx: &mut Tx, transition: &GiftCardAllocationTransition) -> impl Future<Output = Result<GiftCardAllocationReceipt, AllocationError>> + Send;`
      - `fn release_allocations(&self, tx: &mut Tx, transition: &GiftCardAllocationTransition) -> impl Future<Output = Result<GiftCardAllocationReceipt, AllocationError>> + Send;`
      - `fn refund_allocation(&self, tx: &mut Tx, request: &GiftCardRefundRequest) -> impl Future<Output = Result<GiftCardRefundReceipt, AllocationError>> + Send;`
      - `fn load_allocations(&self, tx: &mut Tx, store: u64, order_id: u64) -> impl Future<Output = Result<Option<GiftCardAllocationReceipt>, AllocationError>> + Send;`
    - `pub struct DenyAllGiftCardAllocator;` (fail-closed `impl<Tx: Send> GiftCardAllocator<Tx>` returning `Err(AllocationError::Unavailable)` on mutations and `Ok(None)` on `load_allocations`).

- [ ] **Step 1: Write failing tests in `crates/baskrel-coupons/tests/ports.rs`**

Add unit/integration tests (using `std::task::Context` / `futures`-free minimal block-on helper or sync-ready `poll` helper — zero `tokio` dev-dep needed in `baskrel-coupons`):
- `coupon_usage_request_validation_and_deny_all_defaults`:
  - Rejects `store == 0`, `order_id == 0`, `coupon_id == 0`, `customer_id == Some(0)`, `expected_rule_revision == Some(0)`, blank/whitespace/control/`> 128`-byte `request_key`, and `at_ms <= 0`.
  - Accepts valid guest (`customer_id: None`) and customer (`customer_id: Some(9)`) requests.
  - Asserts `DenyAllCouponUsage` returns `Err(UsageError::Unavailable)` on `reserve_usage`, `commit_usage`, `release_usage`, and `Ok(None)` on `load_usage`.
- `gift_card_allocation_validates_sorts_dedups_and_redacts_debug`:
  - Rejects empty `items`, zero digest `[0u8; 32]`, duplicate digest, `amount_minor <= 0`, `i64::MAX` + `1` overflow, lowercase currency `*b"cad"`, blank `request_key`, `store == 0`, `order_id == 0`, `at_ms <= 0`.
  - Supplies `[digest_b, digest_a]` where `digest_a < digest_b` and asserts `sorted_items()` returns `[digest_a, digest_b]`.
  - Formats `GiftCardAllocationItem`, `GiftCardRefundItem`, `GiftCardItemReceipt`, and `GiftCardRefundReceipt` with `{:?}` and asserts the output contains `"<redacted>"` and does NOT contain any hex/decimal byte run of the test digest `[0xab; 32]`.
  - Asserts `DenyAllGiftCardAllocator` returns `Err(AllocationError::Unavailable)` on reserve/capture/release/refund and `Ok(None)` on `load_allocations`.
- `in_memory_fakes_implement_full_lifecycle_and_replay`:
  - Implements minimal in-memory `CouponUsageStore<FakeTx>` and `GiftCardAllocator<FakeTx>` fakes in the test module to prove the RPITIT trait signatures compose cleanly with caller-owned mutable `tx`, supporting reserve → commit/capture, reserve → release (no reopen), duplicate exact retry (`replayed: true`), conflict on changed amount, and partial refund bounded by captured amount.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo +stable test --locked -p baskrel-coupons --test ports`
Expected: FAIL (missing modules `usage` and `allocation`).

- [ ] **Step 3: Implement `usage.rs`, `allocation.rs`, and re-export from `crates/baskrel-coupons/src/lib.rs`**

- Add `pub mod usage;` and `pub mod allocation;` to `crates/baskrel-coupons/src/lib.rs`.
- Keep all validation deterministic and free of panics; validate `request_key` as `1..=128` trimmed bytes with no control characters.
- Document on `CouponUsageStore` that callers MUST NOT call `reserve_usage` for parked or abandoned carts (reserve at order acceptance only, commit on completion, release on cancel/payment failure).
- Document on `GiftCardAllocator` that implementations MUST lock cards in ascending `digest` order (via `sorted_items()`) and preserve `store`/`currency` isolation.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo +stable test --locked -p baskrel-coupons`
Expected: PASS (all existing `cards`, `coupons`, `refund` tests plus new `ports` tests).

- [ ] **Step 5: Commit Task 1**

```bash
git add crates/baskrel-coupons/src/lib.rs crates/baskrel-coupons/src/usage.rs crates/baskrel-coupons/src/allocation.rs crates/baskrel-coupons/tests/ports.rs
git commit -m "feat(coupons): define shared Wave 3-4 coupon usage and gift-card allocation traits"
```

---

### Task 2: Price-Free Gift-Receipt Mode (`baskrel-receipts`)

**Files:**
- Modify: `crates/baskrel-receipts/src/lib.rs`
- Modify: `crates/baskrel-receipts/src/html.rs`
- Modify: `crates/baskrel-receipts/tests/thermal.rs`

**Interfaces:**
- Consumes: existing `Template`, `Snapshot`, `Item`, `Amount`, `Error`.
- Produces: `Template` adds `#[serde(default, skip_serializing_if = "std::ops::Not::not")] pub hide_prices: bool`.

- [ ] **Step 1: Write failing tests in `crates/baskrel-receipts/tests/thermal.rs`**

Add tests:
- `gift_receipt_hides_all_prices_and_keeps_validation_and_json_compat`:
  - Deserializes a legacy `0.43.0` JSON `Template` lacking `hide_prices` and asserts `hide_prices == false` and re-serializing omits `"hide_prices"`.
  - Sets `style.hide_prices = true`, `style.show_comparison = true`, `sale.items[0].regular_amount = Some(500)`.
  - Calls `fragment(&sale, &style, false)` and `render(&sale, &style, true)`:
    - Asserts root contains `wr-gift`.
    - Asserts item labels (`"Pair"`, `"Loose"`) and quantities (`"2"`, `"0.294 kg"`), merchant, reference, datetime, header, footer, and (when `copy == true`) `copy_label` are present.
    - Asserts NO price, currency symbol, comparison, subtotal, adjustment, total, tender, or change appears (`"$"` absent, `"220"`/`"2.20"`/`"4.40"`/`"5.00"`/`"18.99"`/`"/kg"`/`"5.58"`/`"9.98"`/`"0.50"`/`"10.48"`/`"3.00"`/`"8.00"`/`"0.52"`/`"Tax"`/`"Credit"`/`"Cash"`/`"Change"`/`"<del>"` all absent).
  - Mutates `sale.items[0].amount += 1` (unbalanced) and asserts `fragment(&sale, &style, false)` still returns `Err(Error::Unbalanced)`.
  - Verifies `hide_prices = true` still escapes HTML injection in header/item label and rejects unsafe `logo` paths.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo +stable test --locked -p baskrel-receipts`
Expected: FAIL (missing `Template.hide_prices`).

- [ ] **Step 3: Implement `Template.hide_prices` in `crates/baskrel-receipts/src/lib.rs` and `src/html.rs`**

- Add `#[serde(default, skip_serializing_if = "std::ops::Not::not")] pub hide_prices: bool` to `Template`.
- In `html::fragment`:
  - Keep `t.validate()?` and `s.validate()?` unconditionally.
  - Append `" wr-gift"` to the root class list only when `t.hide_prices` is true (leaving `hide_prices == false` byte-identical to prior output).
  - When `t.hide_prices` is true: render each item as `<div class="wr-item"><div class="wr-pair"><bdi>{label}</bdi><span>{quantity}</span></div></div>` (no `unit_price`, no `unit_suffix`, no `regular_amount`, no `amount`), and omit the subtotal/adjustments/total and tenders/change `<div class="wr-block">` sections entirely.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo +stable test --locked -p baskrel-receipts`
Expected: PASS.

- [ ] **Step 5: Commit Task 2**

```bash
git add crates/baskrel-receipts/src/lib.rs crates/baskrel-receipts/src/html.rs crates/baskrel-receipts/tests/thermal.rs
git commit -m "feat(receipts): add price-free hide_prices gift-receipt mode"
```

---

### Task 3: Register-Scoped Z-Close & Variance Evidence Keys (`baskrel-evidence-postgres`)

**Files:**
- Create: `crates/baskrel-evidence-postgres/migrations/0002_register_close.sql`
- Modify: `crates/baskrel-evidence-postgres/src/lib.rs`
- Modify: `crates/baskrel-evidence-postgres/tests/archive.rs`

**Interfaces:**
- Consumes: existing `baskrel_evidence.records` from `0001_evidence.sql` (untouched!).
- Produces:
  - `baskrel_evidence_postgres::Key::RegisterClose { store: u64, register: u64, report: &'a str, session: u64 }` (`kind = "register_close"`, `subject = "{register}:{report}"`, `event = "{session}"`).
  - `baskrel_evidence_postgres::Key::RegisterVariance { store: u64, register: u64, session: u64, variance: u64 }` (`kind = "register_variance"`, `subject = "{register}:{session}"`, `event = "{variance}"`).

- [ ] **Step 1: Write failing PostgreSQL tests in `crates/baskrel-evidence-postgres/tests/archive.rs`**

Add `#[ignore = "requires disposable PostgreSQL"]` tests:
- `register_close_and_variance_coexist_with_business_day_close_and_remain_immutable`:
  - Inserts `Key::Close { store: 2, report: "sales", day: "2026-11-01" }` and `Key::RegisterClose { store: 2, register: 1, report: "sales", session: 10 }` and asserts both load independently with exact original bytes.
  - Re-inserts the same `RegisterClose` with a different actor/bytes and asserts `Err(Error::Conflict)` without overwriting the original record.
  - Inserts `Key::RegisterVariance { store: 2, register: 1, session: 10, variance: 1 }` and asserts the archived `RegisterClose` bytes remain byte-identical while the variance loads independently.
  - Tampers with `kind` / `subject` / `event_key` in SQL and asserts `load` returns `Err(Error::Corrupt)`.
- `register_keys_reject_invalid_identifiers`:
  - Rejects `register == 0`, `session == 0`, `variance == 0`, `store == 0`, `register == u64::MAX`, empty report, uppercase report `"Sales"`, report with `:` or `/` or length `81`.
- `upgrade_from_0001_preserves_existing_close_and_credit_records`:
  - Applies only `0001_evidence.sql` on a fresh schema check (or runs `migrate` before/after inserting `close`/`credit` — if reusing `0001` SQL directly via `include_str!`, asserts existing `close` and `credit` rows survive `0002_register_close.sql` and pass checksum verification).

- [ ] **Step 2: Run PostgreSQL tests to verify they fail**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-evidence-postgres`
Expected: FAIL (missing `Key::RegisterClose` / `Key::RegisterVariance`).

- [ ] **Step 3: Add `0002_register_close.sql` and extend `Key::scope` in `crates/baskrel-evidence-postgres/src/lib.rs`**

- `crates/baskrel-evidence-postgres/migrations/0002_register_close.sql` (zero triggers/procedures, never editing `0001_evidence.sql`):
  - Drops `records_kind_check` and `records_event_key_check` on `baskrel_evidence.records`.
  - Adds `CHECK (kind IN ('close', 'credit', 'register_close', 'register_variance'))` and `CHECK (octet_length(event_key) BETWEEN 1 AND 64)`.
- In `crates/baskrel-evidence-postgres/src/lib.rs`:
  - Change internal `Scope.subject` from `&'a str` to `std::borrow::Cow<'a, str>` (no public signature change).
  - Add `RegisterClose { store, register, report, session }` and `RegisterVariance { store, register, session, variance }` to `Key<'a>`, validating all IDs via `positive()` and `report` with the exact same `1..=80` `report_char` predicate as `Key::Close`.
  - Keep `Scope::checksum` hashing `self.kind`, `self.subject.as_bytes()`, `self.event.as_bytes()` unchanged so domain separation is automatic and `0001` checksums remain identical.

- [ ] **Step 4: Run PostgreSQL tests to verify they pass**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-evidence-postgres`
Expected: PASS.

- [ ] **Step 5: Commit Task 3**

```bash
git add crates/baskrel-evidence-postgres/migrations/0002_register_close.sql crates/baskrel-evidence-postgres/src/lib.rs crates/baskrel-evidence-postgres/tests/archive.rs
git commit -m "feat(evidence): add register-scoped Z-close and variance keys"
```

---

### Task 4: Register Z-Close vs. Daily Completion Reconciliation Dataset Contract (`baskrel-reports`)

**Files:**
- Modify: `crates/baskrel-reports/src/close.rs`
- Create: `crates/baskrel-reports/src/close/reconcile.rs`
- Modify: `crates/baskrel-reports/tests/close.rs`

**Interfaces:**
- Consumes: `baskrel_reports::{Cell, Column, Error, Fact, Kind, Result, Schema}`.
- Produces (re-exported from `baskrel_reports::close`):
  - `pub struct TenderBucketTotal { pub tender_code: String, pub captures_minor: i64, pub refunds_minor: i64, pub net_minor: i64 }` (exact-penny order-ledger settled totals; cash rounding delta tracked separately).
  - `pub struct RegisterCloseSummary { pub store: u64, pub register_id: u64, pub session_id: u64, pub currency: String, pub local_day: String, pub start_ms: i64, pub end_ms: i64, pub gross_sales_minor: i64, pub refunds_minor: i64, pub cash_rounding_delta_minor: i64, pub expected_cash_minor: i64, pub counted_cash_minor: Option<i64>, pub cash_variance_minor: Option<i64>, pub post_close_variance_minor: i64, pub tenders: Vec<TenderBucketTotal>, pub z_close_fingerprint: [u8; 32] }`
  - `pub struct DailyCompletionSummary { pub store: u64, pub currency: String, pub day: String, pub start_ms: i64, pub end_ms: i64, pub gross_completed_minor: i64, pub refunds_minor: i64, pub tenders: Vec<TenderBucketTotal> }`
  - `pub struct TenderReconciliationRow { pub tender_code: String, pub z_close_net_minor: i64, pub daily_report_net_minor: i64, pub delta_minor: i64 }`
  - `pub enum ReconciliationStatus { Balanced, Discrepancy }`
  - `pub struct ReconciliationDataset { pub store: u64, pub currency: String, pub day: String, pub session_count: usize, pub z_close_gross_minor: i64, pub daily_gross_minor: i64, pub gross_delta_minor: i64, pub z_close_refunds_minor: i64, pub daily_refunds_minor: i64, pub refunds_delta_minor: i64, pub cash_rounding_delta_minor: i64, pub drawer_variance_minor: i64, pub post_close_variance_minor: i64, pub tenders: Vec<TenderReconciliationRow>, pub status: ReconciliationStatus }`
  - `pub fn reconcile_day(z_closes: &[RegisterCloseSummary], daily: &DailyCompletionSummary) -> Result<ReconciliationDataset>`
  - `impl ReconciliationDataset { pub fn report_schema() -> Result<Schema>; pub fn to_report_facts(&self) -> Vec<Fact>; }`

- [ ] **Step 1: Write failing tests in `crates/baskrel-reports/tests/close.rs`**

Add tests:
- `reconcile_day_balances_multi_register_with_cash_rounding_delta`:
  - Two register sessions totaling gross `15003`, refunds `500`, cash rounding delta `+2` (cash drawer expected reflects rounding; `TenderBucketTotal` carries exact-penny order-ledger net), zero drawer variance, zero post-close variance, matching `DailyCompletionSummary` (`gross_completed_minor: 15003`, `refunds_minor: 500`, matching tender nets).
  - Asserts `status == ReconciliationStatus::Balanced`, `session_count == 2`, `cash_rounding_delta_minor == 2`, sorted `tenders` rows with `delta_minor == 0`.
  - Runs `ReconciliationDataset::report_schema().unwrap().run(...)` over `to_report_facts()` and verifies exact additive table totals.
- `reconcile_day_flags_tender_gross_drawer_and_post_close_discrepancies`:
  - Tests 4 separate cases yielding `ReconciliationStatus::Discrepancy`: (a) gross mismatch, (b) tender-only reclassification mismatch (`z_close` cash vs card shifted relative to daily report while gross matches), (c) non-zero drawer `cash_variance_minor`, and (d) non-zero `post_close_variance_minor`.
- `reconcile_day_rejects_invalid_or_mismatched_inputs`:
  - Rejects mismatched `store`, mismatched `currency`, duplicate `session_id`, invalid `end_ms <= start_ms`, mismatched `captures - refunds != net`, duplicate `tender_code` within one summary, mismatched `counted_cash_minor - expected_cash_minor != cash_variance_minor`, `counted_cash_minor: None` with `cash_variance_minor: Some(...)`, and `i64::MAX` overflow (`Error::Overflow`).

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo +stable test --locked -p baskrel-reports --test close`
Expected: FAIL (missing reconciliation types and `reconcile_day`).

- [ ] **Step 3: Implement `crates/baskrel-reports/src/close/reconcile.rs` and re-export in `src/close.rs`**

- Derive `Clone, Debug, PartialEq, Eq, Serialize, Deserialize` (with `#[serde(deny_unknown_fields)]`) on the summary/dataset DTOs so they serialize deterministically into `Review::prepare`.
- Validate `tender_code` as non-empty ASCII `[a-z0-9_-]` (`<= 32` bytes) and `local_day`/`day` non-empty trimmed (`<= 16` bytes); use `BTreeMap` for deterministic tender ordering and `checked_add`/`checked_sub` returning `Error::Overflow`.
- `report_schema()` defines dataset `"register_close_reconciliation"` with additive columns `tender_code` (`Text`), `z_close_net_minor` (`Cents`), `daily_report_net_minor` (`Cents`), `delta_minor` (`Cents`).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo +stable test --locked -p baskrel-reports`
Expected: PASS.

- [ ] **Step 5: Commit Task 4**

```bash
git add crates/baskrel-reports/src/close.rs crates/baskrel-reports/src/close/reconcile.rs crates/baskrel-reports/tests/close.rs
git commit -m "feat(reports): add register Z-close vs daily completion reconciliation dataset"
```

---

### Task 5: Pure Domain Crate `baskrel-pos`

**Files:**
- Modify: `Cargo.toml` (add `"crates/baskrel-pos"` to `[workspace].members`)
- Create: `crates/baskrel-pos/Cargo.toml`
- Create: `crates/baskrel-pos/src/lib.rs`
- Create: `crates/baskrel-pos/src/session.rs`
- Create: `crates/baskrel-pos/src/authority.rs`
- Create: `crates/baskrel-pos/src/basket.rs`
- Create: `crates/baskrel-pos/src/tender.rs`
- Create: `crates/baskrel-pos/tests/session.rs`
- Create: `crates/baskrel-pos/tests/authority.rs`
- Create: `crates/baskrel-pos/tests/basket.rs`
- Create: `crates/baskrel-pos/tests/tender.rs`

**Interfaces:**
- Consumes: `baskrel-access`, `baskrel-cart`, `baskrel-coupons`, `baskrel-orders`, `baskrel-tax`, `baskrel-values`, `serde`, `serde_json` (SQLx-free, `#![forbid(unsafe_code)]`).
- Produces:
  - `baskrel_pos::Error` (`#[non_exhaustive]`: `Invalid`, `InvalidState`, `Stale`, `Unauthorized`, `DiscountConflict`, `NotDiscountable`, `UnsupportedLine`, `InvalidTender`, `InsufficientTender`, `OverTender`, `NotReclassifiable`, `InsufficientRefundable`, `Cart(baskrel_cart::Error)`, `Coupon(baskrel_coupons::Error)`, `Arithmetic(baskrel_values::ArithmeticError)`).
  - `baskrel_pos::session`:
    - `RegisterConfig`, `SessionStatus` (`Open | Closed`), `CashMovementKind` (`FloatOpen | CashIn | CashDrop | CashOut`), `CashMovement`, `SessionCloseSummary`, `PostCloseVariance`, `RegisterSession`:
      - `RegisterSession::open(id: u64, config: &RegisterConfig, actor: u64, at_ms: i64, local_day: String, opening_float_minor: Option<i64>) -> Result<Self, Error>`
      - `RegisterSession::record_movement(&mut self, expected_revision: u64, movement: CashMovement) -> Result<(), Error>`
      - `RegisterSession::apply_cash_sale(&mut self, net_cash_collected_minor: i64) -> Result<(), Error>` (adds cash received minus change, already including cash rounding delta; rejects closed session and overflow)
      - `RegisterSession::apply_cash_refund(&mut self, cash_refund_minor: i64) -> Result<(), Error>` (rejects closed session and overflow)
      - `RegisterSession::is_overdue(&self, current_local_day: &str, now_ms: i64, overdue_after_ms: i64) -> bool` (`current_local_day != self.opened_local_day || now_ms.saturating_sub(self.opened_at_ms) >= overdue_after_ms`)
      - `RegisterSession::close(&mut self, expected_revision: u64, actor: u64, at_ms: i64, closed_local_day: String, counted_cash_minor: Option<i64>, closing_note: Option<String>) -> Result<SessionCloseSummary, Error>`
  - `baskrel_pos::authority`:
    - `PosPermission` (`OpenSession | CloseSession | ParkBasket | LookupItem | Checkout | ApplyCashierCoupon | RecordCashMovement | ManualDiscountOverride | TenderReclassify | ProcessReturn | RecordPostCloseVariance`) implementing `baskrel_access::Permission` (`Protection::Confirm` on `ManualDiscountOverride`, `TenderReclassify`, `ProcessReturn`, `RecordPostCloseVariance`; `Protection::Routine` on the rest).
    - `PosCommand` (`#[derive(Clone, Debug, PartialEq, Eq)]` carrying `store`, `register_id`, `session_id`, `expected_revision`, `order_id`, `amount_minor` for every effect-bearing action) implementing `baskrel_access::Operation<Permission = PosPermission>` (strict `store == actor.store` scope check).
    - `OperatorShift { pub store: u64, pub register_id: u64, pub session_id: u64, pub operator_person: u64, pub started_at_ms: i64, pub ended_at_ms: Option<i64> }` (attribution only; `pub fn verify_authorized_actor(actor: baskrel_access::Actor, command: &PosCommand) -> Result<(), Error>` checks `actor.store == command.store()`).
  - `baskrel_pos::basket`:
    - `BasketStatus` (`Active | Parked | Committed | Discarded`)
    - `CatalogLookupItem`, `pub trait BarcodeLookup { fn lookup(&self, store: u64, code: &str) -> Result<Option<CatalogLookupItem>, Error>; }`
    - `DiscountTarget` (`Line { line_id: u64 } | Cart`), `ManualDiscountOverride { pub target: DiscountTarget, pub amount_minor: i64, pub reason: String, pub authorized_by: u64, pub at_ms: i64 }`
    - `BasketLineKind` (`Catalog { ... } | Custom { sku, label, unit_price_minor, tax_class, discountable, returnable, unit_id }`), `BasketLine` (whole-unit `quantity_units: u32 >= 1` only; no shipping/fee variants)
    - `LineTextMetadata { pub line_id: u64, pub description: String, pub sku: String, pub label: String }`
    - `CounterBasket` (with `add_line`, `remove_line`, `park`, `resume`, `set_coupon`, `set_manual_override`, `clear_promotion`, `discard`)
    - `PosQuote<C, U> { pub cart_quote: baskrel_cart::Quote<C, U>, pub applied_coupon_id: Option<u64>, pub applied_override: Option<ManualDiscountOverride>, pub line_metadata: Vec<LineTextMetadata> }`
    - `pub fn quote_basket<'a, C: Copy + Eq, U: Copy + Eq + From<i64>>(basket: &CounterBasket, currency: C, rounding: RoundAt, mut treatments: impl FnMut(&str) -> Result<Treatment<'a>, Error>, coupon: Option<(&baskrel_coupons::Rule<C>, &baskrel_coupons::Context<'_, C>)>) -> Result<PosQuote<C, U>, Error>`
  - `baskrel_pos::tender`:
    - `TenderKind` (`Cash | ExternalTerminal | GiftCard | Promo | ManualOther`)
    - `TenderSpec { pub code: String, pub kind: TenderKind, pub label: String, pub accepts_change: bool, pub cash_rounding_eligible: bool, pub reclassifiable: bool, pub refund_priority: u16, pub enabled: bool }`
    - `TenderCatalog` (validated unique codes; `cash_rounding_eligible` and `accepts_change` restricted to `TenderKind::Cash`; `reclassifiable` restricted to `Cash | ExternalTerminal | ManualOther`)
    - `CashRoundingPolicy` (`Exact` default | `NearestIncrement { increment_minor: i64 }` for `1..=100`, ties away from zero) with `pub fn round_cash_due(self, exact_cash_due_minor: i64) -> Result<(i64, i64), Error>` returning `(rounded_cash_due_minor, rounding_delta_minor)`
    - `TenderSplitEntry { pub tender_code: String, pub amount_minor: i64, pub external_ref: Option<String>, pub gift_card_digest: Option<[u8; 32]>, pub payment_id: u64 }` (custom `Debug` redacting `gift_card_digest`)
    - `SplitTenderAllocation`, `SplitSettlementPlan { pub entries: Vec<SplitTenderAllocation>, pub order_gross_minor: i64, pub non_cash_applied_minor: i64, pub exact_cash_applied_minor: i64, pub cash_rounding_delta_minor: i64, pub cash_collected_minor: i64, pub change_minor: i64, pub remaining_due_minor: i64, pub is_fully_settled: bool }`
    - `pub fn plan_split_settlement(order_gross_minor: i64, entries: &[TenderSplitEntry], catalog: &TenderCatalog, rounding: CashRoundingPolicy) -> Result<SplitSettlementPlan, Error>`
    - `TenderReclassification`, `pub fn validate_reclassification(reclass: &TenderReclassification, original_capture_amount_minor: i64, already_reclassified_out_minor: i64, catalog: &TenderCatalog) -> Result<(), Error>`
    - `SettledCapture { pub payment_id: u64, pub tender_code: String, pub captured_minor: i64, pub refunded_minor: i64 }`, `RefundAllocation { pub capture_payment_id: u64, pub tender_code: String, pub amount_minor: i64 }`
    - `pub fn plan_refund_tenders(captures: &[SettledCapture], refund_amount_minor: i64, catalog: &TenderCatalog) -> Result<Vec<RefundAllocation>, Error>`

- [ ] **Step 1: Write failing unit/integration tests across `crates/baskrel-pos/tests/{session,authority,basket,tender}.rs`**

- `tests/session.rs`:
  - `session_tracks_optional_float_movements_and_signed_variance`: opens with `opening_float_minor: None`, closes with `counted_cash_minor: None` (`variance_minor: None`); opens second session with `10000` float, `+2000` cash in, `-1500` cash drop, cash sale `+5000`, cash refund `-1000`, expects `14500`, closes with `14300` → `variance_minor: Some(-200)`; rejects double close, stale revision, negative movement amount, and `at_ms` regression.
  - `session_detects_overdue_across_midnight_and_dst_transitions`: spring-forward session (`2026-03-07` → `2026-03-08`, only 23h elapsed) flags `is_overdue == true` because local day rolled over; same-day session below threshold returns `false`; multi-day session `>= overdue_after_ms` returns `true` even before day string check.
- `tests/authority.rs`:
  - `register_unlock_never_confers_continuing_authority_across_handover`: uses `baskrel_access::Access` with two staff accounts (Operator A has `ManualDiscountOverride` + `ProcessReturn`; Operator B has `Checkout` only). Verifies Operator A's `OperatorShift` does NOT authorize Operator B's `ManualDiscountOverride`, `TenderReclassify`, `ProcessReturn`, or `RecordPostCloseVariance` (`Err(Denied::Permission)` / `Err(Denied::ConfirmationRequired)`). Verifies `PosCommand` equality distinguishes `amount_minor`, `order_id`, `session_id`, and `expected_revision` so a confirmation proof cannot be replayed against a mutated command.
- `tests/basket.rs`:
  - `basket_quotes_catalog_custom_and_coupon_via_baskrel_cart_per_line`: quotes catalog item + `Kind::Custom { discountable: false, returnable: false }` + `baskrel_coupons::Rule` percentage coupon; asserts exact per-line reductions flow through `Promotion::PerLine`, custom non-discountable line receives zero discount, `line_metadata` preserves SKU/description/label, `quantity_units == 0` is rejected, and `coupon` + `manual_override` simultaneously returns `Err(Error::DiscountConflict)`.
  - `manual_line_and_cart_discount_overrides_require_audit_and_park_cycle`: tests line override capped at line base, non-discountable target rejection, cart override via `Promotion::Fixed`, blank reason rejection, `authorized_by == 0` rejection, and `Active → Parked → Active` preserving lines while never reserving stock.
- `tests/tender.rs`:
  - `split_tender_and_cash_rounding_preserve_exact_order_gross`:
    - Mixed card (`500`) + cash (`1000` tendered) on `1003` gross with `NearestIncrement { increment_minor: 5 }`: `exact_cash_applied_minor == 503`, `cash_rounding_delta_minor == 2`, `cash_collected_minor == 505`, `change_minor == 495`, `order_gross_minor == 1003`, `is_fully_settled == true`.
    - Mixed card (`500`) + cash (`500` tendered) on `1002` gross: `exact_cash_applied_minor == 502`, `cash_rounding_delta_minor == -2`, `cash_collected_minor == 500`, `change_minor == 0`.
    - Card-only `1002` and gift-card-only `1002`: `cash_rounding_delta_minor == 0`.
    - Cash-only `2`¢ with `5`¢ rounding and `0` tendered: `exact_cash_applied_minor == 2`, `cash_rounding_delta_minor == -2`, `cash_collected_minor == 0`, `change_minor == 0`, `is_fully_settled == true`.
    - Partial split (`400` card on `1000` gross): `remaining_due_minor == 600`, `is_fully_settled == false`.
    - Rejects non-cash over-tender (`1001` card on `1000`), cash rounding on non-cash tender spec, duplicate payment IDs, gift card missing digest, and unredacted digest in `{:?}`.
  - `reclassification_allows_manual_cash_external_only_and_refund_priority_orders_deterministically`:
    - Allows `cash` ↔ `external_terminal` ↔ `manual_other` within original capture amount; rejects `gift_card` or `promo` as source or target, `from == to`, blank reason, and cumulative amount exceeding original capture.
    - `plan_refund_tenders` orders by `refund_priority` ascending, breaks ties by `payment_id` ascending, skips exhausted captures, and rejects excess refunds.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo +stable test --locked -p baskrel-pos`
Expected: FAIL (crate does not exist yet).

- [ ] **Step 3: Implement `baskrel-pos` and add it to workspace `Cargo.toml`**

- Create `crates/baskrel-pos/Cargo.toml` inheriting workspace metadata, zero SQLx dependency.
- Implement `src/lib.rs`, `src/session.rs`, `src/authority.rs`, `src/basket.rs`, `src/tender.rs` matching the Interfaces block exactly.
- Enforce `cash_rounding_delta_minor` application at most once against the remaining net cash settling portion (if non-cash tenders leave `exact_cash_due > 0`), and reject any rounding increment outside `1..=100`.
- Enforce `baskrel_cart::Promotion::PerLine` for coupon quotes and `DiscountTarget::Line` overrides, and `baskrel_cart::Promotion::Fixed` for `DiscountTarget::Cart` overrides.
- Set `#[forbid(unsafe_code)]` at crate root.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo +stable test --locked -p baskrel-pos`
Expected: PASS.

- [ ] **Step 5: Commit Task 5**

```bash
git add Cargo.toml Cargo.lock crates/baskrel-pos
git commit -m "feat(pos): add SQLx-free baskrel-pos domain crate"
```

---

### Task 6: PostgreSQL POS Adapter `baskrel-pos-postgres`

**Files:**
- Create: `crates/baskrel-pos-postgres/Cargo.toml`
- Create: `crates/baskrel-pos-postgres/migrations/0001_pos.sql`
- Create: `crates/baskrel-pos-postgres/src/lib.rs`
- Create: `crates/baskrel-pos-postgres/src/sessions.rs`
- Create: `crates/baskrel-pos-postgres/src/baskets.rs`
- Create: `crates/baskrel-pos-postgres/src/checkout.rs`
- Create: `crates/baskrel-pos-postgres/src/reconcile.rs`
- Create: `crates/baskrel-pos-postgres/tests/pos.rs`

**Interfaces:**
- Consumes: `baskrel-pos`, `baskrel-coupons::{usage::CouponUsageStore, allocation::GiftCardAllocator}`, `baskrel-orders`, `baskrel-orders-postgres` (`features = ["inventory", "payments"]`), `baskrel-inventory`, `baskrel-inventory-postgres`, `baskrel-payments-postgres`, `baskrel-evidence-postgres`, `baskrel-reports`, `baskrel-postgres`, `baskrel-values`. (Workspace glob `"crates/baskrel-*-postgres"` automatically includes `baskrel-pos-postgres`.)
- Produces:
  - `pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError>` (schema `baskrel_pos`, ledger `_baskrel_pos_migrations`, zero triggers/procedures).
  - `#[non_exhaustive] pub enum Error { Database(sqlx::Error), Pos(baskrel_pos::Error), Order(baskrel_orders_postgres::Error), Stock(baskrel_inventory_postgres::Error), Payment(baskrel_payments_postgres::Error), Evidence(baskrel_evidence_postgres::Error), CouponUsage(baskrel_coupons::usage::UsageError), GiftCard(baskrel_coupons::allocation::AllocationError), Report(baskrel_reports::Error), Isolation, Invalid, NotFound, Stale, Conflict }`.
  - `sessions`: `register_device`, `open_session`, `record_shift_start`, `record_shift_end`, `record_cash_movement`, `load_session`, `close_session` (returns `SessionCloseSummary` including `open_partial_count`), `record_post_close_variance`.
  - `baskets`: `save_basket`, `load_basket`, `park_basket`, `resume_basket`, `discard_basket`, `list_parked_baskets` (zero inventory reservations, zero coupon usage calls!).
  - `checkout`:
    - `SaleState` (`OpenPartial | Completed | Aborted`), `ShortfallOverride { pub line_id: u64, pub reason: String }`, `CommitSaleRequest<'a, C, U>`, `CompletePartialRequest<'a, C, U>`, `AbortPartialRequest<'a, C, U>`, `PosReturnRequest<'a, C, U>`, `ReclassifyRequest<'a>`, `SaleReceipt`.
    - `commit_sale`: canonical lock order (`orders` → `inventory` reservation / sorted `balances` or sorted `capture_counter_shortfall` → `pos.sessions` → `coupon_usage.reserve_usage` → `gift_cards.reserve_allocations` [sorted digests] → tender captures). Full settlement captures inventory + gift cards, commits coupon usage, applies `Action::Complete`, updates session cash drawer, saves `sales` + `sale_tenders` (redacted digest only), and marks basket `Committed`. Partial split settlement leaves order `Open`, inventory `Held`, gift cards `Held`, coupon `Reserved`, `sales.state = 'open_partial'`. Checks `replayed` parity across every participating adapter!
    - `complete_partial_sale`: locks `orders` → locks `inventory` hold and sorted balances → locks `pos.sessions` (current open session; may differ from `opened_session_id`!) → `coupon_usage.commit_usage` → `gift_cards.capture_allocations` → records remaining tender captures in `baskrel_payments.events` (attributing new tender rows to the current `session_id`!) → finalizes capture on the already-locked inventory hold → `Action::Complete` → updates current session drawer ONLY (never mutating closed earlier session!).
    - `abort_partial_sale`: executes `baskrel_orders_postgres::cancel` (`Action::Cancel`) FIRST (releasing inventory hold and reducing `totals.gross` to `0`, avoiding `PaymentError::ExcessRefund`), then refunds any already-captured cash/external tenders via `Action::Payment(Refund)` (recording cash refund on current open session or `post_close_variances` if session closed), releases gift-card holds (`release_allocations`), releases coupon usage (`release_usage`), and marks `sales.state = 'aborted'`.
    - `return_pos_line`: enforces Decision 006 (completed order only; rejects open order). Calls `baskrel_orders_postgres::return_line` FIRST (with `ReturnDisposition::{Restock, Discard, Quarantine}`), plans refunds via `plan_refund_tenders`, records `Action::Payment(Refund)` (and `gift_cards.refund_allocation` for gift-card share), updates current open session drawer for cash refunds — OR if the target session is `Closed`, appends an immutable `post_close_variances` row without mutating the closed session!
    - `reclassify_tender`: locks `orders` → `sales` → `sale_tenders`, validates via `validate_reclassification` (manual/cash/external-terminal only, preserving original `payment_id` and refund capacity!), inserts append-only row into `baskrel_pos.tender_reclassifications` (never modifying `baskrel_payments.events` or `sale_tenders`).
  - `reconcile`:
    - `archive_z_close`: builds `RegisterCloseSummary` from locked closed session + `sale_tenders` (exact-penny order-ledger buckets + separate `cash_rounding_delta_minor` + `post_close_variances`), prepares `baskrel_reports::close::Review`, finalizes and inserts under `Key::RegisterClose` in `baskrel_evidence_postgres`, and records link in `baskrel_pos.z_close_links`.
    - `append_variance_evidence`: archives a `PostCloseVariance` under `Key::RegisterVariance` without touching the archived `Key::RegisterClose`.
    - `build_reconciliation`: loads archived session summaries (plus current `post_close_variances` sum) and calls `baskrel_reports::close::reconcile_day` against a host-supplied `DailyCompletionSummary`.

- [ ] **Step 1: Write failing PostgreSQL integration tests in `crates/baskrel-pos-postgres/tests/pos.rs`**

Add `#[ignore = "requires disposable PostgreSQL"]` tests (with reusable in-memory/tx-aware test fakes implementing `CouponUsageStore<Transaction<'t, Postgres>>` and `GiftCardAllocator<Transaction<'t, Postgres>>` and a helper using `baskrel_access_postgres` for staff authority verification):
1. `full_shift_lifecycle_barcode_custom_coupon_split_rounding_park_dst_and_z_close`:
   - Registers device, opens session across a DST spring-forward boundary (`2026-03-07` → `2026-03-08`), parks and resumes a basket verifying zero rows in `baskrel_inventory.reservations` and zero coupon usage calls while parked.
   - Commits sale with catalog item + `Kind::Custom` + percentage coupon + mixed split tender (card + cash with 5¢ rounding) inside `baskrel_postgres::transaction`: asserts `order.totals().gross` stays exact pennies, cash drawer reflects rounding delta, `sale_tenders` contains zero raw bearer secrets, coupon usage transitions `Reserved → Committed`, inventory is captured, and exact retry returns `replayed: true` across all receipts without double-counting.
   - Closes session, verifies `is_overdue` across DST rollover, archives Z-close in `baskrel-evidence-postgres` (`Key::RegisterClose`), reconciles against matching `DailyCompletionSummary` (`ReconciliationStatus::Balanced`).
2. `partial_split_tender_recovers_in_later_session_and_aborts_cleanly`:
   - Sale A (`1000` gross): tender #1 (`400` cash) succeeds, tender #2 declines → `open_partial`, inventory `Held`, gift card `Held`, coupon `Reserved`. Closes session #1 (`open_partial_count == 1`), archives session #1 Z-close. Opens session #2, completes tender #2 (`600` card) → session #1's archived Z-close remains byte-identical, tender #1 stays attributed to session #1, tender #2 to session #2, order `Completed`, inventory captured, gift card captured, coupon committed.
   - Sale B (`1000` gross): tender #1 (`400` cash) succeeds + gift card held + coupon reserved + tender #2 fails → calls `abort_partial_sale` → asserts `Action::Cancel` precedes `Action::Payment(Refund)` (no `ExcessRefund`), inventory hold released, gift card released, coupon usage released, `sales.state == 'aborted'`.
3. `counter_shortfall_protects_web_hold_and_post_capture_return_reclassifies_without_mutating_z_close`:
   - Web order holds the last unit (`on_hand = 1, reserved = 1`). Walk-in POS commits with explicit `ShortfallOverride` → `capture_counter_shortfall` records `+1 shortfall_found` + `-1 capture`, web hold remains intact (`available == 0, on_hand == 1`).
   - Reclassifies cash capture → external terminal (append-only row in `tender_reclassifications`, original capture identity and refund capacity preserved); rejects reclassifying a gift-card tender.
   - Closes session and archives Z-close. Executes Decision 006 `return_pos_line` (`ReturnDisposition::Discard`) + refund: asserts archived `Key::RegisterClose` bytes are untouched, `post_close_variances` + `Key::RegisterVariance` append cleanly, and `build_reconciliation` reports `ReconciliationStatus::Discrepancy`.
4. `enforces_lock_order_isolation_replay_parity_and_access_revocation`:
   - Rejects running outside `READ COMMITTED` (`Error::Isolation`).
   - Triggers a mismatch between `coupon_usage` replay flag and `orders` replay flag and asserts `Err(Error::Conflict)` rolls back the entire transaction.
   - Runs a protected `ManualDiscountOverride` / `ProcessReturn` through `baskrel_access_postgres::run` verifying revoked or unprivileged operator handover fails closed with zero DB side effects.
   - Verifies concurrent multi-card checkout `[digest_b, digest_a]` vs `[digest_a, digest_b]` completes without deadlock.

- [ ] **Step 2: Run PostgreSQL tests to verify they fail**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-pos-postgres`
Expected: FAIL (crate does not exist yet).

- [ ] **Step 3: Create `crates/baskrel-pos-postgres` migration `0001_pos.sql` and modules**

- Schema `baskrel_pos` with tables (zero triggers, zero stored procedures, `numeric(20,0)` for `u64` IDs `payment_id`/`line_id`, strict `CHECK` constraints, `UNIQUE (store_id, request_key)` for idempotency):
  - `registers`, `sessions`, `operator_shifts`, `cash_movements`, `baskets`, `basket_lines`, `sales`, `sale_tenders`, `tender_reclassifications`, `post_close_variances`, `z_close_links`.
- Enforce `current_setting('transaction_isolation') = 'read committed'` in lock helpers matching `baskrel-inventory-postgres`.
- Implement `sessions.rs`, `baskets.rs`, `checkout.rs`, `reconcile.rs`, and `lib.rs` with `#![forbid(unsafe_code)]`.
- Notice multi-line `capture_counter_shortfall`: sort stock keys ascending before looping over lines so concurrent multi-SKU checkouts never deadlock.
- Verify `replayed` parity across all participating adapters before committing any write.

- [ ] **Step 4: Run PostgreSQL tests to verify they pass**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-pos-postgres`
Expected: PASS.

- [ ] **Step 5: Commit Task 6**

```bash
git add crates/baskrel-pos-postgres Cargo.lock
git commit -m "feat(pos-postgres): add transactional POS sessions, split-tender checkout, returns, and Z-close archival"
```

---

### Task 7: Release Metadata (`0.44.0.json`, `README.md`) & Full Verification Gate

**Files:**
- Modify: `docs/upgrades/0.44.0.json`
- Modify: `README.md`

**Interfaces:**
- Consumes: all public APIs, migrations, and behaviors added in Tasks 1–6.
- Produces: canonical `docs/upgrades/0.44.0.json` passing `scripts/check-release.py --base origin/main` and updated `README.md` (`48` crates).

- [ ] **Step 1: Update `docs/upgrades/0.44.0.json` and `README.md`**

- Update `docs/upgrades/0.44.0.json`:
  - Extend `summary`, `api.added` (`baskrel-coupons::{usage, allocation}`, `baskrel-evidence-postgres::Key::{RegisterClose, RegisterVariance}`, `baskrel-reports::close` reconciliation items, `baskrel-pos`, `baskrel-pos-postgres`).
  - Add `api.changed` entry for `baskrel-receipts::Template` (`hide_prices: bool`, `#[serde(default, skip_serializing_if = "std::ops::Not::not")]`, Rust struct literals must supply `hide_prices`).
  - Update `behavior.orders` and `behavior.reports` review notes (preserving all existing changed flags and warnings!).
  - Update `config` (new optional crates `baskrel-pos` and `baskrel-pos-postgres`, schema `baskrel_pos`, ledger `_baskrel_pos_migrations`).
  - Append `migrations`: `baskrel-evidence-postgres/0002_register_close.sql` and `baskrel-pos-postgres/0001_pos.sql` in apply order (zero edits to existing migration entries!).
  - Update `rollback.limits` (noting `0002_register_close.sql` constraint widening / `register_close` & `register_variance` rows rejected by older readers, and `Template.hide_prices` rejected by `0.43.0` when `true` due to `deny_unknown_fields`).
  - Append ordered adoption `actions`.
- Update `README.md`:
  - Update crate count `46` → `48` and add `[point of sale](crates/baskrel-pos)` / `[POS PostgreSQL](crates/baskrel-pos-postgres)` in the Choose components table.

- [ ] **Step 2: Run full workspace, PostgreSQL matrix, release-check, store-check, prove, timing, and hygiene gates**

Run:
```sh
python3 -I -B scripts/test_check_release.py
python3 -I -B scripts/check-release.py --base origin/main
python3 -I -B tools/guide-mcp/test_guide.py
python3 -I -B tools/guide-mcp/guide.py --export-public > /dev/null
python3 -I -B tools/guide-mcp/guide.py --internal < /dev/null
cargo +stable fmt --all -- --check
cargo +stable clippy --workspace --all-targets --locked -- -D warnings
cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo +stable clippy -p baskrel-orders-postgres -p baskrel-reports-postgres --all-targets --no-default-features --locked -- -D warnings
time (
  cargo +stable test --workspace --locked &&
  cargo +stable test --locked -p baskrel-catalog --example channel_availability &&
  cargo +stable test --locked -p baskrel-mcp --all-features &&
  RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh --workspace --all-features &&
  RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features &&
  RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-reports-postgres --no-default-features
)
RUSTUP_TOOLCHAIN=stable scripts/check-store.sh origin/main HEAD
RUSTUP_TOOLCHAIN=stable tools/store-check/prove.sh origin/main HEAD
```
Expected: Every gate exits 0, warm test suite runtime `< 180s`, and a diff/log scan over `origin/main..HEAD` finds zero merchant names, private repo links, real SKUs/customers/codes, credentials, or local filesystem paths.

- [ ] **Step 3: Commit Task 7**

```bash
git add docs/upgrades/0.44.0.json README.md
git commit -m "docs(release): document Wave 3 POS, gift receipts, and Z-close reconciliation in 0.44.0"
```
