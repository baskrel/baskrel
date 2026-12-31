# Collect enquiries and send them to a staff queue

Use this workflow to turn one visitor submission into one enquiry and one queued staff notification. The starter Storefront has no enquiry routes. In a custom store, provide the form, submission endpoint, abuse checks and staff inbox. A business enquiry grants neither [company access](company-approval.md) nor [marketing consent](marketing.md).

## Validate the right form

Choose the `InquiryPayload` variant from the route. Call `baskrel_forms::validate_inquiry` before storing or forwarding anything. Only pass the returned `ValidatedInquiry` to the adapter.

| Form | Required input | Optional input |
| --- | --- | --- |
| `Contact` | Name, email, subject, message | Phone |
| `Event` | Name, email, event date, guest count from 1 to 100,000 | Phone, venue. Supply an empty string for blank notes. |
| `B2bInquiry` | Contact name, company name, email, message | Phone, tax ID, estimated monthly orders from 1 to 10,000,000 |

Apply the same limits in the form to help visitors fix errors. Lengths are UTF-8 bytes.

- Names and company names allow 160 bytes, subject and venue 200, tax ID 64. Single-line fields reject controls and must contain text after trimming when supplied. Pass `None` for omitted optional fields.
- Messages and event notes allow 16 KiB after trimming. They accept tabs and line breaks. Contact and business messages cannot be blank.
- Email allows 254 bytes. Core lowercases ASCII and rejects whitespace. The local part allows 1 to 64 bytes, with no leading, trailing or consecutive dots. Use a dotted domain of at most 253 bytes. Each label needs 1 to 63 ASCII letters, digits or hyphens, with no leading or trailing hyphen.
- A supplied phone needs 7 to 15 digits in at most 32 trimmed bytes. Spaces, parentheses, hyphens, periods and a leading plus are allowed.

For example, submit a request from Robin at `robin@example.test` for 120 guests on `2028-02-29` with blank notes. Expect validation to pass. Changing the date to `2027-02-29` fails. Core checks the calendar in `YYYY-MM-DD` format. Check future dates and capacity in your application before promising a booking.

The validator runs without a database.

```rust
use baskrel_forms::{ContactInquiry, InquiryPayload, validate_inquiry};

fn main() {
    let contact = |email: &str| {
        InquiryPayload::Contact(ContactInquiry {
            name: "Robin".into(),
            email: email.into(),
            phone: None,
            subject: "Pickup hours".into(),
            message: "Are you open on Sunday?".into(),
        })
    };
    let valid = validate_inquiry(contact("Robin@Example.test")).unwrap();
    println!("kind: {}", valid.kind().as_str());
    println!("{:?}", validate_inquiry(contact("robin")).err());
}
```

```text
kind: contact
Some(InvalidEmail)
```

## Accept and forward once

1. Enable `mail` on `baskrel-forms-postgres`. Migrate the forms and mail adapters. Configure `ForwardingConfig` with a trusted sender and staff mailbox. The visitor’s address becomes `reply_to`. The plain-text message includes private enquiry details even with `RedactedAudit`.
2. Generate an unguessable key per submission and retain it across retries. Use 1 to 155 printable ASCII characters without spaces. Apply [request limits](rate-limits.md) to new submissions and replays. A changed client digest can still retrieve a matching receipt.
3. Build `AbuseContext` for the same store and form kind with a 32-byte client key digest, trusted time, honeypot result and measured elapsed milliseconds. Choose an `AbuseChecker`. `DenyAllAbuseChecker` rejects every request. With `HoneypotAndTimingGuard` set to 2,000 ms, an empty honeypot and 2,000 ms pass. Missing time, 1,999 ms or a tripped honeypot fail.
4. Call `submit_checked_with_mail` on an idle connection. It rejects an active transaction or mismatched context, checks abuse, then opens a transaction for both writes. Use `READ COMMITTED` for adapter writes. If composing your own transaction, check abuse before opening it, then call `submit_with_mail` or `submit` for storage alone. Roll back on error.
5. Save the [submission and outbox IDs](../../reference/operations/events.md#form-forwarding) privately. Return a neutral acknowledgement. Run the [mail worker](mail.md) separately.

**Lost response?** Retry with the same store, key, validated input, forwarding mode and message settings. Expect `replayed = true` and the same IDs if both writes committed. Changing the sender, staff recipient or generated message content changes the mail fingerprint and causes a conflict. Switching between storage alone and forwarding also conflicts. Compare the stored records before accepting another submission. A failed notification leaves the enquiry available to staff. Work it from the queue instead of submitting it again.

Steps 3 to 5 fit in one handler. It needs the `mail` feature on `baskrel-forms-postgres`.

```rust
use baskrel_forms::{AbuseContext, HoneypotAndTimingGuard, ValidatedInquiry};
use baskrel_forms_postgres::{
    Error, ForwardingConfig, SubmitWithMailReceipt, submit_checked_with_mail,
};
use sqlx::PgConnection;

pub async fn accept(
    db: &mut PgConnection,
    inquiry: &ValidatedInquiry,
    submission_key: &str,
    client_key_digest: [u8; 32],
    elapsed_ms: u64,
    honeypot_triggered: bool,
    now_ms: i64,
) -> Result<SubmitWithMailReceipt, Error> {
    let context = AbuseContext {
        store: 3,
        kind: inquiry.kind(),
        client_key_digest,
        now_ms,
        honeypot_triggered,
        submission_elapsed_ms: Some(elapsed_ms),
    };
    let forwarding = ForwardingConfig {
        from_email: "web@shop.example.com".into(),
        staff_to_email: "hello@shop.example.com".into(),
    };
    let guard = HoneypotAndTimingGuard { min_elapsed_ms: 2_000 };
    submit_checked_with_mail(
        db, &guard, &context, 3, submission_key, inquiry, &forwarding, now_ms,
    )
    .await
}
```

## Work the queue

Authorize each read and change for the store in your application. Both `list` and `load` return private data for unscrubbed enquiries only: rows scrubbed via `scrub_submissions_by_email` or `scrub_submissions_older_than` (`scrubbed_at_ms IS NOT NULL`, `payload_json = {}`) are omitted from `list` so staff queue pagination continues uninterrupted, return `Ok(None)` from `load`, and fail with `Error::Invalid` on `transition_status`. Filter `list` by kind and status, request 1 to 200 records, then use the last returned ID as `after_id`. Results are in ascending ID order.

For Robin’s enquiry, call `transition_status` with the current revision, a trusted staff actor, time in milliseconds and the intended assignee. The assignment replaces the old one. Passing `None` clears it.

| Action | Expected result |
| --- | --- |
| Accept the submission | `New` at revision 1 |
| Assign to a teammate and start work using revision 1 | `InProgress` at revision 2 |
| Record a reply using revision 2 and note code `reply.sent` | `Closed` at revision 3 |
| Reopen after a follow-up using revision 3 | `InProgress` at revision 4 |

Direct closure from `New` is also allowed. A same-state change, including a request to change only the assignee, fails with `InvalidTransition`. Use a short note code of 1 to 64 ASCII letters, digits, dots, underscores or hyphens starting with a letter or digit. Leave private details out.

After `Conflict`, reload the current assignment and status before deciding whether the change still applies. For example, if Robin’s original submission is retried after reopening, expect the original IDs and **current** status `InProgress` at revision 4. Leave the reopened enquiry in that state. A submission retry should never restart triage.

## Verify without sending mail

From the Core repository, run the validation and [forwarding tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-forms-postgres/tests/forms.rs). The second command starts a disposable PostgreSQL cluster and exercises replay, triage and privacy handling.

```sh
cargo +stable test --locked -p baskrel-forms --test forms
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-forms-postgres --all-features --test forms
```
