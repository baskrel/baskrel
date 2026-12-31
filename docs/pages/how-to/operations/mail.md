# Queue order email and recover failed sends

Use a PostgreSQL outbox to record an order and its notification together. The starter Storefront displays a pickup confirmation in the browser. In a custom integration, your application supplies recipients, templates, provider settings, authorization and a periodic worker.

For an existing incident, go to [Investigate a missing invoice](#investigate-a-missing-invoice). For a new installation, run `baskrel_mail_postgres::migrate` on a dedicated migration connection. Test with a recording transport and fictional recipients.

## Ask your assistant

These layout examples need the [staff tools](staff-mcp.md) with the email [template tools](../../reference/operations/staff-tools.md#templates) registered by your store. They edit and preview layouts. They can't send mail or read its delivery state.

```text
Show me the current order-confirmation email layout and which placeholders it can use.
```

```text
Preview the order-confirmation email with the subject "River Workshop has your order".
```

```text
Prepare publishing that new order-confirmation subject for me to confirm.
```

To see which messages a shop needs, read [how store email works](../../explanation/email.md). If something didn't arrive, [start from the symptom](mail-troubleshoot.md).

## Check or resend a receipt

Ask “Did the receipt for order 820 send?” Enable `mcp` on `baskrel-mail-postgres` and register the [order mail tools](../../reference/operations/staff-tools.md#account-profiles-and-order-mail). Check the assigned order and its trusted outbox link under lock. Use the order ID, which may differ from its displayed number.

1. With `Status`, call `mail.status` with `{"order_id":"820","outbox_id":""}` for the linked receipt on order ID 820. For delivery outcomes and times, use `mail.delivery_audit` with its separate grant. Keep recipients, attachments, links, bodies and provider messages private.
2. Wait for a live attempt. For an eligible dead letter, correct the cause and preview `mail.requeue`. For a sent document, preview `mail.resend` against the original verified document and destination. Both require status access and their own grant. Never infer a link from an address or subject.
3. Submit once with a fresh key and follow the owner’s tier. Retry an uncertain reply with the same key. Reserve the `staff-resend:` outbox key prefix for staff copies. The worker dispatches after commit. A scrubbed record, changed destination or live copy blocks another send.

Use `mail.get_invoice_trigger` before `mail.set_invoice_trigger`. Copy the current value into `expected_statuses_json`. Empty text means no settings. The JSON array `[]` means manual. Check the replacement and reread on conflict.

## Prepare the message

1. Authorize the notification and verify the address against the intended order. Keep the event definition and link destinations under application control. Choose a `baskrel_emails::Template` and call `preview` with its `Definition`. The sample keys define which placeholders are allowed.
2. Supply actual values to `prepare`. For example, `OrderNotificationContext::to_values` supplies `total_display` and `items_summary`. A placeholder such as `{{total_display}}` requires the key in both the sample and the live values. Fix `Placeholder` by checking spelling and missing fields. Never substitute fictional data into an order email.
3. Stop on `Ok(None)`. The template is disabled or required opt-in is absent. For [marketing](marketing.md), supply an opt-in label and trusted unsubscribe URL together and pass the current opt-in decision. A preview grants no permission to send.
4. Build `OutboundMessage::from_rendered` with the enabled result, sender, recipient and sensitivity. Use `order.invoice` as the event key and, for example, `order:42:paid:7` as the idempotency key for a single planned notification at revision 7. Keep names, addresses and private links out of both keys. The constructor copies plain text. Escape rendered values if building an optional HTML body.
5. For marketing, supply the exact consent subject. The constructor uses the presence of the unsubscribe URL to select marketing delivery. For sensitive content such as a claim link, select `Sensitivity::RedactedAudit` and keep the link in the body. [Review retained data](../../reference/operations/delivery.md#audit-and-retention) before giving support staff access.

For a measured sale, use the settled quantity text in your own event values. `OrderNotificationLine::quantity` accepts positive whole numbers only. For example, supply `0.294 kg` as display text for a dedicated placeholder in the sample and live values. Keep the original charged amount. If a long `items_summary` exceeds the [paragraph limit](../../reference/operations/delivery.md#template-and-order-values), use a shorter notification and attach the full issued invoice.

This program builds an order confirmation and runs without a database or provider.

```rust
use baskrel_emails::{Definition, Template, Values, prepare};
use baskrel_mail::{
    OrderNotificationContext, OrderNotificationLine, OutboundMessage, Sensitivity,
};

fn main() {
    let template = Template {
        enabled: true,
        subject: "Order {{order_reference}} received".into(),
        preheader: "Thanks, {{customer_name}}".into(),
        heading: "We have your order".into(),
        paragraphs: vec!["{{items_summary}}".into(), "Total {{total_display}}".into()],
        action_label: None,
        footer: "River Workshop".into(),
        accent: [20, 90, 120],
    };
    let order = OrderNotificationContext {
        order_reference: "820".into(),
        customer_name: "Robin".into(),
        customer_tier_label: None,
        status_label: "Received".into(),
        total_display: "CA$37.80".into(),
        lines: vec![OrderNotificationLine {
            description: "Travel mug".into(),
            sku: "MUG-1".into(),
            parent_sku: None,
            quantity: 2,
            amount_display: "CA$36.00".into(),
        }],
    };
    let values: Values = order.to_values().unwrap();
    let event = Definition {
        key: "order.received",
        template: template.clone(),
        sample: values.clone(),
        action_url: None,
        opt_in_label: None,
        unsubscribe_url: None,
    };

    let rendered = prepare(&event, &template, &values, false).unwrap().unwrap();
    let message = OutboundMessage::from_rendered(
        "order:820:received",
        event.key,
        Sensitivity::Standard,
        "orders@shop.example.com",
        "robin@example.test",
        None,
        &rendered,
    )
    .unwrap();
    println!("{:?}: {}", message.category, message.subject);
}
```

```text
Transactional: Order 820 received
```

## Attach an issued document

Retrieve the [issued PDF](invoices.md#reprint-an-issued-invoice) for the verified recipient. Add the result of `MailAttachment::pdf("invoice.pdf", bytes)` to the message’s attachments. For other files use `MailAttachment::new` with a bare filename, MIME type and bytes. Call `validate` on the complete message.

If validation fails, check the [filename, size and count limits](../../reference/operations/delivery.md#message-boundaries). If you reconstruct an attachment with `from_stored`, call `verify_integrity` before use. On a digest mismatch, stop and compare against the issued archive. Replacing the stored digest would hide the discrepancy.

## Commit and deliver

Call `enqueue(tx, store, now_ms, &message)` inside the order transaction. For a status-driven invoice, use [the conditional enqueue helper](invoices.md#send-on-the-correct-event) instead. Save the returned `outbox_id` with the event. Roll back both writes if either fails.

| What happens for order 42 | Expected result |
| --- | --- |
| First enqueue and commit | One `Pending` row with `replayed = false`. |
| Commit succeeded but the acknowledgement was lost | Retry the same store, key and original payload. Expect the original ID, current status and `replayed = true`. |
| Same key with a changed recipient or PDF | `Conflict`. Stop and compare the intended event and saved payload. |
| Transaction rolled back | No queued message from that transaction. Retry the business operation with its original key. |

After commit, run `baskrel_mail_postgres::worker::process_outbox` on an idle connection. Supply a live millisecond clock, batch limit, retry policy, `MailTransport` and `ConsentChecker`. The worker can claim any due store’s row in this database. Use the store from the dispatch when selecting provider settings.

For marketing, check the store, consent subject, recipient and event immediately before sending. A denial suppresses the message. A lookup error consumes an attempt without sending. `DenyAllMarketingConsent` blocks all marketing delivery. For separate campaign choices, [add the store’s checks](preferences.md#check-a-pending-campaign). Consent can still change between that last check and provider acceptance.

Queue the message in the order transaction, then run the worker from a scheduled job.

```rust
use baskrel_mail::OutboundMessage;
use sqlx::{Postgres, Transaction};

pub async fn queue_order_email(
    tx: &mut Transaction<'_, Postgres>,
    store: u64,
    now_ms: i64,
    message: &OutboundMessage,
) -> Result<i64, baskrel_mail_postgres::Error> {
    // Save the order with this same `tx` before committing.
    let receipt = baskrel_mail_postgres::enqueue(tx, store, now_ms, message).await?;
    Ok(receipt.outbox_id)
}
```

```rust
use baskrel_mail::{DenyAllMarketingConsent, MailTransport, RetryPolicy};
use baskrel_mail_postgres::{DeliveryReport, Error, worker::process_outbox};
use sqlx::PgConnection;

pub async fn send_due_mail<T: MailTransport>(
    db: &mut PgConnection,
    now_ms: impl FnMut() -> i64,
    provider: &T,
) -> Result<DeliveryReport, Error> {
    // This consent checker blocks all marketing. Order mail still goes out.
    process_outbox(db, now_ms, 20, &RetryPolicy::default(), provider, &DenyAllMarketingConsent)
        .await
}
```

## Connect an SMTP relay or provider API

Implement `MailTransport::send` in the application. Keep credentials and relay settings there. Use stable diagnostic codes without customer data or raw provider replies.

| Provider result | What the adapter returns | Worker action |
| --- | --- | --- |
| Accepted | `DeliveryReceipt` with provider message ID and acceptance time in milliseconds | Records `Sent`. |
| Temporary rejection | `TransportError::Transient` with an optional retry delay | Schedules another attempt within policy. |
| Definitive permanent rejection | `TransportError::Permanent` | Records `DeadLetter`. |
| Connection lost after possible acceptance | `TransportError::Uncertain` | Automatically retries within policy. |

**An uncertain send does not pause the queue.** An expired lease can also let a second worker claim an already accepted message. Use a stable provider deduplication key scoped to the store and intended dispatch when supported. Keep it unchanged across attempts. Without provider deduplication, a duplicate can reach the customer even with just one outbox row.

## Investigate a missing invoice

1. Verify the requester’s authority. Check the issue record, [invoice trigger](../../reference/operations/delivery.md#invoice-triggers) and committed outbox ID. A skipped trigger produces no row to requeue.
2. Call `load_outbox_item` and `list_delivery_audit` with the store and outbox ID. Read the [state and attempt history](../../reference/operations/delivery.md#outbox-lifecycle). For `Pending`, check the due time and worker health. For `InFlight`, check the lease. Avoid adding another message while the first can still run.
3. For `Sent`, check the provider receipt and recipient. Acceptance alone cannot confirm inbox delivery. For an uncertain result or lost lease, [reconcile the provider timeout](mail-reconciliation.md) before authorizing any replacement. For `Suppressed`, check for denied consent or an [expired reward](preferences.md#prevent-delivery-of-expired-rewards).
4. For an intact `Standard` dead letter with no integrity failure, correct the transport problem and confirm that the provider did not accept the original. Call `requeue_dead_letter` in a transaction and commit. Expect the same ID, zero attempts and an immediate pending retry. Requeue preserves the original payload.
5. If the payload needs correction, was scrubbed or failed integrity checks, investigate first. Only after confirming a new send is warranted, reauthorize the recipient, recover the trusted document, refresh any one-use material and use a new dispatch key. Keep the existing invoice number.

## Verify the workflow offline

Run from a Core checkout with stable Rust and PostgreSQL server tools. The script starts a disposable database. The tests clear outbox tables, so always use the isolated script for that suite.

```sh
cargo +stable test --locked -p baskrel-emails -p baskrel-mail
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-mail-postgres --test outbox
```

The [outbox tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mail-postgres/tests/outbox.rs) exercise rollback, consent withdrawal, competing workers, corrupted attachments, expired leases and recovery with synthetic messages.
