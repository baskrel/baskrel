# Mail delivery states and limits

These contracts apply to custom Core integrations. The starter Storefront’s browser confirmation does not enqueue email. [Queue order email and recover failed sends](../../how-to/operations/mail.md) covers setup and incident response.

## Invoice triggers

`baskrel_mail_postgres::load_invoice_trigger` reads one policy per store. `set_invoice_trigger` replaces it in the caller’s transaction. Store and actor IDs must be positive and fit a signed 64-bit integer. Timestamps are nonnegative milliseconds. The application checks authority before changing the policy.

| `InvoiceDispatchTrigger` | Result of `enqueue_invoice_on_status` |
| --- | --- |
| `ManualOnly` (default) | `Ok(None)` for any status with valid store and time. Direct `enqueue` remains available. |
| `OnOrderStatuses` | A matching status requires a nonempty `application/pdf` attachment and then follows ordinary enqueue validation. A nonmatch returns `Ok(None)`. |

The configured set must be nonempty. Core rejects control characters **before** trimming. After trimming, each status must contain 1–64 bytes of ASCII letters, digits, underscores or hyphens. Comparisons ignore ASCII case. With `paid` configured, a space-padded `PAID` matches. A tab followed by `paid` is invalid.

Saving an invalid status gives `baskrel_mail::Error::InvalidPolicy`, wrapped in `Error::Mail` by the PostgreSQL adapter. During dispatch an invalid incoming status returns `Ok(None)` for a valid store, time and policy. The caller supplies the transition. No background process watches order changes.

The [staff trigger tool](staff-tools.md#account-profiles-and-order-mail) uses `set_invoice_trigger_checked` to compare the observed settings, including absence, before replacement. Read again after a conflict.

## Outbox lifecycle

Reserve the `staff-resend:` prefix for approved copies of a sent order document. A guarded digest cannot be requeued or resent as order mail. The ordinary worker skips these items. Use [checked dispatch](reporting.md#staff-digest-authority) for every guarded delivery.

`enqueue` identifies a dispatch by store and idempotency key. A matching payload fingerprint returns the existing `outbox_id`, current status and `replayed = true`. A changed fingerprint gives `Conflict`. The fingerprint covers the envelope, bodies and ordered attachment metadata and digests. Replaying a key does not restart delivery.

| `OutboxStatus` | Meaning and next transition |
| --- | --- |
| `Pending` | Initial enqueue, scheduled retry or manual requeue. Eligible for `InFlight` once `available_at_ms` is reached. |
| `InFlight` | A worker holds a timed claim. Each claim increments attempts and the lease token. An expired claim can be reclaimed. A stale token cannot finalize a newer claim. |
| `Sent` | Provider accepted the message. A negative acceptance timestamp is stored as absent and the row remains sent. Inbox arrival is unknown. |
| `Suppressed` | Marketing consent denied or linked coupon expired. No automatic retry. A lookup error instead follows the retry policy without invoking transport. |
| `DeadLetter` | Permanent rejection, integrity failure, exhausted attempts or no valid next retry time. Only eligible rows can be manually requeued. |

`worker::process_outbox` rejects an active transaction with `ActiveTransaction` and a batch limit outside 1–1,000 with `Invalid`. It claims one due or expired row at a time across stores, ordered by due time or lease expiry and then ID, skipping locked candidates. It validates stored payloads before transport. An expired final attempt can be claimed again and dead-lettered without another send.

`DeliveryReport` counts `claimed`, `sent`, `retried`, `suppressed`, `dead_lettered` and `lease_lost` in one pass. Claim counts can exceed transport calls. A lost lease does not establish whether the provider received a previous attempt.

For marketing, the worker renews the claim before checking [linked coupon expiry](../../how-to/operations/preferences.md#prevent-delivery-of-expired-rewards) and consent. After the check, an otherwise allowed message is suppressed when `now_ms / 1000 >= expiry`. If the renewed lease has expired by the time permission is granted, the worker records lease loss and skips transport. A provider request already underway can outlive the lease. See [timeout reconciliation](../../how-to/operations/mail-reconciliation.md).

## Retry policy

The default `RetryPolicy` permits five attempts, a 60-second lease, a 30-second base delay and a one-hour delay ceiling. `max_attempts`, `lease_duration_ms` and `base_delay_ms` must be positive. `max_delay_ms` must be at least the base delay.

| Failed attempt | Default delay from failure to next eligibility |
| --- | --- |
| 1 | 30 seconds |
| 2 | 60 seconds |
| 3 | 120 seconds |
| 4 | 240 seconds |
| 5 | No retry |

Transient and uncertain transport errors both trigger automatic retry within policy. Backoff doubles per failed attempt up to the ceiling. A positive `retry_after_ms` raises the delay up to that same ceiling. `next_retry_ms` returns `None` for invalid policy, exhausted attempts or timestamp overflow. Actual delivery also depends on the worker’s next poll.

## Template and order values

`baskrel_emails::preview` uses sample data. `prepare` skips disabled templates and events missing required opt-in. Otherwise each referenced `{{key}}` must occur in the sample and the supplied values. Keys permit ASCII letters, digits and underscores. Missing or malformed placeholders produce `Placeholder`. Field limits apply before and after substitution. Composed fields must be nonblank and free of control characters.

| Template value | Limit |
| --- | --- |
| Subject, preheader, heading | 512 bytes each |
| Paragraphs | 1–24, each up to 4,096 bytes |
| Action label | 160 bytes, present exactly when an action URL is supplied |
| Footer | 1,024 bytes |
| Action and unsubscribe destinations | 4,096 bytes each, HTTPS with a host, no credentials, whitespace or control characters. Opt-in label and unsubscribe destination must occur together. |

`OrderNotificationContext::to_values` requires `order_reference`, `customer_name` and `status_label` (160 bytes each), `total_display` (64 bytes) and at least one line. Each line needs a description (256 bytes), SKU (64 bytes), positive whole quantity and displayed amount (64 bytes). The result includes `items_summary`. Optional values include `customer_tier` (120 bytes) and `parent_skus` from distinct parent SKUs (64 bytes each) that differ from the child SKU.

## Message boundaries

`OutboundMessage::from_rendered` rejects disabled results. An unsubscribe URL selects marketing, which requires a consent subject. Without that URL the constructor selects transactional mail. Plain text is required even when HTML is present.

| Value | Maximum | Other constraints |
| --- | ---: | --- |
| Idempotency key | 160 bytes | Nonempty printable ASCII without spaces |
| Event key | 128 bytes | Starts with ASCII letter or digit, then ASCII letters, digits, dots, underscores or hyphens |
| Sender, recipient, optional reply-to | 254 bytes each | ASCII address with one `@` and a dotted domain. Local part up to 64 bytes. |
| Consent subject | 160 bytes | Nonblank, no surrounding whitespace or control characters |
| Unsubscribe URL | 4,096 bytes | HTTPS with a host, no credentials, whitespace or control characters |
| Subject | 512 bytes | Nonblank, no controls. `RedactedAudit` rejects HTTP and HTTPS links. |
| Plain text body | 256 KiB | Nonblank. Only carriage return, newline and tab allowed as controls. |
| HTML body | 512 KiB | Same text constraints if present |
| Attachments | 20 | Combined maximum of 20 MiB |
| Individual attachment | 10 MiB | Nonempty, verified against SHA-256 |
| Filename | 255 bytes | Nonempty, trimmed. No controls, path separators, colon, double quote, semicolon, lone dot or double-dot sequence. |
| MIME type | 128 bytes | One type/subtype pair. Tokens permit ASCII letters, digits, hyphen, plus and dot. Constructors normalize to lowercase. |

The [marketing ledger](../../how-to/operations/preferences.md#save-a-change-and-handle-retries) has a stricter subject limit of 128 bytes and prohibits whitespace anywhere. For messages checked against that ledger, use its rules when assigning the subject.

## Audit and retention

`load_outbox_item` returns the current row. `list_delivery_audit` returns entries for the store and outbox ID in ascending audit ID order. Outcomes include `Enqueued`, `Sent`, `Retried`, `Suppressed`, `DeadLetter`, `IntegrityFailed` and `LeaseLost`.

The [mail schema](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mail-postgres/migrations/0001_mail_outbox.sql) separates message content from delivery history.

| Table | Stored data |
| --- | --- |
| `baskrel_mail.outbox` | Envelope, subject, plain text, optional HTML, unsubscribe URL and current delivery state |
| `baskrel_mail.attachments` | File contents, filename, MIME type and digest for each attachment |
| `baskrel_mail.delivery_audit` | Recipient, outcome, subject and body digests, attachment count and digests, and optional subject preview. No full body or file contents. |

- `Standard` normally retains message and attachment contents after delivery. The audit preview can include up to 120 characters of the subject. Standard diagnostic codes and provider identifiers are cleaned and capped at 128 and 256 characters respectively.
- `RedactedAudit` omits the subject preview, restricts error codes and hashes nonempty provider identifiers. On terminal outcomes the worker replaces the subject and filenames and clears body text, HTML, unsubscribe URL and attachment content. Payloads remain available while pending.
- Integrity failure triggers scrubbing even for standard mail. Addresses, audit recipients and digests can remain. Restrict access and apply store retention rules to both outbox and audit records.

`requeue_dead_letter` requires an unscrubbed `Standard` dead letter without an `IntegrityFailed` audit outcome. A provider error code reading `integrity_failed` alone is a different case. A missing row, scrubbed content, redacted sensitivity or integrity history gives `Invalid`. An otherwise eligible row in the wrong state gives `Conflict`. A successful requeue resets attempts to zero, increments the lease token, clears the last error, sets availability to the supplied time and appends an `Enqueued` entry with code `manual_requeue`.

[Message validation](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mail/src/message.rs) · [Retry calculation](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mail/src/policy.rs) · [Worker](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mail-postgres/src/worker.rs) · [Queue and recover mail](../../how-to/operations/mail.md)
