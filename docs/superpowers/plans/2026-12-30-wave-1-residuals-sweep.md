# Wave 1 Residual Sweep Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Close the five Wave 1 load-bearing residual items (per-item inquiry claiming, locked `request_authorize` plus over-capture revision gating, commit-time refund `requested_ms` seeding plus repeat identical-amount refund ambiguity escalation, single-component pack-multiplier return guard coverage, and `docs/upgrades/0.44.0.json` polish) without breaking any feature matrix, Track 1, or Track 2 verification.

**Architecture:** Keep all fixes surgical across `baskrel-payments`, `baskrel-payments-postgres`, `baskrel-orders-postgres`, and `docs/upgrades/0.44.0.json`. No new workspace crates, no new external dependencies in `Cargo.lock`, no new SQL migrations (existing schemas already store `order_revision` and `attempt_inquiries`), no DB triggers/stored procedures/cross-schema FKs, and zero edits to `tools/store-check/full-year/src` (which compiles against both `c5d3c26` and `HEAD`).

**Tech Stack:** Rust `1.101.0` (`edition = "2024"`, `resolver = "3"`), `sqlx`, PostgreSQL 18, `tokio`.

**Spec:** Wave 1 residual items from the Wave 1 re-review and `docs/upgrades/0.44.0.json` polish scope in this coordinator brief (no separate external spec file; rulings without a separate spec are recorded in the SDD ledger as provisional).

## Global Constraints

- Prefix Rust/Postgres shell commands with `export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:/opt/homebrew/opt/postgresql@18/bin:/opt/homebrew/bin:$PATH"`.
- Zero merchant-specific names, private repo links, real SKUs/customers/codes, credentials, or `/Users/...` local paths in code, migrations, plans, docs, or commit messages.
- Zero new external crates in `Cargo.lock`, zero DB triggers, zero stored procedures, zero cross-schema foreign keys, zero edits to base-branch (`origin/main` `0.43.0`) migrations.
- Preserve all `--no-default-features` and `--all-features` feature matrices across the workspace.
- Keep `tools/store-check` (Track 1) and `tools/store-check/full-year` (Track 2, comparing `c5d3c26` vs `HEAD`) 100% green; never call post-`c5d3c26` APIs from `tools/store-check/full-year/src`.
- Strict TDD per task (failing test first, minimal fix, verify green, commit with Conventional Commits).
- Use `scripts/check-postgres.sh` (or disposable `BASKREL_TEST_DATABASE_URL`) for PG integration tests.

## Review Focus

- Mid-batch panic or abort inside `gateway.inquire_status` on item #1 leaves item #2's durable `inquiry_attempts` at `0` in both `poll_pending_attempts` and `reconcile_pending_authorization_ops`, while item #1's budget is durably consumed (`1`) immediately before dispatch.
- Concurrent resolution of item #2 between the initial pending-row snapshot and item #2's per-item claim transaction skips item #2 without burning inquiry budget or dispatching HTTP.
- Direct `start_capture_from_authorization` or `validate_capture` call with `order_gross.minor > authorized_order_gross.minor` but `order_revision <= authorized_order_revision` (or negative `order_revision`) is rejected before mutating payment state; exact/under-capture at `order_revision == authorized_order_revision` still succeeds; `request_capture_from_authorization` forwards the pre-capture revision (`command.expected`), not the newly pushed `RequestCapture` revision.
- `Action::RequestRefund` commits `attempt_inquiries.requested_ms = event.stamp.at_ms` so late polling exceeds `max_age_ms` and escalates without dispatching HTTP; a second identical-amount refund on the same `(account, currency, capture_id, amount_minor)` after a prior declined refund escalates without burning inquiry budget or dispatching HTTP.
- A classified standalone (`save_stock_components_classified(..., &[])`) 1-row pack-multiplier component (`quantity_thousandths = 6_000` on a `1_000` order line) is rejected by `return_line` with `Error::Invalid` and zero order/stock mutation, while `return_bundle_line` remains intact on marked multi-component bundles.

---

### Task 1: Per-item inquiry claiming in reconciliation workers

**Files:**
- Modify: `crates/baskrel-payments-postgres/src/worker.rs`
- Test: `crates/baskrel-payments-postgres/tests/authorizations.rs`

**Interfaces:**
- Consumes: `baskrel_payments_postgres::worker::{poll_pending_attempts, reconcile_pending_authorization_ops, PaymentInquiryPolicy, ReconcileCandidate, ReconcileReport}` (signatures unchanged).
- Produces: Same public signatures; behavioral guarantee that each eligible item is claimed in its own short committed DB transaction immediately before its individual `gateway.inquire_status` call.

- [ ] **Step 1: Write failing mid-batch panic regression tests in `crates/baskrel-payments-postgres/tests/authorizations.rs`**
  - Add `poll_pending_attempts_claims_inquiry_budget_per_item_on_mid_batch_panic`: seed two unresolved authorization-linked capture attempts (`id1 < id2`) with `PaymentInquiryPolicy::single_shot()`, wrap a `PanicFirstGateway` (which panics on call #1 for `id1`) in `tokio::spawn`, assert the spawned task panicked, then query `baskrel_payments.attempt_inquiries` on a fresh connection and assert `id1` has `inquiry_attempts == 1` and `id2` has **no row or `inquiry_attempts == 0`**.
  - Add `reconcile_pending_authorization_ops_claims_inquiry_budget_per_item_on_mid_batch_panic`: seed two pending `authorize` operations (`op1 < op2`) with `PaymentInquiryPolicy::single_shot()`, supply ephemeral tokens for both, panic on call #1 for `op1` inside `tokio::spawn`, assert the spawned task panicked, then query `baskrel_payments.authorization_operations` on a fresh connection and assert `op1` has `inquiry_attempts == 1` and `op2` has `inquiry_attempts == 0`.
  - Add a concurrent-resolution check or verify in the worker tests that a concurrently resolved item #2 is skipped without claiming.
- [ ] **Step 2: Run the new tests to verify they fail**
  - Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh` (or targeted cargo test against disposable PG URL) and confirm both panic tests fail because item #2 was batch-claimed (`inquiry_attempts == 1`).
- [ ] **Step 3: Refactor `poll_pending_attempts` and `reconcile_pending_authorization_ops` in `crates/baskrel-payments-postgres/src/worker.rs`**
  - In `poll_pending_attempts`:
    - Phase A: read unresolved attempt rows ordered by `a.payment_id` with zero writes and zero `FOR UPDATE` locks; classify `AttemptRefState` (`Unlinked` -> `report.still_pending += 1`, `Corrupt` -> `report.errors += 1; report.escalated.push(payment_id)`).
    - Phase B: for each ready candidate, open a short `transaction(&mut *db, ...)` immediately before its HTTP call: verify the attempt still has `resolved_revision IS NULL` (if already resolved, return `ClaimOutcome::Resolved` and skip); insert into `baskrel_payments.attempt_inquiries ... ON CONFLICT DO NOTHING`; `SELECT requested_ms, inquiry_attempts ... FOR UPDATE`; if `!inquiry_allowed(...)` return `ClaimOutcome::Escalated`; increment `inquiry_attempts` and `last_inquired_ms` and commit. Outside any transaction, call `gateway.inquire_status(request).await` and validate outcome (keeping `seen_approved_refs` and `duplicate_in_db` checks).
  - In `reconcile_pending_authorization_ops`:
    - Phase A: read pending `authorization_operations` rows ordered by `o.operation_id` with zero writes and zero `FOR UPDATE` locks.
    - Phase B: for each candidate, if `op.kind == Authorize`, call `token_for_operation(op.operation_id)` first (if `None`, escalate without claiming or calling HTTP); then open a short `transaction(&mut *db, ...)` locking only this row `FOR UPDATE`: if `status != "pending"`, skip; if `!inquiry_allowed(...)`, escalate and skip; increment `inquiry_attempts` and `last_inquired_ms` and commit. Outside any transaction, call `gateway.inquire_status(request).await`. If final `Approved`/`Declined`, apply immediately in its own short `transaction(&mut *db, ...)` (keeping `Error::Database(_)` non-escalated).
  - Keep `report.escalated.sort_unstable()` before returning.
- [ ] **Step 4: Run targeted PG tests to verify Task 1 passes**
  - Run `baskrel-payments-postgres` PG integration tests via `scripts/check-postgres.sh` (or targeted test invocation). Verify 0 failures.
- [ ] **Step 5: Commit**
  - `git add crates/baskrel-payments-postgres/src/worker.rs crates/baskrel-payments-postgres/tests/authorizations.rs`
  - `git commit -m "fix(payments-postgres): claim inquiry budget per item before dispatch"`

### Task 2: Locked `request_authorize` helper and over-capture revision check

**Files:**
- Modify: `crates/baskrel-payments/src/authorization.rs`
- Test: `crates/baskrel-payments/tests/authorization.rs`
- Modify: `crates/baskrel-payments-postgres/src/authorizations.rs`
- Test: `crates/baskrel-payments-postgres/tests/authorizations.rs`
- Modify: `crates/baskrel-orders-postgres/src/lib.rs`
- Modify: `crates/baskrel-orders-postgres/src/revisions.rs`
- Test: `crates/baskrel-orders-postgres/tests/wave1.rs`

**Interfaces:**
- Produces in `baskrel-payments`:
  `Authorization::validate_capture(&self, amount: Money<C>, order_gross: Money<C>, order_net_captured: Money<C>, policy: OverCapturePolicy, current_revision: i64, now_ms: i64) -> Result<(), Error>`
  - Rejects `current_revision < 0` with `Err(Error::Invalid)`.
  - When `amount.minor > self.authorized.minor`, requires BOTH `order_gross.minor > self.authorized_order_gross.minor` AND `current_revision > self.authorized_order_revision` (returning `Err(Error::OverCaptureLimit)` otherwise).
- Produces in `baskrel-payments-postgres`:
  `pub async fn start_capture_from_authorization<C: Copy + Eq>(tx: &mut Tx<'_>, order_id: i64, revision: i64, currency_code: &str, authorization_id: u64, attempt: &Attempt<C>, order_gross: Money<C>, order_revision: i64, order_net_captured: Money<C>, policy: OverCapturePolicy, now_ms: i64) -> Result<(), Error>`
  - Rejects `order_revision < 0` with `Err(Error::Invalid)` and passes `order_revision` to `auth.validate_capture(...)`.
- Produces in `baskrel-orders-postgres` (`#[cfg(feature = "payments")]`, re-exported at crate root):
  `pub async fn request_authorize<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(tx: &mut Tx<'_>, order_id: i64, currency: C, operation_id: u64, account: &str, amount: Money<C>, provider_order_id: &str, requested_ms: i64, expires_ms: i64) -> Result<bool, Error>`
  - Calls `load(tx, order_id, currency)` first (locking `baskrel_orders.orders` `FOR UPDATE` before touching `baskrel_payments`), snapshots `order.totals().gross` and `i64::try_from(order.history().len())`, and delegates to `baskrel_payments_postgres::start_authorize`.
- Updates `request_capture_from_authorization` in `crates/baskrel-orders-postgres/src/revisions.rs` to snapshot `order_revision = i64::try_from(order.history().len())` **before** calling `order.apply(...)` and pass it to `start_capture_from_authorization`.

- [ ] **Step 1: Write failing unit and PG tests**
  - `crates/baskrel-payments/tests/authorization.rs`: update existing `validate_capture` calls to pass `current_revision` (`0` for non-over-capture, `1` for valid over-capture tests) and add assertions proving:
    - `order_gross` raised (`12_000 > 10_000`) with `current_revision == authorized_order_revision` (`0`) returns `Err(Error::OverCaptureLimit)`.
    - `order_gross` raised with `current_revision < authorized_order_revision` returns `Err(Error::OverCaptureLimit)`.
    - `current_revision == -1` returns `Err(Error::Invalid)`.
    - `order_gross` unchanged with `current_revision > authorized_order_revision` (`1 > 0`) still returns `Err(Error::OverCaptureLimit)`.
    - `order_gross` raised AND `current_revision > authorized_order_revision` (`1 > 0`) succeeds.
  - `crates/baskrel-payments-postgres/tests/authorizations.rs`: update `start_capture_from_authorization` calls to pass `order_revision` and assert over-capture with raised `order_gross` but `order_revision == 0` fails with `Error::OverCaptureLimit` (and `order_revision == -1` fails with `Error::Invalid`), while `order_revision == 1` with raised `order_gross` succeeds.
  - `crates/baskrel-orders-postgres/tests/wave1.rs`: add `request_authorize_locks_order_snapshots_terms_and_checks_replay_and_conflict` verifying:
    - Fresh call returns `Ok(true)` and stores exact `order.totals().gross` and `order.history().len()` (including after an `Add` revision so `order_revision == 1` and raised gross are snapshotted).
    - Exact retry returns `Ok(false)`.
    - Retry with mismatched amount/provider_order_id/expires_ms returns `Err(Error::Payment(pay::Error::Conflict))`.
    - Retry after a subsequent `Add` revision changes order gross/revision returns `Err(Error::Payment(pay::Error::Conflict))`.
    - Non-existent order returns `Err(Error::Invalid)` without reserving `baskrel_payments.identities`.
    - Also confirm in `request_capture_from_authorization` that attempting over-capture without any order revision after `request_authorize` fails with `Err(Error::Payment(pay::Error::OverCaptureLimit))` even when `policy` permits over-capture (and check `order.history().len()` before `RequestCapture` is used, not `revision`).
- [ ] **Step 2: Run tests to verify failure**
  - Run `cargo +stable test -p baskrel-payments --test authorization` (fails to compile on arity mismatch / new tests).
- [ ] **Step 3: Implement changes in `baskrel-payments`, `baskrel-payments-postgres`, and `baskrel-orders-postgres`**
  - Update `Authorization::validate_capture` in `crates/baskrel-payments/src/authorization.rs` (plus doc comment).
  - Update `start_capture_from_authorization` in `crates/baskrel-payments-postgres/src/authorizations.rs` (plus doc comment).
  - Add and re-export `request_authorize` in `crates/baskrel-orders-postgres/src/{revisions.rs, lib.rs}` under `#[cfg(feature = "payments")]`, and pass pre-capture `order_revision` in `request_capture_from_authorization`.
- [ ] **Step 4: Run targeted unit and PG tests**
  - Run `cargo +stable test -p baskrel-payments --test authorization`, plus PG tests for `baskrel-payments-postgres` and `baskrel-orders-postgres` (including `--features payments,inventory`). Verify 0 failures.
- [ ] **Step 5: Commit**
  - `git add crates/baskrel-payments/src/authorization.rs crates/baskrel-payments/tests/authorization.rs crates/baskrel-payments-postgres/src/authorizations.rs crates/baskrel-payments-postgres/tests/authorizations.rs crates/baskrel-orders-postgres/src/lib.rs crates/baskrel-orders-postgres/src/revisions.rs crates/baskrel-orders-postgres/tests/wave1.rs`
  - `git commit -m "feat(orders-postgres): add locked request_authorize and require revision advance for over-capture"`

### Task 3: Commit-time refund `requested_ms` seeding and repeat-refund ambiguity escalation

**Files:**
- Modify: `crates/baskrel-payments-postgres/src/lib.rs`
- Modify: `crates/baskrel-payments-postgres/src/recovery.rs`
- Modify: `crates/baskrel-payments-postgres/src/authorizations.rs`
- Modify: `crates/baskrel-payments-postgres/src/worker.rs`
- Modify: `crates/baskrel-orders-postgres/src/revisions.rs`
- Test: `crates/baskrel-payments-postgres/tests/authorizations.rs`
- Test: `crates/baskrel-orders-postgres/tests/wave1.rs`

**Interfaces:**
- Produces in `baskrel-payments-postgres`:
  `pub async fn seed_attempt_inquiry(tx: &mut Tx<'_>, payment_id: u64, requested_ms: i64) -> Result<(), Error>`
  - Rejects `payment_id == 0 || requested_ms < 0` with `Err(Error::Invalid)`.
  - Inserts `(payment_id, requested_ms, 0)` into `baskrel_payments.attempt_inquiries`.
- Reused in `start_capture_from_authorization` (replacing the inline `INSERT INTO baskrel_payments.attempt_inquiries`) and called in `baskrel-orders-postgres/src/revisions.rs::append` when handling `Action::RequestRefund { .. }` with `event.stamp.at_ms`.
- In `baskrel-payments-postgres/src/worker.rs::poll_pending_attempts` (inside the per-item short claim tx, before checking/burning inquiry budget or calling `gateway.inquire_status`):
  - For `Kind::Refund { capture_id }`, query whether any prior declined refund attempt exists with the same `(account, currency, capture_id, amount_minor)` (`prev.payment_id <> current AND prev.resolved_revision IS NOT NULL AND prev.provider_reference IS NULL`). If so, escalate (`report.errors += 1; report.escalated.push(payment_id)`) without incrementing `inquiry_attempts` and without calling `gateway.inquire_status`.

- [ ] **Step 1: Write failing PG tests**
  - `crates/baskrel-orders-postgres/tests/wave1.rs`: add `request_refund_seeds_attempt_inquiry_requested_ms_and_expires_on_late_poll` verifying that committing `Action::RequestRefund` with `stamp(1_000)` immediately inserts `baskrel_payments.attempt_inquiries` with `requested_ms == 1_000` and `inquiry_attempts == 0`, and that calling `poll_pending_attempts` at `now_ms = 121_001` with `PaymentInquiryPolicy::moneris_default()` (`max_age_ms = Some(120_000)`) escalates the refund with `0` HTTP calls and `inquiry_attempts == 0`.
  - `crates/baskrel-payments-postgres/tests/authorizations.rs`: add `poll_pending_attempts_escalates_repeat_identical_amount_refund_after_prior_decline` verifying:
    - Refund `R1` for `200` minor on capture `C` is resolved as declined (`provider_reference IS NULL`).
    - Pending refund `R2` for `200` minor on the same capture `C` is escalated by `poll_pending_attempts` with `errors == 1`, `escalated == vec![R2]`, `0` HTTP calls, and `inquiry_attempts == 0` (even if the mock gateway would return `Declined` or `Approved`).
    - Pending refund `R3` for a *different* amount (`150` minor) on the same capture `C` is NOT treated as ambiguous and polls cleanly to `Approved`.
    - Also add a check that a prior *approved* refund (`provider_reference IS NOT NULL`) for `200` minor does NOT falsely trigger prior-declined ambiguity when `R4` returns a distinct `provider_reference`, while replaying `R1`'s approval ref still escalates via `duplicate_in_db`.
- [ ] **Step 2: Run targeted PG tests to verify failure**
  - Run tests and confirm late-poll refund is not pre-seeded (polls with `requested_ms = 121_001`) and `R2` is dispatched instead of escalated.
- [ ] **Step 3: Implement `seed_attempt_inquiry`, `RequestRefund` seeding, and repeat-refund ambiguity detection**
  - Add `pub async fn seed_attempt_inquiry` in `crates/baskrel-payments-postgres/src/recovery.rs` and re-export from `lib.rs`.
  - Call `seed_attempt_inquiry` from `start_capture_from_authorization` and from `Action::RequestRefund` in `crates/baskrel-orders-postgres/src/revisions.rs::append` (passing `event.stamp.at_ms`).
  - Add `has_prior_declined_same_amount_refund` check inside `poll_pending_attempts`'s per-item claim transaction in `crates/baskrel-payments-postgres/src/worker.rs` before inserting/incrementing `attempt_inquiries` and before dispatching HTTP. Document why `poll_pending_attempts` fails closed for providers without a wire-level refund attempt-ID field.
  - Keep `poll_pending_attempts`'s `INSERT ... ON CONFLICT DO NOTHING` fallback for legacy/direct `start_payment` refund rows lacking an `attempt_inquiries` row.
- [ ] **Step 4: Run targeted PG tests to verify Task 3 passes**
  - Verify `baskrel-payments-postgres` and `baskrel-orders-postgres` PG tests pass with 0 failures.
- [ ] **Step 5: Commit**
  - `git add crates/baskrel-payments-postgres/src/lib.rs crates/baskrel-payments-postgres/src/recovery.rs crates/baskrel-payments-postgres/src/authorizations.rs crates/baskrel-payments-postgres/src/worker.rs crates/baskrel-orders-postgres/src/revisions.rs crates/baskrel-payments-postgres/tests/authorizations.rs crates/baskrel-orders-postgres/tests/wave1.rs`
  - `git commit -m "fix(payments-postgres): seed refund inquiry time at commit and escalate repeat declines"`

### Task 4: Pin single-component pack-multiplier rejection in `return_line`

**Files:**
- Modify: `crates/baskrel-orders-postgres/tests/wave1.rs`
- Note: `ensure_ordinary_return_allowed` in `crates/baskrel-orders-postgres/src/revisions.rs` (called by `return_line` and `apply`) already checks `components[0].quantity_thousandths != original_quantity.thousandths`. Do NOT duplicate this logic in `returns.rs`; pin the exact classified-standalone pack-multiplier contract (`6_000` on a `1_000` line) with a dedicated PG regression test.

**Interfaces:**
- Consumes: `baskrel_orders_postgres::{return_line, return_bundle_line, save_stock_components_classified}`.
- Produces: Regression proof that `return_line` rejects a classified standalone 1-row pack-multiplier component (`quantity_thousandths = 6_000` on a `1_000` line) with `Error::Invalid` and zero order/stock mutation, while `return_bundle_line` continues working on marked bundles.

- [ ] **Step 1: Add regression test `return_line_rejects_classified_pack_multiplier_without_mutation` in `crates/baskrel-orders-postgres/tests/wave1.rs`**
  - Accept a 1-line product order with `quantity = 1_000`.
  - Call `save_stock_components_classified(tx, id, 0, &[StockComponent { line_id: 1, location_id: id, variant_id: 7, quantity_thousandths: 6_000 }], &[])`.
  - Load/reserve/capture `6_000` units of variant `7`, complete the order (`revision == 1`).
  - Call `return_line` with `quantity = 1_000` mapping to `(id, 7)` and assert `Err(Error::Invalid)`.
  - Assert order `history().len() == 1`, `on_hand == 0`, `available == 0`, and reservation `state == "captured"`.
  - Also confirm `return_line` doc comment in `crates/baskrel-orders-postgres/src/returns.rs` stays accurate (already delegates to `ensure_ordinary_return_allowed`; do not edit production code unnecessarily).
- [ ] **Step 2: Run the new test against PostgreSQL (and prove via code/mutation check that removing the `quantity_thousandths` check would fail it)**
  - Run `baskrel-orders-postgres` PG test via `scripts/check-postgres.sh` (or targeted test invocation). Verify green.
- [ ] **Step 3: Commit**
  - `git add crates/baskrel-orders-postgres/tests/wave1.rs`
  - `git commit -m "test(orders-postgres): pin pack-multiplier rejection in return_line"`

### Task 5: Polish `docs/upgrades/0.44.0.json`

**Files:**
- Modify: `docs/upgrades/0.44.0.json`

**Interfaces:**
- Consumes: Final public APIs and behavior from Tasks 1–4.
- Produces: Validated `docs/upgrades/0.44.0.json` passing `scripts/test_check_release.py` and `scripts/check-release.py --base origin/main`, with zero duplicate `(crate, item)` pairs in `api.changed`.

- [ ] **Step 1: Update `docs/upgrades/0.44.0.json`**
  - Add to `api.added`:
    - `"baskrel-orders-postgres: request_authorize"`
    - `"baskrel-payments-postgres: seed_attempt_inquiry"`
  - Add to `api.changed`:
    - `baskrel-payments` / `Authorization::validate_capture`: note new `current_revision: i64` parameter; over-capture requires BOTH `order_gross.minor > self.authorized_order_gross.minor` AND `current_revision > self.authorized_order_revision` (returning `Error::OverCaptureLimit` otherwise; `Error::Invalid` for `current_revision < 0`).
    - `baskrel-payments-postgres` / `start_capture_from_authorization`: note new `order_revision: i64` parameter (pre-capture order revision passed to `Authorization::validate_capture`).
  - Deduplicate the two duplicate `(crate, item)` pairs in `api.changed`:
    - Merge both `("baskrel-seo", "Error")` entries into one combining `#[non_exhaustive]` plus added variants `Regex`, `Redirect`, `RedirectLoop`, `Robots`, and `SitemapIndex`.
    - Merge both `("baskrel-templates-postgres", "Kind")` entries into one combining `#[non_exhaustive]` plus added variants `PageBlock`, `Banner`, and `Popup` (`'page_block'`, `'banner'`, `'popup'`).
  - Update `behavior.orders.review`, `rollback.limits`, and `actions` (specifically the payments cutover action) to document:
    - `request_authorize` locks the order row first (`baskrel_orders` before `baskrel_payments`), snapshots `order.totals().gross` and `order.history().len()`, and calls `start_authorize` atomically.
    - Over-capture requires both upward gross and `order_revision > authorized_order_revision`.
    - `Action::RequestRefund` seeds `baskrel_payments.attempt_inquiries.requested_ms` from `event.stamp.at_ms` at commit time via `seed_attempt_inquiry`.
    - `poll_pending_attempts` and `reconcile_pending_authorization_ops` claim inquiry budget per item immediately before each individual HTTP `inquire_status` call, and `poll_pending_attempts` escalates repeat identical-amount refunds after a prior declined refund on the same `(account, currency, capture_id, amount_minor)` without burning inquiry budget or dispatching an ambiguous inquiry.
    - Explicit operator guidance: `poll_pending_attempts` returns `ReconcileCandidate` entries and never mutates orders; callers must acquire the order lock and apply order-level `reconcile` or `reconcile_refund` inside the order transaction.
    - Explicit recovery limits for legacy plain non-composite capture references: unlinked direct captures with plain non-`order_id:txn_number` `provider_reference` values remain supported for direct capture reconciliation, whereas automated `poll_pending_attempts` refund status inquiries require canonical composite `order_id:txn_number` parent references and escalate refunds against plain-reference captures for manual operator reconciliation.
- [ ] **Step 2: Validate `docs/upgrades/0.44.0.json`**
  - Verify zero duplicate `(crate, item)` rows via `python3`.
  - Run `python3 -I -B scripts/test_check_release.py` and `python3 -I -B scripts/check-release.py --base origin/main`.
- [ ] **Step 3: Commit**
  - `git add docs/upgrades/0.44.0.json`
  - `git commit -m "docs(upgrades): document Wave 1 residual hardening and deduplicate 0.44.0 entries"`
