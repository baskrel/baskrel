use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use baskrel_invoices::packing_slip::{
    PackingSlipLine, PackingSlipPolicy, PackingSlipSnapshot, PackingSlipTemplate, render,
};
use baskrel_mail::{
    AuditOutcome, ConsentChecker, ConsentDecision, ConsentError, DeliveryReceipt, DispatchMessage,
    InvoiceDispatchTrigger, MailAttachment, MailCategory, MailTransport, OutboundMessage,
    RetryPolicy, Sensitivity, TransportError,
};
use baskrel_mail_postgres::{
    Error, OutboxStatus, enqueue, enqueue_invoice_on_status, list_delivery_audit,
    load_invoice_trigger, load_outbox_item, migrate, requeue_dead_letter, set_invoice_trigger,
    worker::process_outbox,
};
use baskrel_postgres::transaction;
use sqlx::{Connection, PgConnection};
use tokio::sync::{Mutex as AsyncMutex, Notify};

const NOW_MS: i64 = 1_735_000_000_000;

// `process_outbox` claims globally across all stores, so serialize tests sharing
// the disposable PostgreSQL schema and clear tables before each test starts.
static TEST_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

async fn connection() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

async fn isolated_connection() -> (tokio::sync::MutexGuard<'static, ()>, PgConnection) {
    let guard = TEST_LOCK.lock().await;
    let mut db = connection().await;
    sqlx::query(
        "TRUNCATE baskrel_mail.delivery_audit, baskrel_mail.attachments, baskrel_mail.outbox, baskrel_mail.triggers RESTART IDENTITY",
    )
    .execute(&mut db)
    .await
    .unwrap();
    (guard, db)
}

fn base_message(idempotency_key: &str, sensitivity: Sensitivity) -> OutboundMessage {
    OutboundMessage {
        idempotency_key: idempotency_key.to_owned(),
        event_key: "order.invoice".to_owned(),
        category: MailCategory::Transactional,
        sensitivity,
        from_email: "orders@example.test".to_owned(),
        to_email: "buyer@example.test".to_owned(),
        reply_to: Some("support@example.test".to_owned()),
        consent_subject: None,
        subject: "Invoice 1042".to_owned(),
        text_body: "Thank you for your order.".to_owned(),
        html_body: Some("<p>Thank you for your order.</p>".to_owned()),
        unsubscribe_url: None,
        attachments: Vec::new(),
    }
}

fn marketing_message(idempotency_key: &str, sensitivity: Sensitivity) -> OutboundMessage {
    let mut msg = base_message(idempotency_key, sensitivity);
    msg.event_key = "campaign.spring".to_owned();
    msg.category = MailCategory::Marketing;
    msg.consent_subject = Some("customer:42".to_owned());
    msg.unsubscribe_url = Some("https://example.test/unsubscribe?tok=unsub-token".to_owned());
    msg
}

fn sample_packing_slip_pdf() -> Vec<u8> {
    let snapshot = PackingSlipSnapshot {
        number: "PS-1042".to_owned(),
        issued: "2026-12-29".to_owned(),
        ordered: "2026-12-28".to_owned(),
        order_reference: "ORD-1042".to_owned(),
        seller: "Example Store".to_owned(),
        ship_to: "Alex Buyer, 123 Rue Principale".to_owned(),
        shipping_phone: "514-555-0199".to_owned(),
        shipping_method: "Local Pickup".to_owned(),
        packing_note: "Handle with care".to_owned(),
        lines: vec![PackingSlipLine {
            description: "Gift Box".to_owned(),
            sku: "GIFT-01".to_owned(),
            parent_sku: String::new(),
            weight: "250 g".to_owned(),
            quantity: "1".to_owned(),
            metadata: String::new(),
        }],
    };
    render(
        &snapshot,
        &PackingSlipTemplate::default(),
        &PackingSlipPolicy::default(),
    )
    .unwrap()
}

fn default_policy() -> RetryPolicy {
    RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 1_000,
        max_delay_ms: 10_000,
        lease_duration_ms: 30_000,
    }
}

struct RecordingTransport {
    calls: Arc<Mutex<Vec<DispatchMessage>>>,
    outcomes: Arc<Mutex<VecDeque<Result<DeliveryReceipt, TransportError>>>>,
}

impl RecordingTransport {
    fn new(outcomes: impl IntoIterator<Item = Result<DeliveryReceipt, TransportError>>) -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            outcomes: Arc::new(Mutex::new(outcomes.into_iter().collect())),
        }
    }

    fn calls(&self) -> Vec<DispatchMessage> {
        self.calls.lock().unwrap().clone()
    }
}

impl MailTransport for RecordingTransport {
    async fn send(&self, message: &DispatchMessage) -> Result<DeliveryReceipt, TransportError> {
        self.calls.lock().unwrap().push(message.clone());
        self.outcomes
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| {
                Ok(DeliveryReceipt {
                    provider_message_id: format!("prov-{}", message.outbox_id),
                    accepted_ms: NOW_MS,
                })
            })
    }
}

struct FixedConsent {
    result: Result<ConsentDecision, ConsentError>,
    calls: Arc<Mutex<usize>>,
}

impl FixedConsent {
    fn new(result: Result<ConsentDecision, ConsentError>) -> Self {
        Self {
            result,
            calls: Arc::new(Mutex::new(0)),
        }
    }

    fn call_count(&self) -> usize {
        *self.calls.lock().unwrap()
    }
}

impl ConsentChecker for FixedConsent {
    async fn check_marketing_consent(
        &self,
        _store: u64,
        _consent_subject: &str,
        _recipient_email: &str,
        _event_key: &str,
    ) -> Result<ConsentDecision, ConsentError> {
        *self.calls.lock().unwrap() += 1;
        self.result.clone()
    }
}

struct BarrierTransport {
    target: usize,
    arrived: Arc<AtomicUsize>,
    started: Arc<Notify>,
    release: Arc<Notify>,
    calls: Arc<Mutex<Vec<String>>>,
}

impl MailTransport for BarrierTransport {
    async fn send(&self, message: &DispatchMessage) -> Result<DeliveryReceipt, TransportError> {
        self.calls
            .lock()
            .unwrap()
            .push(message.message.idempotency_key.clone());
        if self.arrived.fetch_add(1, Ordering::SeqCst) + 1 == self.target {
            self.started.notify_one();
        }
        self.release.notified().await;
        Ok(DeliveryReceipt {
            provider_message_id: format!("barrier-{}", message.outbox_id),
            accepted_ms: NOW_MS,
        })
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn enqueue_commits_and_rolls_back_atomically_and_deduplicates_idempotency_keys() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 301;
    let mut message = base_message("key-atomic-1", Sensitivity::Standard);
    message
        .attachments
        .push(MailAttachment::pdf("slip.pdf", sample_packing_slip_pdf()).unwrap());

    let mut tx = db.begin().await.unwrap();
    let rolled_back = enqueue(&mut tx, store, NOW_MS, &message).await.unwrap();
    assert!(!rolled_back.replayed);
    assert_eq!(rolled_back.status, OutboxStatus::Pending);
    tx.rollback().await.unwrap();

    let (outbox_rows, attachment_rows, audit_rows): (i64, i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM baskrel_mail.outbox WHERE store = $1),
            (SELECT count(*) FROM baskrel_mail.attachments WHERE outbox_id = $2),
            (SELECT count(*) FROM baskrel_mail.delivery_audit WHERE store = $1)",
    )
    .bind(store as i64)
    .bind(rolled_back.outbox_id)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!((outbox_rows, attachment_rows, audit_rows), (0, 0, 0));

    let first = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &message).await
    })
    .await
    .unwrap();
    assert!(!first.replayed);
    assert_eq!(first.status, OutboxStatus::Pending);

    let replay = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS + 100, &message).await
    })
    .await
    .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.outbox_id, first.outbox_id);

    let mut modified = message.clone();
    modified.text_body = "Modified body under same key.".to_owned();
    let conflict = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS + 200, &modified).await
    })
    .await;
    assert!(matches!(conflict, Err(Error::Conflict)));

    let mut modified_unsub = marketing_message("key-atomic-unsub", Sensitivity::Standard);
    transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &modified_unsub).await
    })
    .await
    .unwrap();
    modified_unsub.unsubscribe_url = Some("https://example.test/unsubscribe?tok=other".to_owned());
    let unsub_conflict = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS + 10, &modified_unsub).await
    })
    .await;
    assert!(matches!(unsub_conflict, Err(Error::Conflict)));

    let record = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, first.outbox_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(record.reply_to.as_deref(), Some("support@example.test"));
    assert_eq!(record.subject, "Invoice 1042");

    let audits = transaction(&mut db, async |tx| {
        list_delivery_audit(tx, store, first.outbox_id).await
    })
    .await
    .unwrap();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].outcome, AuditOutcome::Enqueued);
    assert_eq!(audits[0].attachment_count, 1);
    assert_eq!(audits[0].subject_preview.as_deref(), Some("Invoice 1042"));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn worker_rejects_active_transaction_and_delivers_with_pdf_attachment() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 302;
    let pdf = sample_packing_slip_pdf();
    let mut message = base_message("key-pdf-1", Sensitivity::Standard);
    message
        .attachments
        .push(MailAttachment::pdf("packing-slip.pdf", pdf.clone()).unwrap());

    let receipt = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &message).await
    })
    .await
    .unwrap();

    let transport = RecordingTransport::new([Ok(DeliveryReceipt {
        provider_message_id: "msg-pdf-001".to_owned(),
        accepted_ms: NOW_MS + 50,
    })]);
    let consent = FixedConsent::new(Ok(ConsentDecision::Allowed));
    let policy = default_policy();

    let mut tx = db.begin().await.unwrap();
    let active = process_outbox(&mut tx, || NOW_MS, 10, &policy, &transport, &consent).await;
    assert!(matches!(active, Err(Error::ActiveTransaction)));
    assert!(transport.calls().is_empty());
    tx.rollback().await.unwrap();

    let report = process_outbox(&mut db, || NOW_MS, 10, &policy, &transport, &consent)
        .await
        .unwrap();
    assert_eq!(report.claimed, 1);
    assert_eq!(report.sent, 1);

    let sent_calls = transport.calls();
    assert_eq!(sent_calls.len(), 1);
    assert_eq!(sent_calls[0].message.idempotency_key, "key-pdf-1");
    assert_eq!(sent_calls[0].message.attachments.len(), 1);
    assert_eq!(sent_calls[0].message.attachments[0].bytes, pdf);
    assert_eq!(
        sent_calls[0].message.reply_to.as_deref(),
        Some("support@example.test")
    );

    let record = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, receipt.outbox_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(record.status, OutboxStatus::Sent);
    assert_eq!(record.provider_message_id.as_deref(), Some("msg-pdf-001"));

    let second = process_outbox(&mut db, || NOW_MS + 1000, 10, &policy, &transport, &consent)
        .await
        .unwrap();
    assert_eq!(second.claimed, 0);
    assert_eq!(second.sent, 0);
    assert_eq!(transport.calls().len(), 1);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn redacted_audit_scrubs_sensitive_payloads_on_sent_suppressed_and_dead_letter() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 303;
    let policy = default_policy();

    let make_secret = |key: &str, sentinel: &str, marketing: bool| {
        let mut msg = if marketing {
            marketing_message(key, Sensitivity::RedactedAudit)
        } else {
            base_message(key, Sensitivity::RedactedAudit)
        };
        msg.subject = "Sensitive account notice".to_owned();
        msg.text_body = format!("Plain token {sentinel}");
        msg.html_body = Some(format!("<p>HTML token {sentinel}</p>"));
        msg.unsubscribe_url = if marketing {
            Some(format!("https://example.test/unsub/{sentinel}"))
        } else {
            Some(format!("https://example.test/pref/{sentinel}"))
        };
        msg.attachments.push(
            MailAttachment::new(
                format!("secret-{sentinel}.txt"),
                "text/plain",
                format!("Attachment {sentinel}").into_bytes(),
            )
            .unwrap(),
        );
        msg
    };

    let sent_msg = make_secret("key-redact-sent", "SECRET_SENT", false);
    let supp_msg = make_secret("key-redact-supp", "SECRET_SUPP", true);
    let dead_msg = make_secret("key-redact-dead", "SECRET_DEAD", false);

    let sent_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &sent_msg).await
    })
    .await
    .unwrap()
    .outbox_id;
    let supp_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &supp_msg).await
    })
    .await
    .unwrap()
    .outbox_id;
    let dead_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &dead_msg).await
    })
    .await
    .unwrap()
    .outbox_id;

    let transport = RecordingTransport::new([
        Ok(DeliveryReceipt {
            provider_message_id: "msg-redact-sent".to_owned(),
            accepted_ms: NOW_MS + 10,
        }),
        Err(TransportError::Permanent {
            code: "recipient_rejected".to_owned(),
        }),
    ]);
    let consent = FixedConsent::new(Ok(ConsentDecision::Denied {
        reason: "revoked".to_owned(),
    }));

    let report = process_outbox(&mut db, || NOW_MS, 10, &policy, &transport, &consent)
        .await
        .unwrap();
    assert_eq!(
        (report.sent, report.suppressed, report.dead_lettered),
        (1, 1, 1)
    );

    for (id, expected_status) in [
        (sent_id, OutboxStatus::Sent),
        (supp_id, OutboxStatus::Suppressed),
        (dead_id, OutboxStatus::DeadLetter),
    ] {
        let (subject, text_body, html_body, unsubscribe_url, scrubbed_at, status): (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
            String,
        ) = sqlx::query_as(
            "SELECT subject, text_body, html_body, unsubscribe_url, scrubbed_at_ms, status
             FROM baskrel_mail.outbox WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(status, expected_status.as_str());
        assert_eq!(subject, "[redacted]");
        assert!(text_body.is_none());
        assert!(html_body.is_none());
        assert!(unsubscribe_url.is_none());
        assert!(scrubbed_at.is_some());

        let (att_filename, att_content, att_scrubbed): (String, Option<Vec<u8>>, Option<i64>) =
            sqlx::query_as(
                "SELECT filename, content, scrubbed_at_ms FROM baskrel_mail.attachments WHERE outbox_id = $1",
            )
            .bind(id)
            .fetch_one(&mut db)
            .await
            .unwrap();
        assert_eq!(att_filename, "redacted-attachment-0");
        assert!(att_content.is_none());
        assert!(att_scrubbed.is_some());

        let previews: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT subject_preview FROM baskrel_mail.delivery_audit WHERE outbox_id = $1",
        )
        .bind(id)
        .fetch_all(&mut db)
        .await
        .unwrap();
        assert!(!previews.is_empty());
        assert!(previews.into_iter().all(|preview| preview.is_none()));
    }

    for sentinel in ["SECRET_SENT", "SECRET_SUPP", "SECRET_DEAD"] {
        let pattern = format!("%{sentinel}%");
        let leaked_outbox: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM baskrel_mail.outbox o
                WHERE o.store = $1 AND row_to_json(o)::text LIKE $2
            )",
        )
        .bind(store as i64)
        .bind(&pattern)
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert!(!leaked_outbox, "sentinel {sentinel} leaked in outbox");

        let leaked_att: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM baskrel_mail.attachments a
                JOIN baskrel_mail.outbox o ON o.id = a.outbox_id
                WHERE o.store = $1 AND (
                    row_to_json(a)::text LIKE $2
                    OR (a.content IS NOT NULL AND position(convert_to($3, 'UTF8') in a.content) > 0)
                )
            )",
        )
        .bind(store as i64)
        .bind(&pattern)
        .bind(sentinel)
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert!(!leaked_att, "sentinel {sentinel} leaked in attachments");

        let leaked_audit: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM baskrel_mail.delivery_audit d
                WHERE d.store = $1 AND row_to_json(d)::text LIKE $2
            )",
        )
        .bind(store as i64)
        .bind(&pattern)
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert!(
            !leaked_audit,
            "sentinel {sentinel} leaked in delivery_audit"
        );
    }

    let requeue = transaction(&mut db, async |tx| {
        requeue_dead_letter(tx, store, dead_id, NOW_MS + 1000).await
    })
    .await;
    assert!(matches!(requeue, Err(Error::Invalid)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn marketing_fresh_consent_suppresses_revoked_and_fails_closed_on_checker_error() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 304;
    let policy = default_policy();

    let revoked = marketing_message("key-mkt-revoked", Sensitivity::Standard);
    let revoked_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &revoked).await
    })
    .await
    .unwrap()
    .outbox_id;

    let transport = RecordingTransport::new([]);
    let denied = FixedConsent::new(Ok(ConsentDecision::Denied {
        reason: "unsubscribed".to_owned(),
    }));
    let report = process_outbox(&mut db, || NOW_MS, 10, &policy, &transport, &denied)
        .await
        .unwrap();
    assert_eq!(report.suppressed, 1);
    assert!(transport.calls().is_empty());
    assert_eq!(denied.call_count(), 1);

    let revoked_row = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, revoked_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(revoked_row.status, OutboxStatus::Suppressed);

    let err_msg = marketing_message("key-mkt-consent-err", Sensitivity::Standard);
    let err_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &err_msg).await
    })
    .await
    .unwrap()
    .outbox_id;

    let transient_consent = FixedConsent::new(Err(ConsentError::Transient {
        code: "crm_timeout".to_owned(),
    }));
    let err_report = process_outbox(
        &mut db,
        || NOW_MS,
        10,
        &policy,
        &transport,
        &transient_consent,
    )
    .await
    .unwrap();
    assert_eq!(err_report.retried, 1);
    assert!(transport.calls().is_empty());

    let err_row = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, err_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(err_row.status, OutboxStatus::Pending);
    assert!(err_row.available_at_ms > NOW_MS);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn transient_and_uncertain_errors_retry_with_backoff_until_dead_letter_and_standard_requeue_works()
 {
    let (_guard, mut db) = isolated_connection().await;
    let store = 305;
    let policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 1_000,
        max_delay_ms: 10_000,
        lease_duration_ms: 30_000,
    };

    let msg = base_message("key-retry-1", Sensitivity::Standard);
    let outbox_id = transaction(&mut db, async |tx| enqueue(tx, store, NOW_MS, &msg).await)
        .await
        .unwrap()
        .outbox_id;

    let transport = RecordingTransport::new([
        Err(TransportError::Transient {
            code: "rate_limit".to_owned(),
            retry_after_ms: Some(2_500),
        }),
        Err(TransportError::Uncertain {
            code: "read_timeout".to_owned(),
        }),
        Err(TransportError::Transient {
            code: "still_down".to_owned(),
            retry_after_ms: None,
        }),
        Ok(DeliveryReceipt {
            provider_message_id: "msg-after-requeue".to_owned(),
            accepted_ms: NOW_MS + 20_000,
        }),
    ]);
    let consent = FixedConsent::new(Ok(ConsentDecision::Allowed));

    let r1 = process_outbox(&mut db, || NOW_MS, 10, &policy, &transport, &consent)
        .await
        .unwrap();
    assert_eq!(r1.retried, 1);
    let after_1 = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, outbox_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(after_1.status, OutboxStatus::Pending);
    assert_eq!(after_1.available_at_ms, NOW_MS + 2_500);

    // Not yet due.
    let early = process_outbox(
        &mut db,
        || NOW_MS + 2_499,
        10,
        &policy,
        &transport,
        &consent,
    )
    .await
    .unwrap();
    assert_eq!(early.claimed, 0);

    let r2 = process_outbox(
        &mut db,
        || NOW_MS + 2_500,
        10,
        &policy,
        &transport,
        &consent,
    )
    .await
    .unwrap();
    assert_eq!(r2.retried, 1);
    let after_2 = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, outbox_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(after_2.status, OutboxStatus::Pending);
    assert_eq!(after_2.available_at_ms, NOW_MS + 2_500 + 2_000);

    let r3 = process_outbox(
        &mut db,
        || NOW_MS + 4_500,
        10,
        &policy,
        &transport,
        &consent,
    )
    .await
    .unwrap();
    assert_eq!(r3.dead_lettered, 1);
    let after_3 = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, outbox_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(after_3.status, OutboxStatus::DeadLetter);

    transaction(&mut db, async |tx| {
        requeue_dead_letter(tx, store, outbox_id, NOW_MS + 5_000).await
    })
    .await
    .unwrap();

    let r4 = process_outbox(
        &mut db,
        || NOW_MS + 5_000,
        10,
        &policy,
        &transport,
        &consent,
    )
    .await
    .unwrap();
    assert_eq!(r4.sent, 1);
    let after_4 = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, outbox_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(after_4.status, OutboxStatus::Sent);
    assert_eq!(
        after_4.provider_message_id.as_deref(),
        Some("msg-after-requeue")
    );

    let calls = transport.calls();
    assert_eq!(calls.len(), 4);
    assert!(
        calls
            .iter()
            .all(|call| call.message.idempotency_key == "key-retry-1")
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_workers_claim_disjoint_rows_and_expired_lease_fencing_prevents_clobber() {
    let (_guard, mut db1) = isolated_connection().await;
    let mut db2 = connection().await;
    let store = 306;
    let policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 1_000,
        max_delay_ms: 10_000,
        lease_duration_ms: 5_000,
    };

    for key in ["key-conc-1", "key-conc-2"] {
        let msg = base_message(key, Sensitivity::Standard);
        transaction(&mut db1, async |tx| enqueue(tx, store, NOW_MS, &msg).await)
            .await
            .unwrap();
    }

    let arrived = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let release1 = Arc::new(Notify::new());
    let release2 = Arc::new(Notify::new());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let t1 = BarrierTransport {
        target: 2,
        arrived: arrived.clone(),
        started: started.clone(),
        release: release1.clone(),
        calls: calls.clone(),
    };
    let t2 = BarrierTransport {
        target: 2,
        arrived,
        started: started.clone(),
        release: release2.clone(),
        calls: calls.clone(),
    };
    let consent = FixedConsent::new(Ok(ConsentDecision::Allowed));

    let releaser = async {
        started.notified().await;
        release1.notify_one();
        release2.notify_one();
    };
    let (r1, r2, ()) = tokio::join!(
        process_outbox(&mut db1, || NOW_MS, 1, &policy, &t1, &consent),
        process_outbox(&mut db2, || NOW_MS, 1, &policy, &t2, &consent),
        releaser,
    );
    let r1 = r1.unwrap();
    let r2 = r2.unwrap();
    assert_eq!((r1.claimed, r1.sent), (1, 1));
    assert_eq!((r2.claimed, r2.sent), (1, 1));

    let mut seen: Vec<String> = calls.lock().unwrap().clone();
    seen.sort();
    assert_eq!(seen, vec!["key-conc-1", "key-conc-2"]);

    // Simulate a stalled worker whose lease expires before completion while a second worker
    // reclaims and finishes the row.
    let fenced_msg = base_message("key-fence-1", Sensitivity::Standard);
    let fenced_id = transaction(&mut db1, async |tx| {
        enqueue(tx, store, NOW_MS, &fenced_msg).await
    })
    .await
    .unwrap()
    .outbox_id;

    let stalled_started = Arc::new(Notify::new());
    let stalled_release = Arc::new(Notify::new());
    let stalled_transport = BarrierTransport {
        target: 1,
        arrived: Arc::new(AtomicUsize::new(0)),
        started: stalled_started.clone(),
        release: stalled_release.clone(),
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let winner_transport = RecordingTransport::new([Ok(DeliveryReceipt {
        provider_message_id: "winner-msg".to_owned(),
        accepted_ms: NOW_MS + 6_000,
    })]);

    let reclaim_and_release = async {
        stalled_started.notified().await;
        let winner_report = process_outbox(
            &mut db2,
            || NOW_MS + 5_000,
            10,
            &policy,
            &winner_transport,
            &consent,
        )
        .await
        .unwrap();
        assert_eq!((winner_report.claimed, winner_report.sent), (1, 1));
        stalled_release.notify_one();
    };

    let (stalled_report, ()) = tokio::join!(
        process_outbox(
            &mut db1,
            || NOW_MS,
            1,
            &policy,
            &stalled_transport,
            &consent
        ),
        reclaim_and_release,
    );
    let stalled_report = stalled_report.unwrap();
    assert_eq!(stalled_report.lease_lost, 1);
    assert_eq!(stalled_report.sent, 0);

    let final_row = transaction(&mut db1, async |tx| {
        load_outbox_item(tx, store, fenced_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(final_row.status, OutboxStatus::Sent);
    assert_eq!(final_row.provider_message_id.as_deref(), Some("winner-msg"));
    assert_eq!(final_row.lease_token, 2);

    let audits = transaction(&mut db1, async |tx| {
        list_delivery_audit(tx, store, fenced_id).await
    })
    .await
    .unwrap();
    assert!(
        audits
            .iter()
            .any(|entry| entry.outcome == AuditOutcome::LeaseLost)
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn tampered_attachment_fails_integrity_before_transport_call() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 307;
    let mut msg = base_message("key-tampered-1", Sensitivity::Standard);
    msg.attachments
        .push(MailAttachment::pdf("slip.pdf", sample_packing_slip_pdf()).unwrap());

    let outbox_id = transaction(&mut db, async |tx| enqueue(tx, store, NOW_MS, &msg).await)
        .await
        .unwrap()
        .outbox_id;

    sqlx::query("UPDATE baskrel_mail.attachments SET content = $2 WHERE outbox_id = $1")
        .bind(outbox_id)
        .bind(b"tampered-bytes".as_slice())
        .execute(&mut db)
        .await
        .unwrap();

    let transport = RecordingTransport::new([]);
    let consent = FixedConsent::new(Ok(ConsentDecision::Allowed));
    let report = process_outbox(
        &mut db,
        || NOW_MS,
        10,
        &default_policy(),
        &transport,
        &consent,
    )
    .await
    .unwrap();
    assert_eq!(report.dead_lettered, 1);
    assert!(transport.calls().is_empty());

    let row = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, outbox_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(row.status, OutboxStatus::DeadLetter);

    let audits = transaction(&mut db, async |tx| {
        list_delivery_audit(tx, store, outbox_id).await
    })
    .await
    .unwrap();
    assert!(
        audits
            .iter()
            .any(|entry| entry.outcome == AuditOutcome::IntegrityFailed)
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn invoice_dispatch_triggers_honor_manual_and_status_modes() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 308;

    let default_trigger = transaction(&mut db, async |tx| load_invoice_trigger(tx, store).await)
        .await
        .unwrap();
    assert_eq!(default_trigger, InvoiceDispatchTrigger::ManualOnly);

    let mut msg_with_pdf = base_message("key-trigger-pdf", Sensitivity::Standard);
    msg_with_pdf
        .attachments
        .push(MailAttachment::pdf("invoice.pdf", sample_packing_slip_pdf()).unwrap());

    let manual = transaction(&mut db, async |tx| {
        enqueue_invoice_on_status(tx, store, NOW_MS, "paid", &msg_with_pdf).await
    })
    .await
    .unwrap();
    assert!(manual.is_none());

    let trigger = InvoiceDispatchTrigger::OnOrderStatuses {
        statuses: BTreeSet::from(["paid".to_owned(), "completed".to_owned()]),
    };
    transaction(&mut db, async |tx| {
        set_invoice_trigger(tx, store, 99, NOW_MS, &trigger).await
    })
    .await
    .unwrap();

    let loaded = transaction(&mut db, async |tx| load_invoice_trigger(tx, store).await)
        .await
        .unwrap();
    assert_eq!(loaded, trigger);

    let pending = transaction(&mut db, async |tx| {
        enqueue_invoice_on_status(tx, store, NOW_MS, "pending", &msg_with_pdf).await
    })
    .await
    .unwrap();
    assert!(pending.is_none());

    let msg_no_pdf = base_message("key-trigger-no-pdf", Sensitivity::Standard);
    let missing_pdf = transaction(&mut db, async |tx| {
        enqueue_invoice_on_status(tx, store, NOW_MS, "paid", &msg_no_pdf).await
    })
    .await;
    assert!(matches!(missing_pdf, Err(Error::Invalid)));

    let enqueued = transaction(&mut db, async |tx| {
        enqueue_invoice_on_status(tx, store, NOW_MS, "paid", &msg_with_pdf).await
    })
    .await
    .unwrap()
    .unwrap();
    assert!(!enqueued.replayed);
    assert_eq!(enqueued.status, OutboxStatus::Pending);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn tampered_envelope_or_attachment_list_fails_payload_fingerprint_before_transport_call() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 309;
    let policy = default_policy();
    let transport = RecordingTransport::new([]);
    let consent = FixedConsent::new(Ok(ConsentDecision::Allowed));

    // Case 1: envelope field (`to_email`) altered in SQL while subject/body hashes stay valid.
    let msg_env = base_message("key-fp-envelope", Sensitivity::Standard);
    let env_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &msg_env).await
    })
    .await
    .unwrap()
    .outbox_id;
    sqlx::query("UPDATE baskrel_mail.outbox SET to_email = $2 WHERE id = $1")
        .bind(env_id)
        .bind("attacker@example.test")
        .execute(&mut db)
        .await
        .unwrap();

    // Case 2: attachment row deleted in SQL after enqueue.
    let mut msg_del = base_message("key-fp-deleted-att", Sensitivity::Standard);
    msg_del
        .attachments
        .push(MailAttachment::pdf("slip.pdf", sample_packing_slip_pdf()).unwrap());
    let del_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &msg_del).await
    })
    .await
    .unwrap()
    .outbox_id;
    sqlx::query("DELETE FROM baskrel_mail.attachments WHERE outbox_id = $1")
        .bind(del_id)
        .execute(&mut db)
        .await
        .unwrap();

    // Case 3: attachment ordering swapped in SQL after enqueue.
    let mut msg_swap = base_message("key-fp-swapped-att", Sensitivity::Standard);
    msg_swap
        .attachments
        .push(MailAttachment::new("a.txt", "text/plain", b"first".to_vec()).unwrap());
    msg_swap
        .attachments
        .push(MailAttachment::new("b.txt", "text/plain", b"second".to_vec()).unwrap());
    let swap_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &msg_swap).await
    })
    .await
    .unwrap()
    .outbox_id;
    sqlx::query(
        "UPDATE baskrel_mail.attachments
         SET position = CASE position WHEN 0 THEN 2 ELSE 0 END
         WHERE outbox_id = $1",
    )
    .bind(swap_id)
    .execute(&mut db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE baskrel_mail.attachments SET position = 1 WHERE outbox_id = $1 AND position = 2",
    )
    .bind(swap_id)
    .execute(&mut db)
    .await
    .unwrap();

    let report = process_outbox(&mut db, || NOW_MS, 10, &policy, &transport, &consent)
        .await
        .unwrap();
    assert_eq!(report.claimed, 3);
    assert_eq!(report.dead_lettered, 3);
    assert_eq!(report.sent, 0);
    assert!(transport.calls().is_empty());

    for id in [env_id, del_id, swap_id] {
        let row = transaction(&mut db, async |tx| load_outbox_item(tx, store, id).await)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, OutboxStatus::DeadLetter);

        let audits = transaction(&mut db, async |tx| list_delivery_audit(tx, store, id).await)
            .await
            .unwrap();
        assert!(
            audits
                .iter()
                .any(|entry| entry.outcome == AuditOutcome::IntegrityFailed)
        );
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn expired_lease_reclaim_dead_letters_past_max_attempts_without_dispatch() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 310;
    let policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 1_000,
        max_delay_ms: 10_000,
        lease_duration_ms: 5_000,
    };

    let mkt = marketing_message("key-poison-mkt", Sensitivity::Standard);
    let mkt_id = transaction(&mut db, async |tx| enqueue(tx, store, NOW_MS, &mkt).await)
        .await
        .unwrap()
        .outbox_id;

    let mut redacted = base_message("key-poison-redacted", Sensitivity::RedactedAudit);
    redacted.text_body = "SECRET_POISON".to_owned();
    redacted.html_body = Some("<p>SECRET_POISON</p>".to_owned());
    redacted.unsubscribe_url = Some("https://example.test/pref/SECRET_POISON".to_owned());
    let redacted_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &redacted).await
    })
    .await
    .unwrap()
    .outbox_id;

    // Simulate both rows having crashed on their final attempt with expired leases.
    sqlx::query(
        "UPDATE baskrel_mail.outbox
         SET status = 'in_flight',
             attempts = $1,
             lease_token = 3,
             lease_expires_at_ms = $2
         WHERE id IN ($3, $4)",
    )
    .bind(policy.max_attempts as i32)
    .bind(NOW_MS)
    .bind(mkt_id)
    .bind(redacted_id)
    .execute(&mut db)
    .await
    .unwrap();

    let transport = RecordingTransport::new([]);
    let consent = FixedConsent::new(Ok(ConsentDecision::Allowed));
    let report = process_outbox(&mut db, || NOW_MS, 10, &policy, &transport, &consent)
        .await
        .unwrap();
    assert_eq!(report.claimed, 2);
    assert_eq!(report.dead_lettered, 2);
    assert_eq!(report.sent, 0);
    assert_eq!(consent.call_count(), 0);
    assert!(transport.calls().is_empty());

    for id in [mkt_id, redacted_id] {
        let row = transaction(&mut db, async |tx| load_outbox_item(tx, store, id).await)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, OutboxStatus::DeadLetter);
        assert_eq!(
            row.last_error_code.as_deref(),
            Some("max_attempts_exceeded")
        );

        let audits = transaction(&mut db, async |tx| list_delivery_audit(tx, store, id).await)
            .await
            .unwrap();
        assert!(audits.iter().any(|entry| {
            entry.outcome == AuditOutcome::DeadLetter
                && entry.error_code.as_deref() == Some("max_attempts_exceeded")
        }));
    }

    let redacted_row = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, redacted_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(redacted_row.subject, "[redacted]");
    assert!(redacted_row.text_body.is_none());
    assert!(redacted_row.html_body.is_none());
    assert!(redacted_row.unsubscribe_url.is_none());
    assert!(redacted_row.scrubbed_at_ms.is_some());
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn redacted_audit_sanitizes_provider_ids_and_codes_and_standard_handles_nul_and_long_ids() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 311;
    let policy = RetryPolicy {
        max_attempts: 2,
        base_delay_ms: 1_000,
        max_delay_ms: 10_000,
        lease_duration_ms: 30_000,
    };

    let sent_redacted = base_message("key-c2-sent", Sensitivity::RedactedAudit);
    let retry_redacted = base_message("key-c2-retry", Sensitivity::RedactedAudit);
    let unc_redacted = base_message("key-c2-unc", Sensitivity::RedactedAudit);
    let dead_redacted = base_message("key-c2-dead", Sensitivity::RedactedAudit);
    let supp_redacted = marketing_message("key-c2-supp", Sensitivity::RedactedAudit);
    let std_nul_long = base_message("key-c2-std-long", Sensitivity::Standard);

    let sent_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &sent_redacted).await
    })
    .await
    .unwrap()
    .outbox_id;
    let retry_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &retry_redacted).await
    })
    .await
    .unwrap()
    .outbox_id;
    let unc_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &unc_redacted).await
    })
    .await
    .unwrap()
    .outbox_id;
    let dead_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &dead_redacted).await
    })
    .await
    .unwrap()
    .outbox_id;
    let supp_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &supp_redacted).await
    })
    .await
    .unwrap()
    .outbox_id;
    let std_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &std_nul_long).await
    })
    .await
    .unwrap()
    .outbox_id;

    let long_id = format!("id\0-{}", "x".repeat(500));
    let transport = RecordingTransport::new([
        Ok(DeliveryReceipt {
            provider_message_id: "PROVIDER_RECEIPT_SECRET".to_owned(),
            accepted_ms: NOW_MS + 1,
        }),
        Err(TransportError::Transient {
            code: "SMTP_TRANSIENT_SECRET".to_owned(),
            retry_after_ms: None,
        }),
        Err(TransportError::Uncertain {
            code: "SMTP_UNCERTAIN_SECRET".to_owned(),
        }),
        Err(TransportError::Permanent {
            code: "SMTP_PERM_SECRET".to_owned(),
        }),
        Ok(DeliveryReceipt {
            provider_message_id: long_id,
            accepted_ms: NOW_MS + 2,
        }),
    ]);
    let consent = FixedConsent::new(Ok(ConsentDecision::Denied {
        reason: "CONSENT_REASON_SECRET".to_owned(),
    }));

    let report = process_outbox(&mut db, || NOW_MS, 10, &policy, &transport, &consent)
        .await
        .unwrap();
    assert_eq!(
        (
            report.sent,
            report.retried,
            report.dead_lettered,
            report.suppressed
        ),
        (2, 2, 1, 1)
    );

    let unc_row = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, unc_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        unc_row.last_error_code.as_deref(),
        Some("transport_uncertain")
    );

    let sent_row = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, sent_id).await
    })
    .await
    .unwrap()
    .unwrap();
    let hashed_id = sent_row.provider_message_id.as_deref().unwrap();
    assert!(hashed_id.starts_with("sha256:"));
    assert_eq!(hashed_id.len(), 7 + 64);

    let retry_row = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, retry_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        retry_row.last_error_code.as_deref(),
        Some("transport_transient")
    );

    let dead_row = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, dead_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        dead_row.last_error_code.as_deref(),
        Some("transport_permanent")
    );

    let supp_row = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, supp_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(supp_row.last_error_code.as_deref(), Some("consent_denied"));

    let std_row = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, std_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(std_row.status, OutboxStatus::Sent);
    let cleaned_std_id = std_row.provider_message_id.as_deref().unwrap();
    assert_eq!(cleaned_std_id.len(), 256);
    assert!(!cleaned_std_id.contains('\0'));
    assert!(cleaned_std_id.starts_with("id-xxx"));

    // Verify metadata-only Debug on OutboxRecord and DeliveryAuditEntry.
    let audits = transaction(&mut db, async |tx| {
        list_delivery_audit(tx, store, std_id).await
    })
    .await
    .unwrap();
    let rec_dbg = format!("{std_row:?}");
    let aud_dbg = format!("{:?}", audits[0]);
    for leak in [
        "buyer@example.test",
        "orders@example.test",
        "Invoice 1042",
        "key-c2-std-long",
    ] {
        assert!(
            !rec_dbg.contains(leak),
            "OutboxRecord debug leaked {leak}: {rec_dbg}"
        );
        assert!(
            !aud_dbg.contains(leak),
            "DeliveryAuditEntry debug leaked {leak}: {aud_dbg}"
        );
    }

    for secret in [
        "PROVIDER_RECEIPT_SECRET",
        "SMTP_TRANSIENT_SECRET",
        "SMTP_UNCERTAIN_SECRET",
        "SMTP_PERM_SECRET",
        "CONSENT_REASON_SECRET",
    ] {
        let pattern = format!("%{secret}%");
        let leaked_outbox: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM baskrel_mail.outbox WHERE store = $1 AND row_to_json(outbox)::text LIKE $2)",
        )
        .bind(store as i64)
        .bind(&pattern)
        .fetch_one(&mut db)
        .await
        .unwrap();
        let leaked_audit: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM baskrel_mail.delivery_audit WHERE store = $1 AND row_to_json(delivery_audit)::text LIKE $2)",
        )
        .bind(store as i64)
        .bind(&pattern)
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert!(!leaked_outbox, "secret {secret} leaked in outbox");
        assert!(!leaked_audit, "secret {secret} leaked in delivery_audit");
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn corrupted_sensitivity_integrity_failure_scrubs_outbox_attachment_and_blocks_requeue() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 312;
    let mut msg = base_message("key-c3-corrupt", Sensitivity::RedactedAudit);
    msg.subject = "PRIVATE_SUBJECT_C3".to_owned();
    msg.text_body = "PRIVATE_BODY_C3".to_owned();
    msg.html_body = Some("<p>PRIVATE_HTML_C3</p>".to_owned());
    msg.unsubscribe_url = Some("https://example.test/c3/PRIVATE_URL_C3".to_owned());
    msg.attachments.push(
        MailAttachment::new(
            "PRIVATE_FILE_C3.txt",
            "text/plain",
            b"PRIVATE_ATT_C3".to_vec(),
        )
        .unwrap(),
    );

    let outbox_id = transaction(&mut db, async |tx| enqueue(tx, store, NOW_MS, &msg).await)
        .await
        .unwrap()
        .outbox_id;

    // Flip sensitivity to 'standard' in SQL; payload_fingerprint check must fail and still scrub everything.
    sqlx::query("UPDATE baskrel_mail.outbox SET sensitivity = 'standard' WHERE id = $1")
        .bind(outbox_id)
        .execute(&mut db)
        .await
        .unwrap();

    let transport = RecordingTransport::new([]);
    let consent = FixedConsent::new(Ok(ConsentDecision::Allowed));
    let report = process_outbox(
        &mut db,
        || NOW_MS,
        10,
        &default_policy(),
        &transport,
        &consent,
    )
    .await
    .unwrap();
    assert_eq!(report.dead_lettered, 1);
    assert!(transport.calls().is_empty());

    let row = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, outbox_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(row.subject, "[redacted]");
    assert!(row.text_body.is_none());
    assert!(row.html_body.is_none());
    assert!(row.unsubscribe_url.is_none());
    assert!(row.scrubbed_at_ms.is_some());
    assert_eq!(row.last_error_code.as_deref(), Some("integrity_failed"));

    let (filename, content, att_scrubbed): (String, Option<Vec<u8>>, Option<i64>) = sqlx::query_as(
        "SELECT filename, content, scrubbed_at_ms FROM baskrel_mail.attachments WHERE outbox_id = $1",
    )
    .bind(outbox_id)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(filename, "redacted-attachment-0");
    assert!(content.is_none());
    assert!(att_scrubbed.is_some());

    let previews: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT subject_preview FROM baskrel_mail.delivery_audit WHERE outbox_id = $1",
    )
    .bind(outbox_id)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert!(previews.into_iter().all(|p| p.is_none()));

    let requeue = transaction(&mut db, async |tx| {
        requeue_dead_letter(tx, store, outbox_id, NOW_MS + 1000).await
    })
    .await;
    assert!(matches!(requeue, Err(Error::Invalid)));

    // Unscrubbed standard dead_letter with a recorded integrity_failed audit event must also be rejected.
    let std_msg = base_message("key-c3-std-unscrubbed", Sensitivity::Standard);
    let std_id = transaction(&mut db, async |tx| {
        enqueue(tx, store, NOW_MS, &std_msg).await
    })
    .await
    .unwrap()
    .outbox_id;
    sqlx::query("UPDATE baskrel_mail.outbox SET status = 'dead_letter' WHERE id = $1")
        .bind(std_id)
        .execute(&mut db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO baskrel_mail.delivery_audit (
             store, outbox_id, attempt, event_key, category, sensitivity, outcome,
             recipient, subject_sha256, body_sha256, subject_preview,
             attachment_count, attachment_sha256s, provider_message_id, error_code,
             occurred_at_ms
         )
         SELECT store, id, 1, event_key, category, sensitivity, 'integrity_failed',
                to_email, subject_sha256, body_sha256, NULL,
                0, '[]'::jsonb, NULL, 'integrity_failed', $2
         FROM baskrel_mail.outbox
         WHERE id = $1",
    )
    .bind(std_id)
    .bind(NOW_MS + 10)
    .execute(&mut db)
    .await
    .unwrap();
    let requeue_std = transaction(&mut db, async |tx| {
        requeue_dead_letter(tx, store, std_id, NOW_MS + 1000).await
    })
    .await;
    assert!(matches!(requeue_std, Err(Error::Invalid)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn advancing_clock_gives_fresh_lease_and_failure_time_backoff() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 313;
    let policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 2_000,
        max_delay_ms: 10_000,
        lease_duration_ms: 5_000,
    };

    let msg1 = base_message("key-clock-1", Sensitivity::Standard);
    let msg2 = base_message("key-clock-2", Sensitivity::Standard);
    let id1 = transaction(&mut db, async |tx| enqueue(tx, store, NOW_MS, &msg1).await)
        .await
        .unwrap()
        .outbox_id;
    let id2 = transaction(&mut db, async |tx| enqueue(tx, store, NOW_MS, &msg2).await)
        .await
        .unwrap()
        .outbox_id;

    let clock = Arc::new(AtomicI64::new(NOW_MS));
    struct AdvancingTransport {
        clock: Arc<AtomicI64>,
        calls: Arc<AtomicUsize>,
    }
    impl MailTransport for AdvancingTransport {
        async fn send(&self, message: &DispatchMessage) -> Result<DeliveryReceipt, TransportError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                // First delivery exceeds initial 5s lease duration.
                self.clock.fetch_add(12_000, Ordering::SeqCst);
                Err(TransportError::Transient {
                    code: "slow_fail".to_owned(),
                    retry_after_ms: None,
                })
            } else {
                Ok(DeliveryReceipt {
                    provider_message_id: format!("adv-{}", message.outbox_id),
                    accepted_ms: self.clock.load(Ordering::SeqCst),
                })
            }
        }
    }

    let transport = AdvancingTransport {
        clock: clock.clone(),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let consent = FixedConsent::new(Ok(ConsentDecision::Allowed));
    let report = process_outbox(
        &mut db,
        || clock.load(Ordering::SeqCst),
        2,
        &policy,
        &transport,
        &consent,
    )
    .await
    .unwrap();
    assert_eq!((report.claimed, report.retried, report.sent), (2, 1, 1));

    let row1 = transaction(&mut db, async |tx| load_outbox_item(tx, store, id1).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row1.available_at_ms, NOW_MS + 12_000 + 2_000);

    let row2 = transaction(&mut db, async |tx| load_outbox_item(tx, store, id2).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row2.status, OutboxStatus::Sent);
    assert_eq!(row2.updated_at_ms, NOW_MS + 12_000);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn marketing_consent_stall_past_lease_prevents_transport_send() {
    let (_guard, mut db1) = isolated_connection().await;
    let mut db2 = connection().await;
    let store = 314;
    let policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 1_000,
        max_delay_ms: 10_000,
        lease_duration_ms: 5_000,
    };

    let msg = marketing_message("key-i2-race", Sensitivity::Standard);
    let outbox_id = transaction(&mut db1, async |tx| enqueue(tx, store, NOW_MS, &msg).await)
        .await
        .unwrap()
        .outbox_id;

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    struct StallingAllowedConsent {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }
    impl ConsentChecker for StallingAllowedConsent {
        async fn check_marketing_consent(
            &self,
            _store: u64,
            _consent_subject: &str,
            _recipient_email: &str,
            _event_key: &str,
        ) -> Result<ConsentDecision, ConsentError> {
            self.entered.notify_one();
            self.release.notified().await;
            Ok(ConsentDecision::Allowed)
        }
    }

    let stalled_consent = StallingAllowedConsent {
        entered: entered.clone(),
        release: release.clone(),
    };
    let worker_a_clock = Arc::new(AtomicI64::new(NOW_MS));
    let worker_a_transport = RecordingTransport::new([]);
    let worker_b_transport = RecordingTransport::new([]);
    let worker_b_consent = FixedConsent::new(Ok(ConsentDecision::Denied {
        reason: "revoked_during_stall".to_owned(),
    }));

    let clock_for_reclaim = worker_a_clock.clone();
    let reclaim = async {
        entered.notified().await;
        clock_for_reclaim.store(NOW_MS + 5_000, Ordering::SeqCst);
        let b_report = process_outbox(
            &mut db2,
            || NOW_MS + 5_000,
            10,
            &policy,
            &worker_b_transport,
            &worker_b_consent,
        )
        .await
        .unwrap();
        assert_eq!(b_report.suppressed, 1);
        release.notify_one();
    };

    let (a_report, ()) = tokio::join!(
        process_outbox(
            &mut db1,
            || worker_a_clock.load(Ordering::SeqCst),
            1,
            &policy,
            &worker_a_transport,
            &stalled_consent,
        ),
        reclaim,
    );
    let a_report = a_report.unwrap();
    assert_eq!(a_report.lease_lost, 1);
    assert_eq!(a_report.sent, 0);
    assert!(worker_a_transport.calls().is_empty());

    let row = transaction(&mut db1, async |tx| {
        load_outbox_item(tx, store, outbox_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(row.status, OutboxStatus::Suppressed);
    assert_eq!(row.last_error_code.as_deref(), Some("revoked_during_stall"));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn worker_detects_raw_sql_begin_transaction_without_disturbing_caller_writes() {
    let (_guard, mut db) = isolated_connection().await;
    let transport = RecordingTransport::new([]);
    let consent = FixedConsent::new(Ok(ConsentDecision::Allowed));

    sqlx::raw_sql(
        "BEGIN; CREATE TEMP TABLE t_tx_guard (id integer); INSERT INTO t_tx_guard VALUES (42);",
    )
    .execute(&mut db)
    .await
    .unwrap();

    let res = process_outbox(
        &mut db,
        || NOW_MS,
        10,
        &default_policy(),
        &transport,
        &consent,
    )
    .await;
    assert!(matches!(res, Err(Error::ActiveTransaction)));

    let value: i32 = sqlx::query_scalar("SELECT id FROM t_tx_guard")
        .fetch_one(&mut db)
        .await
        .unwrap();
    assert_eq!(value, 42);

    sqlx::raw_sql("ROLLBACK").execute(&mut db).await.unwrap();
    let table_exists: bool =
        sqlx::query_scalar("SELECT to_regclass('pg_temp.t_tx_guard') IS NOT NULL")
            .fetch_one(&mut db)
            .await
            .unwrap();
    assert!(!table_exists);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn mixed_case_pdf_mime_type_normalizes_on_enqueue_and_delivers_cleanly() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 315;
    let trigger = InvoiceDispatchTrigger::OnOrderStatuses {
        statuses: BTreeSet::from(["paid".to_owned()]),
    };
    transaction(&mut db, async |tx| {
        set_invoice_trigger(tx, store, 99, NOW_MS, &trigger).await
    })
    .await
    .unwrap();

    let mut msg = base_message("key-i8-mixed-mime", Sensitivity::Standard);
    let mut att = MailAttachment::pdf("invoice.pdf", sample_packing_slip_pdf()).unwrap();
    att.content_type = "Application/PDF".to_owned();
    msg.attachments.push(att);

    let receipt = transaction(&mut db, async |tx| {
        enqueue_invoice_on_status(tx, store, NOW_MS, "paid", &msg).await
    })
    .await
    .unwrap()
    .unwrap();

    let stored_mime: String = sqlx::query_scalar(
        "SELECT content_type FROM baskrel_mail.attachments WHERE outbox_id = $1",
    )
    .bind(receipt.outbox_id)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(stored_mime, "application/pdf");

    let transport = RecordingTransport::new([]);
    let consent = FixedConsent::new(Ok(ConsentDecision::Allowed));
    let report = process_outbox(
        &mut db,
        || NOW_MS,
        10,
        &default_policy(),
        &transport,
        &consent,
    )
    .await
    .unwrap();
    assert_eq!(report.sent, 1);
    assert_eq!(report.dead_lettered, 0);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn expired_final_attempt_corrupted_sensitivity_scrubs_before_max_attempts() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 316;
    let policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 1_000,
        max_delay_ms: 10_000,
        lease_duration_ms: 5_000,
    };

    let mut msg = base_message("key-c3-expired-final", Sensitivity::RedactedAudit);
    msg.subject = "PRIVATE_SUBJECT_C3_EXP".to_owned();
    msg.text_body = "PRIVATE_BODY_C3_EXP".to_owned();
    msg.html_body = Some("<p>PRIVATE_HTML_C3_EXP</p>".to_owned());
    msg.unsubscribe_url = Some("https://example.test/c3/PRIVATE_URL_C3_EXP".to_owned());
    msg.attachments.push(
        MailAttachment::new(
            "PRIVATE_FILE_C3_EXP.txt",
            "text/plain",
            b"PRIVATE_ATT_C3_EXP".to_vec(),
        )
        .unwrap(),
    );

    let outbox_id = transaction(&mut db, async |tx| enqueue(tx, store, NOW_MS, &msg).await)
        .await
        .unwrap()
        .outbox_id;

    sqlx::query(
        "UPDATE baskrel_mail.outbox
         SET sensitivity = 'standard',
             status = 'in_flight',
             attempts = $2,
             lease_token = 3,
             lease_expires_at_ms = $3
         WHERE id = $1",
    )
    .bind(outbox_id)
    .bind(policy.max_attempts as i32)
    .bind(NOW_MS)
    .execute(&mut db)
    .await
    .unwrap();

    let transport = RecordingTransport::new([]);
    let consent = FixedConsent::new(Ok(ConsentDecision::Allowed));
    let report = process_outbox(&mut db, || NOW_MS, 10, &policy, &transport, &consent)
        .await
        .unwrap();
    assert_eq!(
        (report.claimed, report.dead_lettered, report.sent),
        (1, 1, 0)
    );
    assert!(transport.calls().is_empty());

    let row = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, outbox_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(row.status, OutboxStatus::DeadLetter);
    assert_eq!(row.last_error_code.as_deref(), Some("integrity_failed"));
    assert_eq!(row.subject, "[redacted]");
    assert!(row.text_body.is_none());
    assert!(row.html_body.is_none());
    assert!(row.unsubscribe_url.is_none());
    assert!(row.scrubbed_at_ms.is_some());

    let (filename, content, att_scrubbed): (String, Option<Vec<u8>>, Option<i64>) = sqlx::query_as(
        "SELECT filename, content, scrubbed_at_ms FROM baskrel_mail.attachments WHERE outbox_id = $1",
    )
    .bind(outbox_id)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(filename, "redacted-attachment-0");
    assert!(content.is_none());
    assert!(att_scrubbed.is_some());

    let audits = transaction(&mut db, async |tx| {
        list_delivery_audit(tx, store, outbox_id).await
    })
    .await
    .unwrap();
    assert!(
        audits
            .iter()
            .any(|entry| entry.outcome == AuditOutcome::IntegrityFailed)
    );
    assert!(audits.iter().all(|entry| entry.subject_preview.is_none()));

    let requeue = transaction(&mut db, async |tx| {
        requeue_dead_letter(tx, store, outbox_id, NOW_MS + 1000).await
    })
    .await;
    assert!(matches!(requeue, Err(Error::Invalid)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn marketing_lease_renewal_delayed_by_row_lock_past_new_expiry_abandons_without_send() {
    let (_guard, mut db_worker) = isolated_connection().await;
    let db_url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let store = 317;
    let policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 1_000,
        max_delay_ms: 10_000,
        lease_duration_ms: 5_000,
    };

    let msg = marketing_message("key-i2-post-renew-lock", Sensitivity::Standard);
    let outbox_id = transaction(&mut db_worker, async |tx| {
        enqueue(tx, store, NOW_MS, &msg).await
    })
    .await
    .unwrap()
    .outbox_id;

    let clock = Arc::new(AtomicI64::new(NOW_MS));
    let clock_calls = Arc::new(AtomicUsize::new(0));
    let (pre_renew_tx, pre_renew_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (lock_tx, lock_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let consent = FixedConsent::new(Ok(ConsentDecision::Allowed));
    let transport = RecordingTransport::new([]);
    let clock_for_holder = clock.clone();

    let holder_thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let mut db_lock = PgConnection::connect(&db_url).await.unwrap();
            let mut db_obs = PgConnection::connect(&db_url).await.unwrap();
            pre_renew_rx
                .recv_timeout(std::time::Duration::from_secs(15))
                .unwrap();
            let mut tx = db_lock.begin().await.unwrap();
            let locked_id: i64 =
                sqlx::query_scalar("SELECT id FROM baskrel_mail.outbox WHERE id = $1 FOR UPDATE")
                    .bind(outbox_id)
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
            assert_eq!(locked_id, outbox_id);
            lock_tx.send(()).unwrap();

            let mut saw_lock_wait = false;
            for _ in 0..1000 {
                let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS(
                         SELECT 1 FROM pg_stat_activity
                         WHERE pid <> pg_backend_pid()
                           AND state = 'active'
                           AND wait_event_type = 'Lock'
                           AND query LIKE '%SET lease_expires_at_ms%'
                     )",
                )
                .fetch_one(&mut db_obs)
                .await
                .unwrap();
                if waiting {
                    saw_lock_wait = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            // Advance clock past the renewal's new_expiry (NOW_MS + 5_000) before releasing the row lock.
            clock_for_holder.store(NOW_MS + 5_000, Ordering::SeqCst);
            tx.rollback().await.unwrap();
            assert!(saw_lock_wait, "expected renew_lease to block on row lock");
        });
    });

    let worker_clock = clock.clone();
    let worker_calls = clock_calls.clone();
    let now_fn = || {
        let step = worker_calls.fetch_add(1, Ordering::SeqCst);
        if step == 1 {
            // Pause just before renew_lease until holder_thread holds FOR UPDATE.
            pre_renew_tx.send(()).unwrap();
            lock_rx
                .recv_timeout(std::time::Duration::from_secs(15))
                .unwrap();
        }
        worker_clock.load(Ordering::SeqCst)
    };

    let report = process_outbox(&mut db_worker, now_fn, 1, &policy, &transport, &consent)
        .await
        .unwrap();
    holder_thread.join().unwrap();
    assert_eq!((report.claimed, report.lease_lost, report.sent), (1, 1, 0));
    assert!(transport.calls().is_empty());

    let (status, lease_expires_at_ms): (String, Option<i64>) =
        sqlx::query_as("SELECT status, lease_expires_at_ms FROM baskrel_mail.outbox WHERE id = $1")
            .bind(outbox_id)
            .fetch_one(&mut db_worker)
            .await
            .unwrap();
    assert_eq!(status, OutboxStatus::InFlight.as_str());
    assert_eq!(lease_expires_at_ms, Some(NOW_MS + 5_000));

    let audits = transaction(&mut db_worker, async |tx| {
        list_delivery_audit(tx, store, outbox_id).await
    })
    .await
    .unwrap();
    assert!(
        audits
            .iter()
            .any(|entry| entry.outcome == AuditOutcome::LeaseLost)
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn standard_provider_integrity_failed_error_code_allows_requeue_and_redelivery() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 318;
    let policy = default_policy();
    let msg = base_message("key-n1-provider-code", Sensitivity::Standard);
    let outbox_id = transaction(&mut db, async |tx| enqueue(tx, store, NOW_MS, &msg).await)
        .await
        .unwrap()
        .outbox_id;

    let transport = RecordingTransport::new([
        Err(TransportError::Permanent {
            code: "integrity_failed".to_owned(),
        }),
        Ok(DeliveryReceipt {
            provider_message_id: "prov-n1-requeued".to_owned(),
            accepted_ms: NOW_MS + 1_000,
        }),
    ]);
    let consent = FixedConsent::new(Ok(ConsentDecision::Allowed));

    let first = process_outbox(&mut db, || NOW_MS, 10, &policy, &transport, &consent)
        .await
        .unwrap();
    assert_eq!(first.dead_lettered, 1);

    let dead = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, outbox_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(dead.status, OutboxStatus::DeadLetter);
    assert_eq!(dead.last_error_code.as_deref(), Some("integrity_failed"));
    assert!(dead.scrubbed_at_ms.is_none());

    transaction(&mut db, async |tx| {
        requeue_dead_letter(tx, store, outbox_id, NOW_MS + 500).await
    })
    .await
    .unwrap();

    let second = process_outbox(&mut db, || NOW_MS + 500, 10, &policy, &transport, &consent)
        .await
        .unwrap();
    assert_eq!(second.sent, 1);

    let sent = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, outbox_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(sent.status, OutboxStatus::Sent);
    assert_eq!(
        sent.provider_message_id.as_deref(),
        Some("prov-n1-requeued")
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn marketing_consent_check_runs_after_lease_renewal_and_suppresses_send() {
    use sqlx::PgPool;

    struct LeaseInspectingDenyConsent {
        pool: PgPool,
        outbox_id: i64,
        pre_renew_expiry_ms: i64,
        observed_expiry_ms: AtomicI64,
    }

    impl ConsentChecker for LeaseInspectingDenyConsent {
        async fn check_marketing_consent(
            &self,
            _store: u64,
            _consent_subject: &str,
            _recipient_email: &str,
            _event_key: &str,
        ) -> Result<ConsentDecision, ConsentError> {
            let expiry: i64 = sqlx::query_scalar(
                "SELECT lease_expires_at_ms FROM baskrel_mail.outbox WHERE id = $1",
            )
            .bind(self.outbox_id)
            .fetch_one(&self.pool)
            .await
            .unwrap();
            self.observed_expiry_ms.store(expiry, Ordering::SeqCst);
            assert!(
                expiry > self.pre_renew_expiry_ms,
                "consent check ran before renew_lease: observed={expiry} pre={}",
                self.pre_renew_expiry_ms
            );
            Ok(ConsentDecision::Denied {
                reason: "unsubscribed_during_renew".to_owned(),
            })
        }
    }

    let (_guard, mut db) = isolated_connection().await;
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let pool = PgPool::connect(&url).await.unwrap();
    let store = 319;
    let policy = RetryPolicy {
        lease_duration_ms: 10_000,
        ..default_policy()
    };
    let mut msg = base_message("key-i6-post-renew", Sensitivity::Standard);
    msg.category = MailCategory::Marketing;
    msg.consent_subject = Some("cust:i6".to_owned());
    msg.unsubscribe_url = Some("https://shop.example/unsub?t=i6".to_owned());

    let outbox_id = transaction(&mut db, async |tx| enqueue(tx, store, NOW_MS, &msg).await)
        .await
        .unwrap()
        .outbox_id;

    let clock_step = AtomicI64::new(0);
    let now_fn = || match clock_step.fetch_add(1, Ordering::SeqCst) {
        0 => NOW_MS,         // claim_now_ms -> lease expires at NOW_MS + 10_000
        1 => NOW_MS + 2_000, // pre_renew_now -> renews to NOW_MS + 12_000
        _ => NOW_MS + 2_500, // post_renew_now and commit_now_ms
    };
    let consent = LeaseInspectingDenyConsent {
        pool: pool.clone(),
        outbox_id,
        pre_renew_expiry_ms: NOW_MS + 10_000,
        observed_expiry_ms: AtomicI64::new(0),
    };
    let transport = RecordingTransport::new([]);

    let report = process_outbox(&mut db, now_fn, 1, &policy, &transport, &consent)
        .await
        .unwrap();
    assert_eq!(report.claimed, 1);
    assert_eq!(report.suppressed, 1);
    assert_eq!(report.sent, 0);
    assert!(transport.calls().is_empty());
    assert_eq!(
        consent.observed_expiry_ms.load(Ordering::SeqCst),
        NOW_MS + 12_000
    );

    let row = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, outbox_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(row.status, OutboxStatus::Suppressed);
    assert_eq!(
        row.last_error_code.as_deref(),
        Some("unsubscribed_during_renew")
    );
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn worker_persists_provider_accepted_at_and_enforces_status_check() {
    struct FixedAcceptedTransport {
        accepted_ms: i64,
        done: Arc<std::sync::atomic::AtomicBool>,
        perm_fail: bool,
    }
    impl MailTransport for FixedAcceptedTransport {
        async fn send(
            &self,
            _message: &DispatchMessage,
        ) -> Result<DeliveryReceipt, TransportError> {
            self.done.store(true, Ordering::SeqCst);
            if self.perm_fail {
                Err(TransportError::Permanent {
                    code: "bounce".into(),
                })
            } else {
                Ok(DeliveryReceipt {
                    provider_message_id: "msg-r4-mail".into(),
                    accepted_ms: self.accepted_ms,
                })
            }
        }
    }

    let (_guard, mut db) = isolated_connection().await;
    let store = 99;
    let sent_msg = base_message("r4-sent", Sensitivity::Standard);
    let dead_msg = base_message("r4-dead", Sensitivity::Standard);
    let sent_id = transaction(&mut db, async |tx| enqueue(tx, store, 900, &sent_msg).await)
        .await
        .unwrap()
        .outbox_id;
    let dead_id = transaction(&mut db, async |tx| enqueue(tx, store, 900, &dead_msg).await)
        .await
        .unwrap()
        .outbox_id;

    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let send_transport = FixedAcceptedTransport {
        accepted_ms: 1_000,
        done: done.clone(),
        perm_fail: false,
    };
    let policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 1_000,
        max_delay_ms: 10_000,
        lease_duration_ms: 10_000,
    };
    let report = process_outbox(
        &mut db,
        || {
            if done.load(Ordering::SeqCst) {
                1_500
            } else {
                1_000
            }
        },
        1,
        &policy,
        &send_transport,
        &baskrel_mail::DenyAllMarketingConsent,
    )
    .await
    .unwrap();
    assert_eq!(report.sent, 1);

    let sent_row = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, sent_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(sent_row.status, OutboxStatus::Sent);
    assert_eq!(sent_row.provider_accepted_at_ms, Some(1_000));
    assert_eq!(sent_row.updated_at_ms, 1_500);

    let fail_transport = FixedAcceptedTransport {
        accepted_ms: 1_000,
        done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        perm_fail: true,
    };
    let dead_report = process_outbox(
        &mut db,
        || 1_200,
        1,
        &policy,
        &fail_transport,
        &baskrel_mail::DenyAllMarketingConsent,
    )
    .await
    .unwrap();
    assert_eq!(dead_report.dead_lettered, 1);
    let dead_row = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, dead_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(dead_row.status, OutboxStatus::DeadLetter);
    assert_eq!(dead_row.provider_accepted_at_ms, None);

    // CHECK constraint forbids non-NULL provider_accepted_at_ms on non-sent rows,
    // forbids negative values, and allows NULL on legacy pre-0002 'sent' rows.
    assert!(
        sqlx::query("UPDATE baskrel_mail.outbox SET provider_accepted_at_ms = 100 WHERE id = $1")
            .bind(dead_id)
            .execute(&mut db)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("UPDATE baskrel_mail.outbox SET provider_accepted_at_ms = -1 WHERE id = $1")
            .bind(sent_id)
            .execute(&mut db)
            .await
            .is_err()
    );
    sqlx::query("UPDATE baskrel_mail.outbox SET provider_accepted_at_ms = NULL WHERE id = $1")
        .bind(sent_id)
        .execute(&mut db)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn negative_provider_accepted_ms_commits_sent_scrubs_redacted_and_never_redelivers() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 320;
    let policy = default_policy();

    let mut msg = base_message("key-n5-neg-accepted", Sensitivity::RedactedAudit);
    msg.subject = "Sensitive neg accepted".to_owned();
    msg.text_body = "Plain SECRET_NEG_ACCEPTED".to_owned();
    msg.html_body = Some("<p>HTML SECRET_NEG_ACCEPTED</p>".to_owned());
    msg.unsubscribe_url = Some("https://example.test/unsub/SECRET_NEG_ACCEPTED".to_owned());
    msg.attachments.push(
        MailAttachment::new(
            "secret-neg.txt",
            "text/plain",
            b"Attachment SECRET_NEG_ACCEPTED".to_vec(),
        )
        .unwrap(),
    );

    let outbox_id = transaction(&mut db, async |tx| enqueue(tx, store, NOW_MS, &msg).await)
        .await
        .unwrap()
        .outbox_id;

    let transport = RecordingTransport::new([Ok(DeliveryReceipt {
        provider_message_id: "msg-neg".into(),
        accepted_ms: -1,
    })]);
    let consent = FixedConsent::new(Ok(ConsentDecision::Allowed));

    let first = process_outbox(&mut db, || NOW_MS, 10, &policy, &transport, &consent)
        .await
        .unwrap();
    assert_eq!(first.claimed, 1);
    assert_eq!(first.sent, 1);
    assert_eq!(transport.calls().len(), 1);

    let record = transaction(&mut db, async |tx| {
        load_outbox_item(tx, store, outbox_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(record.status, OutboxStatus::Sent);
    assert_eq!(record.provider_accepted_at_ms, None);
    assert_eq!(record.subject, "[redacted]");
    assert!(record.text_body.is_none());
    assert!(record.html_body.is_none());
    assert!(record.unsubscribe_url.is_none());
    assert!(record.scrubbed_at_ms.is_some());

    let (att_filename, att_content, att_scrubbed): (String, Option<Vec<u8>>, Option<i64>) =
        sqlx::query_as(
            "SELECT filename, content, scrubbed_at_ms FROM baskrel_mail.attachments WHERE outbox_id = $1",
        )
        .bind(outbox_id)
        .fetch_one(&mut db)
        .await
        .unwrap();
    assert_eq!(att_filename, "redacted-attachment-0");
    assert!(att_content.is_none());
    assert!(att_scrubbed.is_some());

    let retry = process_outbox(
        &mut db,
        || NOW_MS + policy.lease_duration_ms + 1_000,
        10,
        &policy,
        &transport,
        &consent,
    )
    .await
    .unwrap();
    assert_eq!(retry.claimed, 0);
    assert_eq!(retry.sent, 0);
    assert_eq!(transport.calls().len(), 1);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn unchecked_workers_skip_guarded_mail_and_checked_workers_renew_before_deciding() {
    use baskrel_mail_postgres::{enqueue_guarded_digest, worker::process_outbox_checked};
    let (_guard, mut db) = isolated_connection().await;
    let mut observer = connection().await;
    let mut tx = db.begin().await.unwrap();
    let protected = base_message("protected", Sensitivity::Standard);
    let receipt = enqueue_guarded_digest(&mut tx, 19, NOW_MS, &protected)
        .await
        .unwrap();
    let retry = enqueue_guarded_digest(&mut tx, 19, NOW_MS, &protected)
        .await
        .unwrap();
    assert!(retry.replayed && retry.outbox_id == receipt.outbox_id);
    let ordinary = enqueue(
        &mut tx,
        19,
        NOW_MS,
        &base_message("ordinary", Sensitivity::Standard),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let transport = RecordingTransport::new([]);
    let consent = FixedConsent::new(Ok(ConsentDecision::Allowed));
    let policy = default_policy();
    let pass = process_outbox(&mut db, || NOW_MS, 2, &policy, &transport, &consent)
        .await
        .unwrap();
    assert_eq!((pass.claimed, pass.sent), (1, 1));
    assert_eq!(transport.calls()[0].outbox_id, ordinary.outbox_id);
    let mut now = NOW_MS;
    let pass = process_outbox_checked(&mut db, || {now += 1; now}, 1, &policy, &transport, &consent, async |store, id| {
        assert_eq!((store, id), (19, receipt.outbox_id));
        let expiry: i64 = sqlx::query_scalar("SELECT lease_expires_at_ms FROM baskrel_mail.outbox WHERE id=$1 AND status='in_flight'")
            .bind(id).fetch_one(&mut observer).await?;
        assert!(expiry > NOW_MS + 1 + policy.lease_duration_ms);
        Ok(false)
    }).await.unwrap();
    assert_eq!((pass.claimed, pass.suppressed, pass.sent), (1, 1, 0));
    assert_eq!(transport.calls().len(), 1);
}
