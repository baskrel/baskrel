# Wave 2 — Packing Slips, Extended Invoices, Mail Outbox & Report Digests Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver offline price-free PDF packing slips, extended invoice snapshots (`shipping_phone`, frozen `invoice_note`, non-sensitive `payment_summary`), a pure SQLx-free mail contract (`baskrel-mail`), a transactional PostgreSQL mail outbox and out-of-transaction delivery worker (`baskrel-mail-postgres`), and a deterministic scheduled report digest system (`baskrel-reports` + `baskrel-reports-postgres`).

**Architecture:** Pure domain logic and provider traits stay SQLx-free (`baskrel-invoices`, `baskrel-mail`, `baskrel-reports`), while PostgreSQL persistence lives in opt-in schema-isolated adapters (`baskrel-mail-postgres` owning `baskrel_mail`, and `baskrel-reports-postgres` extending `baskrel_reports` with an optional `mail` feature for atomic digest enqueue). All external mail transport and consent-check I/O executes strictly outside database transactions using per-item leased claims, SHA-256 attachment integrity checks, and scrubbed append-only delivery audit logs.

**Tech Stack:** Rust `1.101.0` (`edition = "2024"`, `resolver = "3"`, `rust-version = "1.101"`), `pdf-writer 0.16`, `serde 1`, `serde_json 1`, `sha2 0.11`, `url 2`, `sqlx 0.9` (PostgreSQL), `tokio 1`, `baskrel-postgres`.

**Spec:** `docs/superpowers/specs/2026-12-29-full-year-commerce-program-design.md` (§2, §3, §5, §6 Wave 2)

## Global Constraints

- Target latest stable Rust: `cargo +stable` (`1.101.0`, `edition = "2024"`, `resolver = "3"`, `rust-version = "1.101"`), `publish = false`, `license = "MIT"`, shared workspace version `0.44.0`.
- Pure domain crates (`baskrel-invoices`, `baskrel-mail`, `baskrel-reports`) MUST remain SQLx-free and `#![forbid(unsafe_code)]` (for new/already-forbidding crates).
- Every `baskrel-*-postgres` adapter owns its own PostgreSQL schema and embedded migration ledger (`_baskrel_<domain>_migrations`), participates in caller-managed `baskrel_postgres::transaction`, and uses zero database triggers or stored procedures.
- Preserve optionality feature matrices (`baskrel-orders-postgres --no-default-features` and `baskrel-reports-postgres --no-default-features` must compile and pass PostgreSQL tests without optional cross-crate features).
- Canonical lock order: authority/account/ceremony → `orders` → `reservations` → sorted `balances` → `register session` → `coupon usage` → `gift card` → `payment authorization/capture` → `document sequence` → `mail outbox` / `search index`.
- All external network calls (`MailTransport`, `ConsentChecker`) execute strictly outside PostgreSQL transactions; worker entry points reject active transactions (`db.is_in_transaction()`).
- Plaintext bearer secrets (such as gift-card codes or raw claim URLs) MUST never enter durable delivery audit logs.
- Never edit previously released or base-branch (`origin/main`) migration files; add higher-numbered migrations (`0002_digests.sql`) or new crate migrations (`0001_mail_outbox.sql`).
- Extensible error and vocabulary enums use `#[non_exhaustive]`; exhaustive operational state enums (`MailCategory`, `Sensitivity`, `ConsentDecision`, `OutboxStatus`, `DigestCadence`) remain exhaustive.
- Zero merchant-specific names, private repository links, real SKUs/customers/codes, credentials, or developer local paths anywhere in code, migrations, tests, docs, or commit messages.
- Use TDD (failing test first → minimal implementation → refactor) and Conventional Commits (`feat: ...`, `fix: ...`, `docs: ...`).
- Keep full Baskrel test runtime strictly under 3 minutes and maintain high test coverage (`>= 90%` target).

## Review Focus

1. **Sensitive bearer secret & PAN leakage:** Passing a raw PAN (with or without spaces/hyphens) into `baskrel_invoices::Snapshot.payment_summary` must fail closed (`Error::InvalidText`); enqueuing a `Sensitivity::RedactedAudit` message (such as a gift-card claim link) must never write plaintext subject, body, or attachment bytes into `baskrel_mail.delivery_audit`, and must scrub `outbox.subject`, `outbox.text_body`, `outbox.html_body`, and `attachments.content` on every terminal state (`Sent`, `Suppressed`, `DeadLetter`). (Pinned in Task 1 & Task 3.)
2. **Marketing consent revoked or failing between enqueue and dispatch:** A `MailCategory::Marketing` message enqueued while opted-in whose fresh `ConsentChecker` returns `Denied` at dispatch time must transition to `Suppressed` without calling `MailTransport::send`; a `Transient`/`Unavailable` consent lookup error must fail closed (never send) and schedule retry/dead-letter. (Pinned in Task 3.)
3. **Concurrent worker polls, stale lease fencing & tampered attachments:** Two concurrent workers must claim disjoint outbox rows via `FOR UPDATE SKIP LOCKED`; a stalled worker whose lease expired and was reclaimed by another worker must fail its fencing `lease_token` update without clobbering the newer state (`lease_lost`); an attachment whose persisted bytes fail SHA-256 verification must transition to `DeadLetter` with an `'integrity_failed'` audit row without invoking `MailTransport::send`. (Pinned in Task 3.)
4. **Transactional rollback atomicity & active-transaction worker guard:** Enqueuing mail or digest runs inside a rolled-back `baskrel_postgres::transaction` must leave zero rows in `baskrel_mail.*` and `baskrel_reports.digest_runs`; invoking `process_outbox` on a connection inside an open transaction must immediately return `Err(Error::ActiveTransaction)`. (Pinned in Task 3 & Task 4.)
5. **Premature/conflicting report digests & price-free packing slips:** Attempting to record or enqueue a digest before `period.end_ms` (`now_ms < period.end_ms`) must fail with `Error::Invalid`, and retrying an existing `(store, digest_key, period_key)` with mismatched `content_sha256` or time bounds must fail with `Error::Conflict` while an identical retry returns `replayed: true` with zero duplicate outbox rows; `baskrel_invoices::packing_slip::render` must omit any currency badge and never leak hidden fields or allow PDF object injection. (Pinned in Task 1 & Task 4.)

---

### Task 1: Extended Invoice Snapshots & Offline PDF Packing-Slip Renderer (`baskrel-invoices`)

**Files:**
- Modify: `crates/baskrel-invoices/src/lib.rs`
- Modify: `crates/baskrel-invoices/src/pdf.rs`
- Modify: `crates/baskrel-invoices/src/pdf/draw.rs`
- Modify: `crates/baskrel-invoices/src/pdf/trade.rs`
- Modify: `crates/baskrel-invoices/examples/invoice.rs`
- Create: `crates/baskrel-invoices/src/packing_slip.rs`
- Modify: `crates/baskrel-invoices/tests/render.rs`
- Create: `crates/baskrel-invoices/tests/packing_slip.rs`

**Interfaces:**
- Consumes: existing `pdf::draw::{Cell, Pages, Style, WIDTH, count}` and `pdf::text::{encode, wrap}` inside `baskrel-invoices`.
- Produces:
  - `baskrel_invoices::Field::{ShippingPhone, InvoiceNote, PaymentSummary}` (new variants on existing `#[non_exhaustive] Field`).
  - `baskrel_invoices::PaymentSummary { pub brand: String, pub last4: String }` with `PaymentSummary::new(brand: impl Into<String>, last4: impl Into<String>) -> Result<Self, Error>` and `PaymentSummary::format_display(&self) -> String`.
  - `baskrel_invoices::Snapshot` adds `#[serde(default)] pub shipping_phone: String`, `#[serde(default)] pub payment_summary: String`, `#[serde(default)] pub invoice_note: String`.
  - `baskrel_invoices::packing_slip::{PackingSlipField, PackingSlipColumn, PackingSlipLine, PackingSlipSnapshot, PackingSlipTemplate, PackingSlipPolicy, Error, render}`.

- [ ] **Step 1: Write failing tests for extended invoice fields and PAN rejection**

Add tests to `crates/baskrel-invoices/tests/render.rs`:
- `extended_invoice_fields_render_when_enabled_and_remain_json_compatible`:
  - Deserializes a legacy `0.43.0` JSON `Snapshot` lacking `shipping_phone`, `payment_summary`, and `invoice_note` and asserts those fields default to empty strings.
  - Builds `PaymentSummary::new("Visa", "4242").unwrap()`, asserts `format_display()` is `"Visa \u{2022}\u{2022}\u{2022}\u{2022} 4242"`, rejects invalid `last4` (`"42"`, `"424a"`, `"42424"`) and empty/oversized `brand`.
  - Populates `shipping_phone: "514-555-0199"`, `payment_summary`, and `invoice_note: "Frozen pre-issuance note"`; renders both `render()` and `render_trade()` with a template including `Field::ShippingPhone`, `Field::PaymentSummary`, and `Field::InvoiceNote`, asserting deterministic bytes containing all three values; renders again with those three fields removed from the template and asserts none of the three strings appear in PDF bytes.
  - Marks `Field::ShippingPhone`, `Field::PaymentSummary`, and `Field::InvoiceNote` required in `Policy` and asserts empty values fail with `Err(Error::MissingField(...))`.
- `invoice_rejects_pan_like_payment_summary`:
  - Sets `snapshot.payment_summary` to `"4111 1111 1111 1111"`, `"4111-1111-1111-1111"`, `"4111111111111111"`, and `"Visa 1234567"` and asserts both `render()` and `render_trade()` fail with `Err(Error::InvalidText)`.
  - Sets `snapshot.payment_summary` to `"Visa \u{2022}\u{2022}\u{2022}\u{2022} 4242, Gift Card \u{2022}\u{2022}\u{2022}\u{2022} 9012"` and asserts both succeed.

- [ ] **Step 2: Write failing tests for offline PDF packing-slip renderer**

Create `crates/baskrel-invoices/tests/packing_slip.rs` with tests:
- `packing_slip_renders_deterministically_without_prices_or_currency_badge`:
  - Renders a `PackingSlipSnapshot` with `number`, `issued`, `ordered`, `order_reference`, `seller`, `ship_to`, `shipping_phone`, `shipping_method`, `packing_note`, and lines carrying `description`, `sku`, `parent_sku`, `weight`, `quantity`, `metadata`.
  - Asserts `pdf.starts_with(b"%PDF-")`, deterministic identical bytes on repeated call, presence of shipping phone, parent SKU, option metadata, and packing note, and absence of `"CAD"`.
- `packing_slip_enforces_policy_omits_hidden_data_and_blocks_injection`:
  - Verifies `PackingSlipTemplate::validate` requires `PackingSlipField::Items`, `PackingSlipColumn::Quantity`, and all `policy.required_fields` / `policy.required_columns`, rejecting duplicate fields/columns and unknown JSON fields (`#[serde(deny_unknown_fields)]`).
  - Removes `PackingSlipField::ShippingPhone`, `PackingSlipField::PackingNote`, and `PackingSlipColumn::ParentSku` from template and asserts hidden marker strings do not appear in the rendered PDF bytes.
  - Rejects unprintable/unsupported Unicode (`"emoji 📦"`) with `Err(packing_slip::Error::UnsupportedCharacter)` and confirms PDF control payload `") Tj ET\nendstream\n9 0 obj\n<</Launch>>\n("` produces exactly 1 `\nendstream\n` and no injected `\n9 0 obj\n`.
- `packing_slip_paginates_with_repeated_headers`:
  - Renders 90 lines including a long 2,400-char description with trailing sentinel `ENDPACK` and asserts `>= 3` repeated header occurrences and exactly 1 occurrence of every `PACK000..PACK089` and `ENDPACK`.

- [ ] **Step 3: Run tests to verify they fail**

Run: `export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH" && cargo +stable test --locked -p baskrel-invoices`
Expected: FAIL (compile error: missing `Field::{ShippingPhone, InvoiceNote, PaymentSummary}`, `PaymentSummary`, `packing_slip` module).

- [ ] **Step 4: Implement extended invoice fields and `PaymentSummary` in `baskrel-invoices`**

- Update `crates/baskrel-invoices/src/lib.rs`:
  - Add `ShippingPhone`, `PaymentSummary`, `InvoiceNote` to `Field`.
  - Add `pub struct PaymentSummary { pub brand: String, pub last4: String }` (`Serialize, Deserialize, #[serde(deny_unknown_fields)]`) with `new` (validating non-empty brand `<= 40` WinAnsi chars without `>= 7` consecutive digits and `last4.len() == 4 && last4.bytes().all(|b| b.is_ascii_digit())`) and `format_display(&self) -> String` (`format!("{} \u{2022}\u{2022}\u{2022}\u{2022} {}", self.brand, self.last4)`).
  - Add `#[serde(default)] pub shipping_phone: String`, `#[serde(default)] pub payment_summary: String`, `#[serde(default)] pub invoice_note: String` to `Snapshot`; map them in `Snapshot::value(field)`.
  - Add PAN-like rejection helper `validate_payment_summary(text: &str) -> Result<(), Error>` invoked from `Snapshot::validate`: rejects any contiguous ASCII digit run of length `>= 7` OR any contiguous `[0-9 -]` run containing `>= 10` ASCII digits.
- Update `crates/baskrel-invoices/src/pdf/trade.rs`:
  - Render `Field::ShippingPhone` in the `ship` address block alongside `Field::ShipTo`.
  - Render `Field::PaymentSummary` in the `labels`/`facts` pair block alongside `Field::PaymentMethod`.
  - Render `Field::InvoiceNote` in the `notes` summary block alongside `Field::Notes` and `Field::CustomerNotes`.
- Update `crates/baskrel-invoices/src/pdf/draw.rs`:
  - Generalize `Pages::finish` into `finish_document(self, title: &str, accent: [u8; 3], footer: Option<&str>, badge: Option<&[u8]>) -> Result<Vec<u8>, Error>` and keep `Pages::finish(self, t: &Template)` calling it with `Some(b"CAD")` so invoice PDF bytes remain identical.
- Update `crates/baskrel-invoices/examples/invoice.rs` and existing `Snapshot` literals in `crates/baskrel-invoices/tests/render.rs` to populate the 3 new fields (empty string where unused).

- [ ] **Step 5: Implement `crates/baskrel-invoices/src/packing_slip.rs`**

- Export `pub mod packing_slip;` from `crates/baskrel-invoices/src/lib.rs`.
- Define `#[non_exhaustive] pub enum PackingSlipField`, `#[non_exhaustive] pub enum PackingSlipColumn` (both `Serialize, Deserialize, #[serde(rename_all = "snake_case")]`), `PackingSlipLine`, `PackingSlipSnapshot`, `PackingSlipTemplate` (all `Serialize, Deserialize, #[serde(deny_unknown_fields)]`, with `Default` bilingual title `"Bordereau / Packing slip"`), `PackingSlipPolicy`, and `#[non_exhaustive] pub enum Error`.
- Implement `PackingSlipTemplate::validate(&self, policy: &PackingSlipPolicy) -> Result<(), Error>` enforcing unique/valid labels (`<= 40` chars, single line, WinAnsi encodable), mandatory `PackingSlipField::Items` and `PackingSlipColumn::Quantity`, all policy-required fields/columns, and title/footer/header layout bounds.
- Implement `pub fn render(snapshot: &PackingSlipSnapshot, template: &PackingSlipTemplate, policy: &PackingSlipPolicy) -> Result<Vec<u8>, Error>` reusing `pdf::draw::{Cell, Pages, Style, WIDTH, count}` and `Pages::finish_document(..., None)` (no currency badge), rendering subordinate `Weight`, `ParentSku`, and `OptionMetadata` lines below each item when present in `template.columns` and non-empty.

- [ ] **Step 6: Verify Task 1 tests, clippy, and example**

Run:
```sh
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"
cargo +stable test --locked -p baskrel-invoices --all-targets
cargo +stable clippy --locked -p baskrel-invoices --all-targets -- -D warnings
```
Expected: All unit/integration tests and example compile and pass with zero warnings.

- [ ] **Step 7: Commit Task 1**

```bash
git add crates/baskrel-invoices
git commit -m "feat(invoices): add packing slip PDF renderer and extended invoice snapshot fields"
```

---

### Task 2: Pure SQLx-Free Mail Contract (`baskrel-mail`)

**Files:**
- Modify: `Cargo.toml` (add `"crates/baskrel-mail"` to `[workspace].members`)
- Create: `crates/baskrel-mail/Cargo.toml`
- Create: `crates/baskrel-mail/src/lib.rs`
- Create: `crates/baskrel-mail/src/message.rs`
- Create: `crates/baskrel-mail/src/transport.rs`
- Create: `crates/baskrel-mail/src/policy.rs`
- Create: `crates/baskrel-mail/src/order_context.rs`
- Create: `crates/baskrel-mail/tests/mail_contract.rs`

**Interfaces:**
- Consumes: `baskrel_emails::{Rendered, Values}`, `serde`, `sha2`, `url` (zero SQLx dependency).
- Produces:
  - `baskrel_mail::{Error, MailCategory, Sensitivity, ClaimTokenLink, MailAttachment, OutboundMessage, DispatchMessage}`
  - `baskrel_mail::{DeliveryReceipt, TransportError, MailTransport, ConsentDecision, ConsentError, ConsentChecker, DenyAllMarketingConsent}`
  - `baskrel_mail::{RetryPolicy, InvoiceDispatchTrigger, AuditOutcome, DeliveryAuditSummary}`
  - `baskrel_mail::{OrderNotificationLine, OrderNotificationContext}`
  - Validation and digest methods: `MailAttachment::new`, `MailAttachment::pdf`, `MailAttachment::verify_integrity`, `OutboundMessage::validate`, `OutboundMessage::from_rendered`, `OutboundMessage::subject_sha256`, `OutboundMessage::body_sha256`, `OutboundMessage::payload_fingerprint`, `ClaimTokenLink::new`, `ClaimTokenLink::redacted_for_audit`, `RetryPolicy::next_retry_ms`, `InvoiceDispatchTrigger::validate`, `InvoiceDispatchTrigger::should_dispatch_for_status`, `OrderNotificationLine::display_sku`, `OrderNotificationContext::to_values`.

- [ ] **Step 1: Scaffold `crates/baskrel-mail/Cargo.toml` and write failing contract tests**

- Add `"crates/baskrel-mail"` to root `Cargo.toml` workspace members.
- Create `crates/baskrel-mail/Cargo.toml` (`#![forbid(unsafe_code)]`, workspace metadata, dependencies: `baskrel-emails = { path = "../baskrel-emails" }`, `serde = { version = "1", features = ["derive"] }`, `sha2 = "0.11"`, `url = "2"`; dev-dependencies: `serde_json = "1"`, `tokio.workspace = true`).
- Create `crates/baskrel-mail/tests/mail_contract.rs` covering:
  - `outbound_message_validates_idempotency_headers_attachments_and_marketing_consent`:
    - Rejects empty/whitespace/overlong `idempotency_key`, header-injected emails (`"a@b.test\r\nBcc: c@d.test"`), invalid `event_key`, `MailCategory::Marketing` with `consent_subject: None`, and `Sensitivity::RedactedAudit` whose `subject` embeds `https://` or `http://`.
    - Verifies `MailAttachment::pdf("INV-001.pdf", b"%PDF-1.7...".to_vec())` computes a deterministic 32-byte `sha256`, passes `verify_integrity()`, and fails with `Err(Error::AttachmentIntegrity)` if `bytes` are mutated afterward.
    - Rejects path-traversal filenames (`"../secret.pdf"`, `"a/b.pdf"`), empty bytes, and invalid MIME types (`"application/pdf\r\nX: y"`).
  - `redacted_audit_messages_hide_sensitive_payloads_in_debug_and_audit_summaries`:
    - Constructs a `ClaimTokenLink::new("https://shop.example.test/claim?token=SUPERSECRET999")`, asserts `redacted_for_audit()` equals `"https://shop.example.test/[redacted]"` and rejects `http://`, embedded credentials, or whitespace.
    - Constructs a `Sensitivity::RedactedAudit` `OutboundMessage` containing `"SUPERSECRET999"` in `text_body` and attachment bytes, and asserts `format!("{message:?}")` and `DeliveryAuditSummary::from_message(...)` do NOT contain `"SUPERSECRET999"` or the plaintext subject, while `Standard` audit summaries keep `subject_preview: Some(...)`.
  - `retry_policy_computes_clamped_backoff_and_respects_retry_after`:
    - Verifies exponential backoff (`base * 2^(attempt - 1)` clamped to `max_delay_ms`), `retry_after_ms` floor (clamped to `max_delay_ms`), checked arithmetic near `i64::MAX`, and `None` once `attempts >= max_attempts`.
  - `invoice_dispatch_trigger_and_order_notification_context`:
    - Verifies `InvoiceDispatchTrigger::ManualOnly` never auto-dispatches; `OnOrderStatuses` normalizes/validates non-empty status keys, rejects empty status sets, and matches configured statuses cleanly.
    - Verifies `OrderNotificationContext` with `customer_tier_label: Some("Wholesale Gold".into())` and lines carrying both variant `sku` and `parent_sku` produces `baskrel_emails::Values` with `customer_tier`, `items_summary`, and `parent_skus` (omitting redundant parent notation when `parent_sku` equals `sku` or is absent), and feeds directly into `baskrel_emails::prepare` → `OutboundMessage::from_rendered`.
  - `deny_all_marketing_consent_fails_closed`:
    - Runs `DenyAllMarketingConsent.check_marketing_consent(1, "cust-1", "buyer@example.test", "promo").await` and asserts `Ok(ConsentDecision::Denied { .. })`.

- [ ] **Step 2: Update workspace lockfile and run tests to verify they fail**

Run: `export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH" && cargo +stable update --workspace && cargo +stable test --locked -p baskrel-mail`
Expected: FAIL (missing source files / symbols); `Cargo.lock` gains only the new workspace crate entry with zero new external dependencies.

- [ ] **Step 3: Implement `crates/baskrel-mail/src/{lib,message,transport,policy,order_context}.rs`**

- `crates/baskrel-mail/src/lib.rs`: `#![forbid(unsafe_code)]`, `#[non_exhaustive] pub enum Error { InvalidField, InvalidEmail, InvalidAttachment, AttachmentIntegrity, MissingConsentSubject, SensitiveSubjectLeak, InvalidClaimUrl, InvalidPolicy }`, re-exports from submodules.
- `crates/baskrel-mail/src/message.rs`:
  - Exhaustive enums `MailCategory { Transactional, Marketing }` and `Sensitivity { Standard, RedactedAudit }`.
  - `ClaimTokenLink` validating `https` URL (no username/password/whitespace/control chars, `<= 4096` bytes) with `as_str(&self) -> &str`, `redacted_for_audit(&self) -> String`, and redacted `fmt::Debug`.
  - `MailAttachment` with `new(filename, content_type, bytes)`, `pdf(filename, bytes)`, `from_stored(filename, content_type, bytes, sha256)` (without blindly trusting stored hash — requires `verify_integrity()`), `verify_integrity(&self) -> Result<(), Error>`, and redacted byte-length-only `fmt::Debug`.
  - `OutboundMessage` and `DispatchMessage` with manual `fmt::Debug` that redacts `subject`, `text_body`, `html_body`, and attachment details when `sensitivity == Sensitivity::RedactedAudit`.
  - Deterministic SHA-256 helpers: `subject_sha256()`, `body_sha256()`, and `payload_fingerprint()` (length-prefixed domain-separated SHA-256 `"baskrel-mail-v1"` over all envelope fields + attachment metadata/digests so replay mismatch detection is collision-free).
  - `OutboundMessage::from_rendered(...)` bridging `baskrel_emails::Rendered` into an `OutboundMessage`.
- `crates/baskrel-mail/src/transport.rs`:
  - `DeliveryReceipt { pub provider_message_id: String, pub accepted_ms: i64 }`.
  - `#[non_exhaustive] pub enum TransportError { Transient { code: String, retry_after_ms: Option<i64> }, Permanent { code: String }, Uncertain { code: String } }`.
  - Native async `pub trait MailTransport` (`fn send(&self, message: &DispatchMessage) -> impl Future<Output = Result<DeliveryReceipt, TransportError>> + Send`).
  - Exhaustive `pub enum ConsentDecision { Allowed, Denied { reason: String } }`, `#[non_exhaustive] pub enum ConsentError { Transient { code: String }, Unavailable { code: String } }`, native async `pub trait ConsentChecker`, and `pub struct DenyAllMarketingConsent`.
- `crates/baskrel-mail/src/policy.rs`:
  - `RetryPolicy` (`validate`, `next_retry_ms`, `Default`).
  - `InvoiceDispatchTrigger` (`ManualOnly`, `OnOrderStatuses { statuses: BTreeSet<String> }`, `validate`, `should_dispatch_for_status`).
  - `AuditOutcome` and `DeliveryAuditSummary::from_message(...)` ensuring `subject_preview` is always `None` when `sensitivity == Sensitivity::RedactedAudit`.
- `crates/baskrel-mail/src/order_context.rs`:
  - `OrderNotificationLine` (`description`, `sku`, `parent_sku: Option<String>`, `quantity`, `amount_display`, `display_sku(&self) -> String`) and `OrderNotificationContext` (`order_reference`, `customer_name`, `customer_tier_label: Option<String>`, `status_label`, `total_display`, `lines`, `to_values(&self) -> Result<baskrel_emails::Values, Error>`).

- [ ] **Step 4: Verify Task 2 tests and clippy**

Run:
```sh
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"
cargo +stable test --locked -p baskrel-mail --all-targets
cargo +stable clippy --locked -p baskrel-mail --all-targets -- -D warnings
```
Expected: PASS with zero warnings and zero SQLx dependency in `crates/baskrel-mail/Cargo.toml`.

- [ ] **Step 5: Commit Task 2**

```bash
git add Cargo.toml Cargo.lock crates/baskrel-mail
git commit -m "feat(mail): add SQLx-free mail transport, consent, attachment, and policy contracts"
```

---

### Task 3: PostgreSQL Transactional Mail Outbox & Out-of-Transaction Delivery Worker (`baskrel-mail-postgres`)

**Files:**
- Create: `crates/baskrel-mail-postgres/Cargo.toml`
- Create: `crates/baskrel-mail-postgres/migrations/0001_mail_outbox.sql`
- Create: `crates/baskrel-mail-postgres/src/lib.rs`
- Create: `crates/baskrel-mail-postgres/src/outbox.rs`
- Create: `crates/baskrel-mail-postgres/src/triggers.rs`
- Create: `crates/baskrel-mail-postgres/src/worker.rs`
- Create: `crates/baskrel-mail-postgres/tests/outbox.rs`

**Interfaces:**
- Consumes: `baskrel_mail::*`, `baskrel_postgres::transaction`, `sqlx::PgConnection`, `sqlx::Transaction<'_, Postgres>`.
- Produces:
  - `baskrel_mail_postgres::migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError>` (ledger `_baskrel_mail_migrations`, schema `baskrel_mail`).
  - `baskrel_mail_postgres::{Error, OutboxStatus, EnqueueReceipt, OutboxRecord, DeliveryAuditEntry, DeliveryReport}`.
  - Transactional functions (taking `&mut Transaction<'_, Postgres>`):
    - `enqueue(tx, store: u64, now_ms: i64, message: &OutboundMessage) -> Result<EnqueueReceipt, Error>`
    - `load_outbox_item(tx, store: u64, outbox_id: i64) -> Result<Option<OutboxRecord>, Error>`
    - `list_delivery_audit(tx, store: u64, outbox_id: i64) -> Result<Vec<DeliveryAuditEntry>, Error>`
    - `requeue_dead_letter(tx, store: u64, outbox_id: i64, now_ms: i64) -> Result<(), Error>`
    - `set_invoice_trigger(tx, store: u64, actor: u64, now_ms: i64, trigger: &InvoiceDispatchTrigger) -> Result<(), Error>`
    - `load_invoice_trigger(tx, store: u64) -> Result<InvoiceDispatchTrigger, Error>`
    - `enqueue_invoice_on_status(tx, store: u64, now_ms: i64, order_status: &str, message: &OutboundMessage) -> Result<Option<EnqueueReceipt>, Error>`
  - Out-of-transaction worker function (taking `&mut PgConnection`):
    - `worker::process_outbox<T: MailTransport, C: ConsentChecker>(db: &mut PgConnection, now_ms: i64, batch_limit: u32, policy: &RetryPolicy, transport: &T, consent: &C) -> Result<DeliveryReport, Error>`

- [ ] **Step 1: Scaffold crate, migration `0001_mail_outbox.sql`, and failing PostgreSQL integration tests**

- Create `crates/baskrel-mail-postgres/Cargo.toml` (`baskrel-mail`, `baskrel-postgres`, `serde`, `serde_json`, `sha2`, `sqlx.workspace = true`; dev-deps: `baskrel-invoices`, `tokio.workspace = true`). Note: root `Cargo.toml` already globs `"crates/baskrel-*-postgres"`.
- Create `crates/baskrel-mail-postgres/migrations/0001_mail_outbox.sql`:
  - `CREATE SCHEMA baskrel_mail;`
  - Tables: `baskrel_mail.outbox`, `baskrel_mail.attachments`, `baskrel_mail.delivery_audit`, `baskrel_mail.triggers` with strict `CHECK` constraints (`store > 0`, valid statuses, `CHECK (category <> 'marketing' OR (consent_subject IS NOT NULL AND length(trim(consent_subject)) > 0))`, `CHECK (sensitivity <> 'redacted_audit' OR subject_preview IS NULL)` on `delivery_audit`, `UNIQUE (store, idempotency_key)` on `outbox`, `UNIQUE (outbox_id, position)` on `attachments`), indexes on `(status, available_at_ms, id)` and `(status, lease_expires_at_ms, id)`. Zero triggers or stored procedures.
- Create `crates/baskrel-mail-postgres/tests/outbox.rs` (`#[tokio::test] #[ignore = "requires disposable PostgreSQL"]` with isolated store IDs) pinning all required behaviors and Review Focus items:
  1. `enqueue_commits_and_rolls_back_atomically_and_deduplicates_idempotency_keys`:
     - Enqueues inside a rolled-back `baskrel_postgres::transaction` and verifies zero rows in `outbox`, `attachments`, and `delivery_audit`.
     - Enqueues inside a committed transaction (`replayed == false`), replays identical payload (`replayed == true`, same `outbox_id`), replays with modified body under same `(store, idempotency_key)` (`Err(Error::Conflict)`).
  2. `worker_rejects_active_transaction_and_delivers_with_pdf_attachment`:
     - Calls `process_outbox` inside an active `db.begin()` and asserts `Err(Error::ActiveTransaction)` with zero transport calls.
     - Renders a real PDF from `baskrel_invoices::packing_slip::render`, binds it as `MailAttachment::pdf`, enqueues, runs `process_outbox`, verifies mock `MailTransport` received exact `idempotency_key` and byte-identical PDF attachment, row reaches `OutboxStatus::Sent` with `provider_message_id`, and a second `process_outbox` call delivers 0 messages.
  3. `redacted_audit_scrubs_sensitive_payloads_on_sent_suppressed_and_dead_letter`:
     - Enqueues three `Sensitivity::RedactedAudit` messages containing distinct secret sentinels (`SECRET_SENT`, `SECRET_SUPP`, `SECRET_DEAD`) in `text_body`, `html_body`, and an attachment.
     - Drives one to `Sent`, one (marketing with denied consent) to `Suppressed`, and one (permanent transport error) to `DeadLetter`.
     - Queries raw PostgreSQL rows in `baskrel_mail.outbox`, `baskrel_mail.attachments`, and `baskrel_mail.delivery_audit`: asserts zero occurrences of any sentinel anywhere in any column, `subject = '[redacted]'`, `text_body IS NULL`, `html_body IS NULL`, `attachments.content IS NULL`, `delivery_audit.subject_preview IS NULL`, and `requeue_dead_letter` rejects the scrubbed `RedactedAudit` dead-letter with `Err(Error::Invalid)`.
  4. `marketing_fresh_consent_suppresses_revoked_and_fails_closed_on_checker_error`:
     - Enqueues a `MailCategory::Marketing` message, runs worker with `ConsentDecision::Denied` → asserts 0 transport calls, `report.suppressed == 1`, `OutboxStatus::Suppressed`.
     - Enqueues another marketing message, runs worker with `ConsentError::Transient` → asserts 0 transport calls, `report.retried == 1`, row returns to `Pending` with future `available_at_ms`.
  5. `transient_and_uncertain_errors_retry_with_backoff_until_dead_letter_and_standard_requeue_works`:
     - Tests `Transient { retry_after_ms }` and `Uncertain` errors preserving the exact same `idempotency_key` across retries until `max_attempts` → `DeadLetter`, then tests `requeue_dead_letter` on a `Standard` message succeeding on the subsequent poll.
  6. `concurrent_workers_claim_disjoint_rows_and_expired_lease_fencing_prevents_clobber`:
     - Enqueues 2 messages and polls concurrently on two `PgConnection`s (`tokio::join!`) with a barrier/yield inside mock transport, asserting each message is sent exactly once (`claimed == 1` each, total `sent == 2`).
     - Simulates a stalled worker whose lease expires before completion while a second worker reclaims and finishes the item (`lease_token` increments), asserting the stalled worker's late commit observes `lease_lost == 1` and leaves the second worker's `Sent` state intact.
  7. `tampered_attachment_fails_integrity_before_transport_call`:
     - Mutates persisted `baskrel_mail.attachments.content` directly in SQL after enqueue, runs `process_outbox`, and asserts 0 transport calls, `report.dead_lettered == 1`, and an `'integrity_failed'` audit entry.
  8. `invoice_dispatch_triggers_honor_manual_and_status_modes`:
     - Verifies default trigger is `ManualOnly` (`enqueue_invoice_on_status` returns `Ok(None)`).
     - Configures `OnOrderStatuses { ["paid", "completed"] }`, verifies `"pending"` returns `Ok(None)`, verifies `"paid"` without a PDF attachment returns `Err(Error::Invalid)`, and verifies `"paid"` with a bound PDF attachment enqueues atomically inside the caller's transaction.

- [ ] **Step 2: Update workspace lockfile and run PostgreSQL tests to verify they fail**

Run:
```sh
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:/opt/homebrew/opt/postgresql@18/bin:/opt/homebrew/bin:$PATH"
cargo +stable update --workspace
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-mail-postgres
```
Expected: FAIL (missing implementation); `Cargo.lock` gains only the new workspace crate entry with zero new external dependencies.

- [ ] **Step 3: Implement `crates/baskrel-mail-postgres/src/{lib,outbox,triggers,worker}.rs`**

- `crates/baskrel-mail-postgres/src/lib.rs`: `#![forbid(unsafe_code)]`, `migrate`, `#[non_exhaustive] pub enum Error { Database(sqlx::Error), Mail(baskrel_mail::Error), Invalid, Conflict, ActiveTransaction }`, re-exports.
- `crates/baskrel-mail-postgres/src/outbox.rs`:
  - Exhaustive `OutboxStatus { Pending, InFlight, Sent, Suppressed, DeadLetter }`.
  - `enqueue`: validates `store > 0` and `message.validate()?`, inserts with `ON CONFLICT (store, idempotency_key) DO NOTHING RETURNING id`, handles replay comparison via `payload_fingerprint`, inserts `attachments`, appends `'enqueued'` row to `delivery_audit` (strictly omitting `subject_preview` when `RedactedAudit`).
  - `load_outbox_item`, `list_delivery_audit`, `requeue_dead_letter` (only for `Standard` `DeadLetter` rows).
- `crates/baskrel-mail-postgres/src/triggers.rs`:
  - `set_invoice_trigger`, `load_invoice_trigger`, `enqueue_invoice_on_status` (verifying at least one `application/pdf` attachment when triggered).
- `crates/baskrel-mail-postgres/src/worker.rs`:
  - `process_outbox`:
    - Immediately checks `if db.is_in_transaction() { return Err(Error::ActiveTransaction); }`, `policy.validate()?`, and `1..=1000` `batch_limit` guard.
    - Loops up to `batch_limit`, claiming **one** item at a time inside a short `baskrel_postgres::transaction` using `FOR UPDATE SKIP LOCKED`, incrementing `attempts` and `lease_token`, setting `lease_expires_at_ms = now_ms.checked_add(policy.lease_duration_ms)`, and loading its attachments.
    - Outside any DB transaction: verifies SHA-256 + `size_bytes` of every attachment; runs `consent.check_marketing_consent(...)` for `Marketing`; calls `transport.send(...)`.
    - Commits outcome in a second short `baskrel_postgres::transaction` fenced by `WHERE id = $1 AND lease_token = $2 AND status = 'in_flight'`, scrubbing `subject`, `text_body`, `html_body`, and `attachments.content` on any terminal transition (`Sent`, `Suppressed`, `DeadLetter`) when `sensitivity == RedactedAudit`, and inserting the corresponding `delivery_audit` row (never writing plaintext sensitive content).

- [ ] **Step 4: Verify Task 3 PostgreSQL tests and clippy**

Run:
```sh
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:/opt/homebrew/opt/postgresql@18/bin:/opt/homebrew/bin:$PATH"
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-mail-postgres
cargo +stable clippy --locked -p baskrel-mail-postgres --all-targets -- -D warnings
```
Expected: All 8 integration tests pass with zero warnings.

- [ ] **Step 5: Commit Task 3**

```bash
git add crates/baskrel-mail-postgres Cargo.lock
git commit -m "feat(mail-postgres): add transactional mail outbox, triggers, and delivery worker"
```

---

### Task 4: Deterministic Report Digest Scheduler (`baskrel-reports` & `baskrel-reports-postgres`)

**Files:**
- Modify: `crates/baskrel-reports/src/lib.rs`
- Create: `crates/baskrel-reports/src/digest.rs`
- Create: `crates/baskrel-reports/tests/digest.rs`
- Modify: `crates/baskrel-reports-postgres/Cargo.toml`
- Create: `crates/baskrel-reports-postgres/migrations/0002_digests.sql`
- Modify: `crates/baskrel-reports-postgres/src/lib.rs`
- Create: `crates/baskrel-reports-postgres/src/digests.rs`
- Create: `crates/baskrel-reports-postgres/tests/digests.rs`

**Interfaces:**
- Consumes: `baskrel_reports::{Table, render::{csv, html}}`, `baskrel_mail::{OutboundMessage, MailAttachment, MailCategory, Sensitivity}` (optional `mail` feature in `baskrel-reports-postgres`), `baskrel_mail_postgres::{enqueue, EnqueueReceipt}` (optional `mail` feature).
- Produces:
  - `baskrel_reports::digest::{DigestCadence, DigestPeriod, DigestCsvAttachment, RenderedDigest, render_digest}`:
    - `DigestCadence::{Daily, Weekly, Monthly}` (exhaustive).
    - `DigestPeriod::daily(year, month, day, zone, start_ms, end_ms) -> Result<Self, Error>`
    - `DigestPeriod::weekly(iso_year, iso_week, zone, start_ms, end_ms) -> Result<Self, Error>`
    - `DigestPeriod::monthly(year, month, zone, start_ms, end_ms) -> Result<Self, Error>`
    - `DigestPeriod::is_due(&self, now_ms: i64) -> bool`
    - `DigestPeriod::mail_idempotency_key(&self, store: u64, digest_key: &str, recipient_email: &str) -> Result<String, Error>`
    - `render_digest(period: &DigestPeriod, language: &str, title: &str, subtitle: &str, total_label: &str, tables: &[(&str, &Table)], include_csv: bool) -> Result<RenderedDigest, Error>`
  - `baskrel_reports_postgres::digests`:
    - `DigestScheduleInput`, `DigestSchedule`, `DigestRunReceipt`
    - `upsert_schedule`, `load_schedule`, `list_schedules`, `record_digest_run`
    - Under `#[cfg(feature = "mail")]`: `DigestEnqueueReceipt`, `enqueue_digest_emails(tx, store, digest_key, period, now_ms, rendered) -> Result<DigestEnqueueReceipt, Error>` and `Error::Mail(baskrel_mail_postgres::Error)`.

- [ ] **Step 1: Write failing pure domain tests in `crates/baskrel-reports/tests/digest.rs`**

Add tests:
- `digest_period_constructors_validate_calendar_bounds_and_due_gate`:
  - Validates leap-year Feb 29 (`2024-02-29` ok, `2026-02-29` err), ISO week 53 (`2020-W53` ok, `2026-W53` ok vs `2025-W53` err), monthly `1..=12`, `end_ms > start_ms`, and non-empty `zone`.
  - Asserts `period_key` strings are `"daily:2026-04-21"`, `"weekly:2026-W17"`, `"monthly:2026-04"`.
  - Asserts `is_due(end_ms - 1) == false` and `is_due(end_ms) == true`.
  - Asserts `mail_idempotency_key` is case-insensitive on recipient email, invariant across recipient list reordering, `<= 160` ASCII chars, and distinct across different stores, digest keys, periods, and recipients.
- `render_digest_produces_deterministic_text_html_csv_and_sha256`:
  - Renders a multi-section report table with `Cents`, `Integer`, and `BasisPoints` columns plus totals.
  - Asserts deterministic `content_sha256`, plain-text body containing formatted cents/totals, standalone HTML matching `render::html`, CSV attachments present only when `include_csv == true` with sanitized `.csv` filenames, and rejection of empty `tables` or control characters in `title`/`subtitle`.

- [ ] **Step 2: Write failing PostgreSQL tests in `crates/baskrel-reports-postgres/tests/digests.rs`**

- Always-compiled tests (must pass under BOTH `--no-default-features` and `--all-features`):
  - `digest_schedules_and_standalone_runs_enforce_due_window_and_idempotency`:
    - Upserts a `Daily` schedule, lists enabled/all schedules, verifies invalid/duplicate/empty recipients fail with `Error::Invalid`.
    - Calls `record_digest_run` with `now_ms = period.end_ms - 1` → `Err(Error::Invalid)` (premature).
    - Calls `record_digest_run` with `now_ms = period.end_ms` → `Ok(replayed: false)`.
    - Retries with identical `(period, content_sha256, recipient_count)` → `Ok(replayed: true)`.
    - Retries with different `content_sha256` or mismatched cadence/window → `Err(Error::Conflict)` / `Err(Error::Invalid)`.
    - Verifies disabled schedule rejects `record_digest_run` with `Err(Error::Invalid)`.
- Feature-gated tests (`#[cfg(feature = "mail")]`):
  - `enqueue_digest_emails_enqueues_atomically_deduplicates_retries_and_delivers_end_to_end`:
    - Runs both `baskrel_reports_postgres::migrate` and `baskrel_mail_postgres::migrate`.
    - Upserts a schedule with 2 recipients and `include_csv = true`.
    - Verifies rollback leaves zero rows in `baskrel_reports.digest_runs` and `baskrel_mail.outbox`.
    - Commits `enqueue_digest_emails` at `now_ms == period.end_ms`: asserts `replayed == false`, `outbox_ids.len() == 2`.
    - Retries `enqueue_digest_emails` with identical digest: asserts `replayed == true`, identical `outbox_ids`, zero duplicate outbox rows.
    - Retries same `(store, digest_key, period_key)` with modified report content: asserts `Err(Error::Conflict)`.
    - Runs `baskrel_mail_postgres::worker::process_outbox` with a mock `MailTransport` and `DenyAllMarketingConsent`: asserts both transactional digest emails deliver with HTML body, text body, and intact CSV attachments!

- [ ] **Step 3: Run tests to verify they fail**

Run:
```sh
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:/opt/homebrew/opt/postgresql@18/bin:/opt/homebrew/bin:$PATH"
cargo +stable test --locked -p baskrel-reports
```
Expected: FAIL (missing `digest` module).

- [ ] **Step 4: Implement `crates/baskrel-reports/src/digest.rs`**

- Export `pub mod digest;` from `crates/baskrel-reports/src/lib.rs`.
- Implement Gregorian date validation and ISO-8601 week-count calculation (52 vs 53 weeks for a given ISO year, pure integer arithmetic — zero extra crates).
- Implement `DigestCadence`, `DigestPeriod`, `DigestCsvAttachment`, `RenderedDigest`, and `render_digest` using `sha2::Sha256`, `crate::render::{csv, html}`, and a deterministic plain-text table formatter sharing fixed-point formatting with `crate::render`.

- [ ] **Step 5: Implement `0002_digests.sql` and `crates/baskrel-reports-postgres/src/digests.rs`**

- Update `crates/baskrel-reports-postgres/Cargo.toml` to add `baskrel-reports` (required) and optional feature `mail = ["dep:baskrel-mail", "dep:baskrel-mail-postgres"]`, plus `baskrel-postgres` in `[dev-dependencies]`.
- Create `crates/baskrel-reports-postgres/migrations/0002_digests.sql` adding `baskrel_reports.digest_schedules` and `baskrel_reports.digest_runs` (freezing `recipients text[] NOT NULL`, `start_ms`, `end_ms`, `content_sha256`, and `outbox_ids bigint[] NOT NULL DEFAULT '{}'` so replays verify exact recipient-set and content parity; zero changes to `0001_reports.sql`, zero triggers/procedures).
- Run `cargo +stable update --workspace` after editing `crates/baskrel-reports-postgres/Cargo.toml` so `--locked` succeeds with zero new external crates.
- Update `crates/baskrel-reports-postgres/src/lib.rs` to export `pub mod digests;` and add `#[cfg(feature = "mail")] Mail(baskrel_mail_postgres::Error)` to `Error`.
- Implement `crates/baskrel-reports-postgres/src/digests.rs`:
  - `upsert_schedule`, `load_schedule`, `list_schedules`, `record_digest_run` (standalone).
  - `#[cfg(feature = "mail")] pub async fn enqueue_digest_emails(...)`: acquires/inserts `baskrel_reports.digest_runs` BEFORE calling `baskrel_mail_postgres::enqueue` (preserving canonical lock ordering: reports before mail outbox!), stores resulting `outbox_ids`, and verifies replay agreement across all recipients.

- [ ] **Step 6: Verify Task 4 across default and `--all-features` matrices**

Run:
```sh
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:/opt/homebrew/opt/postgresql@18/bin:/opt/homebrew/bin:$PATH"
cargo +stable test --locked -p baskrel-reports --all-targets
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-reports-postgres --no-default-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-reports-postgres --all-features
cargo +stable clippy --locked -p baskrel-reports -p baskrel-reports-postgres --all-targets --all-features -- -D warnings
cargo +stable clippy --locked -p baskrel-reports-postgres --all-targets --no-default-features -- -D warnings
```
Expected: All pure and PostgreSQL tests (both `--no-default-features` and `--all-features`) pass with zero warnings.

- [ ] **Step 7: Commit Task 4**

```bash
git add crates/baskrel-reports crates/baskrel-reports-postgres Cargo.lock
git commit -m "feat(reports): add deterministic period digest scheduler and mail outbox integration"
```

---

### Task 5: Release Metadata (`0.44.0.json`, `README.md`) & Full Verification Gate

**Files:**
- Modify: `docs/upgrades/0.44.0.json`
- Modify: `README.md`

**Interfaces:**
- Consumes: all public items, migrations, and behaviors added in Tasks 1–4.
- Produces: canonical `docs/upgrades/0.44.0.json` passing `scripts/check-release.py --base origin/main` and updated `README.md` (`46` crates).

- [ ] **Step 1: Update `docs/upgrades/0.44.0.json` and `README.md`**

- Update `docs/upgrades/0.44.0.json`:
  - Extend `summary`, `api.added`, `api.changed` (documenting `baskrel-invoices::Snapshot` optional fields, `Field` variants, and `baskrel-reports-postgres::Error::Mail`), `behavior.reports` (digest scheduling), `config` (new optional crates `baskrel-mail` and `baskrel-mail-postgres`, optional `mail` feature on `baskrel-reports-postgres`), `migrations` (`baskrel-mail-postgres/0001_mail_outbox.sql`, `baskrel-reports-postgres/0002_digests.sql`), `rollback.limits`, and `actions`.
- Update `README.md`:
  - Update crate count `44` → `46` and add `[mail](crates/baskrel-mail)` / `[mail outbox](crates/baskrel-mail-postgres)` in the Choose components table.

- [ ] **Step 2: Run full workspace, PostgreSQL matrix, release-check, store-check, prove, timing, and hygiene gates**

Run:
```sh
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:/opt/homebrew/opt/postgresql@18/bin:/opt/homebrew/bin:$PATH"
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
Expected: Every gate passes cleanly; warm test runtime `< 180s`; zero hygiene leakage (scan `git diff origin/main..HEAD` and `git log origin/main..HEAD` for any merchant/private/local-path strings).

- [ ] **Step 3: Commit Task 5**

```bash
git add docs/upgrades/0.44.0.json README.md
git commit -m "docs(release): document Wave 2 packing slips, mail outbox, and report digests in 0.44.0"
```
