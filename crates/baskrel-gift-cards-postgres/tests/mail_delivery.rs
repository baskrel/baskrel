#![cfg(feature = "mail")]

use std::sync::{Arc, Mutex};

use baskrel_gift_cards_postgres::{Error, GiftCardDeliveryRequest, enqueue_gift_card_delivery};
use baskrel_mail::{
    AuditOutcome, ClaimTokenLink, DeliveryReceipt, DenyAllMarketingConsent, DispatchMessage,
    MailCategory, MailTransport, RetryPolicy, Sensitivity, TransportError,
};
use baskrel_mail_postgres::{
    OutboxStatus, list_delivery_audit, load_outbox_item, migrate as migrate_mail,
    worker::process_outbox,
};
use sqlx::{Connection, PgConnection};

const NOW_MS: i64 = 1_735_000_000_000;
const CLAIM_SECRET: &str = "gc_tok_super_secret_claim_token_9f3c2b";
const CLAIM_URL: &str =
    "https://shop.example.test/gift-cards/claim?token=gc_tok_super_secret_claim_token_9f3c2b";

#[derive(Clone, Default)]
struct CapturingTransport {
    sent: Arc<Mutex<Vec<(String, String)>>>,
}

impl MailTransport for CapturingTransport {
    async fn send(&self, message: &DispatchMessage) -> Result<DeliveryReceipt, TransportError> {
        self.sent.lock().unwrap().push((
            message.message.subject.clone(),
            message.message.text_body.clone(),
        ));
        Ok(DeliveryReceipt {
            provider_message_id: "msg-gc-001".to_owned(),
            accepted_ms: NOW_MS + 10,
        })
    }
}

fn sample_request(idempotency_key: &str, subject: &str) -> GiftCardDeliveryRequest {
    GiftCardDeliveryRequest {
        idempotency_key: idempotency_key.to_owned(),
        event_key: "gift_card.issued".to_owned(),
        from_email: "gifts@example.test".to_owned(),
        to_email: "recipient@example.test".to_owned(),
        subject: subject.to_owned(),
        claim_link: ClaimTokenLink::new(CLAIM_URL).unwrap(),
        amount_minor: 5000,
        currency: *b"CAD",
        currency_scale: 2,
        expires_at: Some(1_800_000_000),
        message_note: Some("Happy birthday!".to_owned()),
    }
}

#[test]
fn delivery_request_debug_redacts_sensitive_fields() {
    let req = sample_request("idem-debug-secret", "Your gift card is ready");
    let rendered = format!("{req:?}");
    assert!(
        !rendered.contains(CLAIM_SECRET),
        "claim token leaked in {rendered}"
    );
    assert!(
        !rendered.contains("idem-debug-secret"),
        "idempotency key leaked in {rendered}"
    );
    assert!(
        !rendered.contains("recipient@example.test"),
        "recipient leaked in {rendered}"
    );
    assert!(
        !rendered.contains("Happy birthday!"),
        "note leaked in {rendered}"
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn gift_card_mail_delivery_enqueues_replays_rejects_and_scrubs_audit() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate_mail(&mut db).await.unwrap();
    sqlx::query(
        "TRUNCATE baskrel_mail.delivery_audit, baskrel_mail.attachments, baskrel_mail.outbox, baskrel_mail.triggers RESTART IDENTITY",
    )
    .execute(&mut db)
    .await
    .unwrap();

    let store = 5001u64;

    // Scale-aware formatting for JPY (0) and KWD (3) in a separate rolled-back tx so the
    // delivery worker test below observes only gc-deliver-1.
    let mut scale_tx = db.begin().await.unwrap();
    for (key, currency, scale, expected) in [
        ("gc-scale-jpy", *b"JPY", 0, "5000 JPY"),
        ("gc-scale-kwd", *b"KWD", 3, "5.000 KWD"),
    ] {
        let mut req_cur = sample_request(key, "Your gift card");
        req_cur.currency = currency;
        req_cur.currency_scale = scale;
        let rec = enqueue_gift_card_delivery(&mut scale_tx, store, NOW_MS, &req_cur)
            .await
            .unwrap();
        let item = load_outbox_item(&mut scale_tx, store, rec.outbox_id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            item.text_body.as_deref().unwrap().contains(expected),
            "expected {expected:?} in {:?}",
            item.text_body
        );
    }
    scale_tx.rollback().await.unwrap();

    // URL in subject rejected (both https and http) plus invalid amount/currency/expires_at/scale.
    let mut tx = db.begin().await.unwrap();
    let mut bad_https = sample_request("gc-bad-https", &format!("Claim {CLAIM_URL}"));
    assert!(matches!(
        enqueue_gift_card_delivery(&mut tx, store, NOW_MS, &bad_https).await,
        Err(Error::Invalid)
    ));
    bad_https.subject = "Visit http://shop.example.test/claim".to_owned();
    assert!(matches!(
        enqueue_gift_card_delivery(&mut tx, store, NOW_MS, &bad_https).await,
        Err(Error::Invalid)
    ));

    let mut bad_amount = sample_request("gc-bad-amt", "Your gift card");
    bad_amount.amount_minor = 0;
    assert!(matches!(
        enqueue_gift_card_delivery(&mut tx, store, NOW_MS, &bad_amount).await,
        Err(Error::Invalid)
    ));

    let mut bad_currency = sample_request("gc-bad-cur", "Your gift card");
    bad_currency.currency = *b"cad";
    assert!(matches!(
        enqueue_gift_card_delivery(&mut tx, store, NOW_MS, &bad_currency).await,
        Err(Error::Invalid)
    ));

    let mut bad_expiry = sample_request("gc-bad-exp", "Your gift card");
    bad_expiry.expires_at = Some(0);
    assert!(matches!(
        enqueue_gift_card_delivery(&mut tx, store, NOW_MS, &bad_expiry).await,
        Err(Error::Invalid)
    ));

    let mut bad_scale = sample_request("gc-bad-scale", "Your gift card");
    bad_scale.currency_scale = 5;
    assert!(matches!(
        enqueue_gift_card_delivery(&mut tx, store, NOW_MS, &bad_scale).await,
        Err(Error::Invalid)
    ));

    // Enqueue succeeds with Transactional + RedactedAudit.
    let req = sample_request("gc-deliver-1", "You received a gift card");
    let first = enqueue_gift_card_delivery(&mut tx, store, NOW_MS, &req)
        .await
        .unwrap();
    assert!(!first.replayed);
    assert_eq!(first.status, OutboxStatus::Pending);

    // Idempotent replay succeeds with same outbox_id.
    let replay = enqueue_gift_card_delivery(&mut tx, store, NOW_MS + 1, &req)
        .await
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.outbox_id, first.outbox_id);

    // Mismatched payload on same idempotency key conflicts.
    let mut changed = req.clone();
    changed.amount_minor = 6000;
    assert!(matches!(
        enqueue_gift_card_delivery(&mut tx, store, NOW_MS + 2, &changed).await,
        Err(Error::Conflict)
    ));

    let queued = load_outbox_item(&mut tx, store, first.outbox_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(queued.category, MailCategory::Transactional);
    assert_eq!(queued.sensitivity, Sensitivity::RedactedAudit);
    assert!(queued.text_body.as_deref().unwrap().contains(CLAIM_URL));
    assert!(queued.text_body.as_deref().unwrap().contains("50.00 CAD"));
    assert!(!queued.subject.contains(CLAIM_SECRET));

    let initial_audit = list_delivery_audit(&mut tx, store, first.outbox_id)
        .await
        .unwrap();
    assert_eq!(initial_audit.len(), 1);
    assert_eq!(initial_audit[0].outcome, AuditOutcome::Enqueued);
    assert_eq!(initial_audit[0].subject_preview, None);
    tx.commit().await.unwrap();

    // Post-send worker delivery transmits claim URL once, then scrubs outbox and keeps audit preview NULL.
    let transport = CapturingTransport::default();
    let policy = RetryPolicy::default();
    let mut tick = 0i64;
    let report = process_outbox(
        &mut db,
        || {
            tick += 1;
            NOW_MS + tick
        },
        10,
        &policy,
        &transport,
        &DenyAllMarketingConsent,
    )
    .await
    .unwrap();
    assert_eq!(report.sent, 1);

    let sent_items = transport.sent.lock().unwrap().clone();
    assert_eq!(sent_items.len(), 1);
    assert_eq!(sent_items[0].0, "You received a gift card");
    assert!(sent_items[0].1.contains(CLAIM_URL));

    let mut tx = db.begin().await.unwrap();
    let scrubbed = load_outbox_item(&mut tx, store, first.outbox_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(scrubbed.status, OutboxStatus::Sent);
    assert_eq!(scrubbed.subject, "[redacted]");
    assert_eq!(scrubbed.text_body, None);
    assert_eq!(scrubbed.html_body, None);
    assert_eq!(scrubbed.unsubscribe_url, None);
    assert!(scrubbed.scrubbed_at_ms.is_some());

    let audits = list_delivery_audit(&mut tx, store, first.outbox_id)
        .await
        .unwrap();
    assert_eq!(audits.len(), 2);
    assert_eq!(audits[1].outcome, AuditOutcome::Sent);
    for entry in &audits {
        assert_eq!(entry.subject_preview, None);
    }

    // Verify no raw column across outbox or delivery_audit retains the secret token.
    let leaked_outbox: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM baskrel_mail.outbox
              WHERE coalesce(subject, '') LIKE $1
                 OR coalesce(text_body, '') LIKE $1
                 OR coalesce(html_body, '') LIKE $1
                 OR coalesce(unsubscribe_url, '') LIKE $1
         )",
    )
    .bind(format!("%{CLAIM_SECRET}%"))
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert!(!leaked_outbox);

    let leaked_audit: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM baskrel_mail.delivery_audit
              WHERE coalesce(subject_preview, '') LIKE $1
                 OR coalesce(provider_message_id, '') LIKE $1
                 OR coalesce(error_code, '') LIKE $1
         )",
    )
    .bind(format!("%{CLAIM_SECRET}%"))
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert!(!leaked_audit);
    tx.commit().await.unwrap();
}
