use baskrel_mail::{
    ConsentChecker, ConsentDecision, ConsentError, DeliveryReceipt, DispatchMessage,
    MailAttachment, MailCategory, MailTransport, OutboundMessage, RetryPolicy, Sensitivity,
    TransportError,
};
use baskrel_mail_postgres::{
    Error, OutboxStatus, enqueue, export_mail_by_email, list_delivery_audit, load_outbox_item,
    migrate, scrub_mail_by_email, scrub_mail_older_than, worker::process_outbox,
};
use baskrel_postgres::transaction;
use sqlx::{Connection, PgConnection};
use tokio::sync::Mutex as AsyncMutex;

static TEST_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

async fn isolated_connection() -> (tokio::sync::MutexGuard<'static, ()>, PgConnection) {
    let guard = TEST_LOCK.lock().await;
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    migrate(&mut db).await.unwrap();
    sqlx::query(
        "TRUNCATE baskrel_mail.delivery_audit, baskrel_mail.attachments, baskrel_mail.outbox, baskrel_mail.triggers RESTART IDENTITY",
    )
    .execute(&mut db)
    .await
    .unwrap();
    (guard, db)
}

struct StubTransport {
    fail_event_key: Option<String>,
}

impl MailTransport for StubTransport {
    async fn send(&self, msg: &DispatchMessage) -> Result<DeliveryReceipt, TransportError> {
        if self.fail_event_key.as_deref() == Some(msg.message.event_key.as_str()) {
            return Err(TransportError::Permanent {
                code: "mailbox_not_found".to_owned(),
            });
        }
        Ok(DeliveryReceipt {
            provider_message_id: format!("msg-{}", msg.outbox_id),
            accepted_ms: 5_000,
        })
    }
}

struct DenyMarketingConsent;

impl ConsentChecker for DenyMarketingConsent {
    async fn check_marketing_consent(
        &self,
        _store: u64,
        _consent_subject: &str,
        _recipient_email: &str,
        _event_key: &str,
    ) -> Result<ConsentDecision, ConsentError> {
        Ok(ConsentDecision::Denied {
            reason: "unsubscribed".to_owned(),
        })
    }
}

fn tx_message(
    key: &str,
    to_email: &str,
    subject: &str,
    sensitivity: Sensitivity,
) -> OutboundMessage {
    OutboundMessage {
        idempotency_key: key.to_owned(),
        event_key: "order.receipt".to_owned(),
        category: MailCategory::Transactional,
        sensitivity,
        from_email: "orders@example.test".to_owned(),
        to_email: to_email.to_owned(),
        reply_to: Some("support@example.test".to_owned()),
        consent_subject: None,
        subject: subject.to_owned(),
        text_body: "Confidential body text".to_owned(),
        html_body: Some("<p>Confidential body text</p>".to_owned()),
        unsubscribe_url: None,
        attachments: Vec::new(),
    }
}

#[tokio::test]
#[ignore]
async fn export_and_scrub_mail_by_email_handles_terminal_redacted_audit_and_in_flight() {
    let (_guard, mut db) = isolated_connection().await;
    let store_a = 87_201;
    let store_b = 87_202;

    // 1. Enqueue 4 messages that will become terminal (sent standard + attachment,
    //    sent RedactedAudit with reply_to=alice, suppressed marketing, dead_letter)
    //    plus Bob in store_a and Alice in store_b.
    let (sent_std_id, sent_reply_to_id, suppressed_id, dead_letter_id, bob_id, other_store_id) =
        transaction::<_, Error>(&mut db, async |tx| {
            let mut m_std = tx_message(
                "alice-sent-std",
                "Alice@Example.com",
                "Receipt #101",
                Sensitivity::Standard,
            );
            m_std.attachments.push(
                MailAttachment::new(
                    "invoice-101.pdf",
                    "application/pdf",
                    b"%PDF-1.4-test".to_vec(),
                )
                .unwrap(),
            );
            let r_std = enqueue(tx, store_a, 1_000, &m_std).await?;

            let mut m_reply = tx_message(
                "alice-reply-to",
                "staff@example.test",
                "New inquiry from Alice",
                Sensitivity::RedactedAudit,
            );
            m_reply.reply_to = Some("alice@example.com".to_owned());
            let r_reply = enqueue(tx, store_a, 1_100, &m_reply).await?;

            let mut m_suppressed = tx_message(
                "alice-suppressed",
                "alice@example.com",
                "Promo offer",
                Sensitivity::Standard,
            );
            m_suppressed.category = MailCategory::Marketing;
            m_suppressed.consent_subject = Some("cust:alice".to_owned());
            m_suppressed.unsubscribe_url = Some("https://example.test/unsub/alice".to_owned());
            let r_sup = enqueue(tx, store_a, 1_200, &m_suppressed).await?;

            let mut m_dead = tx_message(
                "alice-dead",
                "alice@example.com",
                "Bounced mail",
                Sensitivity::Standard,
            );
            m_dead.event_key = "mail.bounce".to_owned();
            let r_dead = enqueue(tx, store_a, 1_300, &m_dead).await?;

            let m_bob = tx_message(
                "bob-sent",
                "bob@example.com",
                "Bob receipt",
                Sensitivity::Standard,
            );
            let r_bob = enqueue(tx, store_a, 1_400, &m_bob).await?;

            let m_other = tx_message(
                "other-store-alice",
                "alice@example.com",
                "Other store receipt",
                Sensitivity::Standard,
            );
            let r_other = enqueue(tx, store_b, 1_500, &m_other).await?;

            Ok((
                r_std.outbox_id,
                r_reply.outbox_id,
                r_sup.outbox_id,
                r_dead.outbox_id,
                r_bob.outbox_id,
                r_other.outbox_id,
            ))
        })
        .await
        .unwrap();

    // Drive all 6 messages to terminal states via the real worker.
    let report = process_outbox(
        &mut db,
        || 5_000,
        20,
        &RetryPolicy::default(),
        &StubTransport {
            fail_event_key: Some("mail.bounce".to_owned()),
        },
        &DenyMarketingConsent,
    )
    .await
    .unwrap();
    assert_eq!(report.claimed, 6);
    assert_eq!(report.sent, 4);
    assert_eq!(report.suppressed, 1);
    assert_eq!(report.dead_lettered, 1);

    // 2. Enqueue 2 non-terminal Alice messages: one pending, one in_flight.
    let (pending_id, in_flight_id) = transaction::<_, Error>(&mut db, async |tx| {
        let m_pending = tx_message(
            "alice-pending",
            "alice@example.com",
            "Pending notice",
            Sensitivity::Standard,
        );
        let r_pending = enqueue(tx, store_a, 6_000, &m_pending).await?;

        let m_inflight = tx_message(
            "alice-inflight",
            "alice@example.com",
            "In-flight notice",
            Sensitivity::Standard,
        );
        let r_inflight = enqueue(tx, store_a, 6_100, &m_inflight).await?;
        sqlx::query(
            "UPDATE baskrel_mail.outbox
             SET status = 'in_flight', lease_expires_at_ms = 99999
             WHERE store = $1 AND id = $2",
        )
        .bind(i64::try_from(store_a).unwrap())
        .bind(r_inflight.outbox_id)
        .execute(&mut **tx)
        .await?;

        Ok((r_pending.outbox_id, r_inflight.outbox_id))
    })
    .await
    .unwrap();

    transaction::<_, Error>(&mut db, async |tx| {
        // Export finds all 6 store_a messages for Alice (4 terminal + 2 non-terminal).
        let exported = export_mail_by_email(tx, store_a, "  ALICE@example.com ").await?;
        assert_eq!(exported.messages.len(), 6);
        assert_eq!(exported.delivery_audit_count, 10); // 4 terminal * 2 audits + 2 non-terminal * 1 audit

        // Redacted Debug must not leak email or subject.
        let dbg = format!("{exported:?}");
        assert!(!dbg.contains("alice@example.com"));
        assert!(!dbg.contains("Receipt #101"));

        // Scrub Alice in store_a.
        let scrub = scrub_mail_by_email(tx, store_a, "ALICE@EXAMPLE.COM", 20_000).await?;
        assert_eq!(scrub.messages_scrubbed, 4);
        assert_eq!(scrub.attachments_scrubbed, 1);
        assert_eq!(scrub.delivery_audits_scrubbed, 8);
        assert_eq!(
            scrub.retained_in_flight_outbox_ids,
            vec![pending_id, in_flight_id]
        );

        // Verify terminal rows are scrubbed (including RedactedAudit reply_to!).
        for id in [sent_std_id, sent_reply_to_id, suppressed_id, dead_letter_id] {
            let item = load_outbox_item(tx, store_a, id).await?.unwrap();
            assert_eq!(item.to_email, "[redacted]");
            assert_eq!(item.reply_to, None);
            assert_eq!(item.subject, "[redacted]");
            assert_eq!(item.text_body, None);
            assert_eq!(item.html_body, None);
            assert_eq!(item.unsubscribe_url, None);
            assert_eq!(item.scrubbed_at_ms, Some(20_000));

            let audits = list_delivery_audit(tx, store_a, id).await?;
            assert!(!audits.is_empty());
            for audit in audits {
                assert_eq!(audit.recipient, "[redacted]");
                assert_eq!(audit.subject_preview, None);
            }
        }

        // Verify attachment was scrubbed.
        let (filename, has_content, att_scrubbed): (String, bool, Option<i64>) = sqlx::query_as(
            "SELECT filename, content IS NOT NULL, scrubbed_at_ms
             FROM baskrel_mail.attachments WHERE outbox_id = $1",
        )
        .bind(sent_std_id)
        .fetch_one(&mut **tx)
        .await?;
        assert_eq!(filename, "redacted-attachment-0");
        assert!(!has_content);
        assert_eq!(att_scrubbed, Some(20_000));

        // Verify pending and in-flight rows remain intact.
        let pending_item = load_outbox_item(tx, store_a, pending_id).await?.unwrap();
        assert_eq!(pending_item.status, OutboxStatus::Pending);
        assert_eq!(pending_item.to_email, "alice@example.com");
        assert_eq!(pending_item.scrubbed_at_ms, None);

        let inflight_item = load_outbox_item(tx, store_a, in_flight_id).await?.unwrap();
        assert_eq!(inflight_item.status, OutboxStatus::InFlight);
        assert_eq!(inflight_item.to_email, "alice@example.com");
        assert_eq!(inflight_item.scrubbed_at_ms, None);

        // Second scrub is idempotent on terminal rows and still reports retained IDs.
        let scrub2 = scrub_mail_by_email(tx, store_a, "alice@example.com", 21_000).await?;
        assert_eq!(scrub2.messages_scrubbed, 0);
        assert_eq!(scrub2.attachments_scrubbed, 0);
        assert_eq!(scrub2.delivery_audits_scrubbed, 0);
        assert_eq!(
            scrub2.retained_in_flight_outbox_ids,
            vec![pending_id, in_flight_id]
        );

        // Export after scrub returns only the 2 retained non-terminal messages.
        let after = export_mail_by_email(tx, store_a, "alice@example.com").await?;
        assert_eq!(
            after
                .messages
                .iter()
                .map(|m| m.outbox_id)
                .collect::<Vec<_>>(),
            vec![pending_id, in_flight_id]
        );
        assert_eq!(after.delivery_audit_count, 2);

        // Bob in store_a and Alice in store_b remain completely untouched.
        let bob = load_outbox_item(tx, store_a, bob_id).await?.unwrap();
        assert_eq!(bob.to_email, "bob@example.com");
        assert_eq!(bob.scrubbed_at_ms, None);

        let other = load_outbox_item(tx, store_b, other_store_id)
            .await?
            .unwrap();
        assert_eq!(other.to_email, "alice@example.com");
        assert_eq!(other.scrubbed_at_ms, None);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn scrub_mail_older_than_and_validation_and_db_checks() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 87_210;

    let (old_sent_id, new_sent_id) = transaction::<_, Error>(&mut db, async |tx| {
        let mut old_msg = tx_message(
            "ret-old",
            "old@example.com",
            "Old receipt",
            Sensitivity::Standard,
        );
        old_msg
            .attachments
            .push(MailAttachment::new("old.pdf", "application/pdf", b"%PDF-old".to_vec()).unwrap());
        let r_old = enqueue(tx, store, 1_000, &old_msg).await?;

        let new_msg = tx_message(
            "ret-new",
            "new@example.com",
            "New receipt",
            Sensitivity::Standard,
        );
        let r_new = enqueue(tx, store, 5_000, &new_msg).await?;
        Ok((r_old.outbox_id, r_new.outbox_id))
    })
    .await
    .unwrap();

    let delivered = process_outbox(
        &mut db,
        || 6_000,
        10,
        &RetryPolicy::default(),
        &StubTransport {
            fail_event_key: None,
        },
        &DenyMarketingConsent,
    )
    .await
    .unwrap();
    assert_eq!(delivered.sent, 2);

    // Enqueue an old pending message (created_at_ms = 1_500 < cutoff 3_000).
    let old_pending_id = transaction::<_, Error>(&mut db, async |tx| {
        let pending_msg = tx_message(
            "ret-old-pending",
            "pending@example.com",
            "Still pending",
            Sensitivity::Standard,
        );
        Ok(enqueue(tx, store, 1_500, &pending_msg).await?.outbox_id)
    })
    .await
    .unwrap();

    transaction::<_, Error>(&mut db, async |tx| {
        // Validation checks.
        assert!(matches!(
            export_mail_by_email(tx, 0, "old@example.com").await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            export_mail_by_email(tx, store, "invalid").await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            scrub_mail_by_email(tx, store, "old@example.com", -1).await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            scrub_mail_older_than(tx, store, -1, 10_000).await,
            Err(Error::Invalid)
        ));

        let report = scrub_mail_older_than(tx, store, 3_000, 10_000).await?;
        assert_eq!(report.messages_scrubbed, 1);
        assert_eq!(report.attachments_scrubbed, 1);
        assert_eq!(report.delivery_audits_scrubbed, 2);
        assert_eq!(report.retained_in_flight_outbox_ids, vec![old_pending_id]);

        let old_item = load_outbox_item(tx, store, old_sent_id).await?.unwrap();
        assert_eq!(old_item.to_email, "[redacted]");
        assert_eq!(old_item.scrubbed_at_ms, Some(10_000));

        let new_item = load_outbox_item(tx, store, new_sent_id).await?.unwrap();
        assert_eq!(new_item.to_email, "new@example.com");
        assert_eq!(new_item.scrubbed_at_ms, None);

        // DB CHECK prevents setting scrubbed_at_ms on a pending outbox row.
        let pending_check = sqlx::query(
            "UPDATE baskrel_mail.outbox
             SET subject = '[redacted]', text_body = NULL, html_body = NULL, scrubbed_at_ms = 10000
             WHERE id = $1",
        )
        .bind(old_pending_id)
        .execute(&mut **tx)
        .await;
        assert!(pending_check.is_err());

        // DB CHECK prevents setting delivery_audit.scrubbed_at_ms without redacting recipient.
        let audit_check = sqlx::query(
            "UPDATE baskrel_mail.delivery_audit
             SET scrubbed_at_ms = 10000
             WHERE outbox_id = $1",
        )
        .bind(new_sent_id)
        .execute(&mut **tx)
        .await;
        assert!(audit_check.is_err());

        Ok(())
    })
    .await
    .unwrap();
}

struct ReclaimAndScrubTransport {
    store: u64,
    email: String,
    reclaim_now_ms: i64,
    scrub_now_ms: i64,
}

impl MailTransport for ReclaimAndScrubTransport {
    async fn send(&self, msg: &DispatchMessage) -> Result<DeliveryReceipt, TransportError> {
        let url =
            std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
        let mut peer = PgConnection::connect(&url).await.unwrap();

        let reclaimed = process_outbox(
            &mut peer,
            || self.reclaim_now_ms,
            5,
            &RetryPolicy::default(),
            &StubTransport {
                fail_event_key: None,
            },
            &DenyMarketingConsent,
        )
        .await
        .unwrap();
        assert_eq!(reclaimed.claimed, 1);
        assert_eq!(reclaimed.sent, 1);

        let scrub = transaction::<_, Error>(&mut peer, async |tx| {
            scrub_mail_by_email(tx, self.store, &self.email, self.scrub_now_ms).await
        })
        .await
        .unwrap();
        assert_eq!(scrub.messages_scrubbed, 1);

        Ok(DeliveryReceipt {
            provider_message_id: format!("stale-msg-{}", msg.outbox_id),
            accepted_ms: self.scrub_now_ms + 5_000,
        })
    }
}

#[tokio::test]
#[ignore]
async fn stale_worker_lease_lost_after_scrub_does_not_resurrect_pii() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 87_220;

    let outbox_id = transaction::<_, Error>(&mut db, async |tx| {
        let msg = tx_message(
            "stale-lease-msg",
            "stale@example.com",
            "Confidential Lease Subject",
            Sensitivity::Standard,
        );
        Ok(enqueue(tx, store, 1_000, &msg).await?.outbox_id)
    })
    .await
    .unwrap();

    let policy = RetryPolicy {
        lease_duration_ms: 5_000,
        ..RetryPolicy::default()
    };
    let mut tick = 0usize;
    let times = [2_000i64, 120_000i64];
    let report = process_outbox(
        &mut db,
        || {
            let t = times[tick.min(times.len() - 1)];
            tick += 1;
            t
        },
        1,
        &policy,
        &ReclaimAndScrubTransport {
            store,
            email: "stale@example.com".to_owned(),
            reclaim_now_ms: 100_000,
            scrub_now_ms: 110_000,
        },
        &DenyMarketingConsent,
    )
    .await
    .unwrap();
    assert_eq!(report.claimed, 1);
    assert_eq!(report.lease_lost, 1);
    assert_eq!(report.sent, 0);

    transaction::<_, Error>(&mut db, async |tx| {
        let (recipient, subject_preview, scrubbed_at_ms): (String, Option<String>, Option<i64>) =
            sqlx::query_as(
                "SELECT recipient, subject_preview, scrubbed_at_ms
                 FROM baskrel_mail.delivery_audit
                 WHERE store = $1 AND outbox_id = $2 AND outcome = 'lease_lost'",
            )
            .bind(i64::try_from(store).unwrap())
            .bind(outbox_id)
            .fetch_one(&mut **tx)
            .await?;
        assert_eq!(recipient, "[redacted]");
        assert_eq!(subject_preview, None);
        assert_eq!(scrubbed_at_ms, Some(120_000));

        let exported = export_mail_by_email(tx, store, "stale@example.com").await?;
        assert!(exported.messages.is_empty());
        assert_eq!(exported.delivery_audit_count, 0);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn mail_scrub_requires_read_committed_and_export_matches_audit_recipient() {
    let (_guard, mut db) = isolated_connection().await;
    let store = 87_221;

    let outbox_id = transaction::<_, Error>(&mut db, async |tx| {
        let msg = tx_message(
            "iso-and-audit-match",
            "audit-only@example.com",
            "Audit Match Subject",
            Sensitivity::Standard,
        );
        Ok(enqueue(tx, store, 1_000, &msg).await?.outbox_id)
    })
    .await
    .unwrap();

    let delivered = process_outbox(
        &mut db,
        || 2_000,
        5,
        &RetryPolicy::default(),
        &StubTransport {
            fail_event_key: None,
        },
        &DenyMarketingConsent,
    )
    .await
    .unwrap();
    assert_eq!(delivered.sent, 1);

    // REPEATABLE READ transactions must fail with Error::Isolation before mutating any row.
    let mut rr_tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *rr_tx)
        .await
        .unwrap();
    assert!(matches!(
        scrub_mail_by_email(&mut rr_tx, store, "audit-only@example.com", 10_000).await,
        Err(Error::Isolation)
    ));
    assert!(matches!(
        scrub_mail_older_than(&mut rr_tx, store, 5_000, 10_000).await,
        Err(Error::Isolation)
    ));
    rr_tx.rollback().await.unwrap();

    // Verify no row was mutated by the rejected REPEATABLE READ calls.
    transaction::<_, Error>(&mut db, async |tx| {
        let item = load_outbox_item(tx, store, outbox_id).await?.unwrap();
        assert_eq!(item.to_email, "audit-only@example.com");
        assert_eq!(item.scrubbed_at_ms, None);

        // Simulate outbox.to_email already redacted while delivery_audit still carries recipient:
        // export_mail_by_email must remain symmetric with scrub_mail_by_email and match via delivery_audit.
        sqlx::query(
            "UPDATE baskrel_mail.outbox
             SET to_email = '[redacted]', reply_to = NULL
             WHERE store = $1 AND id = $2",
        )
        .bind(i64::try_from(store).unwrap())
        .bind(outbox_id)
        .execute(&mut **tx)
        .await?;

        let exported = export_mail_by_email(tx, store, "audit-only@example.com").await?;
        assert_eq!(exported.messages.len(), 1);
        assert_eq!(exported.messages[0].outbox_id, outbox_id);
        assert_eq!(exported.delivery_audit_count, 2);

        let scrub = scrub_mail_by_email(tx, store, "audit-only@example.com", 20_000).await?;
        assert_eq!(scrub.delivery_audits_scrubbed, 2);
        Ok(())
    })
    .await
    .unwrap();
}
