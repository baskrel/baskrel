# Fix a missing, late or repeated email

Start with what happened. This guide is for a custom Core shop using `baskrel-mail-postgres`. The starter Storefront sends no email.

With [staff mail tools](mail.md#check-or-resend-a-receipt), check `mail.status` first, then use `mail.delivery_audit` for safe outcomes and times. Missing access or a broken order link gives no evidence of non-delivery. Wait for live attempts. Requeue only an eligible dead letter. A verified sent document needs a separate resend. Never restore scrubbed content from the audit.

| What you see | Go to |
| --- | --- |
| No row was queued | [Nothing queued](#nothing-was-queued) |
| The row stays `Pending` | [Not sending](#the-message-stays-pending) |
| The row is `DeadLetter` | [Gave up](#the-message-is-deadletter) |
| The row is `Suppressed` | [Held back](#the-message-is-suppressed) |
| The row is `Sent` but the customer has nothing | [Not received](#sent-but-not-received) |
| The customer got two copies | [Duplicates](#the-customer-got-two-copies) |
| A resend is refused | [Requeue refused](#requeue-is-refused) |

## Find the message

You need the store and the `outbox_id` returned when the message was queued. Call `load_outbox_item` and `list_delivery_audit`, as shown in [reconciling a timeout](mail-reconciliation.md#check-whether-another-attempt-can-run). Don't queue a second copy while the first can still run.

## Nothing was queued

| Result | Cause | What to do |
| --- | --- | --- |
| Your code never called `enqueue` | Changing an order sends nothing | [Queue the message](mail.md#commit-and-deliver) at that step |
| `prepare` returned `Ok(None)` | The layout is disabled, or a marketing opt-in is missing | Check `enabled` and the consent decision |
| `Placeholder` | A `{{key}}` is misspelled or missing from the sample or the live values | Add the key to both |
| `Destination` | A link isn't HTTPS, carries credentials or doesn't pair with its label | Fix the link and label together |
| `InvalidField`, `InvalidEmail`, `InvalidAttachment` | The message failed validation | Compare with the [limits](../../reference/operations/delivery.md#message-boundaries) |
| `MissingConsentSubject` | Marketing mail has no consent subject | Supply the stored subject |
| `enqueue_invoice_on_status` returned `Ok(None)` | The policy is `ManualOnly`, or the status doesn't match | [Set the trigger](invoices.md#send-on-the-correct-event) |
| `Conflict` | The same key was used with different content | Compare the saved message. Don't change the key to force it. |
| No error, no row | The transaction rolled back | Retry the whole business step with its original key |

## The message stays pending

Check `attempts` first.

**Zero attempts.** No worker has claimed it since it was queued or requeued. Confirm your scheduled job calls `process_outbox` against this database. Check that `available_at_ms` isn't in the future.

| Error from `process_outbox` | What to do |
| --- | --- |
| `ActiveTransaction` | Run it on an idle connection |
| `Invalid` | Use a batch limit from 1 to 1,000 and a valid clock |
| `Mail(InvalidPolicy)` | Fix the [retry policy](../../reference/operations/delivery.md#retry-policy) |

**One or more attempts.** A retry is scheduled. Read `last_error_code` and the audit. A `Standard` message shows your adapter's code. A redacted one shows `transport_transient`, `transport_uncertain`, `consent_transient` or `consent_unavailable`.

## The message is DeadLetter

| Code or audit outcome | Cause |
| --- | --- |
| Your adapter's code, or `transport_permanent` when redacted | The adapter returned `Permanent` |
| `max_attempts_exceeded`, or the last failure's code | All attempts were used. The default is five. |
| `IntegrityFailed` with `integrity_failed` | The stored message is incomplete, invalid or no longer matches its digest. Marketing mail without a consent subject also ends here. Treat an unexplained case as an incident. |

Fix the cause, confirm the provider never accepted it, then follow [recovery](mail.md#investigate-a-missing-invoice).

## The message is Suppressed

This only happens to marketing mail, and it is never retried automatically.

| Code | Cause |
| --- | --- |
| `marketing_consent_provider_unconfigured` | The worker runs `DenyAllMarketingConsent`. Use your consent checker. |
| `consent_denied`, or your checker's reason | No current opt-in for this subject and address |
| `coupon_expired` | The linked reward [expired](preferences.md#prevent-delivery-of-expired-rewards) |

A redacted message may record `consent_denied` instead. Never remove the check to push a message through.

## Sent but not received

1. Compare `to_email` with the address the customer expects.
2. Look up `provider_message_id` with your provider. A redacted message stores only a `sha256:` tag. Compare it with `safe_provider_message_id` of the ID on the provider's receipt. Check bounces, spam filtering and suppression lists there.
3. Check your sending domain's records with the provider.

Core's part ends at provider acceptance. To send a corrected copy, verify the recipient again and use a new idempotency key.

## The customer got two copies

The worker retries an `Uncertain` result, and an expired lease lets another worker claim the row. Pass a stable key built from the store and `idempotency_key` to your provider so it can drop repeats. See [prevent the next duplicate](mail-reconciliation.md#prevent-the-next-duplicate). Two rows mean your application used two keys for one event.

## Requeue is refused

`requeue_dead_letter` returns `Invalid` for a missing row, a `RedactedAudit` message, scrubbed content or an integrity failure. It returns `Conflict` if the row isn't `DeadLetter`. For a redacted gift card or claim link, [issue a fresh link](../selling/gift-cards.md#email-each-recipient-a-claim-link).

## A cart reminder never appeared

The runner returns `Skipped` with a reason such as `NotOptedIn`, `DelayNotElapsed` or `CooldownActive`. For a cart that already has a reminder, it returns the earlier one or `Conflict`. See [lifecycle decisions](../../reference/operations/events.md#lifecycle-decisions).
