# Schedule reminders and honour unsubscribes

Use `baskrel-marketing` to preview eligibility and `baskrel-marketing-postgres` to record consent and campaign decisions. The starter Storefront has no campaign scheduler. In a custom store, provide the permission checks, consent and unsubscribe routes, trusted clock, schedule, candidate selection and message content.

Enable `mail` on the marketing adapter for queued messages and `coupons` for anniversary rewards. Migrate each installed adapter. Use `READ COMMITTED` transactions for writes and roll back on errors. Run external delivery after commit.

## Record the decision

For a settings page, follow [Manage marketing preferences](preferences.md) to handle conflicting choices and check what happens to queued rewards.

1. Resolve a stable private `consent_subject` for this store and person. Verify that the request can change this subject’s preferences. Use 1 to 128 bytes without whitespace or controls. Choose a source such as `checkout` of 1 to 64 bytes without surrounding whitespace or controls.
2. For an affirmative choice call `record_opt_in` with the address, source and trusted occurrence time in milliseconds. `normalize_email` lowercases ASCII and rejects whitespace. To withdraw, call `record_unsubscribe` with the store, subject, source and time even if there is no prior record.
3. Use `load_consent` for the exact store and subject. Check the status and normalized address with `evaluate_consent`. Build candidates only from current facts. Each new trigger requires both the candidate’s `opted_in` flag and matching ledger consent. Keep [analytics permission](analytics.md) separate.

Suppose an opt-in arrives at 09:00 and an unsubscribe at 09:30. A delayed copy of the 09:00 event conflicts. An opt-in stamped exactly 09:30 also conflicts. Leave the refusal in place. Only record a later explicit choice to opt in again. Never advance the timestamp to force a stale event through. See [consent revisions](../../reference/operations/events.md#consent-revisions) for ties and retries.

## Set an abandoned-cart policy

For a different buyer who is still opted in, take a cart last changed at 09:00. Wait an hour, stop after two days, allow a day between reminders for different carts and count conversions for seven days.

```rust
use baskrel_marketing::abandoned_cart::AbandonedCartPolicy;

let policy = AbandonedCartPolicy {
    delay_ms: 3_600_000,
    cooldown_ms: 86_400_000,
    max_cart_age_ms: 172_800_000,
    attribution_window_ms: 604_800_000,
};
```

1. Build `CartActivity` from the current cart ID, subject, email, last activity, converted order ID and consent. Preview with `evaluate_abandoned_cart` using the previous reminder time and whether this cart already triggered. At 09:59 expect `DelayNotElapsed`. At 10:00 an opted-in, unconverted cart without an earlier trigger or active cooldown qualifies. The upper age boundary also qualifies.
2. Refresh the cart before scheduling. Call `run_abandoned_cart_with_mail` in the transaction. Build a valid `MailCategory::Marketing` message with the supplied normalized recipient, matching subject identifier, unsubscribe URL and stable message key. For store 7 and cart 42 the trigger key is `abandoned_cart:7:42`.
3. Record the outcome. A skip creates no new reminder. On success retain the trigger key and outbox ID. A repeated run with identical terms returns the existing record. Cooldown expiry alone never creates a second reminder for cart 42.

Use `run_abandoned_cart` only if you want a trigger without mail. A trigger-only call writes history. Trying to attach mail later through `run_abandoned_cart_with_mail` conflicts because the original trigger has no linked outbox row. To preview without recording anything, use the evaluator.

## Stop a queued reminder after withdrawal

Commit the unsubscribe promptly. Configure the [mail worker](mail.md#commit-and-deliver) with `PgConsentLedger` to read consent afresh before sending. It checks the stored subject and recipient. It does not check whether the cart has since converted. If your policy requires a further cart check, implement it in the store.

For a reminder queued at 10:00 and withdrawal committed at 10:02, a worker checking at 10:05 should suppress it. Call `reconcile_mail_trigger_status` and inspect `load_trigger` for `Suppressed`. A database outage during consent lookup blocks that attempt and follows the retry policy. A withdrawal cannot recall mail already handed off or guarantee cancellation after the final check.

**If dispatch is uncertain**, the worker automatically retries `TransportError::Uncertain` within policy. Use a stable provider deduplication key across attempts where supported. Otherwise a duplicate can reach the buyer. Compare the [outbox and audit](../../reference/operations/delivery.md) with the provider’s record before authorizing a manual replacement. Replaying the scheduler returns history, even if permission has since changed. It does not authorize another send. If the same key conflicts, compare the original policy, activity, recipient and message before proceeding.

## Attribute a later order

Reconcile mail first. Verify that the accepted order belongs to this store and cart. Pass the original policy, store, cart ID, order ID, placement time and current time to `attribute_abandoned_cart_conversion`. The function uses the policy you supply. Preserve the original window. Updating `converted_order_id` in a scheduler input and rerunning the reminder changes its fingerprint and can produce a conflict.

If the provider accepted the reminder at 10:05, an order at 10:04 falls outside the window even though the job ran at 10:00. An order at 10:05 or exactly seven days later qualifies. Expect `Converted` for the first matching order. For `Ok(None)`, check the [attribution rules](../../reference/operations/events.md#conversion-attribution) before retrying. Reuse the actual order ID and placement time.

## Select a different campaign

### Bring inactive buyers back

Build `BuyerActivity` with the last order time and verified consent. Set a positive `inactivity_window_ms`, a nonempty set of `allowed_weekdays`, a nonnegative cooldown and `utc_offset_minutes` between −840 and 840. Use `local_weekday` to check the schedule. At 01:00 UTC on Tuesday, an offset of −300 gives Monday at 20:00. A Monday-only campaign can qualify then. Adjust the fixed offset for seasonal changes.

Preview with `evaluate_winback` and queue with `run_winback_with_mail`. For trigger history alone use `run_winback`. A new weekday alone does not reset the trigger for the same buyer and last order.

### Issue an anniversary reward

1. Supply an `AnniversaryCandidate` with the original milestone date. Derive the target date with `utc_date_from_ms` and the intended offset. Preview with `evaluate_anniversary`. A 29 February 2024 milestone matches 28 February 2025 only with `leap_day_as_feb_28` enabled. The target year must be later.
2. Set `AnniversaryPolicy` with currency, benefit, optional minimum spend, recipient requirement, positive lifetime in **seconds** and a code prefix. Store credit is excluded. Choose a private suffix. Each segment must be nonempty and use ASCII letters, digits, hyphens or underscores, at most 64 characters combined.
3. Use `run_anniversary_with_coupon_and_mail` with a positive coupon ID, actor and trusted positive time in milliseconds. Persist the single-use, individual-use coupon and queued message together. For a coupon alone use `run_anniversary_with_coupon`. For history alone use `record_anniversary_trigger`. Choose the path before writing. Keep the same actor, coupon identity, code and message on retries.
4. [Check pending mail before cleanup](preferences.md#prevent-delivery-of-expired-rewards). Cleanup leaves the outbox row in place. With `PgConsentLedger`, the worker suppresses the cleaned-up offer before dispatch. Run `cleanup_expired_anniversary_coupons` with an expiry cutoff in seconds, a positive limit and update time in milliseconds. Compare `deleted_coupon_ids`, `marked_triggers` and `retained_referenced`. [Cleanup exclusions](../../reference/operations/events.md#anniversary-cleanup) explain why some codes remain.

For example, a 10% reward uses `Benefit::Percent(1000)`. The adapter combines the prefix `ANN-` with the test suffix `test` and passes `ANN-TEST` to the message builder. Use the supplied code in the message. At redemption, if `recipient_required` is enabled, verify the shopper against the intended recipient and supply `recipient_matches = Some(true)` only after a match. The coupon rule rejects a missing or negative match.

## Verify suppression

From the Core repository, run the [lifecycle integration tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-marketing-postgres/tests/marketing.rs) with a disposable database and test transports.

```sh
cargo +stable test --locked -p baskrel-marketing --test lifecycle
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-marketing-postgres --all-features --test marketing
```

Check unsubscribe before opt-in, withdrawal after queueing, competing schedulers and dead-letter recovery. Compare the observed states with the [event reference](../../reference/operations/events.md#lifecycle-decisions).
