# Contacts, Saved Addresses, and Personal Data Privacy (#68, #55, #87)

**Date:** 2026-12-30
**Issues:** #68 (saved customer addresses), #55 (order contact details & addresses with edit history), #87 (personal data export, erasure & retention policies)

## Shared Value Types (`baskrel-values`)

- `AddressError` (`#[non_exhaustive]`): `EmptyField`, `MissingCountry`, `InvalidCountry`, `InvalidEmail`, `ControlCharacter`, `TooLong`.
- `PostalAddress` (optional `serde`; fields are public and deserialization does not validate them, so callers must explicitly call `normalized()` or `validate()` on constructed or deserialized values):
  - `recipient_name: Option<String>` (1..=120 bytes)
  - `company: Option<String>` (1..=120 bytes)
  - `line1: String` (required, 1..=200 bytes)
  - `line2: Option<String>` (1..=200 bytes)
  - `city: String` (required, 1..=120 bytes)
  - `region: Option<String>` (1..=120 bytes)
  - `postal_code: Option<String>` (1..=32 bytes)
  - `country: String` (required; accepts any two ASCII letters, normalized uppercase `^[A-Z]{2}$`, without checking ISO 3166-1 assignment)
  - `phone: Option<String>` (1..=40 bytes)
  - `normalized(&self) -> Result<Self, AddressError>` and `validate(&self) -> Result<(), AddressError>`
- `ContactDetails` (optional `serde`; fields are public and deserialization does not validate them, so callers must explicitly call `normalized()` or `validate()` on constructed or deserialized values):
  - `email: String` (required, trims surrounding whitespace unlike `baskrel-marketing::normalize_email` which rejects outer whitespace, then normalizes ASCII lowercase and enforces 5..=254 bytes such as `a@b.c`, local 1..=64 bytes, dotted domain 3..=253 bytes with no internal whitespace; blank, malformed, or overlong emails return `InvalidEmail`; control characters return `ControlCharacter`)
  - `name: Option<String>` (1..=120 bytes)
  - `phone: Option<String>` (1..=40 bytes)
  - `normalized(&self) -> Result<Self, AddressError>` and `validate(&self) -> Result<(), AddressError>`

## #68 — Customer Saved Billing & Shipping Addresses (`baskrel-customer-accounts-postgres`)

- Migration `0002_addresses.sql` adds `baskrel_customer_accounts.addresses` keyed by `(store, address_id)`, FK `(store, account_id) -> accounts(store, account_id)`, `kind IN ('billing', 'shipping')`, optional `label` (1..=64 bytes), `is_default boolean`, structured address columns, `revision > 0`, `created_at_ms`, `updated_at_ms`, `updated_by`, and partial unique index `(store, account_id, kind) WHERE is_default`.
- Saving or deleting an address locks `(store, account_id)` in `accounts` `FOR UPDATE` to serialize default switching without invalidating active login sessions (`accounts.revision` is unchanged).
- API: `AddressKind::{Billing, Shipping}`, `AddressInput`, `StoredAddress`, `save_address`, `load_address`, `list_addresses`, `default_address`, `delete_address`.
- Changing or deleting a saved address never mutates snapshots stored on orders (#55).

## #55 — Order Contact Details, Billing/Shipping Addresses & Edit History (`baskrel-orders-postgres`)

- Migration `0016_order_contacts.sql` adds two scrubbable tables in `baskrel_orders` (leaving immutable accounting tables `orders`, `quotes`, `revisions`, `payments` untouched):
  - `baskrel_orders.order_contacts`: `order_id PK -> orders(order_id)`, `store_id > 0`, `email`, `email_lower`, `name`, `phone`, `billing_json`, `shipping_json`, `revision >= 0`, `updated_by > 0`, `updated_at_ms >= 0`, `scrubbed_at_ms` (CHECK enforces non-null valid email when `scrubbed_at_ms IS NULL` and all PII columns NULL when `scrubbed_at_ms IS NOT NULL`). Index on `(store_id, email_lower, order_id) WHERE email_lower IS NOT NULL`.
  - `baskrel_orders.order_contact_revisions`: `(order_id, revision) PK`, `UNIQUE (order_id, command_id)`, `actor`, `recorded_ms`, optional non-PII `reason`, `email`, `name`, `phone`, `billing_json`, `shipping_json`, `scrubbed_at_ms`.
- Staff edits require an unforgeable `baskrel_access::Authorized<OrderContactCommand>` (`OrderContactPermission::Edit`, `Protection::Confirm`, binding `store_id`, `order_id`, and `expected_revision` under `baskrel-access` `Operation::in_scope`). Any permit whose `store_id`, `order_id`, or `expected_revision` does not match the locked order returns `Error::Unauthorized`.
- API: `OrderContact`, `StoredOrderContact`, `OrderContactRevision`, `OrderContactReceipt`, `OrderContactPermission`, `OrderContactCommand`, `save_order_contact`, `update_order_contact`, `load_order_contact`, `load_order_contact_history`.
- Blank email or invalid address returns `Error::Invalid`. Unauthorized or mismatched permits return `Error::Unauthorized`. Editing a scrubbed order contact returns `Error::Invalid`.

## #87 — Personal Data Export, Erasure & Retention Policies

- Per-adapter export & scrub primitives (Decision 002 compliant — stores only pull adapters they use):
  - `baskrel-forms-postgres` (`0002_privacy_scrub.sql`): add `scrubbed_at_ms` to `submissions`, scrub `payload_json` to `{}` when scrubbed; `export_submissions_by_email`, `scrub_submissions_by_email`, `scrub_submissions_older_than`.
  - `baskrel-marketing-postgres` (`0002_privacy_scrub.sql`): allow `scrubbed_at_ms` + nullable `email` on `consents`, `consent_events`, `triggers`; `export_marketing_by_email`, `scrub_marketing_by_email`, `scrub_marketing_older_than`.
  - `baskrel-mail-postgres` (`0003_privacy_scrub.sql`): relax `outbox` scrub CHECK to also permit privacy erasure of `to_email` (`[redacted]`), `reply_to` (NULL), `subject`, bodies, attachments, and `delivery_audit.recipient` (`[redacted]`) / `subject_preview` (NULL) for terminal mail (`sent`/`suppressed`/`dead_letter`); report in-flight/pending mail as retained; `export_mail_by_email`, `scrub_mail_by_email`, `scrub_mail_older_than`.
  - `baskrel-customer-accounts-postgres` (`0003_privacy_erasure.sql`): add `erased_at_ms` to `accounts` and `'personal_data_erased'` to `account_events.kind`; `export_account_data`, `erase_account_personal_data` (deletes saved addresses, clears `profile_json` to `{}`, sets `erased_at_ms`, blocks account, logs `PersonalDataErased` without PII), `find_inactive_accounts_for_retention`.
  - `baskrel-orders-postgres` (`0017_notes_scrub.sql`): add `scrubbed_at_ms` to `notes` (redacting `body` to `"[redacted]"` when scrubbed); `export_order_personal_data` (by `customer_id` and/or `email`), `erase_order_personal_data` (scrubs `order_contacts`, `order_contact_revisions`, and `notes` ONLY for closed orders outside the accounting retention window; keeps `orders`, `quotes`, `revisions`, `payments` intact and explicitly returns retained order IDs + retention reasons for open/unsettled orders or orders inside the accounting retention window).
- Optional coordinator crate `crates/baskrel-privacy-postgres` (migration `0001_privacy.sql` for `baskrel_privacy.retention_policies` + `baskrel_privacy.erasure_audit`, feature flags `accounts`, `orders`, `forms`, `marketing`, `mail` so hosts compile only the adapters they use):
  - `RetentionPolicy`, `save_retention_policy`, `load_retention_policy`
  - `PrivacySubject { customer_id: Option<u64>, account_id: Option<u64>, email: Option<String> }`
  - `export_personal_data(...) -> Result<PersonalDataExport, Error>`
  - `erase_personal_data(...) -> Result<ErasureReport, Error>` (returns erased counts per domain AND explicit `retained_records: Vec<RetainedRecord>` for accounting-protected orders / in-flight mail)
  - `enforce_retention(...) -> Result<RetentionSweepReport, Error>`
