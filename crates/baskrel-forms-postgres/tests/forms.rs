use baskrel_forms::{
    B2bInquiry, ContactInquiry, EventInquiry, FormKind, InquiryPayload, TriageStatus,
    ValidatedInquiry, validate_inquiry,
};
use baskrel_forms_postgres::{Error, list, load, migrate, submit, transition_status};
use baskrel_postgres::transaction;
use sqlx::{Connection, PgConnection};

async fn connect_fresh() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("BASKREL_TEST_DATABASE_URL");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn contact(name: &str, email: &str) -> ValidatedInquiry {
    validate_inquiry(InquiryPayload::Contact(ContactInquiry {
        name: name.to_owned(),
        email: email.to_owned(),
        phone: Some("+1-514-555-0100".to_owned()),
        subject: "General inquiry".to_owned(),
        message: "Hello from storefront".to_owned(),
    }))
    .unwrap()
}

fn event(name: &str, date: &str) -> ValidatedInquiry {
    validate_inquiry(InquiryPayload::Event(EventInquiry {
        name: name.to_owned(),
        email: "event@example.com".to_owned(),
        phone: None,
        event_date: date.to_owned(),
        guest_count: 80,
        venue: Some("Main Hall".to_owned()),
        notes: "Afternoon reception".to_owned(),
    }))
    .unwrap()
}

fn b2b(company: &str) -> ValidatedInquiry {
    validate_inquiry(InquiryPayload::B2bInquiry(B2bInquiry {
        contact_name: "Claire Roy".to_owned(),
        company_name: company.to_owned(),
        email: "orders@company.example".to_owned(),
        phone: Some("416-555-0199".to_owned()),
        tax_id: Some("GST-12345".to_owned()),
        estimated_monthly_orders: Some(25),
        message: "Wholesale inquiry".to_owned(),
    }))
    .unwrap()
}

#[tokio::test]
#[ignore]
async fn submit_load_list_filters_pagination_and_tenant_isolation() {
    let mut db = connect_fresh().await;
    let c1 = contact("Alice", "alice@example.com");
    let e1 = event("Bob", "2026-07-01");
    let b1 = b2b("Maple Co");
    let c2 = contact("Mallory", "mallory@other.example");

    let (id1, id2, id3, other_id) = transaction::<_, Error>(&mut db, async |tx| {
        let r1 = submit(tx, 1, "k-1", [1u8; 32], &c1, 100).await?;
        let r2 = submit(tx, 1, "k-2", [2u8; 32], &e1, 200).await?;
        let r3 = submit(tx, 1, "k-3", [3u8; 32], &b1, 300).await?;
        let r4 = submit(tx, 2, "k-1", [4u8; 32], &c2, 400).await?;
        assert!(!r1.replayed && r1.status == TriageStatus::New && r1.revision == 1);
        assert!(!r2.replayed && !r3.replayed && !r4.replayed);
        Ok((
            r1.submission_id,
            r2.submission_id,
            r3.submission_id,
            r4.submission_id,
        ))
    })
    .await
    .unwrap();

    transaction::<_, Error>(&mut db, async |tx| {
        let loaded = load(tx, 1, id1).await?.unwrap();
        assert_eq!(loaded.store, 1);
        assert_eq!(loaded.kind, FormKind::Contact);
        assert_eq!(loaded.status, TriageStatus::New);
        assert_eq!(loaded.revision, 1);
        assert_eq!(loaded.payload_sha256, c1.payload_sha256());
        assert_eq!(loaded.mail_outbox_id, None);
        let dbg = format!("{loaded:?}");
        assert!(!dbg.contains("alice@example.com"));
        assert!(!dbg.contains("Hello from storefront"));
        assert!(!dbg.contains("555-0100"));

        // Tenant isolation: store 1 cannot see store 2's row.
        assert!(load(tx, 1, other_id).await?.is_none());
        assert!(load(tx, 2, id1).await?.is_none());

        // Cursor pagination.
        let page1 = list(tx, 1, None, None, None, 2).await?;
        assert_eq!(
            page1.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![id1, id2]
        );
        let page2 = list(tx, 1, None, None, Some(id2), 2).await?;
        assert_eq!(page2.iter().map(|s| s.id).collect::<Vec<_>>(), vec![id3]);

        // Status & kind filters.
        let events = list(
            tx,
            1,
            Some(TriageStatus::New),
            Some(FormKind::Event),
            None,
            10,
        )
        .await?;
        assert_eq!(events.iter().map(|s| s.id).collect::<Vec<_>>(), vec![id2]);
        let b2bs = list(tx, 1, None, Some(FormKind::B2bInquiry), None, 10).await?;
        assert_eq!(b2bs.iter().map(|s| s.id).collect::<Vec<_>>(), vec![id3]);
        let closed = list(tx, 1, Some(TriageStatus::Closed), None, None, 10).await?;
        assert!(closed.is_empty());

        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn idempotent_replay_and_payload_mismatch_conflict() {
    let mut db = connect_fresh().await;
    let first = contact("Replay User", "replay@example.com");
    let modified = contact("Different User", "replay@example.com");

    transaction::<_, Error>(&mut db, async |tx| {
        let r1 = submit(tx, 10, "idem-key-1", [0xaa; 32], &first, 1_000).await?;
        assert!(!r1.replayed);

        let r2 = submit(tx, 10, "idem-key-1", [0xbb; 32], &first, 2_000).await?;
        assert!(r2.replayed);
        assert_eq!(r2.submission_id, r1.submission_id);
        assert_eq!(r2.revision, 1);

        let err = submit(tx, 10, "idem-key-1", [0xaa; 32], &modified, 3_000)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Conflict), "got {err:?}");

        // Reject idempotency keys > 155 bytes so mail prefixing always stays <= 160.
        let too_long = "k".repeat(156);
        let err = submit(tx, 10, &too_long, [0xaa; 32], &first, 4_000)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Invalid), "got {err:?}");
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn transition_status_enforces_optimistic_lock_rules_and_audit() {
    let mut db = connect_fresh().await;
    let c = contact("Triage Target", "triage@example.com");

    let submission_id = transaction::<_, Error>(&mut db, async |tx| {
        let r = submit(tx, 3, "triage-1", [5u8; 32], &c, 1_000).await?;
        Ok(r.submission_id)
    })
    .await
    .unwrap();

    transaction::<_, Error>(&mut db, async |tx| {
        // Invalid self-transition on New -> New.
        let err = transition_status(
            tx,
            3,
            submission_id,
            1,
            TriageStatus::New,
            None,
            None,
            99,
            1_100,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, Error::Form(baskrel_forms::Error::InvalidTransition)),
            "got {err:?}"
        );

        // Wrong store sees Missing.
        let err = transition_status(
            tx,
            999,
            submission_id,
            1,
            TriageStatus::InProgress,
            None,
            None,
            99,
            1_100,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Missing), "got {err:?}");

        // Valid: New -> InProgress.
        let s2 = transition_status(
            tx,
            3,
            submission_id,
            1,
            TriageStatus::InProgress,
            Some(42),
            Some("assigned_staff"),
            99,
            1_200,
        )
        .await?;
        assert_eq!(s2.status, TriageStatus::InProgress);
        assert_eq!(s2.revision, 2);
        assert_eq!(s2.assigned_to, Some(42));

        // Stale revision fails with Conflict.
        let err = transition_status(
            tx,
            3,
            submission_id,
            1,
            TriageStatus::Closed,
            None,
            None,
            99,
            1_300,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Conflict), "got {err:?}");

        // Invalid: InProgress -> New.
        let err = transition_status(
            tx,
            3,
            submission_id,
            2,
            TriageStatus::New,
            None,
            None,
            99,
            1_300,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, Error::Form(baskrel_forms::Error::InvalidTransition)),
            "got {err:?}"
        );

        // Valid: InProgress -> Closed.
        let s3 = transition_status(
            tx,
            3,
            submission_id,
            2,
            TriageStatus::Closed,
            Some(42),
            Some("resolved"),
            99,
            1_400,
        )
        .await?;
        assert_eq!(s3.status, TriageStatus::Closed);
        assert_eq!(s3.revision, 3);

        // Valid: Closed -> InProgress.
        let s4 = transition_status(
            tx,
            3,
            submission_id,
            3,
            TriageStatus::InProgress,
            Some(43),
            Some("reopened"),
            100,
            1_500,
        )
        .await?;
        assert_eq!(s4.status, TriageStatus::InProgress);
        assert_eq!(s4.revision, 4);
        assert_eq!(s4.assigned_to, Some(43));

        let event_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_forms.triage_events WHERE store = $1 AND submission_id = $2",
        )
        .bind(3i64)
        .bind(submission_id)
        .fetch_one(&mut **tx)
        .await?;
        assert_eq!(event_count, 3);
        Ok(())
    })
    .await
    .unwrap();

    // Tenant-scoped composite FK rejects a cross-store triage_events row.
    let fk_err = sqlx::query(
        "INSERT INTO baskrel_forms.triage_events (
            store, submission_id, from_status, to_status,
            revision, assigned_to, note_code, actor, occurred_at_ms
         ) VALUES (999, $1, 'in_progress', 'closed', 5, NULL, 'cross_store', 100, 1600)",
    )
    .bind(submission_id)
    .execute(&mut db)
    .await
    .unwrap_err();
    let db_err = fk_err.as_database_error().expect("database error");
    assert_eq!(db_err.code().as_deref(), Some("23503"), "got {db_err:?}");
}

#[tokio::test]
#[ignore]
async fn mutations_require_read_committed_isolation() {
    let mut db = connect_fresh().await;
    let c = contact("Iso User", "iso@example.com");

    let submission_id = transaction::<_, Error>(&mut db, async |tx| {
        Ok(submit(tx, 5, "iso-seed", [9u8; 32], &c, 1_000)
            .await?
            .submission_id)
    })
    .await
    .unwrap();

    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .unwrap();
    let err = submit(&mut tx, 5, "iso-bad", [9u8; 32], &c, 1_100)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Isolation), "got {err:?}");
    let err = transition_status(
        &mut tx,
        5,
        submission_id,
        1,
        TriageStatus::InProgress,
        None,
        None,
        7,
        1_200,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, Error::Isolation), "got {err:?}");
    tx.rollback().await.unwrap();
}

#[cfg(feature = "mail")]
mod mail_tests {
    use std::sync::{Arc, Mutex};

    use baskrel_forms::{ContactInquiry, InquiryPayload, TriageStatus, validate_inquiry};
    use baskrel_forms_postgres::{
        Error, ForwardingConfig, load, migrate as migrate_forms, submit, submit_with_mail,
    };
    use baskrel_mail::{
        DeliveryReceipt, DenyAllMarketingConsent, DispatchMessage, MailCategory, MailTransport,
        OutboundMessage, RetryPolicy, Sensitivity, TransportError,
    };
    use baskrel_mail_postgres::{
        enqueue as enqueue_mail, list_delivery_audit, load_outbox_item, migrate as migrate_mail,
        worker::process_outbox,
    };
    use baskrel_postgres::transaction;
    use sqlx::{Connection, PgConnection};

    #[derive(Clone, Default)]
    struct CaptureTransport {
        sent: Arc<Mutex<Vec<DispatchMessage>>>,
    }

    impl MailTransport for CaptureTransport {
        async fn send(&self, message: &DispatchMessage) -> Result<DeliveryReceipt, TransportError> {
            self.sent.lock().unwrap().push(message.clone());
            Ok(DeliveryReceipt {
                provider_message_id: format!("prov-msg-{}", message.outbox_id),
                accepted_ms: 9_000,
            })
        }
    }

    async fn connect_fresh_with_mail() -> PgConnection {
        let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("BASKREL_TEST_DATABASE_URL");
        let mut db = PgConnection::connect(&url).await.unwrap();
        migrate_forms(&mut db).await.unwrap();
        migrate_mail(&mut db).await.unwrap();
        db
    }

    fn sample_contact() -> baskrel_forms::ValidatedInquiry {
        validate_inquiry(InquiryPayload::Contact(ContactInquiry {
            name: "Sensitive Sender".to_owned(),
            email: "sender@example.com".to_owned(),
            phone: Some("514-555-0177".to_owned()),
            subject: "Private catering request".to_owned(),
            message: "Secret inquiry body for staff only.".to_owned(),
        }))
        .unwrap()
    }

    #[tokio::test]
    #[ignore]
    async fn submit_with_mail_atomic_replay_cross_adapter_and_scrub() {
        let mut db = connect_fresh_with_mail().await;
        let inquiry = sample_contact();
        let valid_fwd = ForwardingConfig {
            from_email: "noreply@store.example".to_owned(),
            staff_to_email: "staff@store.example".to_owned(),
        };
        let invalid_fwd = ForwardingConfig {
            from_email: "noreply@store.example".to_owned(),
            staff_to_email: "not-an-email".to_owned(),
        };

        // Invalid forwarding email rolls back submission cleanly.
        let err = transaction::<_, Error>(&mut db, async |tx| {
            submit_with_mail(tx, 11, "mail-bad", [1u8; 32], &inquiry, &invalid_fwd, 1_000).await
        })
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Mail(_)), "got {err:?}");
        let bad_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_forms.submissions WHERE store = 11 AND idempotency_key = 'mail-bad'",
        )
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(bad_count, 0);

        // Successful atomic submit + mail enqueue.
        let receipt = transaction::<_, Error>(&mut db, async |tx| {
            submit_with_mail(tx, 11, "mail-ok", [2u8; 32], &inquiry, &valid_fwd, 2_000).await
        })
        .await
        .unwrap();
        assert!(!receipt.replayed);
        assert_eq!(receipt.status, TriageStatus::New);
        assert_eq!(receipt.revision, 1);

        // Replay returns matching outbox_id and replayed = true.
        let replay = transaction::<_, Error>(&mut db, async |tx| {
            submit_with_mail(tx, 11, "mail-ok", [3u8; 32], &inquiry, &valid_fwd, 3_000).await
        })
        .await
        .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.submission_id, receipt.submission_id);
        assert_eq!(replay.outbox_id, receipt.outbox_id);

        // Replay with drifted ForwardingConfig (from_email or staff_to_email) -> Conflict.
        let drifted_from = ForwardingConfig {
            from_email: "other@store.example".to_owned(),
            staff_to_email: valid_fwd.staff_to_email.clone(),
        };
        let err = transaction::<_, Error>(&mut db, async |tx| {
            submit_with_mail(tx, 11, "mail-ok", [3u8; 32], &inquiry, &drifted_from, 3_100).await
        })
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Conflict), "got {err:?}");

        let drifted_to = ForwardingConfig {
            from_email: valid_fwd.from_email.clone(),
            staff_to_email: "other-staff@store.example".to_owned(),
        };
        let err = transaction::<_, Error>(&mut db, async |tx| {
            submit_with_mail(tx, 11, "mail-ok", [3u8; 32], &inquiry, &drifted_to, 3_200).await
        })
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Conflict), "got {err:?}");

        // Cross-adapter replay: plain submit row replayed via submit_with_mail -> Conflict.
        transaction::<_, Error>(&mut db, async |tx| {
            submit(tx, 11, "non-mail", [4u8; 32], &inquiry, 4_000).await
        })
        .await
        .unwrap();
        let err = transaction::<_, Error>(&mut db, async |tx| {
            submit_with_mail(tx, 11, "non-mail", [4u8; 32], &inquiry, &valid_fwd, 4_100).await
        })
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Conflict), "got {err:?}");

        // Reverse cross-adapter replay: mail row replayed via plain submit -> Conflict.
        let err = transaction::<_, Error>(&mut db, async |tx| {
            submit(tx, 11, "mail-ok", [2u8; 32], &inquiry, 4_200).await
        })
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Conflict), "got {err:?}");

        // Pre-existing outbox row with same form:<key> causes replay mismatch -> Conflict and rollback.
        transaction::<_, Error>(&mut db, async |tx| {
            let msg = OutboundMessage {
                idempotency_key: "form:preexisting".to_owned(),
                event_key: "form.contact.submitted".to_owned(),
                category: MailCategory::Transactional,
                sensitivity: Sensitivity::RedactedAudit,
                from_email: "noreply@store.example".to_owned(),
                to_email: "staff@store.example".to_owned(),
                reply_to: Some("sender@example.com".to_owned()),
                consent_subject: None,
                subject: "Existing outbox entry".to_owned(),
                text_body: "Already queued".to_owned(),
                html_body: None,
                unsubscribe_url: None,
                attachments: Vec::new(),
            };
            enqueue_mail(tx, 11, 4_500, &msg).await?;
            Ok::<_, Error>(())
        })
        .await
        .unwrap();
        let err = transaction::<_, Error>(&mut db, async |tx| {
            submit_with_mail(
                tx,
                11,
                "preexisting",
                [5u8; 32],
                &inquiry,
                &valid_fwd,
                4_600,
            )
            .await
        })
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Conflict), "got {err:?}");
        let preexisting_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_forms.submissions WHERE store = 11 AND idempotency_key = 'preexisting'",
        )
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(preexisting_count, 0);

        // Inspect stored submission and outbox before delivery.
        transaction::<_, Error>(&mut db, async |tx| {
            let sub = load(tx, 11, receipt.submission_id).await?.unwrap();
            assert_eq!(sub.mail_outbox_id, Some(receipt.outbox_id));
            let item = load_outbox_item(tx, 11, receipt.outbox_id).await?.unwrap();
            assert_eq!(item.category, MailCategory::Transactional);
            assert_eq!(item.sensitivity, Sensitivity::RedactedAudit);
            assert_eq!(item.idempotency_key, "form:mail-ok");
            assert_eq!(item.event_key, "form.contact.submitted");
            assert_eq!(item.reply_to.as_deref(), Some("sender@example.com"));
            assert!(!item.subject.contains("http"));
            assert_eq!(
                item.subject,
                format!("New contact inquiry #{}", receipt.submission_id)
            );
            Ok(())
        })
        .await
        .unwrap();

        // Deliver via mail worker and verify terminal RedactedAudit scrubbing.
        let transport = CaptureTransport::default();
        let policy = RetryPolicy::default();
        let report = process_outbox(
            &mut db,
            || 10_000,
            1,
            &policy,
            &transport,
            &DenyAllMarketingConsent,
        )
        .await
        .unwrap();
        assert_eq!(report.sent, 1);

        {
            let sent = transport.sent.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].outbox_id, receipt.outbox_id);
            assert_eq!(
                sent[0].message.reply_to.as_deref(),
                Some("sender@example.com")
            );
            assert!(sent[0].message.text_body.contains("Secret inquiry body"));
        }

        transaction::<_, Error>(&mut db, async |tx| {
            let item = load_outbox_item(tx, 11, receipt.outbox_id).await?.unwrap();
            assert_eq!(item.subject, "[redacted]");
            assert!(item.text_body.is_none());
            assert!(item.html_body.is_none());
            assert!(item.scrubbed_at_ms.is_some());

            let audit = list_delivery_audit(tx, 11, receipt.outbox_id).await?;
            assert!(!audit.is_empty());
            for entry in audit {
                assert!(entry.subject_preview.is_none());
            }
            Ok(())
        })
        .await
        .unwrap();

        // Identical replay after delivery and RedactedAudit scrubbing still succeeds.
        let post_scrub_replay = transaction::<_, Error>(&mut db, async |tx| {
            submit_with_mail(tx, 11, "mail-ok", [9u8; 32], &inquiry, &valid_fwd, 11_000).await
        })
        .await
        .unwrap();
        assert!(post_scrub_replay.replayed);
        assert_eq!(post_scrub_replay.submission_id, receipt.submission_id);
        assert_eq!(post_scrub_replay.outbox_id, receipt.outbox_id);
    }

    #[tokio::test]
    #[ignore]
    async fn submit_with_mail_requires_read_committed() {
        let mut db = connect_fresh_with_mail().await;
        let inquiry = sample_contact();
        let fwd = ForwardingConfig {
            from_email: "noreply@store.example".to_owned(),
            staff_to_email: "staff@store.example".to_owned(),
        };
        let mut tx = db.begin().await.unwrap();
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *tx)
            .await
            .unwrap();
        let err = submit_with_mail(&mut tx, 12, "iso-mail", [7u8; 32], &inquiry, &fwd, 1_000)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Isolation), "got {err:?}");
        tx.rollback().await.unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn submit_checked_with_mail_enforces_tx_guard_and_runs_abuse_checker_outside_tx() {
        use baskrel_forms::{
            AbuseChecker, AbuseContext, DenyAllAbuseChecker, FormKind, HoneypotAndTimingGuard,
        };
        use baskrel_forms_postgres::submit_checked_with_mail;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct TxCheckGuard {
            called: Arc<AtomicBool>,
        }

        impl AbuseChecker for TxCheckGuard {
            async fn check(&self, ctx: &AbuseContext) -> Result<(), baskrel_forms::Error> {
                self.called.store(true, Ordering::SeqCst);
                if ctx.honeypot_triggered {
                    return Err(baskrel_forms::Error::AbuseRejected);
                }
                Ok(())
            }
        }

        let mut db = connect_fresh_with_mail().await;
        let inquiry = sample_contact();
        let fwd = ForwardingConfig {
            from_email: "noreply@store.example".to_owned(),
            staff_to_email: "staff@store.example".to_owned(),
        };
        let ctx = AbuseContext {
            store: 13,
            kind: FormKind::Contact,
            client_key_digest: [5u8; 32],
            now_ms: 5_000,
            honeypot_triggered: false,
            submission_elapsed_ms: Some(1_500),
        };

        // Active SQLx transaction rejected.
        {
            let mut tx = db.begin().await.unwrap();
            let err = submit_checked_with_mail(
                &mut tx,
                &HoneypotAndTimingGuard {
                    min_elapsed_ms: 500,
                },
                &ctx,
                13,
                "chk-tx-sqlx",
                &inquiry,
                &fwd,
                5_000,
            )
            .await
            .unwrap_err();
            assert!(matches!(err, Error::ActiveTransaction), "got {err:?}");
            tx.rollback().await.unwrap();
        }

        // Raw SQL BEGIN transaction rejected.
        sqlx::raw_sql("BEGIN").execute(&mut db).await.unwrap();
        let err = submit_checked_with_mail(
            &mut db,
            &HoneypotAndTimingGuard {
                min_elapsed_ms: 500,
            },
            &ctx,
            13,
            "chk-tx-raw",
            &inquiry,
            &fwd,
            5_000,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::ActiveTransaction), "got {err:?}");
        sqlx::raw_sql("ROLLBACK").execute(&mut db).await.unwrap();

        // DenyAllAbuseChecker blocks without inserting submission or outbox rows.
        let err = submit_checked_with_mail(
            &mut db,
            &DenyAllAbuseChecker,
            &ctx,
            13,
            "chk-denied",
            &inquiry,
            &fwd,
            5_000,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, Error::Form(baskrel_forms::Error::AbuseRejected)),
            "got {err:?}"
        );
        let sub_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM baskrel_forms.submissions WHERE store = 13")
                .fetch_one(&mut db)
                .await
                .unwrap();
        let outbox_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM baskrel_mail.outbox WHERE store = 13")
                .fetch_one(&mut db)
                .await
                .unwrap();
        assert_eq!(sub_count, 0);
        assert_eq!(outbox_count, 0);

        // Passing checker commits submission and outbox atomically.
        let called = Arc::new(AtomicBool::new(false));
        let receipt = submit_checked_with_mail(
            &mut db,
            &TxCheckGuard {
                called: called.clone(),
            },
            &ctx,
            13,
            "chk-pass",
            &inquiry,
            &fwd,
            5_000,
        )
        .await
        .unwrap();
        assert!(called.load(Ordering::SeqCst));
        assert!(!receipt.replayed);

        let replay = submit_checked_with_mail(
            &mut db,
            &HoneypotAndTimingGuard {
                min_elapsed_ms: 500,
            },
            &ctx,
            13,
            "chk-pass",
            &inquiry,
            &fwd,
            5_100,
        )
        .await
        .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.submission_id, receipt.submission_id);
        assert_eq!(replay.outbox_id, receipt.outbox_id);
    }
}
