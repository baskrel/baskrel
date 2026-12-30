# Manage marketing preferences

Use this guide to connect a store’s email preference form to `baskrel-marketing-postgres`. Your application supplies the form, verifies who can change a preference and runs the delivery worker. The starter Storefront has no marketing settings screen.

Run the marketing adapter’s migrations before accepting choices. For [queued reminders](marketing.md), enable its `mail` feature and migrate the mail adapter too. Add `coupons` and the coupons adapter’s migrations if you issue anniversary rewards.

## Load the current choice

1. Resolve the store and a stable private subject such as `buyer-42` from the authorized request. Keep that subject when the customer changes email address.
2. Use `load_consent` for that store and subject. Check the returned record against the intended recipient with `evaluate_consent`. Show marketing as enabled only for a matching opted-in address. If the read fails, show that preferences are unavailable. Avoid saving a default choice over an unknown decision.
3. If your store offers separate choices for newsletters and reminders, store and enforce those choices in your application. The [ledger](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-marketing-postgres/src/consent_store.rs) keeps one decision per store and subject. Check it alongside any narrower campaign preferences when scheduling and again before dispatch. Handle [analytics](analytics.md) separately.

## Save a change and handle retries

1. Show the intended address and explain which messages the choice covers. Only write an opt-in for an explicit choice. Keep unrelated profile saves from changing consent. For an unsubscribe link, verify the link in your application and resolve its store and subject before writing.
2. Capture the trusted occurrence time in nonnegative milliseconds and a source label such as `profile` or `link`. Keep both on retry. Use 1 to 64 bytes for the source, without surrounding whitespace or controls. A subject needs 1 to 128 bytes without whitespace or controls. Keep addresses and private links out of source labels.
3. Open a [transaction](../../reference/transactions.md) at `READ COMMITTED`. For a withdrawal, call `record_unsubscribe` even if you have no address. For a fresh opt-in, call `record_opt_in` with the selected address. The adapter lowercases ASCII and rejects whitespace in addresses. Roll back on error.
4. Confirm the result to the customer after commit. If the response is lost, reload the choice. Retry with the same event details if needed. A later timestamp can create a new revision even if the decision is unchanged.

For example, replay this sequence for store 7 and subject `buyer-42`. The two choices at 10:00 have the same millisecond timestamp.

| Action | Expected result |
| --- | --- |
| 09:00 · Unsubscribe before signup | Revision 1, `Unsubscribed`. |
| 10:00 · Opt in with `Reader@example.test` | Revision 2, `OptedIn`, address `reader@example.test`. |
| Retry the same opt-in | Revision 2, no extra event. |
| 10:00 · Unsubscribe | Revision 3, `Unsubscribed`. The previous address remains on the record. |
| Retry the 10:00 opt-in | `Error::Conflict`. Roll back and reload revision 3. |
| 11:00 · Explicitly opt in with `new@example.test` | Revision 4. Only the new address passes the consent check. |

If a delayed request conflicts, show the latest decision. Never substitute the retry time for the original occurrence time. See [consent revisions](../../reference/operations/events.md#consent-revisions) for other ties. A withdrawal leaves earlier events in the ledger. Include those records in your store’s data retention review.

An unsubscribe handler is short. Call it in your transaction, after your application has verified the link. Pass the subject that the link names, never one typed into the page.

```rust
use baskrel_marketing::ConsentRecord;
use baskrel_marketing_postgres::{Error, record_unsubscribe};
use sqlx::{Postgres, Transaction};

pub async fn unsubscribe(
    tx: &mut Transaction<'_, Postgres>,
    store: u64,
    consent_subject: &str, // from the verified link, such as "buyer-42"
    occurred_at_ms: i64,
) -> Result<ConsentRecord, Error> {
    record_unsubscribe(tx, store, consent_subject, "unsubscribe_link", occurred_at_ms).await
}
```

## Change the recipient address

**Changing only a profile email can leave the old address eligible.** The worker compares the queued recipient with the marketing ledger. It does not load the customer profile. A preference form checked against the new address can show marketing disabled while mail to the old address still passes.

If an address change should stop mail to the previous address, record the withdrawal for the same subject as part of that change. Obtain a fresh choice before enabling the new recipient. A single ledger record can hold only one opted-in address. In the example, verify that the old address fails after revision 3 and that only the new one passes after revision 4.

Suppose you queued a reminder for cart 42 between revisions 2 and 3. Running the same campaign for cart 42 with the new address at revision 4 returns `Conflict`. The original reminder still points to the old address. Let the worker check that recipient against the new decision and verify suppression. Avoid changing cart IDs to force another reminder.

## Check a pending campaign

Configure [the worker](mail.md#commit-and-deliver) with `PgConsentLedger` for store-wide marketing preferences. For separate campaign choices, implement `ConsentChecker` to require both ledger permission and permission for the message’s event key. The built-in checker ignores the event key.

| At the worker’s final check | Expected result |
| --- | --- |
| Missing consent, withdrawal or mismatched recipient | `Suppressed` without a transport call. This includes pending mail to `reader@example.test` after revision 4. |
| Ledger unavailable | No send on that attempt. The [retry policy](../../reference/operations/delivery.md#retry-policy) determines another attempt or a dead letter. |
| Current opt-in for the same address | Consent check passes. A withdrawal followed by a new opt-in to that address before the check can allow previously queued mail. |

Run `reconcile_mail_trigger_status` with the store and original trigger key. For a linked `Enqueued` reminder, expect `Suppressed` after the worker denies delivery. If the provider already accepted the message, a preference change cannot recall it. Check the [delivery audit](../../reference/operations/delivery.md#audit-and-retention) before responding to the customer.

## Prevent delivery of expired rewards

An [anniversary reward](marketing.md#issue-an-anniversary-reward) queued at noon with a lifetime of 3,600 seconds expires at 13:00. Even with current consent, the worker must suppress the offer at 13:00 or later.

1. Use `PgConsentLedger` with `process_outbox`. Give the worker read access to `baskrel_marketing.triggers` as well as consents. The ledger looks up the anniversary trigger by store, consent subject and outbox ID. It treats a `CleanedUp` trigger as expired even if the worker clock lags cleanup.
2. If you wrap the ledger for campaign preferences, forward `ConsentChecker::marketing_coupon_expiry` too. A custom checker must return the linked deadline in Unix **seconds**. The default returns `None`, which skips the deadline check. Propagate lookup errors so the worker withholds delivery and applies the retry policy.
3. Test with a recording transport. Poll once at expiry and, in a separate case, after cleanup. Expect zero provider calls, an outbox state of `Suppressed` and an increment to `DeliveryReport.suppressed`.
4. Compare the [cleanup report](../../reference/operations/events.md#anniversary-cleanup) with the outbox separately. Suppressed and failed triggers can retain expired rules. A cleaned trigger stays `CleanedUp` during mail reconciliation. If the message already went out, verify the receipt and handle any replacement offer under your store’s customer service policy.

## Verify the ledger and worker

From the Core repository, run the [marketing integration tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-marketing-postgres/tests/marketing.rs) with local PostgreSQL server binaries. The script starts a disposable database.

```sh
cargo +stable test --locked -p baskrel-marketing --test lifecycle
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-marketing-postgres --all-features --test marketing
```

Check the equal-time conflict, address mismatch, unsubscribe before dispatch and coupon cleanup cases. Exercise your own campaign filters and reward validity checks separately with a recording transport.
