# Retire a customer profile field

Suppose your shop no longer needs a phone number for pickup. You want to stop collecting it, remove saved numbers and keep each customer’s display name. In `baskrel-customer-accounts-postgres`, **disabling a field leaves its existing values in place**. Your application controls who can see the values and when to remove them.

This is a Core integration for a store with [customer accounts](accounts.md). The starter Storefront has no profile administration screen.

## Decide what to change

| Goal | Action |
| --- | --- |
| Hide the number from a reviewer | Omit `phone` from the reviewer’s response. Keep the field active if customers still use it. |
| Remove one customer’s optional number | Authorize the edit, load that customer’s profile and save it without `phone`. Leave the store definition alone. |
| Stop collecting numbers for everyone | Update all forms and writers, disable the definition, then remove existing values from the accounts you reviewed. |

`load_account`, `load_account_by_customer` and `list_accounts` return full profiles. Select the fields for each audience **before** sending a response to a browser, export or tool. Apply the same rule to registration receipts, including replays. Permit edits separately. Saving only the fields visible to a reviewer could silently remove other optional values.

Test both directions with a fictional reviewer. Show the display name, omit the number from the response and reject attempts to edit the hidden number. Verify that a permitted name edit still preserves the number while the field is active. The account adapter validates keys and values. Your application decides who may read or write them.

## Stop collection

1. Find every use of `phone` in signup, checkout, imports, profile edits and downstream jobs. Remove the field from forms and reject new submissions of that key. If it was required, coordinate the definition change with those writers so new registrations can still succeed.
2. Identify any values your store must keep separately before proceeding. The next successful profile save must omit all inactive fields. Pause conflicting edits during the change if you need time to review those values. Keep the settings and revisions returned by definition writes in your store’s configuration records. The adapter has no public field definition lookup.
3. In a [READ COMMITTED transaction](../../reference/transactions.md), call `upsert_profile_field_def` with the current **definition** revision. For a previously optional field at revision 1, use `Some(1)` and the following input. Supply the store, an authorized actor and the current timestamp in milliseconds.

```rust
use baskrel_customer_accounts_postgres::ProfileFieldDefInput;

let field = ProfileFieldDefInput {
    field_key: "phone".into(),
    required: false,
    max_len: 32,
    active: false,
};
```

Commit the returned definition at revision 2. If the change fails, keep the cleanup paused until the stored definition and the input accepted by every writer agree. An existing account at revision 1 still has revision 1. Disabling the field alone leaves sessions at that revision unchanged. A new registration or profile update that includes `phone` now fails with `Invalid`, even when the submitted value is empty.

## Remove the stored values

Start with a disposable account. For example, register retail account 11 with required `display_name` set to `River Workshop` and optional `phone` set to `555-0199` before disabling the field. Confirm that both keys are still present on the server after the definition change.

1. Call `list_accounts(tx, store, None, None, None, 100)` to include every approval state and both blocked and unblocked accounts. For each subsequent page use `Some(last_account_id)` as the cursor. Stop on an empty page. Each page is a separate read. A newly created account with an ID below the cursor will only appear if you scan that range again.
2. For each affected account, open a short transaction and load its latest profile. Skip accounts that already lack the key. Otherwise remove `phone` from a copy of the full map. Check that each remaining key is active and all required values are present. Set aside unexpected fields for review.
3. Call `update_profile` with the **account** revision you just read, the complete replacement map, actor and timestamp. Commit before recording progress. Keep counts and a private list of unresolved account IDs. Leave profile values out of the progress log.
4. For account 11, expect `{"display_name":"River Workshop"}` at revision 2. Check `list_account_events` for `ProfileUpdated`. The event identifies the change, actor and revision without storing the previous phone number.
5. Check that `verify_session_revision` with revision 1 returns `Conflict`. Ask the customer to sign in again. A [delegated read](buyer-agents.md) tied to the old revision must also fail the account check.

## Preserve unrelated changes

Run these two checks before processing the rest of the directory.

| Test account | Expected result | Safe action |
| --- | --- | --- |
| Account 12 has both `phone` and a previously disabled `old_code`. | Removing only `phone` leaves an inactive key, so the replacement fails with `Invalid`. Removing both would lose the code. | Skip the entire write and flag account 12. Decide separately whether to retain the code elsewhere or authorize removal of both fields. Never strip every inactive key automatically. |
| Account 13 was listed at revision 1. An editor saved the name “River Studio” at revision 2 before retirement. | A write using revision 1 fails with `Conflict`. | Roll back, load revision 2 and remove only `phone` from that map. After a successful write, verify “River Studio” at revision 3. |

## Recover and verify

| Result | What to do |
| --- | --- |
| Definition `Conflict` | Roll back. Reconcile the last committed settings and revision with the authorized configuration owner before resubmitting. Avoid guessing a revision. |
| `Invalid` on save | Check for another disabled key, a newly required field or a stricter [field limit](../../reference/operations/account-states.md). Record the unresolved ID before continuing and revisit it before declaring the cleanup complete. |
| Lost response after a save | Reload the account. If the key is absent, skip the write. A repeat save with a fresh revision would advance the revision again. |
| Original signup retried | An exact replay returns the current account with `replayed = true`. It leaves the removed number absent. Changing the original input under the same request key gives `Conflict`. |

Run a second pass from the first page, including previously skipped records. Report any unresolved accounts separately. A completed pass should find no `phone` keys. Check the store’s own caches, exports, backups and restore procedure separately. A profile update preserves the account, registration fingerprint and event history. Keep contact details out of request keys and reason codes, which are stored separately from the profile. It cannot remove copies from an issued invoice or a separate system. Reactivating a field cannot recover values that have already been removed.

Run the [account suite](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-customer-accounts-postgres/tests/accounts.rs) from Core with [disposable PostgreSQL](../postgres.md). It covers replacement, stale edits, registration replay and session checks.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-customer-accounts-postgres --all-features --test accounts
```

## Export, erase and retain personal data across adapters

To answer "What personal data do we hold for this customer?", erase eligible records on request or run scheduled retention sweeps, use the per-adapter privacy primitives or the optional coordinator crate `baskrel-privacy-postgres` (enabling only the Cargo features for adapters your store uses: `accounts`, `orders`, `forms`, `marketing`, `mail`). Before calling any privacy API, run the current embedded migrations on a dedicated migration connection for each adapter your store uses (including the privacy migrations `customer-accounts` through `0006_counter_privacy.sql`, `orders` `0017`, `0020` and `0021` within current `orders` through `0028_grouped_returns.sql`, `forms` `0002`, `marketing` `0002`, and `mail` `0003` within current `mail` through `0004` — stopping at `mail` `0003` leaves workers without `outbox.digest_guard` even when staff policy is disabled), and also run `baskrel_privacy_postgres::migrate(&pool)` (`0001_privacy.sql`) if using the optional coordinator crate. If `baskrel-orders-postgres` is built with its `payments` feature enabled, also run `baskrel_payments_postgres::migrate` (through `0004_authorizations.sql`) and grant the order privacy/sweep role `USAGE` on schema `baskrel_payments` plus `SELECT` on `baskrel_payments.authorizations` and `baskrel_payments.authorization_operations` before running `erase_order_personal_data` or `scrub_orders_older_than` (the orders migrations alone do not create those payment tables).

Purchase labels are retained catalogue text. Never include personal data in them. The privacy sweep does not scrub them.

| Domain | Adapter functions | What gets scrubbed |
| --- | --- | --- |
| Customer accounts | `export_account_personal_data`, `erase_account_personal_data`, `erase_inactive_accounts_older_than` | Deletes saved addresses in `baskrel_customer_accounts.addresses`, clears `profile_json` to `{}`, overwrites `request_fingerprint` with `[0u8; 32]`, sets `blocked = true`, `blocked_reason_code = "personal_data_erased"` and `erased_at_ms`, increments `revision` and appends `AccountEventKind::PersonalDataErased`. Subsequent account writes, address writes and `register_account` replays against an erased account return `Error::Invalid`. |
| Orders | `export_order_personal_data`, `erase_order_personal_data`, `scrub_orders_older_than` | Erasure revokes guest access and pending verification before retention checks, even for a superseded email. Revocation alone increments `orders_scrubbed` even when the order remains in `retained_orders`. Scrubs `order_contacts`, `order_contact_revisions` (including `reason = NULL`) `notes` (`body = "[redacted]"`), `shipments` (`tracking_number = "[redacted]"`, keeping the carrier) and `payment_references` (`reference = "[redacted]"`, keeping the payment) only on closed, settled orders outside the accounting retention window (with the `payments` feature enabled, orders with open authorizations or pending authorization operations are also retained as `PendingPayment` and skipped by sweeps). When an order matches solely via a superseded `order_contact_revisions` row (neither `orders.customer_id` nor current `order_contacts.email_lower` matches), export returns `contact: None`, `notes: []`, `shipments: []`, `payment_references: []` and only matching revisions, and erasure scrubs only those matching superseded revisions without touching current `order_contacts`, non-matching revisions, `notes`, `shipments` or `payment_references`. Immutable accounting tables (`orders`, `quotes`, `revisions`, `payments`) are never mutated. Any un-backfilled legacy order (`summary_revision = -1`) in any store blocks order privacy export, erasure and retention sweeps globally with `Error::Invalid` until every legacy order is backfilled via `rebuild_order_summary`. Export, erasure and sweep roles need SELECT on `shipments` and `payment_references`, even in a store that uses neither. Erasure and sweep roles also need UPDATE on `shipments` (`tracking_number`, `scrubbed_at_ms`) and `payment_references` (`reference`, `scrubbed_at_ms`). The carrier keeps its own records of each parcel. |
| Inquiry forms | `export_submissions_by_email`, `scrub_submissions_by_email`, `scrub_submissions_older_than` | Clears `payload_json` to `{}` and sets `scrubbed_at_ms` on matching unscrubbed rows. Scrubbed submissions are omitted from `list` (preserving queue pagination), return `Ok(None)` from `load`, and fail with `Error::Invalid` on `transition_status`. |
| Marketing | `export_marketing_by_email`, `scrub_marketing_by_email`, `scrub_marketing_older_than` | Matches any `consent_subject` referencing the email in `consents`, `consent_events` or `triggers`; unsubscribes opted-in matching consents (even if the match came from a historical email on an event or trigger) and clears `email` to `NULL` with `scrubbed_at_ms` across all unscrubbed `consents`, `consent_events` and `triggers` for those subjects. Retention sweeps acquire `FOR UPDATE` on candidate unsubscribed consents in a single ascending `consent_subject` pass and leave active `opted_in` consents untouched. `load_trigger` still returns scrubbed triggers with SQL `NULL` mapped to an empty `TriggerRecord.email`; callers must treat an empty `email` as a missing recipient. |
| Mail | `export_mail_by_email`, `scrub_mail_by_email`, `scrub_mail_older_than` | `export_mail_by_email` matches `outbox.to_email`, `outbox.reply_to` and unscrubbed `delivery_audit.recipient` symmetrically with `scrub_mail_by_email`. `scrub_mail_by_email` and `scrub_mail_older_than` require `READ COMMITTED` (`Error::Isolation`), redact terminal outbox rows (`sent`, `suppressed`, `dead_letter`), clear bodies/attachments and redact `delivery_audit.recipient` and `subject_preview`, leaving `pending` and `in_flight` messages untouched and reporting their IDs. If a stale worker writes a `LeaseLost` audit row after the outbox row was scrubbed, it checks `outbox.scrubbed_at_ms FOR SHARE` and inserts redacted audit fields (`recipient = "[redacted]"`, `subject_preview = None`, `scrubbed_at_ms = Some(now_ms)`). |

For [personal order lookup](accounts.md#find-a-personal-order), call `export_buyer_assignments(tx, store, customer)` separately from `export_order_personal_data`. The coordinator includes these results in `PersonalDataExport.buyer_assignments` with `orders` enabled. Only a verified customer ID selects past and present assignments. Review this restricted export before delivery: a former assignment does not entitle the requester to the order.

`erase_order_personal_data` removes that customer's live and historical assignment identifiers immediately, even on retained orders. Email alone never removes an assignment. Blocking one account does not revoke another. A retention sweep clears all assignment identifiers on eligible orders. Both paths keep the staff actor, reason code, command ID, time and revision. The count `orders_scrubbed` includes assignment changes, so an order may count as scrubbed while financial records remain in `retained_orders`. Revoke application links in the same transaction. Never rebuild access from old contacts or restored backups.

Grant assignment export, erasure and sweep roles `SELECT` on `baskrel_orders.buyer_assignments` and `purchase_buyers`. Erasure and sweep roles also need `SELECT` on `buyer_corrections` and `UPDATE` on the customer, account, company and membership ID columns of both tables, even if checkout has `buyers` disabled.

After orders migration `0025_guest_tracking.sql`, grant erasure and sweep roles `SELECT` and `UPDATE` on `baskrel_orders.guest_tracking` even without `buyers`. An eligible sweep also revokes access. A revoked opt-in cannot issue another link.

For the [counter directory](../selling/pos.md#choose-a-personal-buyer), enable both `accounts` and `orders`. Use a verified customer ID or an account that resolves to it, never a shared email alone. `PersonalDataExport.counter` contains the name, lookup contact, receipt flags and last update time even for a customer without an account. Erasure deletes the entry and counts it in `counter_entries_deleted`. The orders operations cover pending and aborted assignments too. Settlement and replay cannot restore erased access.

Grant `SELECT` on `baskrel_customer_accounts.counter_directory` to accounts privacy roles and `DELETE` to erasure and sweep roles. `inactive_account_days` also expires directory entries independently of accounts, from creation or the last remembered choice (database clock), not the last purchase. `None` disables this sweep. Outside the coordinator use `export_counter_data`, `erase_counter_data` and `erase_counter_data_older_than` after account operations and before order operations in the same transaction. Your application must still export, erase and apply retention rules to destinations in its delivery queue. Reconcile outstanding deliveries before corrections or erasure. Keep the `receipt_decisions` store and order keys while a sale can be retried to prevent duplicate delivery.

### Configure a store retention policy

Before running `enforce_retention`—and before running `erase_personal_data` when the `orders` feature is enabled—save a store retention policy with `save_retention_policy` inside a `READ COMMITTED` transaction (`Error::Isolation` otherwise). `order_pii_retention_days` is required (`1..=36500`); optional domain windows accept `1..=36500` or `None`. Pass `None` for initial creation and `Some(revision)` for optimistic updates.

```rust
use baskrel_privacy_postgres::{RetentionPolicyInput, save_retention_policy};

let policy = RetentionPolicyInput {
    inactive_account_days: Some(730),
    order_pii_retention_days: 2555,
    forms_retention_days: Some(180),
    mail_retention_days: Some(90),
    marketing_retention_days: Some(30),
};
let stored = save_retention_policy(tx, store, &policy, None, actor, now_ms).await?;
```

### Export and erase one customer

When a customer has several accounts, use `list_accounts_by_customer` to identify them. The accounts adapter rejects an ambiguous customer-only request. Supply the exact account ID for each profile and use a separate erasure key for each request. The coordinator still resolves orders by customer, not by account. For a profile-only request, call the accounts adapter directly.

1. Verify the requester's identity in your application, verify **every** identifier you supply in `PrivacySubject` (`customer_id`, `account_id` and `email`) belongs to that requester, and authorize the staff actor or self-service route. `baskrel-orders-postgres` matches orders by `customer_id` **OR** current (`order_contacts.email_lower`) or historical (`order_contact_revisions.email`) email (isolating superseded-revision-only matches so they neither expose nor scrub another buyer's current contact, later revisions or notes), so passing an unverified email or mismatched `customer_id` can still export or scrub another buyer's orders.
2. Build a `PrivacySubject` with all verified identifiers for the customer (at least one of `customer_id`, `account_id` or `email`; emails are validated and normalized via `baskrel_values::ContactDetails`). Enabled adapters whose required identifiers are `None` are **silently skipped without error**: `accounts` requires `account_id` or `customer_id`, `orders` requires `customer_id` (or `account_id` when both `accounts` and `orders` features are enabled, in which case the coordinator resolves `customer_id` from the matched account) or `email`, and `forms`, `marketing` and `mail` each require `email`. Omitting an identifier leaves those domains untouched.
3. Call `export_personal_data(tx, store, &subject)` to gather matching records across enabled adapters into a `PersonalDataExport` (with PII-redacted `Debug`). Before delivering an export to a customer, filter out internal and third-party fields: `PersonalDataExport.orders` includes both `Internal` and `CustomerVisible` order notes as well as staff actor IDs (`actor`, `updated_by`), `PersonalDataExport.account` includes the full profile map and `updated_by`, and `PersonalDataExport.mail` matches `to_email`, `reply_to` and unscrubbed `delivery_audit.recipient` (for example, staff-forwarded form emails whose `to_email` is an internal or third-party inbox). Never return internal notes, staff identities or third-party recipient addresses and subjects to the buyer.
4. To erase, supply an **opaque, non-personal** `request_key` (never include an email address, name or other personal data, because `baskrel_privacy.erasure_audit` stores `request_key` verbatim) and call `erase_personal_data(tx, store, request_key, &subject, actor, now_ms)` inside a `READ COMMITTED` transaction (`Error::Isolation` under stricter isolation levels), **rolling back the entire transaction on any error** (never commit after a failed erasure call, which could commit partial adapter scrubs without an audit entry or leave an inconsistent state that blocks clean retry/replay). Note that `scrub_mail_by_email` matches `to_email`, `reply_to` and unscrubbed `delivery_audit.recipient`, so matching a requester's `reply_to` also scrubs those terminal messages, their attachments and their `delivery_audit` records. The coordinator records the audit entry keyed by `(store, request_key)` with a domain-separated SHA-256 `subject_digest` mixing `store`, `request_key` and the normalized subject (so the same subject erased across different stores or requests yields distinct digests) alongside a PII-free counts/retained-record summary. Replaying the same `(store, request_key)` with the same normalized subject returns `replayed: true` with the stored `ErasureReport` (a report saved by an earlier 0.45 draft shows `order_shipments_scrubbed: 0` or `order_payment_references_scrubbed: 0`; a new `request_key` covers its parcels and references only on orders that still match by `customer_id` or an unscrubbed email, so run `enforce_retention` to redact eligible ones on guest orders whose email is already gone); reusing `request_key` for a different subject returns `Error::Conflict`. Warning: compiling `baskrel-privacy-postgres` with its default empty feature set can still record a successful zero-domain erasure, and reusing that `request_key` after later enabling adapter features only replays the stored empty report—enable every adapter feature your store uses before running erasures, or issue a fresh `request_key` after enabling additional adapters.
5. Inspect `ErasureReport.retained_records`. Records that could not be scrubbed are reported explicitly with non-PII IDs and a `RetentionReason` (`OpenOrder`, `UnsettledBalance`, `PendingPayment`—including open authorizations and pending authorization operations when `baskrel-orders-postgres` enables `payments`—`AccountingRetentionWindow`, or `InFlightMail`). Communicate any retained accounting or in-flight records to the requester according to your legal obligations.

### Run scheduled retention sweeps

From your store's [scheduled job](scheduled-work.md), call `enforce_retention(tx, store, actor, now_ms)` inside a `READ COMMITTED` transaction (`Error::Isolation` under stricter isolation levels). It loads the store's `StoredRetentionPolicy` (failing with `Error::Missing` if unconfigured) and invokes each enabled adapter's age-based scrub helper using checked day-to-millisecond arithmetic. Setting an optional domain window (`inactive_account_days`, `forms_retention_days`, `mail_retention_days`, `marketing_retention_days`) to `None` disables that domain's sweep. Note that `erase_inactive_accounts_older_than` checks `baskrel_customer_accounts.accounts.updated_at_ms < cutoff_ms` and excludes accounts with any saved address in `baskrel_customer_accounts.addresses` whose `updated_at_ms >= cutoff_ms`; recent logins, sessions and order purchases still do not update either table and therefore do not prevent erasure if `inactive_account_days` is enabled. For marketing, `scrub_marketing_older_than` scrubs all unscrubbed events and triggers belonging to any unsubscribed consent whose `updated_at_ms < cutoff_ms` (so newer triggers for that unsubscribed subject can be scrubbed when the consent itself predates the cutoff), and also scrubs any unscrubbed triggers with `sent_at_ms < cutoff_ms` for recently unsubscribed subjects even when their consent and consent events are retained. For orders, `scrub_orders_older_than` silently skips open, unsettled, pending-payment (including open authorizations and pending authorization operations when `payments` is enabled) and in-window orders instead of listing them in `retained_records`.

Run the coordinator suite across all five domains in [disposable PostgreSQL](../postgres.md):

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-privacy-postgres --all-features
```
