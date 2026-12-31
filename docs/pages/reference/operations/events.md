# Operational events and failure states

Core returns typed decisions, receipts and audit records at different stages of an operation. A store integrates these records with its own support tooling. No single event implies that all later work succeeded.

## Staff decisions and account changes

`baskrel_access::Audit` includes the authenticated actor, millisecond timestamp, stage, action, optional challenge reference and authorization result. `Stage` is `Direct`, `Propose`, `Confirm` or `Reject`. A successful proposal is pending. Confirmation records an authorization decision. The business transaction and any external delivery have separate outcomes.

| Registry or access result | Meaning and recovery |
| --- | --- |
| `InvalidDefinition` | Check the registered tool definition and its binding before making it available. |
| `UnknownTool` | The name is unavailable in the selected registry. Refresh authorized discovery. |
| `InvalidArguments` | Check scalar types, required fields, current revision and domain restrictions against the [argument reference](staff-tools.md). |
| `Unavailable` | Required authority or service state was unavailable. Withhold protected data and restore the dependency. |
| `Denied` | Current authorization failed. Recheck session, active profile, record scope and deadline. |
| `Denied::AuditFull` | Ordinary admissions have reached audit capacity. Successful sign-out and rejection can still be recorded. Drain `take_audit` to a trusted sink and investigate the backlog. |

The [policy gateway](mcp.md) can return `input_required` for a client question, `declined` when the answer closes it, or `approval_required` for external review. A protected disclosure may yield `read_approved` before a separate write. Only `committed` with the original command ID confirms the local mutation. Check payment evidence or mail delivery separately.

Policy changes record the store, revision, person, client, action, time and previous and new tiers in `baskrel_access.policy_audit`. Retain denial evidence across rollbacks. Exclude raw arguments, private terms, state, assertions and credentials from operational logs.

An account’s [event history](account-states.md) is a separate record of changes that took effect. For example, confirmation of `accounts.block` alone cannot establish a completed suspension. The account revision, `Blocked` event and revocations in the [suspension transaction](../../how-to/operations/company-approval.md) establish the result.

## Form forwarding

For submission key `support-42`, the mail integration derives outbox key `form:support-42`. This example illustrates the prefix only. Use unguessable keys for [real submissions](../../how-to/operations/forms.md#accept-and-forward-once). The event key depends on the validated type.

| Form kind | Event key |
| --- | --- |
| `Contact` | `form.contact.submitted` |
| `Event` | `form.event.submitted` |
| `B2bInquiry` | `form.b2b_inquiry.submitted` |

A `SubmitWithMailReceipt` links `submission_id`, triage status, revision, `outbox_id` and `replayed`. A forwarded form can be `New` while its mail has already been sent, or `Closed` after a failed send. A mismatch between stored submission and notification replay is a conflict.

The staff notification is transactional and uses `RedactedAudit`. Changing the sender or staff address on replay causes a conflict. A redacted dead letter cannot be requeued with `requeue_dead_letter`. The staff queue retains the submitted enquiry independently of mail delivery.

## Consent revisions

[Marketing consent](../../how-to/operations/marketing.md#record-the-decision) is scoped by store and subject. The first write creates revision 1. Each accepted change advances the revision and appends an `opt_in` or `unsubscribe` event. Times are trusted occurrence times in milliseconds.

| Incoming write | Effect on the current record |
| --- | --- |
| Unsubscribe with no prior record | `Unsubscribed`, no email required |
| Either action earlier than the current record | `Error::Conflict` |
| Equal-time opt-in with the same normalized email on `OptedIn` | Existing revision, no new event |
| Equal-time opt-in with a different email or on `Unsubscribed` | `Error::Conflict` |
| Equal-time unsubscribe on `OptedIn` | Changes to `Unsubscribed` |
| Equal-time unsubscribe on `Unsubscribed` | Existing revision, no new event |
| Later valid action | New revision with the supplied source and decision |

An unsubscribe before signup returns an empty email string in `ConsentRecord`. After a previous opt-in, ordinary withdrawal retains the previous email in the current row and the unsubscribe event; however, `scrub_marketing_by_email` (and `scrub_marketing_older_than` once an unsubscribed consent’s `updated_at_ms` predates the cutoff) clears `email` to `NULL` across matching `consents`, `consent_events` (including prior `opt_in` events) and `triggers` and sets `scrubbed_at_ms`, after which `ConsentRecord.email` returns an empty string (when `scrub_marketing_older_than` scrubs only older triggers for a recently unsubscribed subject, the consent and event emails are retained and `ConsentRecord.email` remains populated). An equal-time retry that returns the existing revision retains its original source label too. See [changing the recipient](../../how-to/operations/preferences.md#change-the-recipient-address).

An [analytics dispatch](../../how-to/operations/analytics.md#check-consent-at-dispatch) returns a separate result. `Ok(false)` means no sink call. `Ok(true)` means the sink returned success. Neither writes the marketing ledger or records a campaign conversion.

## Lifecycle decisions

The pure evaluators return `LifecycleDecision::Eligible` with a trigger key or `Skipped` with a reason. Invalid data or policy returns an error. The PostgreSQL runners return a `TriggerReceipt` containing `TriggerOutcome::Skipped` or `Enqueued { record, replayed }`. For a replay, the record’s **status** gives the current state. The outcome name alone does not establish a new message or delivery.

| Campaign | Trigger key | Policy and timing |
| --- | --- | --- |
| Abandoned cart | `abandoned_cart:{store}:{cart_id}` | Positive delay and attribution window. Maximum age at least the delay. Both age boundaries are inclusive. |
| Win-back | `winback:{store}:{subject_hash}:{last_order_at_ms}` | Positive inactivity window, inclusive at the threshold. At least one allowed weekday in the configured fixed UTC offset. |
| Anniversary | `anniversary:{store}:{subject_hash}:{target_year}` | Valid target date in a later year. The caller supplies the date and leap-day policy. One key per subject and year. |

`subject_key_hash` returns the first 16 lowercase hexadecimal characters of the subject’s SHA-256 digest. Cart and win-back cooldowns are nonnegative. Each uses the greatest `sent_at_ms` among **other** keys for the same store, kind and subject, regardless of trigger status. Even a suppressed trigger can count. Equality with the cooldown permits a new eligible key.

| Skip reason | Interpretation |
| --- | --- |
| `NotOptedIn` | The candidate flag is false or the adapter cannot confirm a matching opted-in record. |
| `Converted` | The cart already has a converted order ID. |
| `DelayNotElapsed` or `TooOld` | Cart age is below the delay or above maximum age. |
| `CooldownActive` | Too little time has passed since another trigger. |
| `AlreadyTriggered` | The cart or anniversary evaluator received an explicit prior-trigger flag. A matching stored request can instead yield a replay. |
| `WrongWeekday` or `InactivityNotMet` | Local weekday or order age excludes the buyer. |
| `NotAnniversaryDate` | The supplied target date does not match the milestone rule. |

### Trigger retries

Each request fingerprint includes the store, trigger key, subject, normalized address and campaign policy. It excludes the candidate’s `opted_in` flag and the time the runner executes. The following inputs also affect the comparison.

| Campaign | Additional fingerprint inputs |
| --- | --- |
| Abandoned cart | Cart ID, last activity time and optional converted order ID |
| Win-back | Last order time |
| Anniversary | Original milestone and target dates, including year, month and day |

Once a runner finds an existing trigger, a changed fingerprint returns `Error::Conflict`. A matching replay can return stored history without a new consent decision. Mail runners additionally verify the linked outbox key and message fingerprint. Coupon runners verify the coupon ID, code, actor and stored instance identity. After cleanup, the replay check skips the live rule lookup and never issues a replacement. [The worker checks consent again](../../how-to/operations/marketing.md#stop-a-queued-reminder-after-withdrawal) before sending marketing mail.

### Mail reconciliation

`reconcile_mail_trigger_status` updates only linked triggers in `Enqueued` or `Failed`. A missing trigger returns `Ok(None)`. An unlinked trigger or another status returns the unchanged record. A missing linked outbox row is a conflict when reconciliation requires that row.

| Outbox | Trigger | `dispatched_at_ms` |
| --- | --- | --- |
| `Pending` or `InFlight` | `Enqueued` | Absent |
| `Sent` | `Dispatched` | `provider_accepted_at_ms`, falling back to outbox `updated_at_ms` if absent |
| `Suppressed` | `Suppressed` | Absent |
| `DeadLetter` | `Failed` | Absent |

An authorized requeue of an eligible standard dead letter can therefore move `Failed` back to `Enqueued` on reconciliation, then to `Dispatched` after acceptance. See [delivery recovery](delivery.md).

## Conversion attribution

`attribute_abandoned_cart_conversion` looks up the cart within its store. The supplied policy determines the inclusive interval from the anchor through `anchor + attribution_window_ms`.

| Trigger | Required state | Anchor |
| --- | --- | --- |
| Linked to mail | `Dispatched` | `dispatched_at_ms` after reconciliation |
| Trigger only | `Enqueued` | `sent_at_ms` recorded when the trigger was created |

For a fresh attribution, an absent trigger, ineligible state or order outside the interval returns `Ok(None)`. A match stores `Converted`, the order ID and placement time. Repeating that pair returns the converted record. Changing either field after conversion returns `Error::Conflict`. This records timing and cart association, without proving that the customer opened a message.

## Anniversary cleanup

`cleanup_expired_anniversary_coupons` considers expired anniversary coupons on `Enqueued` or `Dispatched` triggers. It skips locked candidates and matches coupon ID **and instance ID**. Only deleted pairs move their matching triggers to `CleanedUp`. Referenced coupons may be retained. `Suppressed` and `Failed` triggers are excluded, so expired rewards linked to them can remain. Cleanup leaves pending mail in the outbox. The worker using `PgConsentLedger` [suppresses expired and cleaned-up offers](../../how-to/operations/preferences.md#prevent-delivery-of-expired-rewards).

## Delivery evidence

`AuditOutcome` distinguishes `Enqueued`, `Sent`, `Retried`, `Suppressed`, `DeadLetter`, `IntegrityFailed` and `LeaseLost`. An integrity failure prevents dispatch of altered content. A lease loss means the worker no longer owns the claim and should leave resolution to the current owner. See the [worker implementation](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mail-postgres/src/worker.rs) and [trigger reconciliation](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-marketing-postgres/src/integrations.rs).
