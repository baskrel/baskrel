# Wave 5: Customer Accounts, B2B Policy, Inquiry Forms & Lifecycle Automations Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver Wave 5 of the Full-Year Omnichannel Commerce Program — fail-closed per-tier shipping and payment eligibility, PostgreSQL persistence for companies and auth-agnostic customer accounts (with checkout-signup approval gating, immediate revocation of Decision 011 OAuth/company delegations, and optional staff MCP tools), typed inquiry forms with atomic mail forwarding, and consent-gated lifecycle marketing automations — bringing the workspace from 51 to 57 crates.

**Architecture:** Pure domain rules remain SQLx-free with `#![forbid(unsafe_code)]` (`baskrel-shipping::eligibility`, `baskrel-payments::eligibility`, `baskrel-forms`, `baskrel-marketing`). Four opt-in PostgreSQL adapter crates (`baskrel-companies-postgres`, `baskrel-customer-accounts-postgres`, `baskrel-forms-postgres`, `baskrel-marketing-postgres`) each own an isolated schema (`baskrel_<domain>`) and `_baskrel_<domain>_migrations` ledger, participate in caller-managed `baskrel_postgres::transaction` calls with strict `READ COMMITTED` checks and canonical lock ordering, and isolate cross-crate integrations behind strictly additive Cargo features (`mcp`, `customer`, `mail`, `coupons`) so `--no-default-features` always builds and passes.

**Tech Stack:** Rust stable (`1.101.0`, edition `2024`, resolver `3`, `rust-version = "1.101"`), PostgreSQL 15+/18 (via `scripts/check-postgres.sh`), `sqlx 0.9`, `tokio 1`, `serde 1`, `serde_json 1`, `sha2 0.11`.

**Spec:** `docs/superpowers/specs/2026-12-29-full-year-commerce-program-design.md` (§2, §3, §5, §6 Wave 5) and `docs/decisions/0011-customer-delegation.md`, `docs/decisions/0002-postgres.md`, `docs/decisions/0012-compatibility.md`.

## Global Constraints

- Base commit: `872ec51` (`main`, `0.44.0`, 51 crates). Never edit any base-branch (`origin/main`) migration files.
- Always prefix Rust/Postgres shell commands with `export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:/opt/homebrew/opt/postgresql@18/bin:/opt/homebrew/bin:$PATH"`.
- Toolchain: `cargo +stable` (`1.101.0`, `edition = "2024"`, `resolver = "3"`, `rust-version.workspace = true`, `publish.workspace = true` = `false`, `license.workspace = true` = `"MIT"`, `repository.workspace = true`).
- Zero new external crates in `Cargo.lock`: only workspace crate entries added via `cargo +stable update --workspace`. Reuse `serde = { version = "1", features = ["derive"] }`, `serde_json = "1"`, `sha2 = "0.11"`, `sqlx.workspace = true`, `tokio.workspace = true`.
- Zero merchant-specific names, private repo links, real SKUs/customers/codes, credentials, or `/Users/...` local paths anywhere in code, migrations, plans, docs, or commit messages.
- Pure domain crates MUST be SQLx-free and `#![forbid(unsafe_code)]`; PG adapters MUST also be `#![forbid(unsafe_code)]`, own isolated schemas + `_baskrel_<domain>_migrations` ledgers, have zero SQL triggers/stored procedures, zero cross-schema FKs, and enforce `READ COMMITTED` on mutations.
- Zero password code and zero browser session code anywhere in Core. `baskrel-customer-accounts-postgres` is strictly auth-agnostic.
- Cargo features (`mcp`, `customer`, `mail`, `coupons`) MUST be strictly additive and preserve `--no-default-features` compilation and tests.
- Extensible error and action enums use `#[non_exhaustive]`; state, permission, standing, and kind enums remain exhaustive.
- Canonical lock ordering across Wave 5 schemas: `baskrel_access` -> `baskrel_customer_accounts.accounts` -> `baskrel_customer.grants` -> `baskrel_companies.companies` (ascending `company_id`) -> `baskrel_companies.requests` -> `baskrel_companies.memberships` (ascending `membership_id`); `baskrel_forms.submissions` -> `baskrel_mail.outbox`; `baskrel_marketing.consents` -> `baskrel_marketing.triggers` -> `baskrel_coupons.rules` -> `baskrel_mail.outbox`.
- Every commit uses Conventional Commits and leaves the workspace building with `--locked`.
- Every task follows TDD: write failing tests first, confirm failure, implement minimal code, run focused tests, clippy, and commit.

## Review Focus

1. **Single-method fail-closed bypass:** When a tier policy leaves 1 or 0 eligible shipping services or payment methods (or when a tier is unknown or account standing is `Pending`/`Disapproved`/`Blocked`/`Unknown`), filters MUST return `Err(Error::Unavailable)` and never bypass the policy to return the sole remaining method. (Pinned in Task 1.)
2. **Checkout-signup rollback trap:** Wrapping `Pending` checkout signup inside the order-acceptance transaction would roll back the `Pending` account row when order acceptance fails. `register_for_checkout` / `checkout_signup_and_guard` MUST reject an already-active transaction (via savepoint guard), commit the `Pending` account in its own transaction, and return `Err(Error::ApprovalRequired(ApprovalStatus::Pending))` without invoking the order-acceptance callback (0 inventory reservations, 0 payment captures). (Pinned in Task 3.)
3. **Revocation vs. concurrent grant read race:** Blocking an account MUST bump `accounts.revision` (invalidating host sessions and `grant.subject().revision` comparisons) AND with feature `customer` lock and stamp `revoked_ms` on all active `baskrel_customer.grants` rows in ascending `id` order inside the same transaction; callers revoking company memberships compose `revoke_all_for_buyer` in ascending `company_id` then `membership_id` order to prevent deadlocks. (Pinned in Tasks 2 & 3.)
4. **Cross-adapter replay divergence:** In `baskrel-forms-postgres::submit_with_mail` and `baskrel-marketing-postgres` `*_with_mail` / `*_with_coupon*` runners, a replay where one adapter reports `replayed: true` and another reports `replayed: false` (or returns a mismatched `outbox_id` or payload fingerprint) MUST return `Err(Error::Conflict)` so the enclosing transaction rolls back cleanly. (Pinned in Tasks 4 & 6.)
5. **TOCTOU consent suppression:** A buyer who opts out between marketing trigger enqueue and `baskrel_mail_postgres::worker::process_outbox` MUST be suppressed (`DeliveryReport.suppressed == 1`, `sent == 0`, zero transport calls) by `PgConsentLedger::check_marketing_consent` reading fresh committed state from `baskrel_marketing.consents` outside any transaction, including rejecting email mismatches and DB errors (fail-closed). (Pinned in Task 6.)

---

### Task 1: Declarative Fail-Closed Per-Tier Eligibility (`baskrel-shipping`, `baskrel-payments`)

**Files:**
- Modify: `crates/baskrel-shipping/src/lib.rs`
- Create: `crates/baskrel-shipping/src/eligibility.rs`
- Create: `crates/baskrel-shipping/tests/eligibility.rs`
- Modify: `crates/baskrel-payments/src/lib.rs`
- Modify: `crates/baskrel-payments/src/authorization.rs` (add `Error::Unavailable` variant + `Display` arm; `Error` is already `#[non_exhaustive]`)
- Create: `crates/baskrel-payments/src/eligibility.rs`
- Create: `crates/baskrel-payments/tests/eligibility.rs`

**Interfaces:**
- Consumes: `baskrel_shipping::{Error, Offer, Rate, Request, offers}`, `baskrel_payments::Error` (extended with `Error::Unavailable`).
- Produces:
  - `baskrel_shipping::eligibility`:
    - `pub enum AccountStanding { Active, Pending, Disapproved, Blocked, Unknown }` (`#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]`)
    - `pub struct TierPolicy { pub tier: String, pub allowed_services: BTreeSet<u64>, pub allowed_standings: BTreeSet<AccountStanding> }` with `pub fn active_only(tier: impl Into<String>, allowed_services: impl IntoIterator<Item = u64>) -> Result<Self, Error>`
    - `pub struct ShippingEligibilityPolicy` with:
      - `pub fn new(rules: impl IntoIterator<Item = TierPolicy>) -> Result<Self, Error>`
      - `pub fn filter_offers<C: Copy>(&self, tier: &str, standing: AccountStanding, offers: &[Offer<C>]) -> Result<Vec<Offer<C>>, Error>`
      - `pub fn check_service(&self, tier: &str, standing: AccountStanding, service: u64) -> Result<(), Error>`
      - `pub fn eligible_offers<D, C: Copy + Eq>(&self, tier: &str, standing: AccountStanding, request: &Request<D, C>, rates: &[Rate<C>], now: SystemTime) -> Result<Vec<Offer<C>>, Error>`
  - `baskrel_payments::eligibility`:
    - `pub enum AccountStanding { Active, Pending, Disapproved, Blocked, Unknown }`
    - `pub struct PaymentTierPolicy { pub tier: String, pub allowed_methods: BTreeSet<String>, pub allowed_standings: BTreeSet<AccountStanding> }` with `pub fn active_only(tier: impl Into<String>, allowed_methods: impl IntoIterator<Item = impl Into<String>>) -> Result<Self, Error>`
    - `pub struct PaymentEligibilityPolicy` with:
      - `pub fn new(rules: impl IntoIterator<Item = PaymentTierPolicy>) -> Result<Self, Error>`
      - `pub fn filter_methods(&self, tier: &str, standing: AccountStanding, candidates: &[&str]) -> Result<Vec<String>, Error>`
      - `pub fn check_method(&self, tier: &str, standing: AccountStanding, method: &str) -> Result<(), Error>`
  - Validation: tier keys match `^[a-z0-9_-]{1,64}$`; payment method codes match `^[a-z0-9_-]{1,32}$`; shipping service IDs must be `> 0`; duplicate tier keys rejected with `Err(Error::Invalid)`.

- [ ] **Step 1: Write failing tests in `crates/baskrel-shipping/tests/eligibility.rs` and `crates/baskrel-payments/tests/eligibility.rs`**
  - Test valid active-tier filtering preserving order.
  - Test single-method restriction: when only 1 shipping offer (or 1 payment method) exists and it is disallowed for the tier, return `Err(Error::Unavailable)` (never bypass).
  - Test 0-method / empty candidates and empty `allowed_services` / `allowed_methods` return `Err(Error::Unavailable)`.
  - Test unknown tier returns `Err(Error::Unavailable)`.
  - Test `Pending`, `Disapproved`, `Blocked`, `Unknown` standings fail closed with `Err(Error::Unavailable)` under `active_only`.
  - Test explicit non-Active standing allowlist works only for listed standings.
  - Test duplicate tier keys, invalid tier keys (uppercase, spaces, empty, >64 bytes), `service == 0`, and invalid method codes return `Err(Error::Invalid)`.
  - Test `eligible_offers` composes `baskrel_shipping::offers` with `filter_offers`.
- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo +stable test --locked -p baskrel-shipping -p baskrel-payments --test eligibility`
  - Expected: FAIL (missing `eligibility` module / `Error::Unavailable`).
- [ ] **Step 3: Implement `baskrel-shipping/src/eligibility.rs` and `baskrel-payments/src/eligibility.rs`**
  - Add `#![forbid(unsafe_code)]` to `baskrel-shipping/src/lib.rs` and `baskrel-payments/src/lib.rs`, export `pub mod eligibility;`, and add `Error::Unavailable` to `baskrel-payments`.
  - Keep both crates zero-extra-dependency and SQLx-free.
  - Do not allow any fallback/default-allow tier or `len() <= 1` shortcut.
- [ ] **Step 4: Verify pass and clippy**
  - Run: `cargo +stable test --locked -p baskrel-shipping -p baskrel-payments && cargo +stable clippy --locked -p baskrel-shipping -p baskrel-payments --all-targets -- -D warnings`
  - Expected: PASS with 0 warnings.
- [ ] **Step 5: Commit**
  - Commit message: `feat(shipping,payments): add fail-closed per-tier eligibility policies`

---

### Task 2: `baskrel-customer-postgres` Revocation Helpers & `baskrel-companies-postgres`

**Files:**
- Modify: `crates/baskrel-customer-postgres/src/lib.rs`
- Modify: `crates/baskrel-customer-postgres/tests/delegation.rs`
- Create: `crates/baskrel-companies-postgres/Cargo.toml`
- Create: `crates/baskrel-companies-postgres/migrations/0001_companies.sql`
- Create: `crates/baskrel-companies-postgres/src/lib.rs`
- Create: `crates/baskrel-companies-postgres/src/types.rs`
- Create: `crates/baskrel-companies-postgres/src/store.rs`
- Create: `crates/baskrel-companies-postgres/tests/companies.rs`
- Modify: `Cargo.lock` (via `cargo +stable update --workspace`)

**Interfaces:**
- Consumes: `baskrel_companies::{Agreement, Approval, Buyer, Challenge, Channel, Choice, Commercial, Company, Denied, Directory, HumanVerifier, Membership, Period, Permission, Proposal, Purchase, Request, Standing}`.
- Produces:
  - In `baskrel-customer-postgres`:
    - `pub async fn revoke_account_grants(tx: &mut Tx<'_>, store: i64, account: i64, customer: i64) -> Result<u64>` (validates positive IDs, locks active rows `ORDER BY id FOR UPDATE`, stamps `revoked_ms = now(tx)`, returns count revoked)
    - `pub async fn revoke_membership_grants(tx: &mut Tx<'_>, store: i64, company: i64, membership: i64) -> Result<u64>` (same ordered lock + stamp pattern scoped to `(store, company, membership)`)
  - In `baskrel-companies-postgres` (schema `baskrel_companies`, ledger `_baskrel_companies_migrations`, no triggers/stored procedures/cross-schema FKs):
    - `pub type Tx<'a> = Transaction<'a, Postgres>;`
    - `#[non_exhaustive] pub enum Error { Invalid, Missing, Conflict, Isolation, Denied(baskrel_companies::Denied), Storage(sqlx::Error) }`
    - `pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError>`
    - `pub struct CompanyInput { pub company_id: u64, pub standing: Standing, pub terms: Option<Agreement> }`
    - `pub struct StoredCompany { pub company: Company, pub updated_by: u64, pub updated_at_ms: i64 }`
    - `pub enum RequestStatus { Pending, Approved, Cancelled }` (exhaustive)
    - `pub struct CreateRequestInput { pub request_id: u64, pub company_id: u64, pub buyer_person: u64, pub channel: Channel, pub validity: Period, pub expires_ms: i64, pub permissions: Vec<Permission> }`
    - `pub struct StoredRequest { pub store: u64, pub request_id: u64, pub company_id: u64, pub buyer_person: u64, pub channel: Channel, pub validity: Period, pub expires_ms: i64, pub permissions: Vec<Permission>, pub status: RequestStatus, pub revision: u64, pub created_by: u64, pub created_at_ms: i64, pub closed_by: Option<u64>, pub closed_at_ms: Option<i64>, pub approval_evidence: Option<u64> }`
    - `pub struct BootstrapManagerInput { pub company_id: u64, pub membership_id: u64, pub buyer_person: u64, pub validity: Period, pub permissions: Vec<Permission> }`
    - `pub struct StoredMembership { pub store: u64, pub membership_id: u64, pub company_id: u64, pub buyer_person: u64, pub revision: u64, pub validity: Period, pub revoked_at_ms: Option<i64>, pub permissions: Vec<Permission>, pub approval: Approval }`
    - `pub struct CompanySnapshot { pub company: StoredCompany, pub memberships: Vec<StoredMembership> }` with `pub fn with_directory<R>(&self, now_ms: i64, f: impl FnOnce(&Directory<'_>) -> R) -> R`
    - Functions (all mutating calls require `READ COMMITTED`):
      - `upsert_company(tx, store, input, expected_revision: Option<u64>, actor, now_ms) -> Result<StoredCompany, Error>`
      - `load_company(tx, store, company_id) -> Result<Option<StoredCompany>, Error>`
      - `bootstrap_initial_manager(tx, store, input, actor_person, evidence_id, now_ms) -> Result<StoredMembership, Error>` (rejects `actor_person == buyer_person` and rejects if any membership row already exists for `(store, company_id)`)
      - `create_request(tx, store, input, actor, now_ms) -> Result<StoredRequest, Error>` (rejects ID colliding with existing membership or request, empty permissions, `expires_ms <= now_ms`)
      - `load_request(tx, store, request_id) -> Result<Option<StoredRequest>, Error>`
      - `list_requests_for_company(tx, store, company_id, status: Option<RequestStatus>) -> Result<Vec<StoredRequest>, Error>`
      - `cancel_request(tx, store, request_id, expected_revision, actor, now_ms) -> Result<StoredRequest, Error>`
      - `approve_request(tx, store, request_id, expected_request_revision, expected_company_revision, actor_person, verifier: &mut impl HumanVerifier, now_ms) -> Result<StoredMembership, Error>` (locks `companies` -> `requests` -> `memberships` in ascending ID order, delegates review/approval to `baskrel_companies::Request`, inserts canonical challenge SHA-256 into `approval_evidence`, marks request `approved`, inserts `memberships`)
      - `update_membership(tx, store, membership_id, expected_revision, permissions, validity, actor, now_ms) -> Result<StoredMembership, Error>` (validates non-overlap against active/future memberships for same buyer+company, bumps revision)
      - `revoke_membership(tx, store, membership_id, expected_revision, actor, now_ms) -> Result<StoredMembership, Error>` (bumps revision, sets `revoked_at_ms`)
      - `revoke_all_for_buyer(tx, store, buyer_person, now_ms) -> Result<Vec<StoredMembership>, Error>` (locks affected companies ascending `company_id`, then active unrevoked memberships ascending `membership_id`, bumps revision + sets `revoked_at_ms`)
      - `list_memberships_for_buyer(tx, store, buyer_person) -> Result<Vec<StoredMembership>, Error>`
      - `load_company_snapshot(tx, store, company_id) -> Result<Option<CompanySnapshot>, Error>`
      - `authorize(tx, store, buyer: Buyer, company_id: u64, permission: Permission, now_ms: i64) -> Result<(), Error>`
      - `purchase(tx, store, buyer: Buyer, choice: Choice, now_ms: i64) -> Result<Purchase, Error>`
      - `checkout(tx, store, buyer: Buyer, choice: Choice, reviewed: Purchase, now_ms: i64) -> Result<Purchase, Error>`
- Note: `Cargo.toml` root workspace glob `"crates/baskrel-*-postgres"` automatically includes `baskrel-companies-postgres`.
- Migration `0001_companies.sql`: tables `companies`, `requests`, `approval_evidence`, `memberships` (same-schema FKs only, CHECK constraints enforcing positive IDs, sorted/valid permission names, request status consistency, bootstrap vs approval evidence shape, and `UNIQUE (store, approval_evidence)`).

- [ ] **Step 1: Write failing tests**
  - Add tests to `crates/baskrel-customer-postgres/tests/delegation.rs` covering `revoke_account_grants` (revokes all open grants for that `(store, account, customer)` without touching another store/account/customer; idempotent returning 0 on second call; rejects zero/negative IDs) and `revoke_membership_grants` (revokes only matching `(store, company, membership)` grants, leaving personal and other-company grants active).
  - Create `crates/baskrel-companies-postgres/tests/companies.rs` (`#[ignore]` Postgres tests matching repo convention) covering:
    - Tenant isolation (store 2 cannot read, approve, cancel, revoke, or purchase under store 1's company/request/membership).
    - Optimistic concurrency on `upsert_company`, `cancel_request`, `approve_request` (both request and company revision drift), `update_membership`, and `revoke_membership`.
    - `bootstrap_initial_manager` self-approval rejection and second-bootstrap rejection once any membership exists.
    - Full `create_request` -> `approve_request` via `HumanVerifier` -> `purchase` -> `checkout` -> `upsert_company` revision bump invalidates `checkout` (`Denied::Changed`).
    - Denied cases: self-approval, reused approval evidence, expired request, cancelled request, overlapping future membership, revoked manager.
    - `revoke_all_for_buyer` revokes multiple companies in deterministic order, leaves other buyers untouched, bumps revisions, and blocks subsequent `purchase`.
    - `READ COMMITTED` enforcement rejects `REPEATABLE READ` / `SERIALIZABLE` with `Error::Isolation`.
- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo +stable update --workspace` (after creating minimal `Cargo.toml`/`src/lib.rs` stub), or run `baskrel-customer-postgres` test first to verify missing functions fail compilation.
- [ ] **Step 3: Implement `baskrel-customer-postgres` revocation helpers and `baskrel-companies-postgres`**
  - Implement minimal, cohesive modules (`types.rs`, `store.rs`, `lib.rs`) with `#![forbid(unsafe_code)]`, canonical lock ordering (`companies` -> `requests` -> `memberships`), and domain-separated SHA-256 of `Challenge` fields for `approval_evidence.challenge_sha256`.
  - Normalize/sort/deduplicate `Permission` slices before persistence and verify exact canonical values on load.
  - Refresh `Cargo.lock` with `cargo +stable update --workspace` and verify zero new external packages were added.
- [ ] **Step 4: Run Postgres tests and clippy**
  - Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-customer-postgres -p baskrel-companies-postgres && cargo +stable clippy --locked -p baskrel-customer-postgres -p baskrel-companies-postgres --all-targets -- -D warnings`
  - Expected: PASS with 0 warnings.
- [ ] **Step 5: Commit**
  - Commit message: `feat(companies-postgres,customer-postgres): add company persistence and grant revocation helpers`

---

### Task 3: `baskrel-customer-accounts-postgres` (Auth-Agnostic Accounts, Approval Gate, Delegation Revocation & Optional MCP)

**Files:**
- Create: `crates/baskrel-customer-accounts-postgres/Cargo.toml`
- Create: `crates/baskrel-customer-accounts-postgres/migrations/0001_customer_accounts.sql`
- Create: `crates/baskrel-customer-accounts-postgres/src/lib.rs`
- Create: `crates/baskrel-customer-accounts-postgres/src/types.rs`
- Create: `crates/baskrel-customer-accounts-postgres/src/store.rs`
- Create: `crates/baskrel-customer-accounts-postgres/src/mcp.rs` (`#[cfg(feature = "mcp")]`)
- Create: `crates/baskrel-customer-accounts-postgres/tests/accounts.rs`
- Create: `crates/baskrel-customer-accounts-postgres/tests/mcp.rs` (`#![cfg(feature = "mcp")]`)
- Modify: `Cargo.lock` (via `cargo +stable update --workspace`)

**Interfaces:**
- Consumes: `baskrel-postgres::transaction`, optional `baskrel-customer-postgres::revoke_account_grants` (`feature = "customer"`), optional `baskrel-access` + `baskrel-mcp` (`feature = "mcp"`). Dev-tests also compose with `baskrel-companies-postgres` and `baskrel-oauth`.
- Features:
  - `default = []`
  - `mcp = ["dep:baskrel-access", "dep:baskrel-mcp"]`
  - `customer = ["dep:baskrel-customer-postgres"]`
- Produces (schema `baskrel_customer_accounts`, ledger `_baskrel_customer_accounts_migrations`, zero passwords/sessions, zero triggers/stored procedures/cross-schema FKs):
  - `pub type Tx<'a> = Transaction<'a, Postgres>;`
  - `#[non_exhaustive] pub enum Error { Invalid, Missing, Conflict, Isolation, ActiveTransaction, Blocked, ApprovalRequired(ApprovalStatus), Storage(sqlx::Error), #[cfg(feature = "customer")] Customer(baskrel_customer_postgres::Error) }`
  - `pub enum ApprovalStatus { Exempt, Pending, Approved, Disapproved, Unknown }` (exhaustive)
  - `pub enum AccountEventKind { Registered, ApprovalChanged, TierChanged, ProfileUpdated, Blocked, Unblocked }` (exhaustive)
  - `pub struct TierDefInput { pub tier_key: String, pub approval_required: bool, pub active: bool }`
  - `pub struct ProfileFieldDefInput { pub field_key: String, pub required: bool, pub max_len: u32, pub active: bool }`
  - `pub struct RegistrationInput { pub account_id: u64, pub customer_id: u64, pub request_key: String, pub tier_key: String, pub profile: BTreeMap<String, String> }`
  - `pub struct CustomerAccount { pub store: u64, pub account_id: u64, pub customer_id: u64, pub tier_key: String, pub approval_status: ApprovalStatus, pub blocked: bool, pub blocked_reason_code: Option<String>, pub revision: u64, pub profile: BTreeMap<String, String>, pub created_at_ms: i64, pub updated_at_ms: i64, pub updated_by: u64 }` — **PII-safe `Debug`** redacting `profile` values (prints `profile_field_count` only), plus `is_permitted_to_sign_in(&self) -> bool` and `is_permitted_for_checkout(&self) -> bool`.
  - `pub struct RegisterReceipt { pub account: CustomerAccount, pub replayed: bool }`
  - `pub enum CheckoutSignupOutcome { Permitted(CustomerAccount), PendingApproval(CustomerAccount) }`
  - `pub struct AccountEvent { pub id: i64, pub store: u64, pub account_id: u64, pub revision: u64, pub kind: AccountEventKind, pub from_status: Option<ApprovalStatus>, pub to_status: Option<ApprovalStatus>, pub from_tier: Option<String>, pub to_tier: Option<String>, pub reason_code: Option<String>, pub actor: u64, pub at_ms: i64 }`
  - Core functions:
    - `migrate(db: &mut PgConnection)`
    - `upsert_tier_def(tx, store, input, expected_revision: Option<u64>, actor, now_ms) -> Result<StoredTierDef, Error>`
    - `upsert_profile_field_def(tx, store, input, expected_revision: Option<u64>, actor, now_ms) -> Result<StoredProfileFieldDef, Error>`
    - `register_account(tx, store, input: &RegistrationInput, actor, now_ms) -> Result<RegisterReceipt, Error>` — derives initial `ApprovalStatus` strictly from active `tier_defs.approval_required` (`Pending` if true, `Exempt` if false; unknown/inactive tier rejected), validates `profile` strictly against active `profile_field_defs` (rejects unknown fields, missing required fields, control chars, `> max_len`), computes domain-separated SHA-256 `request_fingerprint` for idempotent replay (`Conflict` on mismatch).
    - `register_for_checkout(db: &mut PgConnection, store, input: &RegistrationInput, actor, now_ms) -> Result<CheckoutSignupOutcome, Error>` — rejects active transactions via savepoint guard, commits the account (including `Pending`!) in its own `baskrel_postgres::transaction`, and returns `PendingApproval(account)` or `Permitted(account)` (or `Err(Error::Blocked)` / `Err(Error::ApprovalRequired(_))` if replaying an already-blocked/disapproved/unknown account).
    - `checkout_signup_and_guard<T>(db: &mut PgConnection, store, input: &RegistrationInput, actor, now_ms, accept_order: impl AsyncFnOnce(&mut Tx<'_>, &CustomerAccount) -> Result<T, Error>) -> Result<T, Error>` — runs `register_for_checkout`, commits `Pending` first, returns `Err(Error::ApprovalRequired(ApprovalStatus::Pending))` without calling `accept_order` when not permitted, otherwise opens a fresh `baskrel_postgres::transaction`, locks the account `FOR SHARE`, re-verifies standing and revision, and invokes `accept_order`.
    - `enforce_login_standing(tx, store, account_id, now_ms) -> Result<CustomerAccount, Error>` — rejects `blocked` (`Error::Blocked`) and `Pending | Disapproved | Unknown` (`Error::ApprovalRequired(status)`).
    - `verify_session_revision(tx, store, account_id, expected_revision) -> Result<CustomerAccount, Error>` — locks `FOR SHARE`, returns `Conflict` on revision mismatch, `Blocked` or `ApprovalRequired` if standing no longer allows sign-in.
    - `set_approval_status(tx, store, account_id, expected_revision, next_status, reason_code: Option<&str>, actor, now_ms) -> Result<CustomerAccount, Error>` — enforces valid transitions, bumps `revision`, appends `account_events`.
    - `assign_tier(tx, store, account_id, expected_revision, next_tier_key, actor, now_ms) -> Result<CustomerAccount, Error>` — checks target tier exists & is active, bumps `revision`, appends `account_events`.
    - `update_profile(tx, store, account_id, expected_revision, profile: &BTreeMap<String, String>, actor, now_ms) -> Result<CustomerAccount, Error>` — revalidates against active `profile_field_defs`, bumps `revision`, appends `account_events`.
    - `block_account(tx, store, account_id, expected_revision, reason_code: Option<&str>, actor, now_ms) -> Result<CustomerAccount, Error>` — sets `blocked = true`, bumps `revision`, appends `account_events`.
    - `unblock_account(tx, store, account_id, expected_revision, actor, now_ms) -> Result<CustomerAccount, Error>` — sets `blocked = false`, clears `blocked_reason_code`, bumps `revision`, appends `account_events`.
    - `#[cfg(feature = "customer")] pub async fn block_account_and_revoke_delegations(tx, store, account_id, expected_revision, reason_code: Option<&str>, actor, now_ms) -> Result<(CustomerAccount, u64), Error>` — runs `block_account` then `baskrel_customer_postgres::revoke_account_grants` in the same tx (`accounts` -> `grants` lock order).
    - `load_account(tx, store, account_id) -> Result<Option<CustomerAccount>, Error>`
    - `load_account_by_customer(tx, store, customer_id) -> Result<Option<CustomerAccount>, Error>`
    - `list_accounts(tx, store, status_filter: Option<ApprovalStatus>, blocked_filter: Option<bool>, after_account_id: Option<u64>, limit: u32) -> Result<Vec<CustomerAccount>, Error>`
    - `list_account_events(tx, store, account_id) -> Result<Vec<AccountEvent>, Error>`
  - Optional `#[cfg(feature = "mcp")] pub mod mcp`:
    - `pub enum AccountPermission { Lookup, ListDirectory, SetApproval, AssignTier, BlockAccount, UnblockAccount }` (exhaustive; `Lookup` & `ListDirectory` are `Routine`, all 4 mutators are `Confirm`!)
    - `#[non_exhaustive] pub enum AccountAction { Lookup { account_id }, ListDirectory { status, blocked_only, limit }, SetApproval { account_id, expected_revision, status, reason_code }, AssignTier { account_id, expected_revision, tier_key }, Block { account_id, expected_revision, reason_code }, Unblock { account_id, expected_revision } }`
    - `pub struct AccountCommand { pub store: u64, pub action: AccountAction }` implementing `baskrel_access::Operation` (`in_scope` checks `actor.store == self.store`).
    - `pub struct AccountSnapshot { pub store: u64, pub account: Option<CustomerAccount>, pub tier_exists: bool }`
    - `pub fn tools() -> Vec<Tool<AccountCommand, AccountSnapshot>>` (`accounts.lookup`, `accounts.list`, `accounts.set_approval`, `accounts.assign_tier`, `accounts.block`, `accounts.unblock`).

- [ ] **Step 1: Write failing tests in `tests/accounts.rs` and `tests/mcp.rs`**
  - Verify zero password/session fields exist in schema or API.
  - Test `profile_field_defs` validation (unknown field, missing required, > max_len, control char) and PII-safe `Debug` output (never prints profile values).
  - Test all 5 `ApprovalStatus` states (`Exempt`, `Pending`, `Approved`, `Disapproved`, `Unknown`) at `enforce_login_standing` and `verify_session_revision`.
  - Test checkout-signup: buyer registers into approval-required tier via `checkout_signup_and_guard`; assert the `Pending` account IS durably committed in PostgreSQL so staff `list_accounts` sees it, `Err(Error::ApprovalRequired(ApprovalStatus::Pending))` is returned, AND `accept_order` callback was NEVER called (0 invocations). Also verify `register_for_checkout` rejects an active DB transaction (`Error::ActiveTransaction`).
  - Test checkout-signup into `Exempt` tier commits account AND invokes `accept_order`.
  - Test idempotent registration replay vs. mismatched fingerprint `Conflict`.
  - Test `block_account` immediately bumps `revision`, invalidates `verify_session_revision`, and (under `--all-features`) `block_account_and_revoke_delegations` atomically revokes active Decision 011 OAuth grants in `baskrel_customer.grants` AND composes with `baskrel_companies_postgres::revoke_all_for_buyer` in one transaction!
  - Test `unblock_account` bumps `revision` again (old pre-block session/grant still invalid!) and permits login only if `approval_status` allows.
  - Test tenant isolation across stores and `READ COMMITTED` enforcement.
  - Test `mcp::tools()` prepares `Routine` lookups and `Confirm` mutations bound to locked `expected_revision`, rejects store mismatch, invalid status/tier, and missing account snapshot.
- [ ] **Step 2: Run tests to verify failure**
  - Expected: compile failure before crate implementation.
- [ ] **Step 3: Implement `baskrel-customer-accounts-postgres`**
  - Write `Cargo.toml`, `migrations/0001_customer_accounts.sql`, `src/{lib,types,store,mcp}.rs`.
  - Run `cargo +stable update --workspace` and verify zero new external crates in `Cargo.lock`.
- [ ] **Step 4: Run Postgres matrix (`--no-default-features` and `--all-features`) and clippy**
  - Run:
    - `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-customer-accounts-postgres --no-default-features`
    - `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-customer-accounts-postgres --all-features`
    - `cargo +stable clippy --locked -p baskrel-customer-accounts-postgres --no-default-features --all-targets -- -D warnings`
    - `cargo +stable clippy --locked -p baskrel-customer-accounts-postgres --all-features --all-targets -- -D warnings`
  - Expected: PASS with 0 warnings.
- [ ] **Step 5: Commit**
  - Commit message: `feat(customer-accounts-postgres): add auth-agnostic accounts, approval gate, and optional MCP tools`

---

### Task 4: Storefront Inquiry & Lead Forms (`baskrel-forms`, `baskrel-forms-postgres`)

**Files:**
- Modify: `Cargo.toml` (add `"crates/baskrel-forms"` to `[workspace].members`)
- Create: `crates/baskrel-forms/Cargo.toml`
- Create: `crates/baskrel-forms/src/lib.rs`
- Create: `crates/baskrel-forms/src/inquiry.rs`
- Create: `crates/baskrel-forms/src/abuse.rs`
- Create: `crates/baskrel-forms/tests/forms.rs`
- Create: `crates/baskrel-forms-postgres/Cargo.toml`
- Create: `crates/baskrel-forms-postgres/migrations/0001_forms.sql`
- Create: `crates/baskrel-forms-postgres/src/lib.rs`
- Create: `crates/baskrel-forms-postgres/src/store.rs`
- Create: `crates/baskrel-forms-postgres/src/mail_forward.rs` (`#[cfg(feature = "mail")]`)
- Create: `crates/baskrel-forms-postgres/tests/forms.rs`
- Modify: `Cargo.lock` (via `cargo +stable update --workspace`)

**Interfaces:**
- Consumes: `baskrel-mail` + `baskrel-mail-postgres` (`feature = "mail"` on `baskrel-forms-postgres`).
- Produces:
  - `baskrel-forms` (SQLx-free, `#![forbid(unsafe_code)]`, deps: `serde`, `sha2`):
    - `#[non_exhaustive] pub enum Error { InvalidField, InvalidEmail, InvalidPhone, InvalidDate, InvalidQuantity, RateLimited, AbuseRejected, InvalidTransition }`
    - `pub enum FormKind { Contact, Event, B2bInquiry }` (exhaustive)
    - `pub enum TriageStatus { New, InProgress, Closed }` (exhaustive) with `pub fn can_transition_to(self, next: Self) -> bool` (`New -> {InProgress, Closed}`, `InProgress -> {Closed}`, `Closed -> {InProgress}`)
    - `pub struct ContactInquiry { pub name: String, pub email: String, pub phone: Option<String>, pub subject: String, pub message: String }` (PII-safe `Debug`)
    - `pub struct EventInquiry { pub name: String, pub email: String, pub phone: Option<String>, pub event_date: String, pub guest_count: u32, pub venue: Option<String>, pub notes: String }` (PII-safe `Debug`; validates leap-year-aware `YYYY-MM-DD`, `guest_count` in `1..=100_000`)
    - `pub struct B2bInquiry { pub contact_name: String, pub company_name: String, pub email: String, pub phone: Option<String>, pub tax_id: Option<String>, pub estimated_monthly_orders: Option<u32>, pub message: String }` (PII-safe `Debug`)
    - `pub enum InquiryPayload { Contact(ContactInquiry), Event(EventInquiry), B2bInquiry(B2bInquiry) }` (PII-safe `Debug`)
    - `pub struct ValidatedInquiry` (private fields; PII-safe `Debug`) with `validate_inquiry(payload: InquiryPayload) -> Result<ValidatedInquiry, Error>`, `kind(&self) -> FormKind`, `payload(&self) -> &InquiryPayload`, `email(&self) -> &str`, `payload_sha256(&self) -> [u8; 32]` (domain-separated SHA-256 over normalized fields), `format_plain_text(&self, store: u64, submission_id: i64) -> String`
    - `pub struct AbuseContext { pub store: u64, pub kind: FormKind, pub client_key_digest: [u8; 32], pub now_ms: i64, pub honeypot_triggered: bool, pub submission_elapsed_ms: Option<u64> }` (redacts `client_key_digest` in `Debug`)
    - `pub trait AbuseChecker { fn check(&self, ctx: &AbuseContext) -> impl Future<Output = Result<(), Error>> + Send; }`
    - `pub struct DenyAllAbuseChecker;` (fail-closed default)
    - `pub struct HoneypotAndTimingGuard { pub min_elapsed_ms: u64 }` (rejects `honeypot_triggered`, missing or `< min_elapsed_ms` elapsed time with `Error::AbuseRejected`)
  - `baskrel-forms-postgres` (schema `baskrel_forms`, ledger `_baskrel_forms_migrations`, `default = []`, `mail = ["dep:baskrel-mail", "dep:baskrel-mail-postgres"]`):
    - `#[non_exhaustive] pub enum Error { Invalid, Missing, Conflict, Isolation, Form(baskrel_forms::Error), #[cfg(feature = "mail")] Mail(baskrel_mail_postgres::Error), Storage(sqlx::Error) }`
    - `pub struct StoredSubmission` (PII-safe `Debug`: never prints payload PII!)
    - `pub struct SubmitReceipt { pub submission_id: i64, pub status: TriageStatus, pub revision: u64, pub replayed: bool }`
    - `#[cfg(feature = "mail")] pub struct ForwardingConfig { pub from_email: String, pub staff_to_email: String }`
    - `#[cfg(feature = "mail")] pub struct SubmitWithMailReceipt { pub submission_id: i64, pub status: TriageStatus, pub revision: u64, pub outbox_id: i64, pub replayed: bool }`
    - Functions (`READ COMMITTED` on mutations):
      - `migrate(db: &mut PgConnection)`
      - `submit(tx, store, idempotency_key, client_key_digest: [u8; 32], inquiry: &ValidatedInquiry, now_ms) -> Result<SubmitReceipt, Error>`
      - `#[cfg(feature = "mail")] submit_with_mail(tx, store, idempotency_key, client_key_digest: [u8; 32], inquiry: &ValidatedInquiry, forwarding: &ForwardingConfig, now_ms) -> Result<SubmitWithMailReceipt, Error>` — locks `baskrel_forms.submissions` then `baskrel_mail.outbox`; builds `OutboundMessage` with `MailCategory::Transactional`, `Sensitivity::RedactedAudit`, `idempotency_key = format!("form:{idempotency_key}")` (truncated/validated cleanly — reject keys `> 155` chars upfront so `"form:{key}"` always stays `<= 160`!), `event_key = format!("form.{}.submitted", kind.as_str())`, `reply_to = Some(inquiry.email().to_owned())`; verifies `form_receipt.replayed == mail_receipt.replayed` and matching `mail_outbox_id` on replay (else `Err(Error::Conflict)`!).
      - `load(tx, store, submission_id) -> Result<Option<StoredSubmission>, Error>`
      - `list(tx, store, status: Option<TriageStatus>, kind: Option<FormKind>, after_id: Option<i64>, limit: u32) -> Result<Vec<StoredSubmission>, Error>`
      - `transition_status(tx, store, submission_id, expected_revision, next_status, assigned_to: Option<u64>, note_code: Option<&str>, actor, now_ms) -> Result<StoredSubmission, Error>`

- [ ] **Step 1: Write failing tests in `crates/baskrel-forms/tests/forms.rs` and `crates/baskrel-forms-postgres/tests/forms.rs`**
  - Unit tests: valid Contact / Event / B2B inquiries; invalid email, phone, date (including `2025-02-29` vs `2024-02-29`), guest count `0` / `> 100_000`, control characters; `Debug` output contains zero raw email, phone, name, tax ID, or message text; `AbuseChecker` (`DenyAllAbuseChecker`, `HoneypotAndTimingGuard`); `TriageStatus` valid & invalid transitions; `payload_sha256` sensitivity to every field.
  - Postgres tests (`--no-default-features` and `--all-features`):
    - Submit, load, list with status/kind filters & cursor pagination, tenant isolation.
    - Idempotent replay returns `replayed: true`; mismatched payload returns `Err(Error::Conflict)`.
    - `transition_status` optimistic concurrency (`Conflict` on stale revision, `InvalidTransition` on `New -> New` or `InProgress -> New`, valid `New -> InProgress -> Closed -> InProgress` appends `triage_events`).
    - Under `--all-features`: `submit_with_mail` atomically writes submission + `baskrel_mail.outbox` row with `Sensitivity::RedactedAudit` and `reply_to`; rolling back on invalid `forwarding` email leaves **0** submission rows; idempotent replay returns matching `outbox_id` and `replayed: true`; replaying a non-mail `submit` row through `submit_with_mail` returns `Err(Error::Conflict)` (cross-adapter replay parity!); delivering via `baskrel_mail_postgres::worker::process_outbox` scrubs body/subject in outbox & audit.
    - `READ COMMITTED` enforcement.
- [ ] **Step 2: Run tests to verify failure**
  - Expected: compile failure before implementation.
- [ ] **Step 3: Implement `baskrel-forms` and `baskrel-forms-postgres`**
  - Add `"crates/baskrel-forms"` to root `Cargo.toml`, run `cargo +stable update --workspace`, verify zero new external crates in `Cargo.lock`.
- [ ] **Step 4: Run tests and clippy (`--no-default-features` and `--all-features`)**
  - Run:
    - `cargo +stable test --locked -p baskrel-forms`
    - `cargo +stable clippy --locked -p baskrel-forms --all-targets -- -D warnings`
    - `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-forms-postgres --no-default-features`
    - `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-forms-postgres --all-features`
    - `cargo +stable clippy --locked -p baskrel-forms-postgres --no-default-features --all-targets -- -D warnings`
    - `cargo +stable clippy --locked -p baskrel-forms-postgres --all-features --all-targets -- -D warnings`
  - Expected: PASS with 0 warnings.
- [ ] **Step 5: Commit**
  - Commit message: `feat(forms,forms-postgres): add typed inquiry forms, triage store, and atomic mail forwarding`

---

### Task 5: Pure Marketing Consent & Lifecycle Rules (`baskrel-marketing`)

**Files:**
- Modify: `Cargo.toml` (add `"crates/baskrel-marketing"` to `[workspace].members`)
- Create: `crates/baskrel-marketing/Cargo.toml`
- Create: `crates/baskrel-marketing/src/lib.rs`
- Create: `crates/baskrel-marketing/src/consent.rs`
- Create: `crates/baskrel-marketing/src/abandoned_cart.rs`
- Create: `crates/baskrel-marketing/src/winback.rs`
- Create: `crates/baskrel-marketing/src/anniversary.rs`
- Create: `crates/baskrel-marketing/tests/lifecycle.rs`
- Modify: `Cargo.lock` (via `cargo +stable update --workspace`)

**Interfaces:**
- Consumes: `baskrel_coupons::{Benefit, Rule}`, `baskrel_values::Money`, `serde`, `sha2`. (100% SQLx-free, `#![forbid(unsafe_code)]`.)
- Produces:
  - `#[non_exhaustive] pub enum Error { InvalidField, InvalidEmail, InvalidPolicy, InvalidDate, InvalidCoupon }`
  - `pub enum ConsentStatus { OptedIn, Unsubscribed }` (exhaustive)
  - `pub enum ConsentEventKind { OptIn, Unsubscribe }` (exhaustive)
  - `pub enum LifecycleKind { AbandonedCart, Winback, Anniversary }` (exhaustive)
  - `pub enum SkipReason { NotOptedIn, Converted, DelayNotElapsed, TooOld, CooldownActive, AlreadyTriggered, WrongWeekday, InactivityNotMet, NotAnniversaryDate }` (exhaustive)
  - `pub enum LifecycleDecision { Eligible { trigger_key: String }, Skipped(SkipReason) }` (exhaustive)
  - `pub struct ConsentRecord { pub store: u64, pub consent_subject: String, pub email: String, pub status: ConsentStatus, pub revision: u64, pub source: String, pub updated_at_ms: i64 }` (PII-safe `Debug` redacting `email`)
  - Helpers: `normalize_email(&str) -> Result<String, Error>`, `validate_consent_subject(&str) -> Result<(), Error>`, `validate_source(&str) -> Result<(), Error>`, `subject_key_hash(subject: &str) -> String` (first 16 lowercase hex chars of SHA-256 so trigger keys never expose PII), `evaluate_consent(latest: Option<&ConsentRecord>, expected_email: &str) -> bool`.
  - `abandoned_cart`:
    - `pub struct AbandonedCartPolicy { pub delay_ms: i64, pub cooldown_ms: i64, pub max_cart_age_ms: i64, pub attribution_window_ms: i64 }`
    - `pub struct CartActivity { pub cart_id: u64, pub consent_subject: String, pub email: String, pub last_activity_ms: i64, pub converted_order_id: Option<u64>, pub opted_in: bool }` (PII-safe `Debug`)
    - `evaluate_abandoned_cart(store: u64, policy: &AbandonedCartPolicy, cart: &CartActivity, last_sent_ms: Option<i64>, already_triggered: bool, now_ms: i64) -> Result<LifecycleDecision, Error>` (key: `format!("abandoned_cart:{store}:{}", cart.cart_id)`)
    - `is_conversion_attributed(policy: &AbandonedCartPolicy, sent_at_ms: i64, order_placed_ms: i64) -> bool`
  - `winback`:
    - `pub enum Weekday { Mon, Tue, Wed, Thu, Fri, Sat, Sun }` (exhaustive)
    - `pub struct WinbackPolicy { pub inactivity_window_ms: i64, pub allowed_weekdays: BTreeSet<Weekday>, pub cooldown_ms: i64, pub utc_offset_minutes: i32 }`
    - `pub struct BuyerActivity { pub consent_subject: String, pub email: String, pub last_order_at_ms: i64, pub opted_in: bool }` (PII-safe `Debug`)
    - `local_weekday(now_ms: i64, utc_offset_minutes: i32) -> Result<Weekday, Error>`
    - `evaluate_winback(store: u64, policy: &WinbackPolicy, buyer: &BuyerActivity, last_sent_ms: Option<i64>, now_ms: i64) -> Result<LifecycleDecision, Error>` (key: `format!("winback:{store}:{}:{}", subject_key_hash(&buyer.consent_subject), buyer.last_order_at_ms)`)
  - `anniversary`:
    - `pub struct AnniversaryPolicy { pub coupon_benefit: Benefit<[u8; 3]>, pub currency: [u8; 3], pub minimum_spend: Option<Money<[u8; 3]>>, pub coupon_ttl_sec: i64, pub code_prefix: String, pub leap_day_as_feb_28: bool, pub recipient_required: bool }`
    - `pub struct AnniversaryCandidate { pub consent_subject: String, pub email: String, pub milestone_year: i32, pub milestone_month: u8, pub milestone_day: u8, pub opted_in: bool }` (PII-safe `Debug`)
    - `utc_date_from_ms(now_ms: i64, utc_offset_minutes: i32) -> Result<(i32, u8, u8), Error>`
    - `matches_anniversary_date(candidate: &AnniversaryCandidate, year: i32, month: u8, day: u8, leap_day_as_feb_28: bool) -> bool` (requires `year > candidate.milestone_year`; handles Feb 29 -> Feb 28 in non-leap years when `leap_day_as_feb_28 == true`, or exact Feb 29 only when `false`)
    - `evaluate_anniversary(store: u64, policy: &AnniversaryPolicy, candidate: &AnniversaryCandidate, target_date: (i32, u8, u8), already_triggered: bool) -> Result<LifecycleDecision, Error>` (key: `format!("anniversary:{store}:{}:{}", subject_key_hash(&candidate.consent_subject), target_date.0)`)
    - `build_anniversary_coupon(policy: &AnniversaryPolicy, coupon_id: u64, code_suffix: &str, now_sec: i64) -> Result<(String, Rule<[u8; 3]>), Error>` (sets `usage_limit: Some(1)`, `per_customer_limit: Some(1)`, `individual_use: true`, `expires_at: Some(now_sec + policy.coupon_ttl_sec)`, validates rule, rejects `Benefit::StoreCredit`)

- [ ] **Step 1: Write failing tests in `crates/baskrel-marketing/tests/lifecycle.rs`**
  - Consent: email normalization, case-insensitive match, unsubscribed/missing/mismatched email deny, PII-safe `Debug`.
  - Abandoned cart: delay boundary (`delay - 1` skipped, `delay` eligible), `max_cart_age_ms` skip, converted cart skip, cooldown boundary, already-triggered skip, opt-out skip, conversion attribution window boundaries (before send, at send, at deadline, past deadline).
  - Win-back: UTC epoch Thursday check, timezone offset crossing midnight into next weekday, wrong weekday skip, inactivity boundary, cooldown boundary, opt-out skip, PII-free trigger key.
  - Anniversary: signup-year (same year) does NOT fire, year+1 matches, Feb 29 leap-day mapped to Feb 28 in non-leap year vs disabled, already-triggered skip, single-use coupon minting (`usage_limit == Some(1)`, `per_customer_limit == Some(1)`, `individual_use == true`, `expires_at`), invalid `StoreCredit` benefit and invalid prefix rejected, `code` length bound `<= 64`.
- [ ] **Step 2: Run tests to verify failure**
  - Expected: compile failure before implementation.
- [ ] **Step 3: Implement `baskrel-marketing`**
  - Add `"crates/baskrel-marketing"` to root `Cargo.toml`, implement modules using Howard Hinnant's exact civil date math (no external date crate), refresh `Cargo.lock` with `cargo +stable update --workspace`.
- [ ] **Step 4: Run tests and clippy**
  - Run: `cargo +stable test --locked -p baskrel-marketing && cargo +stable clippy --locked -p baskrel-marketing --all-targets -- -D warnings`
  - Expected: PASS with 0 warnings.
- [ ] **Step 5: Commit**
  - Commit message: `feat(marketing): add consent rules and lifecycle automation evaluators`

---

### Task 6: `baskrel-marketing-postgres` (Consent Ledger, `ConsentChecker`, Idempotent Trigger Runners & Optional `mail`/`coupons`)

**Files:**
- Create: `crates/baskrel-marketing-postgres/Cargo.toml`
- Create: `crates/baskrel-marketing-postgres/migrations/0001_marketing.sql`
- Create: `crates/baskrel-marketing-postgres/src/lib.rs`
- Create: `crates/baskrel-marketing-postgres/src/consent_store.rs`
- Create: `crates/baskrel-marketing-postgres/src/triggers.rs`
- Create: `crates/baskrel-marketing-postgres/src/integrations.rs` (`#[cfg(any(feature = "mail", feature = "coupons"))]`)
- Create: `crates/baskrel-marketing-postgres/tests/marketing.rs`
- Modify: `Cargo.lock` (via `cargo +stable update --workspace`)

**Interfaces:**
- Consumes: `baskrel-marketing::*`, optional `baskrel-mail` + `baskrel-mail-postgres` (`feature = "mail"`), optional `baskrel-coupons` + `baskrel-coupons-postgres` (`feature = "coupons"`).
- Features:
  - `default = []`
  - `mail = ["dep:baskrel-mail", "dep:baskrel-mail-postgres"]`
  - `coupons = ["dep:baskrel-coupons", "dep:baskrel-coupons-postgres"]`
- Produces (schema `baskrel_marketing`, ledger `_baskrel_marketing_migrations`, zero triggers/stored procedures/cross-schema FKs):
  - `#[non_exhaustive] pub enum Error { Invalid, Missing, Conflict, Isolation, Marketing(baskrel_marketing::Error), #[cfg(feature = "mail")] Mail(baskrel_mail_postgres::Error), #[cfg(feature = "coupons")] Coupons(baskrel_coupons_postgres::Error), Storage(sqlx::Error) }`
  - `pub enum TriggerStatus { Enqueued, Suppressed, Converted, CleanedUp }` (exhaustive)
  - `pub struct TriggerRecord` (PII-safe `Debug` redacting `email` and `coupon_code`!)
  - `pub struct TriggerReceipt { pub outcome: TriggerOutcome }` where `pub enum TriggerOutcome { Enqueued { record: TriggerRecord, replayed: bool }, Skipped(SkipReason) }`
  - `#[cfg(feature = "coupons")] pub struct AnniversaryCleanupReport { pub deleted_coupon_ids: Vec<u64>, pub marked_triggers: usize, pub retained_referenced: u64 }`
  - `#[cfg(feature = "mail")] pub struct PgConsentLedger { pool: PgPool }` with `pub fn new(pool: PgPool) -> Self` implementing `baskrel_mail::ConsentChecker` (fresh read outside transaction; returns `Allowed` ONLY if `status == 'opted_in'` and normalized recipient email matches; returns `Denied` on missing/unsubscribed/email_mismatch; fails closed with `ConsentError::Unavailable` on DB error).
  - Consent functions (`READ COMMITTED` on mutations):
    - `record_opt_in(tx, store, consent_subject, email, source, now_ms) -> Result<ConsentRecord, Error>`
    - `record_unsubscribe(tx, store, consent_subject, source, now_ms) -> Result<ConsentRecord, Error>` (upserts `unsubscribed` row even if no prior opt-in row existed, preventing future sends!)
    - `load_consent(tx, store, consent_subject) -> Result<Option<ConsentRecord>, Error>`
  - Lifecycle trigger functions (lock order: `consents FOR SHARE` -> `triggers` -> `baskrel_coupons.rules` -> `baskrel_mail.outbox`):
    - `run_abandoned_cart(tx, store, policy, cart, now_ms) -> Result<TriggerReceipt, Error>`
    - `attribute_abandoned_cart_conversion(tx, store, policy, cart_id, order_id, order_placed_ms, now_ms) -> Result<Option<TriggerRecord>, Error>`
    - `run_winback(tx, store, policy, buyer, now_ms) -> Result<TriggerReceipt, Error>`
    - `record_anniversary_trigger(tx, store, policy, candidate, target_date, now_ms) -> Result<TriggerReceipt, Error>`
    - `load_trigger(tx, store, trigger_key) -> Result<Option<TriggerRecord>, Error>`
    - `#[cfg(feature = "mail")] run_abandoned_cart_with_mail(tx, store, policy, cart, now_ms, build_msg: impl FnOnce(&str) -> OutboundMessage) -> Result<TriggerReceipt, Error>` (forces `category == MailCategory::Marketing`, `consent_subject == Some(cart.consent_subject)`, `to_email` matches normalized email, `unsubscribe_url.is_some()`, checks cross-adapter replay parity and matching `mail_outbox_id`!)
    - `#[cfg(feature = "mail")] run_winback_with_mail(tx, store, policy, buyer, now_ms, build_msg: impl FnOnce(&str) -> OutboundMessage) -> Result<TriggerReceipt, Error>` (same guards!)
    - `#[cfg(feature = "coupons")] run_anniversary_with_coupon(tx, store, policy, candidate, target_date, coupon_id, code_suffix, actor, now_ms) -> Result<TriggerReceipt, Error>` (mints single-use coupon via `baskrel_coupons_postgres::rules::upsert_rule` and persists `coupon_id`, `coupon_code`, `coupon_expires_at` atomically; idempotent replay skips re-minting!)
    - `#[cfg(all(feature = "mail", feature = "coupons"))] run_anniversary_with_coupon_and_mail(tx, store, policy, candidate, target_date, coupon_id, code_suffix, actor, now_ms, build_msg: impl FnOnce(&str, &str) -> OutboundMessage) -> Result<TriggerReceipt, Error>` (mints coupon + records trigger + enqueues marketing email atomically, enforcing replay parity!)
    - `#[cfg(feature = "coupons")] cleanup_expired_anniversary_coupons(tx, store, now_sec, limit, now_ms) -> Result<AnniversaryCleanupReport, Error>` (calls `baskrel_coupons_postgres::cleanup_expired_single_use`, marks matching `triggers` rows `cleaned_up`!)
  - Note: idempotent trigger replay compares `request_fingerprint` (domain-separated SHA-256) and returns `Err(Error::Conflict)` on mismatch, or `Enqueued { record, replayed: true }` on exact match! Also check cooldown strictly against *other* triggers (`trigger_key <> $this_key`) so replaying the exact same trigger does not trip its own cooldown!

- [ ] **Step 1: Write failing tests in `crates/baskrel-marketing-postgres/tests/marketing.rs`**
  - Base tests (`--no-default-features`):
    - Consent opt-in -> opt-out -> re-opt-in ledger events with strictly monotonic revision, tenant isolation, and unsubscribe-before-opt-in fail-closed row creation.
    - Abandoned cart runner: delay/cooldown enforcement, idempotent replay (`replayed: true`) not tripped by its own cooldown, mismatched payload `Conflict`, conversion attribution within window vs. outside window vs. replay vs. conflicting second order ID.
    - Win-back runner: weekday schedule + inactivity window + cooldown + idempotent replay.
    - Anniversary trigger: year-matching, idempotent replay, PII-safe `Debug`.
    - `READ COMMITTED` enforcement.
  - Mail feature tests (`#[cfg(feature = "mail")]`):
    - **Fresh-consent suppression proof:** opt in -> `run_abandoned_cart_with_mail` (and `run_winback_with_mail`) commits `baskrel_mail.outbox` `pending` row -> `record_unsubscribe` commits -> run `baskrel_mail_postgres::worker::process_outbox` with `&PgConsentLedger::new(pool)` -> assert `report.suppressed == 1`, `report.sent == 0`, recording transport called **0** times, outbox status `Suppressed`, audit outcome `Suppressed`.
    - **Email mismatch suppression:** consent email updated to another address between enqueue and dispatch -> `PgConsentLedger` denies (`"email_mismatch"`).
    - **Missing consent & DB failure:** `PgConsentLedger` denies missing consent and returns `Err(ConsentError::Unavailable)` on closed pool (fail-closed!).
    - Rejects `build_msg` returning `Transactional` or missing `unsubscribe_url` or mismatched `consent_subject`/`to_email`.
    - Cross-adapter replay parity rejects replaying a non-mail trigger through `*_with_mail`.
  - Coupons + mail feature tests (`#[cfg(all(feature = "mail", feature = "coupons"))]`):
    - `run_anniversary_with_coupon_and_mail` mints single-use rule in `baskrel_coupons.rules`, records trigger, enqueues marketing email with minted code; idempotent replay does not mint duplicate coupon or email; unsubscribe before dispatch suppresses delivery.
    - `cleanup_expired_anniversary_coupons` deletes expired unreferenced coupon rule, marks trigger `cleaned_up`, and retains referenced coupon rules!
- [ ] **Step 2: Run tests to verify failure**
  - Expected: compile failure before implementation.
- [ ] **Step 3: Implement `baskrel-marketing-postgres`**
  - Write `Cargo.toml`, `migrations/0001_marketing.sql`, `src/{lib,consent_store,triggers,integrations}.rs`.
  - Run `cargo +stable update --workspace` and verify zero new external crates in `Cargo.lock`.
- [ ] **Step 4: Run Postgres matrix (`--no-default-features`, `--features mail`, `--features coupons`, `--all-features`) and clippy**
  - Run:
    - `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-marketing-postgres --no-default-features`
    - `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-marketing-postgres --features mail`
    - `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-marketing-postgres --features coupons`
    - `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-marketing-postgres --all-features`
    - `cargo +stable clippy --locked -p baskrel-marketing-postgres --no-default-features --all-targets -- -D warnings`
    - `cargo +stable clippy --locked -p baskrel-marketing-postgres --all-features --all-targets -- -D warnings`
  - Expected: PASS with 0 warnings.
- [ ] **Step 5: Commit**
  - Commit message: `feat(marketing-postgres): add consent ledger, trigger runners, and mail/coupon integrations`

---

### Task 7: Release Metadata (`docs/upgrades/0.44.0.json`) & `README.md`

**Files:**
- Modify: `docs/upgrades/0.44.0.json`
- Modify: `README.md`

**Interfaces:**
- Consumes: Final public APIs, behavior reviews, config/feature changes, and migrations from Tasks 1–6.
- Produces: Complete `docs/upgrades/0.44.0.json` (preserving all Wave 0–4 entries verbatim and adding every Wave 5 addition/migration/behavior/config note) and `README.md` updated from 51 to 57 crates with Wave 5 crates linked in the component table.

- [ ] **Step 1: Verify exact public symbols, migrations, and Cargo deps across Tasks 1–6**
  - Confirm every new crate name, schema, migration ledger, migration file, optional feature, and public item against the committed diff.
- [ ] **Step 2: Update `docs/upgrades/0.44.0.json` and `README.md`**
  - Preserve all existing Wave 0–4 entries intact; append Wave 5 entries to `summary`, `api.added`, `api.changed` (if `baskrel-payments::Error` variant note is warranted), `behavior`, `config`, and `migrations`.
  - Update `README.md` crate count `51` -> `57` in all 3 places and add Wave 5 crates (`baskrel-companies-postgres`, `baskrel-customer-accounts-postgres`, `baskrel-forms`, `baskrel-forms-postgres`, `baskrel-marketing`, `baskrel-marketing-postgres`) to the Choose Components table.
- [ ] **Step 3: Validate release metadata & guide tooling**
  - Run:
    - `python3 -I -B scripts/test_check_release.py`
    - `python3 -I -B scripts/check-release.py --base origin/main`
    - `python3 -I -B tools/guide-mcp/test_guide.py`
    - `python3 -I -B tools/guide-mcp/guide.py --export-public > /dev/null`
    - `python3 -I -B tools/guide-mcp/guide.py --internal < /dev/null`
  - Expected: All exit 0.
- [ ] **Step 4: Commit**
  - Commit message: `docs(release): record Wave 5 crates, migrations, and APIs in 0.44.0 notes`
