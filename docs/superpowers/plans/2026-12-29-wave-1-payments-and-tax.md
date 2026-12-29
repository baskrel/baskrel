# Wave 1 — Card Authorization Lifecycle, Sans-IO Moneris Adapter, Shipping/Fee Credits & Multi-Jurisdiction Tax Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver Wave 1 of the Full-Year Omnichannel Commerce Program in `baskrel`: SQLx-free payment gateway contracts and authorization domain rules (`baskrel-payments`), durable authorizations and out-of-transaction status-inquiry reconciliation (`baskrel-payments-postgres`), a sans-IO Canadian Moneris Gateway XML & Hosted Tokenization adapter (`baskrel-payments-moneris`), standalone partial/full shipping & fee credits plus atomic `Restock` / `Discard` / `Quarantine` return orchestration (`baskrel-inventory`, `baskrel-inventory-postgres`, `baskrel-orders`, `baskrel-orders-postgres`), and an effective-dated multi-jurisdiction tax schedule resolver (`baskrel-tax-postgres`).

**Architecture:** Pure domain logic and gateway/HTTP wire codecs stay strictly SQLx-free (`baskrel-payments`, `baskrel-payments-moneris`, `baskrel-inventory`, `baskrel-orders`), while PostgreSQL persistence lives in opt-in `baskrel-*-postgres` crates participating in caller-managed `baskrel_postgres::transaction` calls with their own schemas and embedded migration ledgers. External payment I/O executes strictly outside database transactions using durable pending records and idempotent reconciliation, and `baskrel-orders-postgres` preserves full `--no-default-features` optionality.

**Tech Stack:** Rust 1.101.0 (edition 2024, resolver 3, `rust-version = "1.101"`), Cargo workspace, PostgreSQL 15+, SQLx 0.9, `http` 1, `url` 2, `tokio` 1 (dev-dependencies / async worker).

**Spec:** [Full-Year Omnichannel Commerce Program — Baskrel Design](../specs/2026-12-29-full-year-commerce-program-design.md) (§2, §3, §5, §6 Wave 1)

## Global Constraints

- **Toolchain & MSRV:** Rust 1.101.0 (`rust-version.workspace = true`), edition 2024, resolver 3, MIT license, `publish = false`, shared workspace version `0.44.0` (unreleased relative to `origin/main` `0.43.0`).
- **Store-agnostic boundary:** Zero merchant-specific names, private repository links, private dataset identifiers, real SKUs/customers/codes, credentials, or developer local paths anywhere in code, migrations, docs, tests, or commit messages.
- **Domain / Postgres separation (Decision 002):** Pure domain & wire-codec crates must have zero SQLx dependency; PostgreSQL adapters own isolated schemas (`baskrel_payments`, `baskrel_inventory`, `baskrel_orders`, `baskrel_tax`) with embedded migration ledgers and zero SQL triggers or stored procedures. Preserve `baskrel-orders-postgres --no-default-features`.
- **Canonical lock ordering (Decisions 002, 009):** `orders` → `reservations` → sorted `balances` → `payment authorization/capture`. Never acquire a reservation row lock directly before calling `baskrel-inventory-postgres`.
- **External I/O & recovery (Decisions 003, 004):** All gateway network calls execute outside DB transactions. Expiry never auto-resolves an uncertain in-flight operation; reconciliation requires verified final gateway evidence.
- **Compatibility & verification (Decision 012):** Never edit previously released or base-branch migrations; mark new extensible error/input enums `#[non_exhaustive]` while keeping state enums exhaustive; update `docs/upgrades/0.44.0.json`; maintain `>= 90%` line coverage hygiene and `< 3 minutes` total test runtime; pass `fmt`, `clippy --all-targets --all-features --locked -- -D warnings`, `clippy -p baskrel-orders-postgres --no-default-features`, workspace tests, `check-postgres.sh --workspace --all-features`, `check-postgres.sh -p baskrel-orders-postgres --no-default-features`, `check-release.py --base origin/main`, and `check-store.sh origin/main HEAD`.

## Review Focus

1. **Uncertain in-flight attempt vs. authorization expiry race:** When `now_ms >= expires_ms` on an `Open` authorization that has an unresolved capture or void attempt, expiry marking must skip it (never resolving or expiring an uncertain operation). *(Pinned in Task 2)*
2. **Over-capture bounds & single-capture finality:** Capturing above the authorized amount must fail when `order.totals().gross` was not revised upward OR when it exceeds `OverCapturePolicy` tolerance; a second capture against an already-captured authorization must fail. *(Pinned in Tasks 1 & 2)*
3. **Hostile or ambiguous Moneris XML responses:** Oversized bodies (`> 64 KiB`), DTD/entity declarations, duplicate elements, `TimedOut != "false"`, `Complete != "true"`, mismatched `ReceiptId`/`TransType`/`TransAmount`, echoed parent `TransID`, non-200 HTTP status, or system error codes (`>= "900"`) must never be misclassified as `Approved` or `Declined`. *(Pinned in Task 3)*
4. **Partial shipping/fee credit before cancel & `NoRestock` quarantine stock accounting:** Partially crediting shipping on an open order then cancelling must credit only the remaining uncredited balance with exact cumulative tax; returning a captured unit with `ReturnDisposition::Quarantine` when `on_hand == 0` must restore physical `on_hand` while quarantining the unit so `available` stays `0`, `on_hand >= reserved` holds, and `blocks_reversal` prevents transitioning to `Restocked`. *(Pinned in Task 4)*
5. **Half-open effective-dated tax boundaries & deterministic jurisdiction precedence:** At exact transition instant `as_of_ms == effective_to_ms == next.effective_from_ms`, only the new revision applies (`[effective_from_ms, effective_to_ms)`); overlapping postal-prefix, region, and country rules must select strictly the most specific matching tier (longest postal prefix → region → country fallback) without mixing rates across tiers. *(Pinned in Task 5)*

---

## File Map

- **Create `crates/baskrel-payments/`** (`Cargo.toml`, `src/lib.rs`, `src/authorization.rs`, `src/gateway.rs`, `tests/authorization.rs`) — SQLx-free payment contracts: `ProviderReference`, `AuthorizationStatus`, `OverCapturePolicy`, `Authorization<C>`, gateway DTOs, and async `PaymentGateway<C>` trait.
- **Modify `crates/baskrel-payments-postgres/`** (`Cargo.toml`, `migrations/0004_authorizations.sql`, `src/lib.rs`, `src/recovery.rs`, `src/authorizations.rs`, `src/worker.rs`, `tests/authorizations.rs`) — Durable authorizations, pending authorize/void operations, authorization-linked captures, expiry alerting/marking, and out-of-transaction status-inquiry reconciliation worker.
- **Create `crates/baskrel-payments-moneris/`** (`Cargo.toml`, `src/lib.rs`, `src/hosted_tokenization.rs`, `src/xml.rs`, `src/codec.rs`, `tests/moneris.rs`) — Sans-IO Canadian Moneris Hosted Tokenization URL/message parser, Gateway XML request/response codecs (`res_preauth_cc`, `completion`, `purchasecorrection`, `refund`, `status_check`), and `MonerisGateway<T: HttpExchange>` adapter.
- **Modify `crates/baskrel-inventory/` & `crates/baskrel-inventory-postgres/`** (`baskrel-inventory/src/adjustment.rs`, `baskrel-inventory/src/lib.rs`, `baskrel-inventory-postgres/migrations/0007_return_dispositions.sql`, `baskrel-inventory-postgres/src/edits.rs`, `baskrel-inventory-postgres/src/lib.rs`, `baskrel-inventory-postgres/tests/returns.rs`) — `ReturnDisposition { Restock, Discard, Quarantine }`, `Reservation::adjust_return`, persisted return disposition auditing, and `stock_history` `'return_quarantine'` distinction.
- **Modify `crates/baskrel-orders/` & `crates/baskrel-orders-postgres/`** (`baskrel-orders/src/lib.rs`, `baskrel-orders/tests/charge_credits.rs`, `baskrel-orders-postgres/Cargo.toml`, `baskrel-orders-postgres/migrations/0010_charge_credits_and_returns.sql`, `baskrel-orders-postgres/src/lib.rs`, `baskrel-orders-postgres/src/revisions.rs`, `baskrel-orders-postgres/src/returns.rs`, `baskrel-orders-postgres/src/stock_links.rs`, `baskrel-orders-postgres/tests/wave1.rs`) — `Order::net_captured`, `Order::remaining_charge`, `Action::CreditCharge`, cancel double-credit protection, `request_capture_from_authorization`, and atomic `return_line` with `ReturnDisposition`.
- **Create `crates/baskrel-tax-postgres/`** (`Cargo.toml`, `migrations/0001_tax_schedules.sql`, `src/lib.rs`, `tests/schedules.rs`) — Effective-dated jurisdiction + tax-class schedule persistence and deterministic rate resolver for `baskrel-tax`.
- **Modify workspace & release files:** `Cargo.toml`, `README.md`, `docs/upgrades/0.44.0.json`, `tools/store-check/prove.sh` (verify latest `stock_history` migration targeting).

---

### Task 1: SQLx-Free `baskrel-payments` Crate (Authorization Domain & Gateway Trait)

**Files:**
- Modify: `Cargo.toml` (add `"crates/baskrel-payments"` to `[workspace].members`)
- Create: `crates/baskrel-payments/Cargo.toml`
- Create: `crates/baskrel-payments/src/lib.rs`
- Create: `crates/baskrel-payments/src/authorization.rs`
- Create: `crates/baskrel-payments/src/gateway.rs`
- Test: `crates/baskrel-payments/tests/authorization.rs`

**Interfaces:**
- Consumes: `baskrel_values::Money`
- Produces:
  - `baskrel_payments::Error` (`#[non_exhaustive]`: `Invalid`, `InvalidState`, `Currency`, `Amount`, `OverCaptureLimit`, `ExcessCapture`, `Overflow`)
  - `baskrel_payments::ProviderReference { order_id: String, txn_number: String }` with `ProviderReference::new(order_id: impl Into<String>, txn_number: impl Into<String>) -> Result<Self, Error>`, `encode(&self) -> String` (canonical `"{order_id}:{txn_number}"` after forbidding `':'` and whitespace in components), `decode(encoded: &str) -> Result<Self, Error>`
  - `baskrel_payments::AuthorizationStatus` (exhaustive: `Open`, `Captured`, `Voided`, `Expired`)
  - `baskrel_payments::OverCapturePolicy { max_over_capture_bps: u32, max_over_capture_minor: Option<i64> }` with `OverCapturePolicy::none()`, `max_capturable(&self, authorized_minor: i64) -> Result<i64, Error>`
  - `baskrel_payments::Authorization<C>` with `new(...) -> Result<Self, Error>`, `is_expired_at(&self, now_ms: i64) -> bool`, `is_expiring_soon(&self, now_ms: i64, warn_window_ms: i64) -> bool`, `validate_capture(&self, amount: Money<C>, order_gross: Money<C>, order_net_captured: Money<C>, policy: OverCapturePolicy) -> Result<(), Error>`, `validate_void(&self) -> Result<(), Error>`
  - `baskrel_payments::gateway::{GatewayOperation, AuthorizeRequest<C>, CaptureRequest<C>, VoidRequest, RefundRequest<C>, StatusInquiryRequest<C>, GatewayOutcome, StatusResult, GatewayError, PaymentGateway<C>}` where `GatewayOperation` is exhaustive (`Authorize`, `Capture`, `Void`, `Refund`) and `PaymentGateway<C>` defines native Rust 2024 async trait methods `authorize`, `capture`, `void`, `refund`, `inquire_status` returning `impl Future<Output = Result<..., GatewayError>> + Send`.

- [ ] **Step 1: Scaffold `crates/baskrel-payments` and write failing domain & gateway tests**

Add `"crates/baskrel-payments"` to `Cargo.toml`, create `crates/baskrel-payments/Cargo.toml` depending only on `baskrel-values`, and create `crates/baskrel-payments/tests/authorization.rs` testing:
- `provider_reference_validates_and_round_trips`: accepts valid alphanumeric/`-`/`_` components, round-trips `encode()`/`decode()`, rejects empty, whitespace, `"null"`, or `':'` inside components.
- `over_capture_policy_and_authorization_capture_bounds`:
  - `OverCapturePolicy::none()` allows exact and under-capture, rejects `+1` minor over-capture with `Err(Error::OverCaptureLimit)`.
  - `OverCapturePolicy { max_over_capture_bps: 1_500, max_over_capture_minor: Some(2_000) }` on a `10_000` ($100.00) auth caps at `11_500` (min of `+15%` and `+$20.00`); on a `20_000` ($200.00) auth caps at `22_000` (absolute cap wins).
  - Over-capture up to `11_500` fails with `Err(Error::ExcessCapture)` when `order_gross == 10_000` (no order revision), and succeeds when `order_gross == 11_500` and `order_net_captured == 0`.
  - Capture on `Captured`, `Voided`, or `Expired` authorization fails with `Err(Error::InvalidState)`.
  - `validate_void()` succeeds on `Open`, fails with `Err(Error::InvalidState)` otherwise.
- `expiry_alerting_only_flags_open_authorizations`: `is_expiring_soon(now_ms, warn_window_ms)` is `true` for `Open` when `expires_ms - now_ms <= warn_window_ms` (including already past `expires_ms`), `false` before the window, and always `false` for `Captured`/`Voided`/`Expired`.
- `gateway_trait_compiles_with_fake_implementation`: implements `PaymentGateway<u8>` on an in-memory mock and exercises `authorize`, `capture`, `void`, `refund`, `inquire_status` returning `GatewayOutcome::Approved`, `Declined`, `Uncertain`, and `StatusResult::PendingOrUnknown`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo +stable test -p baskrel-payments`
Expected: FAIL (missing modules/items).

- [ ] **Step 3: Implement `baskrel-payments` (`src/lib.rs`, `src/authorization.rs`, `src/gateway.rs`)**

- Keep `baskrel-payments` strictly free of `sqlx`, `tokio`, and HTTP crates.
- Implement `OverCapturePolicy::max_capturable` using checked `i128` arithmetic: `pct_delta = (authorized as i128 * bps as i128) / 10_000`, capped by `max_over_capture_minor` if `Some(cap)` (reject negative `cap`), added to `authorized` with checked `i64` narrowing.
- In `Authorization::validate_capture`, check `self.status == AuthorizationStatus::Open`, currency match across `self.authorized`, `amount`, `order_gross`, `order_net_captured`, `amount.minor > 0`, `order_net_captured.minor >= 0`, `order_gross.minor >= 0`, `amount.minor <= policy.max_capturable(self.authorized.minor)?`, and `order_net_captured.minor.checked_add(amount.minor) <= Some(order_gross.minor)` (returning `Error::ExcessCapture` if exceeded).
- Mark `Error` and `GatewayError` `#[non_exhaustive]`; keep `AuthorizationStatus`, `OperationKind`, `GatewayOutcome`, `StatusResult` exhaustive.

- [ ] **Step 4: Run tests and lints to verify pass**

Run: `cargo +stable test -p baskrel-payments && cargo +stable clippy -p baskrel-payments --all-targets -- -D warnings`
Expected: PASS (0 warnings).

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock crates/baskrel-payments
git commit -m "feat(payments): add SQLx-free authorization domain and gateway contracts"
```

---

### Task 2: `baskrel-payments-postgres` Durable Authorizations, Pending Operations & Reconciliation Worker

**Files:**
- Modify: `crates/baskrel-payments-postgres/Cargo.toml` (add `baskrel-payments` dependency; add `baskrel-postgres` dependency for worker transactions)
- Create: `crates/baskrel-payments-postgres/migrations/0004_authorizations.sql`
- Create: `crates/baskrel-payments-postgres/src/authorizations.rs`
- Create: `crates/baskrel-payments-postgres/src/worker.rs`
- Modify: `crates/baskrel-payments-postgres/src/lib.rs`
- Modify: `crates/baskrel-payments-postgres/src/recovery.rs`
- Test: `crates/baskrel-payments-postgres/tests/authorizations.rs`

**Interfaces:**
- Consumes: `baskrel_payments::{Authorization, AuthorizationStatus, OverCapturePolicy, ProviderReference, gateway::*}`, `baskrel_orders::payments::{Attempt, Kind, Outcome, Resolution}`, `baskrel_postgres::transaction`
- Produces:
  - `baskrel_payments_postgres::Error` (existing `#[non_exhaustive]` enum; add `Conflict`, `OverCaptureLimit`, `InvalidState` or map cleanly without breaking existing variants)
  - `baskrel_payments_postgres::AuthorizationOpKind` (exhaustive: `Authorize`, `Void`) and `baskrel_payments_postgres::AuthorizationOperation<C>` (`operation_id: u64`, `kind: AuthorizationOpKind`, `order_id: i64`, `authorization_id: Option<u64>`, `account: String`, `amount: Money<C>`, `provider_order_id: String`, `requested_ms: i64`, `expires_ms: Option<i64>`)
  - `baskrel_payments_postgres::start_authorize<C>(tx, order_id, operation_id, account, currency_code, amount, provider_order_id, requested_ms, expires_ms) -> Result<bool, Error>` (idempotent replay returns `Ok(false)` on identical fields, `Err(Error::Conflict)` on mismatch)
  - `baskrel_payments_postgres::resolve_authorize<C>(tx, operation_id, currency_code, currency, outcome: &GatewayOutcome) -> Result<Option<Authorization<C>>, Error>` (`Approved` inserts `authorizations` row with `authorization_id = operation_id` and returns `Some(auth)`; `Declined` marks op declined and returns `None`; `Uncertain` returns `Err(Error::Invalid)` — never resolves uncertain!)
  - `baskrel_payments_postgres::load_authorization<C>(tx, authorization_id, currency_code, currency) -> Result<Authorization<C>, Error>`
  - `baskrel_payments_postgres::start_capture_from_authorization<C>(tx, order_id, revision, currency_code, authorization_id, attempt: &Attempt<C>, order_gross: Money<C>, order_net_captured: Money<C>, policy: OverCapturePolicy) -> Result<(), Error>` (locks `authorizations FOR UPDATE`, verifies `Open`, verifies zero pending captures/voids on that auth, validates via `Authorization::validate_capture`, calls `start_payment(..., Kind::Capture, attempt)`, inserts `authorization_captures(payment_id, authorization_id)`)
  - `baskrel_payments_postgres::start_void_authorization<C>(tx, authorization_id, operation_id, currency_code, requested_ms) -> Result<bool, Error>` (locks `authorizations FOR UPDATE`, verifies `Open` and zero pending captures/voids on that auth, inserts pending `void` op)
  - `baskrel_payments_postgres::resolve_void_authorization(tx, operation_id, outcome: &GatewayOutcome) -> Result<bool, Error>` (`Approved` marks auth `voided` with `voided_ms` and returns `true`; `Declined` closes void op leaving auth `open` and returns `false`; `Uncertain` returns `Err(Error::Invalid)`)
  - `baskrel_payments_postgres::expiring_authorizations<C>(db, account, currency_code, currency, now_ms, warn_window_ms) -> Result<Vec<Authorization<C>>, Error>`
  - `baskrel_payments_postgres::mark_expired_authorizations(tx, account, now_ms) -> Result<Vec<u64>, Error>` (marks ONLY `Open` authorizations where `expires_ms <= now_ms` AND zero unresolved captures in `authorization_captures`/`attempts` AND zero pending `void` operations)
  - `baskrel_payments_postgres::worker::{PendingAttempt<C>, ReconcileCandidate<C>, ReconcileReport, poll_pending_attempts, reconcile_pending_authorization_ops}` — performs ALL `gateway.inquire_status(...)` calls strictly outside database transactions!

- [ ] **Step 1: Write migration `0004_authorizations.sql` and failing PostgreSQL integration tests**

Create `crates/baskrel-payments-postgres/migrations/0004_authorizations.sql` defining:
- `baskrel_payments.authorizations` (PK `authorization_id REFERENCES baskrel_payments.identities`, `order_id`, `account`, `currency`, `authorized_minor`, `provider_order_id`, `provider_txn_number`, `authorized_ms`, `expires_ms > authorized_ms`, `status IN ('open','captured','voided','expired')`, `captured_payment_id UNIQUE REFERENCES baskrel_payments.events(payment_id)`, `captured_minor`, `voided_ms`, `void_provider_txn_number`, `UNIQUE(account, provider_order_id, provider_txn_number)`, consistency CHECKs).
- `baskrel_payments.authorization_captures` (`payment_id PRIMARY KEY REFERENCES baskrel_payments.attempts(payment_id)`, `authorization_id NOT NULL REFERENCES baskrel_payments.authorizations(authorization_id)`).
- `baskrel_payments.authorization_operations` (`operation_id PRIMARY KEY REFERENCES baskrel_payments.identities`, `kind IN ('authorize','void')`, `order_id`, `authorization_id REFERENCES baskrel_payments.authorizations`, `account`, `currency`, `amount_minor`, `provider_order_id`, `requested_ms`, `expires_ms`, `status IN ('pending','approved','declined')`, `occurred_ms`, `provider_txn_number`, partial unique indexes for at-most-one pending `void` per `authorization_id` and at-most-one pending `authorize` per `(order_id, account)`).

Create `crates/baskrel-payments-postgres/tests/authorizations.rs` covering:
- `authorize_capture_exact_under_and_over_within_policy`: tests exact capture, under-capture closing auth, over-capture rejected before `order_gross` rises and rejected above policy tolerance, over-capture accepted after `order_gross` rises within tolerance, and second capture rejected on closed auth.
- `void_authorization_lifecycle_and_mutual_exclusion`: pending void blocks `start_capture_from_authorization`; pending capture blocks `start_void_authorization`; declined void leaves auth `Open`; approved void transitions auth to `Voided`.
- `expiry_never_resolves_uncertain_in_flight_capture_or_void` *(Review Focus #1)*: creates 3 expired `Open` authorizations — one idle, one with pending capture, one with pending void; `mark_expired_authorizations` transitions ONLY the idle one to `Expired`, leaving both in-flight authorizations `Open`; `expiring_authorizations` surfaces only idle approaching/past expiry.
- `reconciliation_worker_inquires_outside_transaction_and_reconciles_idempotently`: uses a mock `PaymentGateway` that asserts no DB lock is held during `inquire_status`, resolves pending `authorize` and `void` ops cleanly, leaves `PendingOrUnknown` / transport errors pending in `ReconcileReport`, and produces verified `ReconcileCandidate` entries from `poll_pending_attempts` for order-level capture/refund reconciliation.

- [ ] **Step 2: Run test to verify it fails**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-payments-postgres`
Expected: FAIL (missing modules/functions).

- [ ] **Step 3: Implement `authorizations.rs`, `worker.rs`, and hook `resolve_payment` in `recovery.rs`**

- In `recovery.rs::resolve_payment`: after recording a confirmed capture (`Kind::Capture`, `reference.is_some()`), query `baskrel_payments.authorization_captures` for `payment_id`; if linked, lock and update `baskrel_payments.authorizations SET status='captured', captured_payment_id=$1, captured_minor=$2 WHERE authorization_id=$3 AND status='open'` (erroring with `Error::Invalid` if `rows_affected != 1`).
- In `authorizations.rs`: implement `start_authorize`, `resolve_authorize`, `load_authorization`, `start_capture_from_authorization`, `start_void_authorization`, `resolve_void_authorization`, `expiring_authorizations`, `mark_expired_authorizations`, and `authorization_for_payment(tx, payment_id)` with exact replay verification and strict conflict detection.
- In `worker.rs`: load pending items in a short read query (no open transaction), run `gateway.inquire_status` sequentially/async outside any DB transaction, and commit each verified final authorization-op resolution in its own `baskrel_postgres::transaction` call.

- [ ] **Step 4: Run PostgreSQL tests and lints to verify pass**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-payments-postgres && cargo +stable clippy -p baskrel-payments-postgres --all-targets -- -D warnings`
Expected: PASS (0 warnings, all existing `confirmed.rs` + new `authorizations.rs` tests green).

- [ ] **Step 5: Commit**

```bash
git add Cargo.lock crates/baskrel-payments-postgres
git commit -m "feat(payments-postgres): add durable authorizations, expiry guards, and status reconciliation worker"
```

---

### Task 3: Sans-IO `baskrel-payments-moneris` Crate (Canadian Moneris Gateway XML & Hosted Tokenization)

**Files:**
- Modify: `Cargo.toml` (add `"crates/baskrel-payments-moneris"` to `[workspace].members`)
- Create: `crates/baskrel-payments-moneris/Cargo.toml`
- Create: `crates/baskrel-payments-moneris/src/lib.rs`
- Create: `crates/baskrel-payments-moneris/src/hosted_tokenization.rs`
- Create: `crates/baskrel-payments-moneris/src/xml.rs`
- Create: `crates/baskrel-payments-moneris/src/codec.rs`
- Test: `crates/baskrel-payments-moneris/tests/moneris.rs`

**Interfaces:**
- Consumes: `http = "1"`, `url = "2"`, `baskrel_payments::{ProviderReference, gateway::*}`, `baskrel_values::Money`
- Produces:
  - `baskrel_payments_moneris::Environment` (`Sandbox`, `Production`) with `gateway_url(&self) -> &'static str`, `hosted_tokenization_origin(&self) -> &'static str`
  - `baskrel_payments_moneris::Credentials` (runtime-only `store_id`, `api_token`, `environment`, `timezone_offset_minutes: i32`; custom `Debug` redacting `api_token`)
  - `baskrel_payments_moneris::TemporaryToken` (validated `ot-...` safe token)
  - `baskrel_payments_moneris::HostedTokenizationConfig` (`environment`, `profile_id`, `pmmsg: bool` default `true`, `enable_exp: bool`, `enable_cvd: bool`, `display_labels: bool`, optional CSS params) + `hosted_tokenization_url(&config) -> Result<String, Error>` + `parse_tokenization_message(origin: &str, expected_origin: &str, payload: &str) -> Result<TemporaryToken, Error>`
  - `baskrel_payments_moneris::MonerisCodec` with sans-IO builders & parsers:
    - `build_preauth(&self, token: &TemporaryToken, order_id: &str, amount_minor: i64, status_check: bool) -> Result<http::Request<Vec<u8>>, Error>`
    - `build_completion(&self, auth_ref: &ProviderReference, amount_minor: i64, status_check: bool) -> Result<http::Request<Vec<u8>>, Error>`
    - `build_void(&self, auth_ref: &ProviderReference, status_check: bool) -> Result<http::Request<Vec<u8>>, Error>`
    - `build_refund(&self, capture_ref: &ProviderReference, amount_minor: i64, status_check: bool) -> Result<http::Request<Vec<u8>>, Error>`
    - `parse_response(&self, expected: &ExpectedReceipt<'_>, response: &http::Response<Vec<u8>>) -> Result<GatewayOutcome, Error>`
  - `baskrel_payments_moneris::HttpExchange` trait + `MonerisGateway<T: HttpExchange>` implementing `baskrel_payments::gateway::PaymentGateway<C>`

- [ ] **Step 1: Scaffold `crates/baskrel-payments-moneris` and write failing golden & adversarial tests**

Add `"crates/baskrel-payments-moneris"` to `Cargo.toml`, create `Cargo.toml` depending only on `http = "1"`, `url = "2"`, `serde_json = "1"`, `baskrel-payments`, `baskrel-values` (all already in `Cargo.lock`!).
Create `crates/baskrel-payments-moneris/tests/moneris.rs` testing:
- `hosted_tokenization_url_and_postmessage_validation`: builds exact sandbox (`esqa.moneris.com/HPPtoken/index.php?...&pmmsg=true...`) and production (`www3.moneris.com/HPPtoken/index.php?...`) URLs, rejects invalid `profile_id`, verifies `parse_tokenization_message` accepts matching origin + valid `ot-...` JSON payload and rejects wrong origin, error `responseCode`, or malformed token.
- `xml_request_golden_formats_and_escaping`: verifies exact XML payloads for `res_preauth_cc`, `completion`, `purchasecorrection`, `refund`, and `<status_check>true</status_check>`; verifies exact minor-unit formatting (`105` -> `"1.05"`, `200` -> `"2.00"`, `5` -> `"0.05"`), XML escaping in `store_id`/`api_token`, and redacted `Debug` output for `Credentials` (never contains `api_token`).
- `xml_response_approved_declined_and_adversarial_rejection` *(Review Focus #3)*:
  - Approved `027` receipt returns `GatewayOutcome::Approved { provider_ref, occurred_ms }` with exact civil-date epoch conversion.
  - Issuer declines (`"050"`, `"051"`, `"055"`, `"056"`, `"057"`, `"058"`, `"059"`) return `GatewayOutcome::Declined`.
  - System errors (`"900"`, `"983"`, `"null"`), `TimedOut=true`, `Complete=false` return `GatewayOutcome::Uncertain` (never `Approved` or `Declined`!).
  - Non-200 HTTP status, body `> 64 KiB`, `<!DOCTYPE>` / `<!ENTITY>`, duplicate `<ResponseCode>`, mismatched `ReceiptId`/`TransType`/`TransAmount`, or echoed parent `TransID` on completion/refund fail closed (`Err(...)` / `Uncertain`, never `Approved`/`Declined`).
- `moneris_gateway_implements_payment_gateway_with_mock_exchange`: exercises `authorize`, `capture`, `void`, `refund`, and `inquire_status` through `MonerisGateway<MockHttp>` verifying HTTP requests and decoded outcomes.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo +stable test -p baskrel-payments-moneris`
Expected: FAIL (missing modules/items).

- [ ] **Step 3: Implement `hosted_tokenization.rs`, `xml.rs`, `codec.rs`, and `lib.rs`**

- Implement a compact, strict zero-dependency XML serializer (with `&`, `<`, `>`, `"`, `'` escaping) and strict XML reader for Moneris `<response><receipt>...</receipt></response>` envelopes rejecting `<!DOCTYPE`, `<!ENTITY`, nested unknown depth, duplicate receipt tags, unclosed tags, and payloads `> 65_536` bytes.
- Implement exact Howard Hinnant civil-from-days / days-from-civil Gregorian date-to-epoch conversion for `TransDate` (`YYYY-MM-DD`) + `TransTime` (`HH:MM:SS`) adjusted by `timezone_offset_minutes`, validating real calendar dates (leap years, month lengths, `00..=23`, `00..=59`, `00..=59`).
- Never retain raw response XML or card/PAN fields anywhere in returned structs or errors.

- [ ] **Step 4: Run tests and lints to verify pass**

Run: `cargo +stable test -p baskrel-payments-moneris && cargo +stable clippy -p baskrel-payments-moneris --all-targets -- -D warnings`
Expected: PASS (0 warnings).

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock crates/baskrel-payments-moneris
git commit -m "feat(payments-moneris): add sans-IO Canadian Moneris XML and Hosted Tokenization adapter"
```

---

### Task 4: Standalone Shipping/Fee Credits & Atomic `Restock` / `NoRestock` Return Transitions

**Files:**
- Modify: `crates/baskrel-inventory/src/adjustment.rs`
- Modify: `crates/baskrel-inventory/src/lib.rs`
- Create: `crates/baskrel-inventory-postgres/migrations/0007_return_dispositions.sql`
- Modify: `crates/baskrel-inventory-postgres/src/edits.rs`
- Modify: `crates/baskrel-inventory-postgres/src/lib.rs`
- Test: `crates/baskrel-inventory-postgres/tests/returns.rs`
- Modify: `crates/baskrel-orders/src/lib.rs`
- Test: `crates/baskrel-orders/tests/charge_credits.rs`
- Modify: `crates/baskrel-orders-postgres/Cargo.toml` (add `baskrel-payments = { path = "../baskrel-payments", optional = true }` and extend `payments = ["dep:baskrel-payments", "dep:baskrel-payments-postgres"]` so `--no-default-features` remains payment-free)
- Create: `crates/baskrel-orders-postgres/migrations/0010_charge_credits_and_returns.sql`
- Create: `crates/baskrel-orders-postgres/src/returns.rs`
- Modify: `crates/baskrel-orders-postgres/src/lib.rs`
- Modify: `crates/baskrel-orders-postgres/src/revisions.rs`
- Modify: `crates/baskrel-orders-postgres/src/stock_links.rs`
- Test: `crates/baskrel-orders-postgres/tests/wave1.rs`

**Interfaces:**
- Consumes: `baskrel_tax::Assessment::credit`, `baskrel_payments::OverCapturePolicy`, `baskrel_payments_postgres::start_capture_from_authorization`
- Produces:
  - `baskrel_inventory::ReturnDisposition` (exhaustive: `Restock`, `Discard`, `Quarantine`)
  - `baskrel_inventory::Reservation::adjust_return<K: Ord + Copy>(self, current: &Demand<K>, quantity: Quantity<K>, disposition: ReturnDisposition, now_ms: i64) -> Result<AdjustmentPlan<K>, Error>`
    - `Restock` → `(quarantine: None, restock: Some(q))`
    - `Discard` → `(quarantine: None, restock: None)`
    - `Quarantine` → `(quarantine: Some(q), restock: Some(q))` (physically returns unit to `on_hand` AND marks it quarantined so `available` is unchanged and `on_hand >= reserved` holds unconditionally!)
  - `baskrel_inventory_postgres::ReturnEdit { command: i64, expected: i64, quantity: Quantity<Key>, disposition: ReturnDisposition }` + `baskrel_inventory_postgres::record_return(tx, key, edit) -> Result<Receipt<i64>, Error>` (persists `disposition` in `baskrel_inventory.adjustments`, sets `blocks_reversal = true` on `Discard` / `Quarantine`, emits `'return_quarantine'` in `stock_history` for `Quarantine` and `'return'` for `Restock`, zero `stock_history` delta for `Discard`)
  - `baskrel_orders::Action::CreditCharge { line_id: u64, amount: Money<C>, reason: Reason }`
  - `baskrel_orders::Order::remaining_charge(&self, id: u64) -> Result<Money<C>, Error>`
  - `baskrel_orders::Order::net_captured(&self) -> Money<C>`
  - `baskrel_orders_postgres::ReturnReceipt { order_revision: i64, stock_revision: i64, replayed: bool }` + `#[cfg(feature = "inventory")] pub async fn return_line(...) -> Result<ReturnReceipt, Error>` (locks order → reservation → balances, guards `stock_bearing`, applies `Action::Return` + `stock::record_return`, saves replay receipt in `baskrel_orders.returns`)
  - `#[cfg(feature = "payments")] pub async fn request_capture_from_authorization<C, U>(tx, id, currency, authorization_id, policy, command) -> Result<Receipt, Error>` (locks order, applies `Action::RequestCapture`, calls `baskrel_payments_postgres::start_capture_from_authorization` using `order.totals().gross` & `order.net_captured()`, verifies replay link match on retry)

- [ ] **Step 1: Write failing domain & PostgreSQL tests across inventory and orders**

1. Create `crates/baskrel-inventory-postgres/tests/returns.rs` testing *(Review Focus #4)*:
   - `return_restock_discard_and_quarantine_stock_invariants`: starts with `on_hand = 3`, reserves & captures 3 (`on_hand = 0`), then:
     - returns 1 with `ReturnDisposition::Discard`: `on_hand == 0`, `quarantined == 0`, `available == 0`, `adjustments` row has `kind = 'return', disposition = 'discard', blocks_reversal = true`, `stock_history` unchanged.
     - returns 1 with `ReturnDisposition::Quarantine`: `on_hand == 1`, `quarantined == 1`, `available == 0`, `adjustments` row has `kind = 'return', disposition = 'quarantine', blocks_reversal = true`, `stock_history` has `'return_quarantine'` with `delta = +1`.
     - returns final 1 with `ReturnDisposition::Restock`: `on_hand == 2`, `quarantined == 1`, `available == 1`, reservation stays `Captured` (NOT `Restocked`, because `blocks_reversal` is set!), replay returns `replayed == true`, mismatched disposition on same command returns `KeyConflict`.
2. Create `crates/baskrel-orders/tests/charge_credits.rs` testing *(Review Focus #4)*:
   - `partial_shipping_and_fee_credits_protect_cancel_from_double_credit`: order with Product + Shipping ($10.00 + 15% tax = $11.50) + Fee ($5.00 + 15% tax = $5.75):
     - Credits $4.00 net of Shipping on `Open` order → verifies exact proportional tax credit via `baskrel_tax::Assessment::credit`, `remaining_charge(shipping_id) == 600`.
     - Credits remaining $6.00 net of Shipping → `remaining_charge == 0`; further credit fails with `Error::Amount`.
     - Credits $2.00 net of Fee, then calls `Action::Cancel` → cancels ONLY remaining $3.00 of Fee and full Product, NEVER double-crediting Shipping or already-credited Fee; final `totals() == (0, 0, 0)`.
   - `credit_charge_allowed_on_completed_order_and_rejected_on_product_or_custom_lines`: verifies `CreditCharge` succeeds on `Status::Completed(_)`, rejects `Product` and `Custom` lines with `Error::Line`, rejects `Status::Cancelled` with `Error::State`, rejects zero/negative/excess/wrong-currency amounts with `Error::Amount`.
3. Create `crates/baskrel-orders-postgres/tests/wave1.rs` testing:
   - `credit_charge_persists_replays_and_survives_no_default_features`: runs under BOTH `--no-default-features` and `--all-features`! Persists partial & full `CreditCharge` revisions on `Open` and `Completed` orders, reloads via `load`, replays identically, rejects conflicting replay.
   - `return_line_orchestrates_order_and_inventory_atomically` (`#[cfg(feature = "inventory")]`): exercises `Restock`, `Discard`, and `Quarantine` end-to-end with `return_line`, verifies replay agreement and rejects non-`stock_bearing` custom lines.
   - `request_capture_from_authorization_and_reconcile_end_to_end` (`#[cfg(feature = "payments")]`): exercises pre-auth → order `Add` revision raising `gross` → `request_capture_from_authorization` (under-capture, policy-bounded over-capture, excess rejection) → `reconcile` closing the authorization atomically, plus replay safety.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo +stable test -p baskrel-orders -p baskrel-inventory && RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-inventory-postgres -p baskrel-orders-postgres --all-features`
Expected: FAIL (missing `ReturnDisposition`, `CreditCharge`, `return_line`, `request_capture_from_authorization`).

- [ ] **Step 3: Implement inventory return dispositions, order charge credits, and composed Postgres adapters**

- `baskrel-inventory`: add `ReturnDisposition { Restock, Discard, Quarantine }` and `Reservation::adjust_return` in `src/adjustment.rs`, re-export from `src/lib.rs`.
- `baskrel-inventory-postgres`: add `migrations/0007_return_dispositions.sql` adding `disposition text CHECK (disposition IS NULL OR disposition IN ('restock', 'discard', 'quarantine'))` on `baskrel_inventory.adjustments` and replacing `baskrel_inventory.stock_history` so `kind = 'return' AND disposition = 'quarantine'` emits `'return_quarantine'`; implement `ReturnEdit` and `record_return` in `src/edits.rs` and re-export from `src/lib.rs`.
- `baskrel-orders`: add `Action::CreditCharge { line_id, amount, reason }`, `Order::remaining_charge`, `Order::net_captured`, and update `Order::cancel()` to credit only remaining uncredited charge balance via `line.assessment.credit(previous, total, total)` (skipping when `remaining == 0`).
- `baskrel-orders-postgres`:
  - Add `migrations/0010_charge_credits_and_returns.sql`: widen `baskrel_orders.revisions` constraints for `'credit_charge'` + `amount_minor bigint CHECK (amount_minor > 0)` column; add `baskrel_orders.returns(order_id, revision, request_key, stock_revision, disposition)` table.
  - Update `revisions.rs` to persist & reload `Action::CreditCharge` (works under `--no-default-features`!) and add `#[cfg(feature = "payments")] request_capture_from_authorization`.
  - Add `#[cfg(feature = "inventory")] src/returns.rs` (`ReturnReceipt`, `return_line`) and include `baskrel_orders.returns` in `stock_links::check_prior_links`.

- [ ] **Step 4: Run tests and lints under BOTH `--all-features` and `--no-default-features`**

Run:
```bash
cargo +stable test -p baskrel-inventory -p baskrel-orders
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-inventory-postgres -p baskrel-orders-postgres --all-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features
cargo +stable clippy -p baskrel-inventory -p baskrel-inventory-postgres -p baskrel-orders -p baskrel-orders-postgres --all-targets --all-features -- -D warnings
cargo +stable clippy -p baskrel-orders-postgres --no-default-features --all-targets -- -D warnings
```
Expected: PASS (0 warnings, all tests green).

- [ ] **Step 5: Commit**

```bash
git add Cargo.lock crates/baskrel-inventory crates/baskrel-inventory-postgres crates/baskrel-orders crates/baskrel-orders-postgres
git commit -m "feat(orders,inventory): add standalone charge credits, return dispositions, and authorization capture bridge"
```

---

### Task 5: Effective-Dated Multi-Jurisdiction Tax Resolver (`baskrel-tax-postgres`)

**Files:**
- Modify: `Cargo.toml` (note: `"crates/baskrel-*-postgres"` glob in `Cargo.toml` auto-discovers `crates/baskrel-tax-postgres`; verify explicitly!)
- Create: `crates/baskrel-tax-postgres/Cargo.toml`
- Create: `crates/baskrel-tax-postgres/migrations/0001_tax_schedules.sql`
- Create: `crates/baskrel-tax-postgres/src/lib.rs`
- Test: `crates/baskrel-tax-postgres/tests/schedules.rs`

**Interfaces:**
- Consumes: `baskrel_tax::{Rate, Status}` (or builds `ResolvedTreatment` convertible directly to `baskrel_tax::Treatment<'_>`!), `sqlx`
- Produces:
  - `baskrel_tax_postgres::Error` (`#[non_exhaustive]`: `Database(sqlx::Error)`, `Invalid`, `NotFound`, `Overlap`)
  - `baskrel_tax_postgres::Jurisdiction` (`country: String`, `region: Option<String>`, `postal_prefix: Option<String>`) — normalized uppercase trimmed ASCII
  - `baskrel_tax_postgres::RuleKind` (exhaustive: `Taxable`, `ZeroRated`, `Exempt`)
  - `baskrel_tax_postgres::RateInput` (`code: String`, `ppm: u32`, `compound: bool`, `priority: i32`)
  - `baskrel_tax_postgres::ScheduleInput` (`jurisdiction: Jurisdiction`, `tax_class: String`, `kind: RuleKind`, `effective_from_ms: i64`, `effective_to_ms: Option<i64>`, `rates: Vec<RateInput>`)
  - `baskrel_tax_postgres::ResolvedTax` (`schedule_id: i64`, `kind: RuleKind`, `rates: Vec<Rate>`) with `as_treatment(&self) -> baskrel_tax::Treatment<'_>`
  - `baskrel_tax_postgres::migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError>` (ledger `_baskrel_tax_migrations`)
  - `baskrel_tax_postgres::define_schedule(tx: &mut Transaction<'_, Postgres>, input: &ScheduleInput) -> Result<i64, Error>` (validates non-empty normalized country/class, `region` present when `postal_prefix` is set, `effective_to_ms > effective_from_ms`, non-empty valid `ppm` rates for `Taxable` and empty rates for `ZeroRated`/`Exempt`, rejects overlapping active window for the same exact `(country, region, postal_prefix, tax_class)`, inserts immutable schedule + rate rows with `bigserial` `revision_id`)
  - `baskrel_tax_postgres::retire_schedule(tx: &mut Transaction<'_, Postgres>, schedule_id: i64, effective_to_ms: i64) -> Result<(), Error>` (closes an open-ended schedule cleanly so a new effective-dated revision can take over at `effective_to_ms`)
  - `baskrel_tax_postgres::resolve(db: &mut PgConnection, destination: &Jurisdiction, tax_class: &str, as_of_ms: i64) -> Result<ResolvedTax, Error>` (normalizes input, selects active schedules `effective_from_ms <= as_of_ms AND (effective_to_ms IS NULL OR as_of_ms < effective_to_ms)` matching `country`, optional `region`, and prefix-matching `postal_prefix`, picks the single highest-specificity schedule: longest `postal_prefix` → exact `region` → `country` fallback, returns ordered `Vec<Rate>` by `(compound ASC, priority ASC, revision_id ASC)`)

- [ ] **Step 1: Scaffold `crates/baskrel-tax-postgres` and write failing PostgreSQL tests**

Create `crates/baskrel-tax-postgres/Cargo.toml`, `migrations/0001_tax_schedules.sql`, and `tests/schedules.rs` testing:
- `multi_province_and_tax_class_resolution_feeds_baskrel_tax`: defines generic country + region schedules (e.g. dual non-compound rates, single combined rate, compound secondary rate, and `ZeroRated` / `Exempt` classes), resolves each, passes `resolved.as_treatment()` directly into `baskrel_tax::calculate`, and asserts exact net/tax/gross cents.
- `effective_dated_transition_is_half_open_and_preserves_historical_revision_ids` *(Review Focus #5)*: defines schedule v1 `[1_000, 5_000)` and v2 `[5_000, None)`; resolves at `999` (`Err(Error::NotFound)`), `1_000` (v1), `4_999` (v1), `5_000` (v2 — distinct `revision_id`s!), and rejects overlapping window `[4_000, 6_000)` with `Err(Error::Overlap)`.
- `precedence_selects_longest_postal_prefix_then_region_then_country_without_mixing` *(Review Focus #5)*: defines country fallback (`5%`), region override (`13%`), 3-char postal prefix (`10%`), and 6-char postal prefix (`12%`); verifies lookups pick strictly ONE matching tier (`"H1A2B3"` → `12%`, `"H1A9Z9"` → `10%`, `"M5V1E3"` → `13%`, unmatched region → `5%` country fallback), with case-insensitive / whitespace-stripped postal normalization.
- `retire_and_replace_schedule_atomically`: retires open-ended v1 at `10_000`, inserts v2 starting at `10_000`, verifies historical lookup at `9_999` still returns v1 and `10_000` returns v2.

- [ ] **Step 2: Run test to verify it fails**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-tax-postgres`
Expected: FAIL (unimplemented functions).

- [ ] **Step 3: Implement `migrations/0001_tax_schedules.sql` and `src/lib.rs`**

- Schema `baskrel_tax`:
  - `baskrel_tax.schedules`: `schedule_id bigserial PRIMARY KEY`, `country text NOT NULL`, `region text NOT NULL DEFAULT ''`, `postal_prefix text NOT NULL DEFAULT ''`, `tax_class text NOT NULL`, `kind text NOT NULL CHECK (kind IN ('taxable','zero_rated','exempt'))`, `effective_from_ms bigint NOT NULL CHECK (effective_from_ms >= 0)`, `effective_to_ms bigint CHECK (effective_to_ms IS NULL OR effective_to_ms > effective_from_ms)`, `CHECK (postal_prefix = '' OR region <> '')`.
  - `baskrel_tax.schedule_rates`: `revision_id bigserial PRIMARY KEY`, `schedule_id bigint NOT NULL REFERENCES baskrel_tax.schedules`, `code text NOT NULL CHECK (code ~ '[^[:space:]]')`, `ppm integer NOT NULL CHECK (ppm BETWEEN 1 AND 1000000)`, `compound boolean NOT NULL DEFAULT false`, `priority integer NOT NULL DEFAULT 0`, `UNIQUE (schedule_id, code)`.
- Lock matching `(country, region, postal_prefix, tax_class)` via `pg_advisory_xact_lock(hashtextextended(...))` during `define_schedule` / `retire_schedule` to prevent concurrent overlapping schedule races under `READ COMMITTED`.
- Normalize postal inputs (trim, remove internal spaces/hyphens, uppercase ASCII) consistently on both write and lookup so `"H1A 2B3"` matches prefix `"H1A"`.

- [ ] **Step 4: Run PostgreSQL tests and lints to verify pass**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-tax-postgres && cargo +stable clippy -p baskrel-tax-postgres --all-targets -- -D warnings`
Expected: PASS (0 warnings).

- [ ] **Step 5: Commit**

```bash
git add Cargo.lock crates/baskrel-tax-postgres
git commit -m "feat(tax-postgres): add effective-dated multi-jurisdiction tax schedule resolver"
```

---

### Task 6: Release Notes, Crate Count, Store-Check Proof & Full Wave 1 Verification Gate

**Files:**
- Modify: `docs/upgrades/0.44.0.json`
- Modify: `README.md` (update crate count from 41 to 44)
- Check/Modify: `tools/store-check/prove.sh` (verify latest `stock_history` migration detection still works with `0007_return_dispositions.sql`)

**Interfaces:**
- Consumes: All Wave 1 crates and migrations from Tasks 1–5
- Produces: Canonical `docs/upgrades/0.44.0.json` passing `scripts/check-release.py --base origin/main`, clean `scripts/check-store.sh origin/main HEAD`, and verified zero-leakage workspace.

- [ ] **Step 1: Update `docs/upgrades/0.44.0.json` and `README.md`**

- Document every Wave 1 added crate/API/migration (`baskrel-payments`, `baskrel-payments-moneris`, `baskrel-tax-postgres`, `0004_authorizations.sql`, `0007_return_dispositions.sql`, `0010_charge_credits_and_returns.sql`, `0001_tax_schedules.sql`), exhaustive `Action::CreditCharge` change, `stock_history` `'return_quarantine'` behavior, and rollback notes.
- Update `README.md` crate count (`41` → `44` MIT-licensed Rust crates).

- [ ] **Step 2: Run full workspace, PostgreSQL, release, store-check, and hygiene verification**

Run from `<worktree-path>`:
```bash
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:/opt/homebrew/opt/postgresql@18/bin:/opt/homebrew/bin:$PATH"
python3 -I -B scripts/test_check_release.py
python3 -I -B scripts/check-release.py --base origin/main
python3 -I -B tools/guide-mcp/test_guide.py
python3 -I -B tools/guide-mcp/guide.py --export-public > /dev/null
python3 -I -B tools/guide-mcp/guide.py --internal < /dev/null
cargo +stable fmt --all -- --check
cargo +stable clippy --workspace --all-targets --locked -- -D warnings
cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo +stable clippy -p baskrel-orders-postgres --no-default-features --all-targets --locked -- -D warnings
cargo +stable test --workspace --locked
cargo +stable test --locked -p baskrel-catalog --example channel_availability
cargo +stable test --locked -p baskrel-mcp --all-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh --workspace --all-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features
RUSTUP_TOOLCHAIN=stable scripts/check-store.sh origin/main HEAD
RUSTUP_TOOLCHAIN=stable tools/store-check/prove.sh
```
Also run a diff hygiene scan against `origin/main..HEAD` verifying zero merchant names, private repo links, credentials, or developer local paths, and measure warm test runtime (must remain `< 3 minutes`).

- [ ] **Step 3: Commit release notes and docs updates**

```bash
git add docs/upgrades/0.44.0.json README.md tools/store-check/prove.sh
git commit -m "docs(release): update 0.44.0 upgrade notes and crate count for Wave 1"
```
