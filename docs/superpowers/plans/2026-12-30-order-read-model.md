# Queryable Order Read Model / Projection (#54) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a store-scoped, trigger-free, drift-resistant order-header read model to `baskrel-orders`, `baskrel-orders-postgres`, and `baskrel-pos-postgres` so staff and customers can list, search, filter, and paginate orders and counter sales (#54).

**Architecture:** Compute all derived order-header state in pure Rust (`Order::summary()` in `baskrel-orders`). Persist opaque lookup fields (`store_id`, `customer_id`, `order_number`, `channel`) and projected summary columns directly on `baskrel_orders.orders` (Approach A) via single-statement atomic write-through in `accept()` and `insert_revision()`, with `CHECK` constraints, fail-closed `load()` verification, a global `summary_revision = -1` backfill guard for pre-0.45 legacy rows, and keyset-paginated queries.

**Tech Stack:** Rust (edition 2024, MSRV 1.101), SQLx + PostgreSQL 15+ (tested on PG 18 via `scripts/check-postgres.sh`), `baskrel-orders`, `baskrel-orders-postgres`, `baskrel-pos-postgres`.

**Spec:** `docs/superpowers/specs/2026-12-30-order-read-model-design.md`

## Global Constraints

- Base branch must be at or after `origin/main` commit `e9d3aab` (includes `unpaid.rs` and orders migrations `0012_rate_code.sql` through `0014_line_promises.sql`).
- Decision 001: Exact signed 64-bit integer minor units with checked arithmetic; never saturate or approximate.
- Decision 002: All business/projection calculations stay in Rust; zero PostgreSQL triggers or stored procedures. `baskrel-orders-postgres` must compile and pass tests under both `--no-default-features` and `--all-features`.
- Decision 003: `unpaid_candidates` and `cancel_if_unpaid` (gated behind `#[cfg(all(feature = "inventory", feature = "payments"))]`) must keep `NOT EXISTS` checks on `baskrel_payments.authorization_operations` (`status = 'pending'`) and `baskrel_payments.authorizations` (`status = 'open'`).
- Decision 006 & POS lock order: `baskrel-pos-postgres::commit_sale` must keep canonical lock order `orders -> inventory -> pos.sessions -> pos.baskets`.
- Decision 012: Never edit existing migrations `0001`–`0014`. Add `0015_order_read_model.sql` and update `docs/upgrades/0.45.0.json` (`0.45.0`, unreleased) and affected guide pages in the same change.
- Coverage & CI: Maintain ≥ 90% workspace line coverage and pass `scripts/check-release.py --base origin/main`, `fmt`, `clippy --all-targets --all-features -D warnings`, `cargo test --workspace --locked`, and `scripts/check-postgres.sh` (workspace `--all-features` and `-p baskrel-orders-postgres --no-default-features`).

## Review Focus

1. **Order number prefix containing SQL `LIKE` metacharacters (`%`, `_`, `\`) or non-ASCII UTF-8 bytes:** Must match literally without acting as wildcards or corrupting UTF-8 boundaries. (Pinned in Task 3.)
2. **Equal `accepted_ms` timestamps across keyset pages (`AcceptedAsc` and `AcceptedDesc`, `limit = 1`):** Tie-breaking on `order_id` must never skip or duplicate rows. (Pinned in Task 3.)
3. **Zero-gross (`gross = 0`) and refund-owed (`balance_minor < 0`) orders:** `BalanceFilter::{Due, Settled, Refund}` must classify accurately, `unpaid_candidates` must exclude zero-gross orders, and DB `CHECK` constraints must hold. (Pinned in Tasks 1, 3, 4.)
4. **Concurrent basket `customer_id` change during POS `commit_sale` between unlocked preview and Step 3 lock:** Must detect mismatch as `Option<u64>`, return `Error::Stale`, and roll back the inserted `baskrel_orders.orders` row. (Pinned in Task 5.)
5. **Replaying an already-recorded `accept` or `apply` command against an un-backfilled legacy (`summary_revision = -1`) row:** Must fail closed with `Error::Invalid` before `check_replay()` or metadata comparison. (Pinned in Task 2.)

---

### Task 1: Domain `Summary<C>`, `Ledger::captured()`, `Ledger::refunded()`, and `Order::summary()` in `baskrel-orders`

**Files:**
- Modify: `crates/baskrel-orders/src/payments.rs`
- Modify: `crates/baskrel-orders/src/lib.rs`
- Test: `crates/baskrel-orders/tests/summary.rs` (create)

**Interfaces:**
- Produces in `baskrel_orders::payments::Ledger<C>`:
  - `pub fn captured(&self) -> Result<Money<C>, PaymentError>`
  - `pub fn refunded(&self) -> Result<Money<C>, PaymentError>`
- Produces in `baskrel_orders`:
  - `#[derive(Debug, Copy, Clone, PartialEq, Eq)] pub struct Summary<C> { pub revision: usize, pub status: Status, pub accepted: Stamp, pub updated: Stamp, pub completed_ms: Option<i64>, pub cancelled_ms: Option<i64>, pub totals: Totals<C>, pub captured: Money<C>, pub refunded: Money<C>, pub net_captured: Money<C>, pub balance: Balance<C>, pub has_pending_capture: bool, pub has_pending_refund: bool, pub line_count: usize }`
  - `impl<C: Copy + Eq, U: Copy + Eq> Order<C, U> { pub fn summary(&self) -> Result<Summary<C>, Error> }`

- [ ] **Step 1: Write failing unit tests in `crates/baskrel-orders/tests/summary.rs`**

Write tests verifying:
1. `summary_tracks_lifecycle_edits_payments_and_returns`: fresh accepted order (`revision = 0`, `status = Open`, `updated == accepted`, `completed_ms = None`, `cancelled_ms = None`, `captured = 0`, `refunded = 0`, `net_captured = 0`, `balance = Due(gross)`, `has_pending_capture = false`, `has_pending_refund = false`, `line_count = original.lines.len()`); after `Add` (`line_count` increments, `totals` increases); after `Reduce` and `CreditCharge`; after `RequestCapture` (`has_pending_capture = true`); after declined `ResolveCapture` (`has_pending_capture = false`, `captured = 0`); after captured `ResolveCapture` (`captured`, `net_captured`, `balance = Settled`); after `Complete` (`status = Completed(stamp)`, `completed_ms = Some(stamp.at_ms)`, `cancelled_ms = None`); after `Return` (`totals` reduced, `balance = Refund(diff)`, `completed_ms` preserved, `updated` advanced); after `RequestRefund` (`has_pending_refund = true`); after refunded `ResolveRefund` (`refunded > 0`, `net_captured = captured - refunded`, `balance = Settled`, `has_pending_refund = false`).
2. `summary_records_cancelled_timestamp_and_zero_gross_balance`: cancelling an open order sets `status = Cancelled`, `cancelled_ms = Some(cancel_stamp.at_ms)`, `completed_ms = None`, `totals = 0`, `balance = Settled` (or `Refund(net)` if already paid).
3. `summary_returns_overflow_error_when_cumulative_captures_exceed_i64_max`: add + capture + reduce + refund + add + capture exceeding `i64::MAX` cumulative captures returns `Err(Error::Payment(PaymentError::Arithmetic(ArithmeticError::Overflow)))`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo +stable test --locked -p baskrel-orders --test summary`
Expected: FAIL (missing `summary` method / `Summary` type).

- [ ] **Step 3: Implement `Ledger::captured()`, `Ledger::refunded()`, `Summary<C>`, and `Order::summary()`**

- In `crates/baskrel-orders/src/payments.rs`: implement `Ledger::captured(&self)` and `Ledger::refunded(&self)` folding matching `self.entries` with `Money::checked_add` and mapping overflow to `PaymentError::Arithmetic`.
- In `crates/baskrel-orders/src/lib.rs`: define `pub struct Summary<C>` and `Order::summary(&self) -> Result<Summary<C>, Error>`. Compute `cancelled_ms` by finding the `Action::Cancel(_)` revision stamp when `status == Status::Cancelled`, `completed_ms` from `Status::Completed(stamp)`, `updated` from `self.history.last().map_or(self.accepted, |r| r.stamp)`, `line_count` from `self.lines().count()`, and `captured`/`refunded` via `self.ledger.captured().map_err(Error::Payment)?` / `refunded()`.

- [ ] **Step 4: Run `baskrel-orders` tests to verify pass**

Run: `cargo +stable test --locked -p baskrel-orders`
Expected: PASS (all existing + new summary tests).

- [ ] **Step 5: Commit Task 1**

```bash
git add -- crates/baskrel-orders/src/payments.rs crates/baskrel-orders/src/lib.rs crates/baskrel-orders/tests/summary.rs
git commit -m "feat(orders): add pure domain Order::summary projection (#54)" -- crates/baskrel-orders/src/payments.rs crates/baskrel-orders/src/lib.rs crates/baskrel-orders/tests/summary.rs
```

---

### Task 2: Migration `0015_order_read_model.sql`, `OrderMeta`, Write-Through, Legacy Guards, Drift Detection, and `rebuild_order_summary()`

**Files:**
- Create: `crates/baskrel-orders-postgres/migrations/0015_order_read_model.sql`
- Create: `crates/baskrel-orders-postgres/src/summary.rs`
- Modify: `crates/baskrel-orders-postgres/src/lib.rs`
- Modify: `crates/baskrel-orders-postgres/src/revisions.rs`
- Modify: `crates/baskrel-orders-postgres/src/cancellation.rs`
- Modify: `crates/baskrel-orders-postgres/src/increase.rs`
- Modify: `crates/baskrel-orders-postgres/src/substitution.rs`
- Modify: `crates/baskrel-orders-postgres/src/returns.rs`
- Modify (existing `accept()` callers):
  - `crates/baskrel-orders-postgres/examples/pickup_store.rs`
  - `crates/baskrel-orders-postgres/tests/orders.rs`
  - `crates/baskrel-orders-postgres/tests/orders/cancellation.rs`
  - `crates/baskrel-orders-postgres/tests/orders/increases.rs`
  - `crates/baskrel-orders-postgres/tests/substitutions.rs`
  - `crates/baskrel-orders-postgres/tests/wave0.rs`
  - `crates/baskrel-orders-postgres/tests/wave1.rs`
  - `crates/baskrel-orders-postgres/tests/wave4_bundle_returns.rs`
  - `crates/baskrel-pos-postgres/src/checkout.rs` (minimal temporary `OrderMeta` pass-through before Task 5 adds `order_number` + `provisional_customer_id`)
  - `crates/baskrel-pos-postgres/tests/wave4_ports.rs`
  - `tools/store-check/src/bin/probe.rs`
- Test: `crates/baskrel-orders-postgres/tests/read_model.rs` (create)

**Interfaces:**
- Consumes from Task 1: `baskrel_orders::{Summary, Order::summary}`
- Produces in `baskrel_orders_postgres`:
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub struct OrderMeta { pub store_id: u64, pub customer_id: Option<u64>, pub order_number: Option<String>, pub channel: Option<String> }`
  - `#[derive(Debug, Copy, Clone, PartialEq, Eq)] pub enum OrderStatus { Open, Cancelled, Completed }`
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub struct OrderSummary { pub store_id: u64, pub order_id: i64, pub order_number: Option<String>, pub customer_id: Option<u64>, pub channel: Option<String>, pub currency: String, pub actor: u64, pub revision: i64, pub status: OrderStatus, pub accepted_ms: i64, pub updated_ms: i64, pub completed_ms: Option<i64>, pub cancelled_ms: Option<i64>, pub net_minor: i64, pub tax_minor: i64, pub gross_minor: i64, pub captured_minor: i64, pub refunded_minor: i64, pub net_captured_minor: i64, pub balance_minor: i64, pub has_pending_capture: bool, pub has_pending_refund: bool, pub line_count: i32 }`
  - `pub async fn accept<C: Currency, U: Copy + Eq + Into<i64> + From<i64>>(tx: &mut Tx<'_>, id: i64, meta: &OrderMeta, order: &Order<C, U>) -> Result<bool, Error>`
  - `pub async fn rebuild_order_summary<C: Currency, U: Copy + Eq + From<i64>>(tx: &mut Tx<'_>, id: i64, currency: C, meta: Option<&OrderMeta>) -> Result<OrderSummary, Error>`
  - Internal `pub(crate)` helpers: `load_backfilled`, `ensure_no_unbackfilled_orders`, `StoredHeader`, `validate_meta`, `parse_order_status`.

- [ ] **Step 1: Write failing integration tests in `crates/baskrel-orders-postgres/tests/read_model.rs`**

Cover:
1. `accept_validates_meta_enforces_replay_and_unique_order_number_per_store`: rejects `store_id = 0`, `customer_id = Some(0)`, untrimmed/empty/control-char `order_number`/`channel` with `Error::Invalid`; exact retry returns `Ok(false)`; changed `OrderMeta` on retry returns `Error::Conflict`; duplicate `(store_id, order_number)` on a different `order_id` returns `Error::Conflict`; same `order_number` in a different `store_id` succeeds.
2. `write_through_updates_projection_and_load_detects_drift`: accept, add, reduce, credit_charge, complete, return — assert stored row in `baskrel_orders.orders` matches `order.summary()`; tamper with `gross_minor`/`status` directly in SQL and verify `load()` returns `Err(Error::Invalid)`; call `rebuild_order_summary(tx, id, Cash::A, None)` and verify `load()` succeeds again.
3. `legacy_unbackfilled_row_fails_closed_before_replay_and_rebuilds_once`: simulate a pre-0.45 legacy row (`UPDATE baskrel_orders.orders SET store_id = 1, customer_id = NULL, order_number = NULL, channel = NULL, summary_revision = -1 WHERE order_id = $1`); verify `accept()` retry, `apply()` fresh command, and `apply()` replay of an already-recorded `command_id` all return `Err(Error::Invalid)`; verify `rebuild_order_summary(tx, id, Cash::A, None)` returns `Err(Error::Invalid)`; verify `rebuild_order_summary(tx, id, Cash::A, Some(&store_2_meta))` succeeds and sets `store_id = 2`, `order_number`, `summary_revision = revision`; verify subsequent `rebuild_order_summary` with different `OrderMeta` returns `Err(Error::Conflict)` and with identical `OrderMeta` succeeds.
4. Feature-gated (`#[cfg(feature = "payments")]`): projection updates across `Payment`, `RequestCapture`, `ResolveCapture`, `RequestRefund`, `ResolveRefund`, `reconcile`, `reconcile_refund`, `request_capture_from_authorization`; `request_authorize` fails closed with `Err(Error::Invalid)` on `summary_revision = -1`; `rebuild_order_summary` works on orders with payment revisions.
5. Feature-gated (`#[cfg(feature = "inventory")]`): projection updates across `cancel`, `increase`, `substitute`, `return_line`, `return_bundle_line`.

- [ ] **Step 2: Run test to verify it fails to compile**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --test read_model --all-features`
Expected: FAIL (missing `OrderMeta`, `rebuild_order_summary`, 4-arg `accept`).

- [ ] **Step 3: Write `crates/baskrel-orders-postgres/migrations/0015_order_read_model.sql`**

Implement exact columns, temporary migration defaults + `UPDATE ... SET updated_ms = accepted_ms` + `DROP DEFAULT`, all row-level and cross-column `CHECK` constraints, and all 7 indexes (`orders_store_order_number`, `orders_store_accepted`, `orders_store_status_accepted`, `orders_store_customer_accepted`, `orders_store_channel_accepted`, `orders_store_open_unpaid`, `orders_unbackfilled`) per spec Section 2.

- [ ] **Step 4: Implement `crates/baskrel-orders-postgres/src/summary.rs` and wire `lib.rs`, `revisions.rs`, and inventory wrappers**

- `summary.rs`: `OrderMeta`, `OrderStatus`, `OrderSummary`, validation helpers (`validate_meta`, `validate_store_id`, `validate_text`), SQL row decoding, `verify_stored_matches(&StoredHeader, &Summary<C>)`, `ensure_no_unbackfilled_orders(tx)`, `update_projection(tx, id, revision, summary)`, and `rebuild_order_summary(tx, id, currency, meta)`.
- `lib.rs`:
  - Update `accept(tx, id, meta, order)` to validate `meta`, compute `order.summary()?`, insert all columns (`summary_revision = 0`), handle unique violation on `(store_id, order_number)` as `Error::Conflict`, and on `order_id` conflict reject `summary_revision == -1` with `Error::Invalid` before comparing quote, stamp, and `OrderMeta`.
  - Update `original()`/`load()` to fetch stored header/summary columns under `FOR UPDATE`, replay revisions, compute `order.summary()?`, and fail closed (`Error::Invalid`) if `summary_revision >= 0` and any projected column or `summary_revision` differs from `order.summary()`.
  - Add `pub(crate) async fn load_backfilled(...)` that calls the base loader and immediately returns `Err(Error::Invalid)` if `summary_revision == -1`.
- `revisions.rs`, `cancellation.rs`, `increase.rs`, `substitution.rs`, `returns.rs`:
  - Switch all live mutating entrypoints (`apply`, `reconcile`, `reconcile_refund`, `request_authorize`, `request_capture_from_authorization`, `increase`, `substitute`, `return_line`, `return_bundle_line`) to `load_backfilled()` BEFORE `check_replay()` or any payment/inventory write.
  - Compute `let summary = order.summary()?;` before payment/quote writes in `append()` and `request_capture_from_authorization()`, and update `revision`, `summary_revision`, and all projected summary columns in `insert_revision()` with `WHERE order_id = $1 AND revision = $3 AND summary_revision = $3`.
- Update existing `accept()` call sites across workspace tests/examples/tools to pass `&OrderMeta::for_store(1)` (or POS `req.store`).

- [ ] **Step 5: Run Postgres tests under both `--no-default-features` and `--all-features`**

Run:
```bash
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --all-features
```
Expected: PASS (all existing + new `read_model` tests).

- [ ] **Step 6: Commit Task 2**

```bash
git add -- crates/baskrel-orders-postgres crates/baskrel-pos-postgres/src/checkout.rs crates/baskrel-pos-postgres/tests/wave4_ports.rs tools/store-check/src/bin/probe.rs
git commit -m "feat(orders): persist write-through order summary projection and drift guards (#54)" -- crates/baskrel-orders-postgres crates/baskrel-pos-postgres/src/checkout.rs crates/baskrel-pos-postgres/tests/wave4_ports.rs tools/store-check/src/bin/probe.rs
```

---

### Task 3: Query, Search, Filter, and Keyset Pagination API (`list_orders`, `get_order_summary`, `get_order_summary_by_number`)

**Files:**
- Create: `crates/baskrel-orders-postgres/src/query.rs`
- Modify: `crates/baskrel-orders-postgres/src/lib.rs` (re-export query types & functions)
- Test: `crates/baskrel-orders-postgres/tests/read_model.rs` (extend)

**Interfaces:**
- Consumes from Task 2: `OrderSummary`, `OrderStatus`, `ensure_no_unbackfilled_orders`, `validate_store_id`, `validate_text`, `SummaryRow`.
- Produces in `baskrel_orders_postgres`:
  - `#[derive(Debug, Copy, Clone, PartialEq, Eq)] pub enum BalanceFilter { Due, Settled, Refund }`
  - `#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)] pub enum OrderSort { #[default] AcceptedDesc, AcceptedAsc }`
  - `#[derive(Debug, Copy, Clone, PartialEq, Eq)] pub struct OrderCursor { pub accepted_ms: i64, pub order_id: i64 }`
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub enum OrderNumberQuery { Exact(String), Prefix(String) }`
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub struct OrderFilter { pub store_id: u64, pub status: Option<OrderStatus>, pub customer_id: Option<u64>, pub channel: Option<String>, pub currency: Option<String>, pub balance: Option<BalanceFilter>, pub has_pending_payment: Option<bool>, pub accepted_from_ms: Option<i64>, pub accepted_to_ms: Option<i64>, pub order_id: Option<i64>, pub order_number: Option<OrderNumberQuery>, pub sort: OrderSort, pub after: Option<OrderCursor>, pub limit: u32 }` (with `OrderFilter::for_store(store_id: u64) -> Self` convenience constructor)
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub struct OrderPage { pub items: Vec<OrderSummary>, pub next_cursor: Option<OrderCursor> }`
  - `pub async fn list_orders(tx: &mut Tx<'_>, filter: &OrderFilter) -> Result<OrderPage, Error>`
  - `pub async fn get_order_summary(tx: &mut Tx<'_>, store_id: u64, order_id: i64) -> Result<Option<OrderSummary>, Error>`
  - `pub async fn get_order_summary_by_number(tx: &mut Tx<'_>, store_id: u64, order_number: &str) -> Result<Option<OrderSummary>, Error>`

- [ ] **Step 1: Write failing query/filter/pagination tests in `crates/baskrel-orders-postgres/tests/read_model.rs`**

Cover:
1. `list_orders_acceptance_scenario_and_store_isolation`: accept 3 orders in store 1 (different dates), cancel 1, accept 1 in store 2; list open orders in `AcceptedAsc` and `AcceptedDesc` with `limit = 1`, stepping via `next_cursor` until `None`; caller scoped to store 3 gets empty page; `get_order_summary` and `get_order_summary_by_number` scoped to store 2 return `None` for store 1's order.
2. `list_orders_keyset_pagination_with_equal_timestamps`: 3 orders with identical `accepted_ms`, page size 1 in both `AcceptedAsc` and `AcceptedDesc`, asserting every order appears exactly once in deterministic `order_id` order.
3. `list_orders_filters_and_literal_prefix_search`: filter by `customer_id`, `channel`, `currency`, `balance` (`Due`, `Settled` on zero-gross order, plus `Refund` under `#[cfg(feature = "payments")]`), `has_pending_payment`, half-open `[accepted_from_ms, accepted_to_ms)`, `order_id`, `OrderNumberQuery::Exact`, and `OrderNumberQuery::Prefix` containing `%`, `_`, `\`, and non-ASCII UTF-8 characters (`"CAFÉ-100%_\\"`), verifying no wildcard injection or false matches.
4. `list_orders_rejects_invalid_filters`: `store_id = 0`, `limit = 0`, `limit = 201`, `accepted_from_ms >= accepted_to_ms`, negative timestamps, `customer_id = Some(0)`, `order_id = Some(0)`, empty/control-char `order_number`, invalid cursor (`order_id <= 0` or `accepted_ms < 0`).
5. `global_backfill_guard_blocks_all_reads_for_legacy_store_2_order`: legacy row (`summary_revision = -1`, placeholder `store_id = 1`, `order_number = NULL`) whose true owner is `store_id = 2`; assert `list_orders(store_id = 2)`, `get_order_summary(store_id = 2, id)`, `get_order_summary_by_number(store_id = 1, "ORD-2")`, and `get_order_summary_by_number(store_id = 2, "ORD-2")` all return `Err(Error::Invalid)` until `rebuild_order_summary(tx, id, Cash::A, Some(&store_2_meta))` runs, after which store 2 sees it and store 1 does not.

- [ ] **Step 2: Run tests to verify failure**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --test read_model --no-default-features`
Expected: FAIL (missing `list_orders`, `OrderFilter`, etc.).

- [ ] **Step 3: Implement `crates/baskrel-orders-postgres/src/query.rs` and re-export in `lib.rs`**

- Validate every `OrderFilter` field up front (`limit` in `1..=200`, positive IDs, non-negative timestamps, `from < to`, trimmed non-empty strings without control chars).
- Call `ensure_no_unbackfilled_orders(tx).await?` at the start of `list_orders`, `get_order_summary`, and `get_order_summary_by_number`.
- For `OrderNumberQuery::Prefix(p)`: compute C-collation prefix range (`order_number >= $prefix AND order_number < $upper` where `upper` is next lexicographic UTF-8 string or escaped `LIKE ... ESCAPE '\'`; note escaped `LIKE $escaped || '%' ESCAPE '\'` on `COLLATE "C"` uses `orders_store_order_number` B-tree index directly and handles all UTF-8 cleanly without byte-increment edge cases!).
- Fetch `limit + 1` rows; if `rows.len() > limit`, truncate to `limit` and set `next_cursor` from the last returned item (`OrderCursor { accepted_ms, order_id }`).

- [ ] **Step 4: Run tests under both `--no-default-features` and `--all-features`**

Run:
```bash
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --all-features
```
Expected: PASS.

- [ ] **Step 5: Commit Task 3**

```bash
git add -- crates/baskrel-orders-postgres/src/query.rs crates/baskrel-orders-postgres/src/lib.rs crates/baskrel-orders-postgres/tests/read_model.rs
git commit -m "feat(orders): add store-scoped order listing, search, filters, and keyset pagination (#54)" -- crates/baskrel-orders-postgres/src/query.rs crates/baskrel-orders-postgres/src/lib.rs crates/baskrel-orders-postgres/tests/read_model.rs
```

---

### Task 4: Store-Scoped `unpaid_candidates` and `cancel_if_unpaid` Alignment (`crates/baskrel-orders-postgres/src/unpaid.rs`)

**Files:**
- Modify: `crates/baskrel-orders-postgres/src/unpaid.rs`
- Modify: `crates/baskrel-orders-postgres/tests/orders/cancellation.rs`

**Interfaces:**
- Consumes from Tasks 2–3: `ensure_no_unbackfilled_orders`, `validate_store_id`, projected columns on `baskrel_orders.orders`, partial index `orders_store_open_unpaid`.
- Produces in `baskrel_orders_postgres` (under `#[cfg(all(feature = "inventory", feature = "payments"))]`):
  - `pub async fn unpaid_candidates<C: Currency>(tx: &mut Tx<'_>, store_id: u64, currency: C, now_ms: i64, timeout_ms: i64, after_id: i64, limit: i64) -> Result<Vec<i64>, Error>`
  - `pub async fn cancel_if_unpaid<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(tx: &mut Tx<'_>, store_id: u64, id: i64, currency: C, key: &str, stock_revision: i64, timeout_ms: i64, command: Command<C, U>) -> Result<Option<CancellationReceipt>, Error>`

- [ ] **Step 1: Update existing unpaid tests and add failing tests in `crates/baskrel-orders-postgres/tests/orders/cancellation.rs`**

Add tests for:
1. Store isolation: store 1 and store 2 both have overdue unpaid orders; `unpaid_candidates(tx, 1, ...)` returns only store 1's order; `cancel_if_unpaid(tx, 2, store1_order_id, ...)` returns `Err(Error::Invalid)` even when a matching `command_id` already exists in `revisions` (proving cross-store check runs before replay fallback).
2. Zero-gross order (`gross_minor = 0`) is excluded by `unpaid_candidates`.
3. Legacy `summary_revision = -1` row (whose true owner is store 2) causes `unpaid_candidates(tx, 2, ...)` and `cancel_if_unpaid(tx, 2, id, ...)` to return `Err(Error::Invalid)` until backfilled.
4. Existing Decision 003 checks (pending capture attempt, pending authorize operation, open authorization, confirmed capture) remain passing.

- [ ] **Step 2: Run cancellation tests to verify failure**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --test orders --all-features`
Expected: FAIL (signature mismatch / missing `store_id`).

- [ ] **Step 3: Update `crates/baskrel-orders-postgres/src/unpaid.rs`**

- Validate `store_id` via `validate_store_id(store_id)?`.
- Call `ensure_no_unbackfilled_orders(tx).await?` in both `unpaid_candidates` and `cancel_if_unpaid`.
- In `candidates()`: query `baskrel_orders.orders o` using `o.store_id = $1 AND o.currency = $2 AND o.status = 'open' AND o.gross_minor > 0 AND o.captured_minor = 0 AND NOT o.has_pending_capture AND NOT o.has_pending_refund AND o.accepted_ms <= $3 AND o.order_id > $4 AND o.order_id <= $5` plus `NOT EXISTS` checks on `baskrel_payments.events`, `baskrel_payments.authorization_operations (status = 'pending')`, and `baskrel_payments.authorizations (status = 'open')`.
- In `cancel_if_unpaid()`: lock `SELECT store_id, summary_revision FROM baskrel_orders.orders WHERE order_id = $1 FOR UPDATE`; if missing, `row_store_id != store_i64`, or `summary_revision == -1`, return `Err(Error::Invalid)` before running `candidates()` or the replay fallback (and also run `ensure_no_unbackfilled_orders(tx).await?`).

- [ ] **Step 4: Run Postgres tests under `--all-features` and `--no-default-features`**

Run:
```bash
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --all-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features
```
Expected: PASS.

- [ ] **Step 5: Commit Task 4**

```bash
git add -- crates/baskrel-orders-postgres/src/unpaid.rs crates/baskrel-orders-postgres/tests/orders/cancellation.rs
git commit -m "feat(orders): scope unpaid expiry sweep by store and projection (#54)" -- crates/baskrel-orders-postgres/src/unpaid.rs crates/baskrel-orders-postgres/tests/orders/cancellation.rs
```

---

### Task 5: `baskrel-pos-postgres::commit_sale` Wiring (`OrderMeta` + `CommitSaleRequest::order_number`)

**Files:**
- Modify: `crates/baskrel-pos-postgres/src/checkout.rs`
- Modify: `crates/baskrel-pos-postgres/tests/pos.rs`
- Modify: `crates/baskrel-pos-postgres/tests/wave4_ports.rs`
- Modify: `tools/store-check/full-year/src/pos.rs`

**Interfaces:**
- Consumes from Tasks 2–3: `orders::OrderMeta`, `orders::accept`, `orders::list_orders`, `orders::get_order_summary_by_number`.
- Produces in `baskrel_pos_postgres::checkout`:
  - `CommitSaleRequest<'a, C, U>` adds `pub order_number: Option<&'a str>`.

- [ ] **Step 1: Write failing POS integration tests in `crates/baskrel-pos-postgres/tests/pos.rs`**

Add tests verifying:
1. `pos_sales_appear_in_order_read_model_with_number_customer_and_channel`: commit a POS sale with `order_number: Some("POS-1001")`, basket `customer_id`, and `channel: "pos"` (open partial, completed, aborted, and returned sales); query `orders::list_orders` filtered by `store_id`, `channel`, `customer_id`, `status`, and `OrderNumberQuery::Prefix("POS-")` plus `orders::get_order_summary_by_number`, verifying exact totals, captured, refunded, and balance.
2. `pos_commit_sale_replay_with_changed_order_number_returns_order_conflict`: commit with `order_number: Some("POS-2001")`, replay same `request_key` with `order_number: Some("POS-2002")` -> returns `Err(baskrel_pos_postgres::Error::Order(baskrel_orders_postgres::Error::Conflict))`; exact replay with `Some("POS-2001")` succeeds with `replayed = true`.
3. `pos_commit_sale_rolls_back_when_basket_customer_changes_between_preview_and_lock`: exercise the `locked_customer_id != provisional_customer_id` check (or verify atomic rollback if `Stale` triggers) so no orphan `baskrel_orders.orders` row survives.

- [ ] **Step 2: Run POS tests to verify compilation fails on new `order_number` field**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-pos-postgres --test pos`
Expected: FAIL (no field `order_number` on `CommitSaleRequest`).

- [ ] **Step 3: Implement `CommitSaleRequest::order_number` and canonical-lock-order `customer_id` wiring in `checkout.rs`**

- Add `pub order_number: Option<&'a str>` to `CommitSaleRequest`.
- Before Step 1 (`orders::accept`), read unlocked `preview_basket` when `req.basket_id` is `Some` and compute `provisional_customer_id: Option<u64> = preview_basket.as_ref().and_then(|b| b.customer_id()).or_else(|| req.coupon.and_then(|c| c.customer_id))`.
- Build `OrderMeta { store_id: req.store, customer_id: provisional_customer_id, order_number: req.order_number.map(str::to_owned), channel: Some(req.channel.trim().to_owned()) }` (rejecting empty trimmed `req.channel` with `Error::Invalid` before calling `accept`, consistent with `baskrel_pos.sales` CHECK constraint).
- Pass `&meta` to `orders::accept(tx, req.order_id, &meta, req.order)`.
- At Step 3 after locking the basket, compute `locked_customer_id: Option<u64> = basket_locked.as_ref().and_then(|(_, _, b)| b.customer_id()).or_else(|| req.coupon.and_then(|c| c.customer_id))`; assert `locked_customer_id == provisional_customer_id` (returning `Err(Error::Stale)` on mismatch so the transaction rolls back), then convert to `expected_customer_id: Option<i64>` via `positive_i64`.
- Update existing `CommitSaleRequest` literals in `crates/baskrel-pos-postgres/tests/pos.rs`, `crates/baskrel-pos-postgres/tests/wave4_ports.rs`, and `tools/store-check/full-year/src/pos.rs` with `order_number: None`.

- [ ] **Step 4: Run POS and `store-check` tests**

Run:
```bash
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-pos-postgres --all-features
cargo +stable check --workspace --all-targets --all-features --locked
```
Expected: PASS.

- [ ] **Step 5: Commit Task 5**

```bash
git add -- crates/baskrel-pos-postgres tools/store-check/full-year/src/pos.rs
git commit -m "feat(pos): populate order read-model metadata and order_number on commit_sale (#54)" -- crates/baskrel-pos-postgres tools/store-check/full-year/src/pos.rs
```

---

### Task 6: Documentation, Upgrade Notes (`0.45.0.json`), and Full CI Verification

**Files:**
- Modify: `docs/upgrades/0.45.0.json`
- Modify: `docs/pages/reference/selling/order-actions.md`
- Modify: `docs/pages/how-to/selling/troubleshoot.md`
- Modify: `docs/pages/how-to/selling/pos.md`
- Modify: `docs/pages/reference/woocommerce.md`
- Modify: `docs/pages/reference/transactions.md`
- Modify: `docs/pages/how-to/selling/cancellations.md`
- Modify: `docs/pages/how-to/selling/manual-order.md`
- Modify: `docs/pages/how-to/selling/checkout.md`
- Modify: `docs/guide/public/checkout.md`
- Modify: `docs/pages/how-to/products/shortfalls.md`

- [ ] **Step 1: Update `docs/upgrades/0.45.0.json`**

Add all new/changed APIs (`baskrel-orders`, `baskrel-orders-postgres`, `baskrel-pos-postgres`), migration `0015_order_read_model.sql`, behaviour review for orders/payments/reports, and the upgrade requirement to backfill all pre-0.45 rows with `rebuild_order_summary` (with `payments` enabled for stores with payment history) before serving reads or writes.

- [ ] **Step 2: Update all affected guide and reference pages**

Update:
- `docs/pages/reference/selling/order-actions.md`, `docs/pages/how-to/selling/troubleshoot.md`, `docs/pages/how-to/selling/pos.md`, `docs/pages/reference/woocommerce.md` (#54 required guide pages, answering "Which orders are still open from last week?").
- `docs/pages/reference/transactions.md`, `docs/pages/how-to/selling/cancellations.md`, `docs/pages/how-to/selling/manual-order.md`, `docs/pages/how-to/selling/checkout.md`, `docs/guide/public/checkout.md`, `docs/pages/how-to/products/shortfalls.md` (updated `accept(&OrderMeta)`, `unpaid_candidates`/`cancel_if_unpaid` with `store_id`, `CommitSaleRequest::order_number`, and backfill guard).

- [ ] **Step 3: Run full CI verification suite**

Run:
```bash
python3 -I -B scripts/test_check_release.py
python3 -I -B scripts/check-release.py --base origin/main
python3 -I -B tools/guide-mcp/test_guide.py
python3 -I -B tools/guide-mcp/guide.py --export-public > /dev/null
python3 -I -B tools/guide-mcp/guide.py --internal < /dev/null
cargo +stable fmt --all -- --check
cargo +stable clippy --workspace --all-targets --locked -- -D warnings
cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo +stable test --workspace --locked
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh --workspace --all-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features
```
Also verify coverage (`cargo +stable llvm-cov` if installed) and check `git diff origin/main --stat`.
Expected: All commands exit 0 with zero warnings or failures.

- [ ] **Step 4: Commit Task 6**

```bash
git add -- docs/
git commit -m "docs: document order read model APIs, migration 0013, and 0.45.0 upgrade notes (#54)" -- docs/
```
