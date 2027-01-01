use baskrel_postgres::transaction;
use baskrel_privacy_postgres::{
    Error, PrivacySubject, RetentionPolicyInput, enforce_retention, erase_personal_data,
    export_personal_data, load_retention_policy, migrate, save_retention_policy,
};
use sqlx::{Connection, PgConnection, PgPool};

const DAY_MS: i64 = 86_400_000;

async fn setup_pool_and_conn() -> (PgPool, PgConnection) {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let pool = PgPool::connect(&url).await.unwrap();
    migrate(&pool).await.unwrap();
    migrate(&pool).await.unwrap();
    #[allow(unused_mut)]
    let mut db = PgConnection::connect(&url).await.unwrap();
    #[cfg(feature = "accounts")]
    baskrel_customer_accounts_postgres::migrate(&mut db)
        .await
        .unwrap();
    #[cfg(feature = "orders")]
    {
        baskrel_orders_postgres::migrate(&mut db).await.unwrap();
        baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    }
    #[cfg(feature = "forms")]
    baskrel_forms_postgres::migrate(&mut db).await.unwrap();
    #[cfg(feature = "marketing")]
    baskrel_marketing_postgres::migrate(&mut db).await.unwrap();
    #[cfg(feature = "mail")]
    baskrel_mail_postgres::migrate(&mut db).await.unwrap();
    (pool, db)
}

#[tokio::test]
#[ignore]
async fn retention_policy_crud_optimistic_locking_and_validation() {
    let (_pool, mut db) = setup_pool_and_conn().await;
    let store = 87_301;

    transaction::<_, Error>(&mut db, async |tx| {
        assert!(load_retention_policy(tx, store).await?.is_none());

        // Missing policy causes enforce_retention to fail with Missing.
        assert!(matches!(
            enforce_retention(tx, store, 1, 100 * DAY_MS).await,
            Err(Error::Missing)
        ));

        // Invalid inputs rejected.
        let bad_zero = RetentionPolicyInput {
            inactive_account_days: Some(365),
            order_pii_retention_days: 0,
            forms_retention_days: Some(90),
            mail_retention_days: Some(90),
            marketing_retention_days: Some(30),
        };
        assert!(matches!(
            save_retention_policy(tx, store, &bad_zero, None, 1, 1_000).await,
            Err(Error::Invalid)
        ));

        let bad_too_large = RetentionPolicyInput {
            inactive_account_days: None,
            order_pii_retention_days: 2555,
            forms_retention_days: Some(36_501),
            mail_retention_days: None,
            marketing_retention_days: None,
        };
        assert!(matches!(
            save_retention_policy(tx, store, &bad_too_large, None, 1, 1_000).await,
            Err(Error::Invalid)
        ));

        let initial_input = RetentionPolicyInput {
            inactive_account_days: Some(730),
            order_pii_retention_days: 2555,
            forms_retention_days: Some(180),
            mail_retention_days: Some(90),
            marketing_retention_days: Some(30),
        };
        // Updating non-existent policy with expected_revision = Some(1) fails with Missing.
        assert!(matches!(
            save_retention_policy(tx, store, &initial_input, Some(1), 42, 1_000).await,
            Err(Error::Missing)
        ));

        // Create initial policy (revision = 1).
        let created = save_retention_policy(tx, store, &initial_input, None, 42, 1_000).await?;
        assert_eq!(created.store, store);
        assert_eq!(created.revision, 1);
        assert_eq!(created.updated_by, 42);
        assert_eq!(created.updated_at_ms, 1_000);
        assert_eq!(created.order_pii_retention_days, 2555);
        assert_eq!(created.forms_retention_days, Some(180));

        // Duplicate create with expected_revision = None fails with Conflict.
        assert!(matches!(
            save_retention_policy(tx, store, &initial_input, None, 42, 2_000).await,
            Err(Error::Conflict)
        ));

        // Update with stale revision fails with Conflict.
        let updated_input = RetentionPolicyInput {
            inactive_account_days: None,
            order_pii_retention_days: 3650,
            forms_retention_days: Some(60),
            mail_retention_days: Some(45),
            marketing_retention_days: Some(14),
        };
        assert!(matches!(
            save_retention_policy(tx, store, &updated_input, Some(2), 43, 2_000).await,
            Err(Error::Conflict)
        ));

        // Update with matching expected_revision = Some(1) increments to 2.
        let updated = save_retention_policy(tx, store, &updated_input, Some(1), 43, 2_000).await?;
        assert_eq!(updated.revision, 2);
        assert_eq!(updated.updated_by, 43);
        assert_eq!(updated.order_pii_retention_days, 3650);
        assert_eq!(updated.inactive_account_days, None);

        let loaded = load_retention_policy(tx, store).await?.unwrap();
        assert_eq!(loaded, updated);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn subject_validation_erasure_idempotency_and_conflict() {
    let (_pool, mut db) = setup_pool_and_conn().await;
    let store = 87_302;

    transaction::<_, Error>(&mut db, async |tx| {
        // Empty subject rejected.
        let empty = PrivacySubject {
            customer_id: None,
            account_id: None,
            email: None,
        };
        assert!(matches!(
            export_personal_data(tx, store, &empty).await,
            Err(Error::Invalid)
        ));

        // Invalid email rejected.
        let bad_email = PrivacySubject {
            customer_id: None,
            account_id: None,
            email: Some("not-an-email".to_owned()),
        };
        assert!(matches!(
            export_personal_data(tx, store, &bad_email).await,
            Err(Error::Invalid)
        ));

        // Redacted Debug on PrivacySubject and PersonalDataExport.
        let subject = PrivacySubject {
            customer_id: Some(77),
            account_id: None,
            email: Some("  Alice@Example.com ".to_owned()),
        };
        assert!(!format!("{subject:?}").contains("Alice@Example.com"));

        let export = export_personal_data(tx, store, &subject).await?;
        assert_eq!(export.store, store);
        assert_eq!(export.customer_id, Some(77));
        assert_eq!(export.email.as_deref(), Some("alice@example.com"));
        assert!(!format!("{export:?}").contains("alice@example.com"));

        // Invalid request_key rejected.
        assert!(matches!(
            erase_personal_data(tx, store, "  padded  ", &subject, 10, 5_000).await,
            Err(Error::Invalid)
        ));

        // When `orders` feature is enabled, missing retention policy fails closed with Missing.
        #[cfg(feature = "orders")]
        {
            assert!(matches!(
                erase_personal_data(tx, store, "req-no-policy", &subject, 10, 5_000).await,
                Err(Error::Missing)
            ));
            save_retention_policy(
                tx,
                store,
                &RetentionPolicyInput {
                    inactive_account_days: Some(365),
                    order_pii_retention_days: 365,
                    forms_retention_days: Some(90),
                    mail_retention_days: Some(90),
                    marketing_retention_days: Some(30),
                },
                None,
                10,
                1_000,
            )
            .await?;
        }

        // First erasure succeeds with replayed = false.
        let r1 = erase_personal_data(tx, store, "req-idemp-1", &subject, 10, 5_000).await?;
        assert!(!r1.replayed);
        assert_eq!(r1.request_key, "req-idemp-1");

        // Replay with equivalent normalized subject returns replayed = true.
        let same_subject = PrivacySubject {
            customer_id: Some(77),
            account_id: None,
            email: Some("alice@example.com".to_owned()),
        };
        let r2 = erase_personal_data(tx, store, "req-idemp-1", &same_subject, 10, 6_000).await?;
        assert!(r2.replayed);
        assert_eq!(r2.request_key, r1.request_key);
        assert_eq!(r2.forms_scrubbed, r1.forms_scrubbed);

        // Replay with different subject returns Error::Conflict.
        let different_subject = PrivacySubject {
            customer_id: Some(78),
            account_id: None,
            email: Some("bob@example.com".to_owned()),
        };
        assert!(matches!(
            erase_personal_data(tx, store, "req-idemp-1", &different_subject, 10, 7_000).await,
            Err(Error::Conflict)
        ));

        // Verify erasure_audit.summary_json contains zero PII.
        let summary_text: String = sqlx::query_scalar(
            "SELECT summary_json::text
             FROM baskrel_privacy.erasure_audit
             WHERE store = $1 AND request_key = $2",
        )
        .bind(i64::try_from(store).unwrap())
        .bind("req-idemp-1")
        .fetch_one(&mut **tx)
        .await?;
        assert!(!summary_text.contains("alice@example.com"));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn privacy_mutations_require_read_committed_and_salt_subject_digest() {
    let (_pool, mut db) = setup_pool_and_conn().await;
    let store_a = 87_303;
    let store_b = 87_304;
    let policy_input = RetentionPolicyInput {
        inactive_account_days: Some(365),
        order_pii_retention_days: 365,
        forms_retention_days: Some(90),
        mail_retention_days: Some(90),
        marketing_retention_days: Some(30),
    };
    let subject = PrivacySubject {
        customer_id: Some(77),
        account_id: None,
        email: Some("shared@example.com".to_owned()),
    };

    // REPEATABLE READ must fail cleanly with Error::Isolation before mutating any table.
    let mut rr_tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *rr_tx)
        .await
        .unwrap();
    assert!(matches!(
        save_retention_policy(&mut rr_tx, store_a, &policy_input, None, 10, 1_000).await,
        Err(Error::Isolation)
    ));
    assert!(matches!(
        erase_personal_data(&mut rr_tx, store_a, "rr-req-1", &subject, 10, 5_000).await,
        Err(Error::Isolation)
    ));
    assert!(matches!(
        enforce_retention(&mut rr_tx, store_a, 10, 100 * DAY_MS).await,
        Err(Error::Isolation)
    ));
    rr_tx.rollback().await.unwrap();

    // Verify zero mutations occurred and test cross-store / cross-request digest distinctness.
    transaction::<_, Error>(&mut db, async |tx| {
        assert!(load_retention_policy(tx, store_a).await?.is_none());

        save_retention_policy(tx, store_a, &policy_input, None, 10, 1_000).await?;
        save_retention_policy(tx, store_b, &policy_input, None, 10, 1_000).await?;

        erase_personal_data(tx, store_a, "req-shared", &subject, 10, 5_000).await?;
        erase_personal_data(tx, store_a, "req-second", &subject, 10, 5_001).await?;
        erase_personal_data(tx, store_b, "req-shared", &subject, 10, 5_002).await?;

        let d_a1: Vec<u8> = sqlx::query_scalar(
            "SELECT subject_digest FROM baskrel_privacy.erasure_audit
             WHERE store = $1 AND request_key = 'req-shared'",
        )
        .bind(i64::try_from(store_a).unwrap())
        .fetch_one(&mut **tx)
        .await?;
        let d_a2: Vec<u8> = sqlx::query_scalar(
            "SELECT subject_digest FROM baskrel_privacy.erasure_audit
             WHERE store = $1 AND request_key = 'req-second'",
        )
        .bind(i64::try_from(store_a).unwrap())
        .fetch_one(&mut **tx)
        .await?;
        let d_b1: Vec<u8> = sqlx::query_scalar(
            "SELECT subject_digest FROM baskrel_privacy.erasure_audit
             WHERE store = $1 AND request_key = 'req-shared'",
        )
        .bind(i64::try_from(store_b).unwrap())
        .fetch_one(&mut **tx)
        .await?;

        assert_eq!(d_a1.len(), 32);
        assert_eq!(d_a2.len(), 32);
        assert_eq!(d_b1.len(), 32);
        assert_ne!(d_a1, d_b1, "cross-store digests must differ");
        assert_ne!(d_a1, d_a2, "distinct request_key digests must differ");
        assert_ne!(d_a2, d_b1);
        Ok(())
    })
    .await
    .unwrap();
}

#[cfg(all(
    feature = "accounts",
    feature = "orders",
    feature = "forms",
    feature = "marketing",
    feature = "mail"
))]
mod five_domain_e2e_tests {
    use super::*;
    use baskrel_cart::{Kind, Line, Promotion, quote};
    use baskrel_customer_accounts_postgres::{
        AddressInput, AddressKind, ProfileFieldDefInput, RegistrationInput, TierDefInput,
    };
    use baskrel_forms::{ContactInquiry, InquiryPayload, validate_inquiry};
    use baskrel_mail::{
        ConsentChecker, ConsentDecision, ConsentError, DeliveryReceipt, DispatchMessage,
        MailAttachment, MailCategory, MailTransport, OutboundMessage, RetryPolicy, Sensitivity,
        TransportError,
    };
    use baskrel_marketing::abandoned_cart::{AbandonedCartPolicy, CartActivity};
    use baskrel_orders::{Action, NoteVisibility, Order, OrderNote, Reason, Stamp};
    use baskrel_orders_postgres::{Command, Currency, OrderContact, OrderMeta, Shipment};
    use baskrel_privacy_postgres::RetentionReason;
    use baskrel_tax::{Rate, RoundAt, Treatment};
    use baskrel_values::{ContactDetails, Money, PostalAddress, Quantity};
    use std::collections::BTreeMap;
    use tokio::sync::Mutex as AsyncMutex;

    static MAIL_WORKER_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

    fn parcel(at_ms: i64, tracking_number: &str) -> Shipment {
        Shipment {
            id: 1,
            expected: 0,
            stamp: Stamp { actor: 99, at_ms },
            carrier: "Test Express".into(),
            tracking_number: tracking_number.into(),
            items: [(1, Quantity::from_thousandths(1_000, 1))].into(),
        }
    }

    #[derive(Debug, Copy, Clone, PartialEq, Eq)]
    enum Cash {
        Cad,
    }
    impl Currency for Cash {
        fn code(self) -> &'static str {
            "CAD"
        }
    }

    struct OkTransport;
    impl MailTransport for OkTransport {
        async fn send(&self, msg: &DispatchMessage) -> Result<DeliveryReceipt, TransportError> {
            Ok(DeliveryReceipt {
                provider_message_id: format!("priv-msg-{}", msg.outbox_id),
                accepted_ms: 5_000,
            })
        }
    }

    struct AllowConsent;
    impl ConsentChecker for AllowConsent {
        async fn check_marketing_consent(
            &self,
            _store: u64,
            _consent_subject: &str,
            _recipient_email: &str,
            _event_key: &str,
        ) -> Result<ConsentDecision, ConsentError> {
            Ok(ConsentDecision::Allowed)
        }
    }

    fn sample_order(accepted_ms: i64) -> Order<Cash, i64> {
        let rates = [Rate {
            revision_id: 71,
            code: Some("GST".into()),
            ppm: 50_000,
            compound: false,
        }];
        let accepted = quote(
            &[Line {
                id: 1,
                kind: Kind::Product {
                    unit_price: Money::from_minor(1_000, Cash::Cad).per(1),
                    quantity: Quantity::from_thousandths(2_000, 1),
                    eligible: true,
                },
                treatment: Treatment::Taxable(&rates),
            }],
            Promotion::None,
            RoundAt::Subtotal,
        )
        .unwrap();
        Order::new(
            accepted,
            Stamp {
                actor: 17,
                at_ms: accepted_ms,
            },
        )
        .unwrap()
    }

    fn sample_address(line1: &str) -> PostalAddress {
        PostalAddress {
            recipient_name: Some("Alice Buyer".into()),
            company: None,
            line1: line1.into(),
            line2: None,
            city: "Montreal".into(),
            region: Some("QC".into()),
            postal_code: Some("H2X 1Y4".into()),
            country: "CA".into(),
            phone: Some("+1-514-555-0100".into()),
        }
    }

    fn sample_order_contact(email: &str, line1: &str) -> OrderContact {
        OrderContact {
            contact: ContactDetails {
                email: email.into(),
                name: Some("Alice Buyer".into()),
                phone: Some("+1-514-555-0100".into()),
            },
            billing: Some(sample_address(line1)),
            shipping: None,
        }
    }

    #[tokio::test]
    #[ignore]
    async fn equivalent_order_reports_and_fresh_sweeps() {
        let (_pool, mut db) = setup_pool_and_conn().await;
        let base = 100 * DAY_MS;
        let now = base + 400 * DAY_MS;
        transaction::<_, Error>(&mut db, async |tx| {
            for (case, rich) in [(0_i64, false), (1, true)] {
                for side in 0_i64..2 {
                    let store = (87_410 + case * 2 + side) as u64;
                    let id = 87_410_000 + case * 2 + side;
                    save_retention_policy(
                        tx,
                        store,
                        &RetentionPolicyInput {
                            inactive_account_days: None,
                            order_pii_retention_days: 365,
                            forms_retention_days: None,
                            mail_retention_days: None,
                            marketing_retention_days: None,
                        },
                        None,
                        99,
                        base,
                    )
                    .await?;
                    baskrel_orders_postgres::accept(
                        tx,
                        id,
                        &OrderMeta {
                            store_id: store,
                            customer_id: None,
                            order_number: None,
                            channel: None,
                        },
                        &sample_order(base),
                    )
                    .await?;
                    baskrel_orders_postgres::save_order_contact(
                        tx,
                        id,
                        1,
                        &sample_order_contact("counts@example.com", "1 Example St"),
                        99,
                        base,
                    )
                    .await?;
                    if rich {
                        // Seed snapshots without coupling this test to edit authorization.
                        for n in 1..=3_i64 {
                            sqlx::query(
                                "INSERT INTO baskrel_orders.order_contact_revisions
                                 (order_id, revision, command_id, actor, recorded_ms, reason,
                                  email, name, phone, billing_json, shipping_json)
                                 SELECT order_id, $2, $2 + 1, actor, recorded_ms + $2,
                                        'correction', email, name, phone, billing_json, shipping_json
                                 FROM baskrel_orders.order_contact_revisions
                                 WHERE order_id = $1 AND revision = 0",
                            )
                            .bind(id)
                            .bind(n)
                            .execute(&mut **tx)
                            .await?;
                        }
                        for n in 1..=3 {
                            baskrel_orders_postgres::append_note(
                                tx,
                                id,
                                &OrderNote::new(
                                    n,
                                    NoteVisibility::Internal,
                                    Stamp { actor: 99, at_ms: base + 10 + n as i64 },
                                    format!("Example note {n}"),
                                ).unwrap(),
                            ).await?;
                        }
                        baskrel_orders_postgres::record_shipment(
                            tx, id, Cash::Cad, &parcel(base + 20, "TEST-PARCEL"),
                        ).await?;
                        for n in 1..=2_i64 {
                            sqlx::query(
                                "INSERT INTO baskrel_orders.payment_references
                                 (payment_id, order_id, reference)
                                 VALUES ($1::bigint::numeric, $2, $3)",
                            )
                            .bind(id * 10 + n)
                            .bind(id)
                            .bind(format!("TEST-{n}"))
                            .execute(&mut **tx)
                            .await?;
                        }
                    } else {
                        // Leave only the current contact unscrubbed.
                        sqlx::query(
                            "UPDATE baskrel_orders.order_contact_revisions
                             SET email = NULL, name = NULL, phone = NULL, billing_json = NULL,
                                 shipping_json = NULL, scrubbed_at_ms = $2
                             WHERE order_id = $1",
                        )
                        .bind(id)
                        .bind(base + 1)
                        .execute(&mut **tx)
                        .await?;
                    }
                    baskrel_orders_postgres::apply::<Cash, i64>(
                        tx,
                        id,
                        Cash::Cad,
                        Command {
                            id: 10,
                            expected: 0,
                            stamp: Stamp { actor: 99, at_ms: base + DAY_MS },
                            action: Action::Cancel(Reason::CustomerRequest),
                        },
                    ).await?;
                }
                let erase_store = (87_410 + case * 2) as u64;
                let sweep_store = erase_store + 1;
                let subject = PrivacySubject {
                    customer_id: None,
                    account_id: None,
                    email: Some("counts@example.com".into()),
                };
                let erased = erase_personal_data(tx, erase_store, "counts", &subject, 99, now).await?;
                let untouched = export_personal_data(tx, sweep_store, &subject).await?;
                assert_eq!(untouched.orders.len(), 1);
                assert!(untouched.orders[0].contact.is_some());
                let swept = enforce_retention(tx, sweep_store, 99, now).await?;
                let expected = if rich { (1, 4, 3, 1, 2) } else { (1, 0, 0, 0, 0) };
                assert_eq!(
                    (erased.orders_scrubbed, erased.order_contact_revisions_scrubbed,
                     erased.order_notes_scrubbed, erased.order_shipments_scrubbed,
                     erased.order_payment_references_scrubbed),
                    expected,
                );
                assert_eq!(
                    (swept.orders_scrubbed, swept.order_contact_revisions_scrubbed,
                     swept.order_notes_scrubbed, swept.order_shipments_scrubbed,
                     swept.order_payment_references_scrubbed),
                    expected,
                );
                let repeated = enforce_retention(tx, sweep_store, 99, now).await?;
                assert_eq!(
                    (repeated.orders_scrubbed, repeated.order_contact_revisions_scrubbed,
                     repeated.order_notes_scrubbed, repeated.order_shipments_scrubbed,
                     repeated.order_payment_references_scrubbed),
                    (0, 0, 0, 0, 0),
                );
                let normalized = PrivacySubject {
                    email: Some(" COUNTS@EXAMPLE.COM ".into()),
                    ..subject.clone()
                };
                let replay = erase_personal_data(
                    tx, erase_store, "counts", &normalized, 99, now,
                ).await?;
                let mut original = erased.clone();
                original.replayed = true;
                assert_eq!(replay, original);
            }
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn five_domain_export_erasure_accounting_retention_and_sweep() {
        let _guard = MAIL_WORKER_LOCK.lock().await;
        let (_pool, mut db) = setup_pool_and_conn().await;

        let store = 87_401u64;
        let alice_account_id = 87_401_001u64;
        let alice_customer_id = 87_401_101u64;
        let carol_account_id = 87_401_002u64;
        let carol_customer_id = 87_401_102u64;

        let order_alice_old_closed = 87_401_001i64;
        let order_alice_open = 87_401_002i64;
        let order_alice_in_window = 87_401_003i64;
        let order_carol_old_closed = 87_401_004i64;

        let base_ts = 100 * DAY_MS;
        let erasure_now_ms = base_ts + 400 * DAY_MS;
        let gross_minor = sample_order(base_ts).original().totals.gross.minor;

        // 1. Seed all 5 domains for Alice (erasure target) and Carol (retention sweep target).
        transaction::<_, Error>(&mut db, async |tx| {
            // Configure retention policy: 365d accounting window, 30d forms/mail/marketing, 30d inactive accounts.
            save_retention_policy(
                tx,
                store,
                &RetentionPolicyInput {
                    inactive_account_days: Some(30),
                    order_pii_retention_days: 365,
                    forms_retention_days: Some(30),
                    mail_retention_days: Some(30),
                    marketing_retention_days: Some(30),
                },
                None,
                99,
                base_ts,
            )
            .await?;

            // Accounts setup (tier + profile field)
            baskrel_customer_accounts_postgres::upsert_tier_def(
                tx,
                store,
                TierDefInput {
                    tier_key: "retail".to_owned(),
                    approval_required: false,
                    active: true,
                },
                None,
                99,
                base_ts,
            )
            .await?;
            baskrel_customer_accounts_postgres::upsert_profile_field_def(
                tx,
                store,
                ProfileFieldDefInput {
                    field_key: "display_name".to_owned(),
                    required: false,
                    max_len: 120,
                    active: true,
                },
                None,
                99,
                base_ts,
            )
            .await?;

            // Alice account + 2 saved addresses
            let mut alice_profile = BTreeMap::new();
            alice_profile.insert("display_name".to_owned(), "Alice Sweet".to_owned());
            baskrel_customer_accounts_postgres::register_account(
                tx,
                store,
                &RegistrationInput {
                    account_id: alice_account_id,
                    customer_id: alice_customer_id,
                    request_key: "e2e-alice-acct".to_owned(),
                    tier_key: "retail".to_owned(),
                    profile: alice_profile,
                },
                99,
                base_ts,
            )
            .await?;
            baskrel_customer_accounts_postgres::save_address(
                tx,
                store,
                alice_account_id,
                &AddressInput {
                    address_id: 87_401_001,
                    kind: AddressKind::Billing,
                    label: Some("Home".to_owned()),
                    is_default: true,
                    address: sample_address("10 Rue Alice"),
                },
                None,
                99,
                base_ts + 1_000,
            )
            .await?;
            baskrel_customer_accounts_postgres::save_address(
                tx,
                store,
                alice_account_id,
                &AddressInput {
                    address_id: 87_401_002,
                    kind: AddressKind::Shipping,
                    label: Some("Work".to_owned()),
                    is_default: true,
                    address: sample_address("20 Rue Alice"),
                },
                None,
                99,
                base_ts + 2_000,
            )
            .await?;

            // Carol old inactive account + 1 address (for enforce_retention)
            let mut carol_profile = BTreeMap::new();
            carol_profile.insert("display_name".to_owned(), "Carol Old".to_owned());
            baskrel_customer_accounts_postgres::register_account(
                tx,
                store,
                &RegistrationInput {
                    account_id: carol_account_id,
                    customer_id: carol_customer_id,
                    request_key: "e2e-carol-acct".to_owned(),
                    tier_key: "retail".to_owned(),
                    profile: carol_profile,
                },
                99,
                base_ts,
            )
            .await?;
            baskrel_customer_accounts_postgres::save_address(
                tx,
                store,
                carol_account_id,
                &AddressInput {
                    address_id: 87_401_003,
                    kind: AddressKind::Shipping,
                    label: None,
                    is_default: true,
                    address: sample_address("99 Rue Carol"),
                },
                None,
                99,
                base_ts + 1_000,
            )
            .await?;

            // Orders for Alice:
            // (a) Old closed & settled order (closed at base_ts + 1 DAY < erasure_now - 365d) -> ELIGIBLE FOR SCRUB
            baskrel_orders_postgres::accept(
                tx,
                order_alice_old_closed,
                &OrderMeta {
                    store_id: store,
                    customer_id: Some(alice_customer_id),
                    order_number: Some("E2E-ALICE-OLD".to_owned()),
                    channel: Some("web".to_owned()),
                },
                &sample_order(base_ts),
            )
            .await?;
            baskrel_orders_postgres::save_order_contact(
                tx,
                order_alice_old_closed,
                1,
                &sample_order_contact("alice@example.com", "10 Old Order St"),
                99,
                base_ts,
            )
            .await?;
            baskrel_orders_postgres::append_note(
                tx,
                order_alice_old_closed,
                &OrderNote::new(
                    1,
                    NoteVisibility::Internal,
                    Stamp {
                        actor: 99,
                        at_ms: base_ts + 500,
                    },
                    "Alice old order note".to_owned(),
                )
                .unwrap(),
            )
            .await?;
            baskrel_orders_postgres::record_shipment(
                tx,
                order_alice_old_closed,
                Cash::Cad,
                &parcel(base_ts + 500, "ALICE-PKG"),
            )
            .await?;
            sqlx::query(
                "INSERT INTO baskrel_orders.payment_references(payment_id,order_id,reference)
                 VALUES ($1::bigint::numeric,$1,'ALICE-TRF')",
            )
            .bind(order_alice_old_closed)
            .execute(&mut **tx)
            .await?;
            baskrel_orders_postgres::apply::<Cash, i64>(
                tx,
                order_alice_old_closed,
                Cash::Cad,
                Command {
                    id: 10,
                    expected: 0,
                    stamp: Stamp {
                        actor: 99,
                        at_ms: base_ts + DAY_MS,
                    },
                    action: Action::Cancel(Reason::CustomerRequest),
                },
            )
            .await?;

            // (b) Open order -> MUST BE RETAINED (OpenOrder)
            baskrel_orders_postgres::accept(
                tx,
                order_alice_open,
                &OrderMeta {
                    store_id: store,
                    customer_id: Some(alice_customer_id),
                    order_number: Some("E2E-ALICE-OPEN".to_owned()),
                    channel: Some("web".to_owned()),
                },
                &sample_order(base_ts + 390 * DAY_MS),
            )
            .await?;
            baskrel_orders_postgres::save_order_contact(
                tx,
                order_alice_open,
                1,
                &sample_order_contact("alice@example.com", "10 Open Order St"),
                99,
                base_ts + 390 * DAY_MS,
            )
            .await?;

            // (c) Closed order inside 365d accounting window (closed at base_ts + 380d) -> MUST BE RETAINED (AccountingRetentionWindow)
            baskrel_orders_postgres::accept(
                tx,
                order_alice_in_window,
                &OrderMeta {
                    store_id: store,
                    customer_id: Some(alice_customer_id),
                    order_number: Some("E2E-ALICE-WIN".to_owned()),
                    channel: Some("web".to_owned()),
                },
                &sample_order(base_ts + 379 * DAY_MS),
            )
            .await?;
            baskrel_orders_postgres::save_order_contact(
                tx,
                order_alice_in_window,
                1,
                &sample_order_contact("alice@example.com", "10 Window St"),
                99,
                base_ts + 379 * DAY_MS,
            )
            .await?;
            baskrel_orders_postgres::apply::<Cash, i64>(
                tx,
                order_alice_in_window,
                Cash::Cad,
                Command {
                    id: 10,
                    expected: 0,
                    stamp: Stamp {
                        actor: 99,
                        at_ms: base_ts + 380 * DAY_MS,
                    },
                    action: Action::Cancel(Reason::CustomerRequest),
                },
            )
            .await?;

            // Order for Carol: old closed & settled order (for enforce_retention)
            baskrel_orders_postgres::accept(
                tx,
                order_carol_old_closed,
                &OrderMeta {
                    store_id: store,
                    customer_id: Some(carol_customer_id),
                    order_number: Some("E2E-CAROL-OLD".to_owned()),
                    channel: Some("web".to_owned()),
                },
                &sample_order(base_ts),
            )
            .await?;
            baskrel_orders_postgres::save_order_contact(
                tx,
                order_carol_old_closed,
                1,
                &sample_order_contact("carol@example.com", "99 Carol Order St"),
                99,
                base_ts,
            )
            .await?;
            baskrel_orders_postgres::append_note(
                tx,
                order_carol_old_closed,
                &OrderNote::new(
                    1,
                    NoteVisibility::Internal,
                    Stamp {
                        actor: 99,
                        at_ms: base_ts + 500,
                    },
                    "Carol old order note".to_owned(),
                )
                .unwrap(),
            )
            .await?;
            baskrel_orders_postgres::record_shipment(
                tx,
                order_carol_old_closed,
                Cash::Cad,
                &parcel(base_ts + 500, "CAROL-PKG"),
            )
            .await?;
            sqlx::query(
                "INSERT INTO baskrel_orders.payment_references(payment_id,order_id,reference)
                 VALUES ($1::bigint::numeric,$1,'CAROL-TRF')",
            )
            .bind(order_carol_old_closed)
            .execute(&mut **tx)
            .await?;
            baskrel_orders_postgres::apply::<Cash, i64>(
                tx,
                order_carol_old_closed,
                Cash::Cad,
                Command {
                    id: 10,
                    expected: 0,
                    stamp: Stamp {
                        actor: 99,
                        at_ms: base_ts + DAY_MS,
                    },
                    action: Action::Cancel(Reason::CustomerRequest),
                },
            )
            .await?;

            // Forms: Alice + Carol
            let alice_inquiry = validate_inquiry(InquiryPayload::Contact(ContactInquiry {
                name: "Alice".to_owned(),
                email: "alice@example.com".to_owned(),
                phone: None,
                subject: "Hello".to_owned(),
                message: "Please help".to_owned(),
            }))
            .unwrap();
            baskrel_forms_postgres::submit(
                tx,
                store,
                "e2e-form-alice",
                [1u8; 32],
                &alice_inquiry,
                base_ts,
            )
            .await?;
            let carol_inquiry = validate_inquiry(InquiryPayload::Contact(ContactInquiry {
                name: "Carol".to_owned(),
                email: "carol@example.com".to_owned(),
                phone: None,
                subject: "Old".to_owned(),
                message: "Old question".to_owned(),
            }))
            .unwrap();
            baskrel_forms_postgres::submit(
                tx,
                store,
                "e2e-form-carol",
                [2u8; 32],
                &carol_inquiry,
                base_ts,
            )
            .await?;

            // Marketing: Alice opted in + trigger; Carol opted in then unsubscribed
            baskrel_marketing_postgres::record_opt_in(
                tx,
                store,
                "cust:e2e-alice",
                "alice@example.com",
                "checkout",
                base_ts,
            )
            .await?;
            let mpolicy = AbandonedCartPolicy {
                delay_ms: 3_600_000,
                cooldown_ms: 6 * 3_600_000,
                max_cart_age_ms: 2 * DAY_MS,
                attribution_window_ms: DAY_MS,
            };
            baskrel_marketing_postgres::run_abandoned_cart(
                tx,
                store,
                &mpolicy,
                &CartActivity {
                    cart_id: 87_401_001,
                    consent_subject: "cust:e2e-alice".to_owned(),
                    email: "alice@example.com".to_owned(),
                    opted_in: true,
                    last_activity_ms: base_ts,
                    converted_order_id: None,
                },
                base_ts + 2 * 3_600_000,
            )
            .await?;
            baskrel_marketing_postgres::record_opt_in(
                tx,
                store,
                "cust:e2e-carol",
                "carol@example.com",
                "web",
                base_ts,
            )
            .await?;
            baskrel_marketing_postgres::record_unsubscribe(
                tx,
                store,
                "cust:e2e-carol",
                "link",
                base_ts + 1_000,
            )
            .await?;

            // Mail: one sent mail with attachment for Alice + one old sent mail for Carol
            let mut sent_msg = OutboundMessage {
                idempotency_key: "e2e-alice-sent".to_owned(),
                event_key: "order.receipt".to_owned(),
                category: MailCategory::Transactional,
                sensitivity: Sensitivity::Standard,
                from_email: "orders@example.test".to_owned(),
                to_email: "alice@example.com".to_owned(),
                reply_to: None,
                consent_subject: None,
                subject: "Your receipt".to_owned(),
                text_body: "Thanks Alice".to_owned(),
                html_body: None,
                unsubscribe_url: None,
                attachments: vec![
                    MailAttachment::new("r.pdf", "application/pdf", b"%PDF-1.4".to_vec()).unwrap(),
                ],
            };
            baskrel_mail_postgres::enqueue(tx, store, base_ts, &sent_msg).await?;
            sent_msg.idempotency_key = "e2e-carol-old".to_owned();
            sent_msg.to_email = "carol@example.com".to_owned();
            sent_msg.attachments.clear();
            baskrel_mail_postgres::enqueue(tx, store, base_ts, &sent_msg).await?;

            Ok(())
        })
        .await
        .unwrap();

        // Deliver the 2 enqueued messages so they become 'sent'.
        let delivered = baskrel_mail_postgres::worker::process_outbox(
            &mut db,
            || base_ts + 1_000,
            10,
            &RetryPolicy::default(),
            &OkTransport,
            &AllowConsent,
        )
        .await
        .unwrap();
        assert_eq!(delivered.sent, 2);

        // Enqueue one pending mail for Alice so it is retained as InFlightMail.
        let alice_pending_id = transaction::<_, Error>(&mut db, async |tx| {
            let pending_msg = OutboundMessage {
                idempotency_key: "e2e-alice-pending".to_owned(),
                event_key: "order.shipping".to_owned(),
                category: MailCategory::Transactional,
                sensitivity: Sensitivity::Standard,
                from_email: "orders@example.test".to_owned(),
                to_email: "alice@example.com".to_owned(),
                reply_to: None,
                consent_subject: None,
                subject: "Shipped".to_owned(),
                text_body: "On its way".to_owned(),
                html_body: None,
                unsubscribe_url: None,
                attachments: Vec::new(),
            };
            Ok(
                baskrel_mail_postgres::enqueue(tx, store, base_ts + 10_000, &pending_msg)
                    .await?
                    .outbox_id,
            )
        })
        .await
        .unwrap();

        // 2. Full 5-domain export + erasure + retention sweep verification!
        transaction::<_, Error>(&mut db, async |tx| {
            let subject = PrivacySubject {
                customer_id: Some(alice_customer_id),
                account_id: Some(alice_account_id),
                email: Some("  ALICE@example.com ".to_owned()),
            };

            let exported = export_personal_data(tx, store, &subject).await?;
            let acct_export = exported.account.as_ref().unwrap();
            assert_eq!(acct_export.account.account_id, alice_account_id);
            assert_eq!(acct_export.addresses.len(), 2);
            assert_eq!(exported.orders.len(), 3);
            assert_eq!(exported.forms.len(), 1);
            assert_eq!(exported.marketing.consents.len(), 1);
            assert_eq!(exported.marketing.triggers.len(), 1);
            assert_eq!(exported.mail.messages.len(), 2);

            let dbg = format!("{exported:?}");
            assert!(!dbg.contains("alice@example.com"));
            assert!(!dbg.contains("10 Rue Alice"));
            assert!(!dbg.contains("Alice old order note"));
            assert!(!dbg.contains("ALICE-PKG"));
            assert!(!dbg.contains("ALICE-TRF"));

            // Erase Alice at base_ts + 400 days (365-day accounting window => cutoff = base_ts + 35d).
            let erasure = erase_personal_data(
                tx,
                store,
                "e2e-erasure-alice-1",
                &subject,
                99,
                erasure_now_ms,
            )
            .await?;
            assert!(!erasure.replayed);
            assert_eq!(erasure.accounts_erased, 1);
            assert_eq!(erasure.addresses_deleted, 2);
            assert_eq!(erasure.orders_scrubbed, 1);
            assert_eq!(erasure.order_contact_revisions_scrubbed, 1);
            assert_eq!(erasure.order_notes_scrubbed, 1);
            assert_eq!(erasure.order_shipments_scrubbed, 1);
            assert_eq!(erasure.order_payment_references_scrubbed, 1);
            assert_eq!(erasure.forms_scrubbed, 1);
            assert_eq!(erasure.marketing_consents_scrubbed, 1);
            assert_eq!(erasure.marketing_events_scrubbed, 1);
            assert_eq!(erasure.marketing_triggers_scrubbed, 1);
            assert_eq!(erasure.mail_messages_scrubbed, 1);
            assert_eq!(erasure.mail_attachments_scrubbed, 1);
            assert_eq!(erasure.mail_audits_scrubbed, 2);

            // Retained records explicitly report open order, in-window order, and in-flight mail!
            assert_eq!(erasure.retained_records.len(), 3);
            assert_eq!(erasure.retained_records[0].domain, "orders");
            assert_eq!(
                erasure.retained_records[0].record_id,
                order_alice_open.to_string()
            );
            assert_eq!(
                erasure.retained_records[0].reason,
                RetentionReason::OpenOrder
            );
            assert_eq!(erasure.retained_records[1].domain, "orders");
            assert_eq!(
                erasure.retained_records[1].record_id,
                order_alice_in_window.to_string()
            );
            assert_eq!(
                erasure.retained_records[1].reason,
                RetentionReason::AccountingRetentionWindow
            );
            assert_eq!(erasure.retained_records[2].domain, "mail");
            assert_eq!(
                erasure.retained_records[2].record_id,
                alice_pending_id.to_string()
            );
            assert_eq!(
                erasure.retained_records[2].reason,
                RetentionReason::InFlightMail
            );

            // Financial accounting rows on the scrubbed order remain 100% intact!
            let scrubbed_summary =
                baskrel_orders_postgres::get_order_summary(tx, store, order_alice_old_closed)
                    .await?
                    .unwrap();
            assert_eq!(
                scrubbed_summary.status,
                baskrel_orders_postgres::OrderStatus::Cancelled
            );
            assert_eq!(scrubbed_summary.balance_minor, 0);
            let replayed_order =
                baskrel_orders_postgres::load::<Cash, i64>(tx, order_alice_old_closed, Cash::Cad)
                    .await?;
            assert_eq!(replayed_order.original().totals.gross.minor, gross_minor);

            // Audit row holds zero raw PII and replays idempotently.
            let summary_text: String = sqlx::query_scalar(
                "SELECT summary_json::text
                 FROM baskrel_privacy.erasure_audit
                 WHERE store = $1 AND request_key = $2",
            )
            .bind(i64::try_from(store).unwrap())
            .bind("e2e-erasure-alice-1")
            .fetch_one(&mut **tx)
            .await?;
            assert!(!summary_text.contains("alice@example.com"));
            assert!(!summary_text.contains("10 Rue Alice"));

            let replay = erase_personal_data(
                tx,
                store,
                "e2e-erasure-alice-1",
                &subject,
                99,
                erasure_now_ms + 1_000,
            )
            .await?;
            assert!(replay.replayed);
            assert_eq!(replay.accounts_erased, erasure.accounts_erased);
            assert_eq!(replay.orders_scrubbed, erasure.orders_scrubbed);
            assert_eq!(replay.retained_records, erasure.retained_records);

            // A summary saved before parcels were counted still replays.
            sqlx::query(
                "UPDATE baskrel_privacy.erasure_audit
                 SET summary_json = summary_json - 'order_shipments_scrubbed'
                                                 - 'order_payment_references_scrubbed'
                 WHERE store = $1 AND request_key = 'e2e-erasure-alice-1'",
            )
            .bind(i64::try_from(store).unwrap())
            .execute(&mut **tx)
            .await?;
            let earlier = erase_personal_data(
                tx,
                store,
                "e2e-erasure-alice-1",
                &subject,
                99,
                erasure_now_ms + 1_000,
            )
            .await?;
            assert!(earlier.replayed);
            assert_eq!(earlier.order_shipments_scrubbed, 0);
            assert_eq!(earlier.order_payment_references_scrubbed, 0);

            // 3. Retention sweep at base_ts + 400 days sweeps Carol across ALL 5 domains!
            let sweep = enforce_retention(tx, store, 99, erasure_now_ms + 5_000).await?;
            assert_eq!(sweep.accounts_erased, 1); // Carol's inactive account
            assert_eq!(sweep.addresses_deleted, 1); // Carol's saved address
            assert_eq!(sweep.orders_scrubbed, 1); // Carol's old closed order
            assert_eq!(sweep.order_contact_revisions_scrubbed, 1);
            assert_eq!(sweep.order_notes_scrubbed, 1);
            assert_eq!(sweep.order_shipments_scrubbed, 1);
            assert_eq!(sweep.order_payment_references_scrubbed, 1);
            assert_eq!(sweep.forms_scrubbed, 1); // Carol's old form
            assert_eq!(sweep.marketing_consents_scrubbed, 1); // Carol's old unsubscribed consent
            assert_eq!(sweep.marketing_events_scrubbed, 2);
            assert_eq!(sweep.mail_messages_scrubbed, 1); // Carol's old sent mail
            assert_eq!(sweep.mail_audits_scrubbed, 2);
            assert_eq!(sweep.retained_records.len(), 1); // Alice's pending mail
            assert_eq!(
                sweep.retained_records[0].record_id,
                alice_pending_id.to_string()
            );
            assert_eq!(
                sweep.retained_records[0].reason,
                RetentionReason::InFlightMail
            );
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn account_only_subject_resolves_customer_id_for_orders_export_and_erasure() {
        let (_pool, mut db) = setup_pool_and_conn().await;
        let store = 87_402u64;
        let account_id = 87_402_001u64;
        let customer_id = 87_402_101u64;
        let order_id = 87_402_001i64;
        let base_ts = 100 * DAY_MS;
        let erasure_now_ms = base_ts + 400 * DAY_MS;

        transaction::<_, Error>(&mut db, async |tx| {
            save_retention_policy(
                tx,
                store,
                &RetentionPolicyInput {
                    inactive_account_days: Some(30),
                    order_pii_retention_days: 365,
                    forms_retention_days: None,
                    mail_retention_days: None,
                    marketing_retention_days: None,
                },
                None,
                99,
                base_ts,
            )
            .await?;
            baskrel_customer_accounts_postgres::upsert_tier_def(
                tx,
                store,
                TierDefInput {
                    tier_key: "retail".to_owned(),
                    approval_required: false,
                    active: true,
                },
                None,
                99,
                base_ts,
            )
            .await?;
            baskrel_customer_accounts_postgres::register_account(
                tx,
                store,
                &RegistrationInput {
                    account_id,
                    customer_id,
                    request_key: "acct-only-reg".to_owned(),
                    tier_key: "retail".to_owned(),
                    profile: BTreeMap::new(),
                },
                99,
                base_ts,
            )
            .await?;

            baskrel_orders_postgres::accept(
                tx,
                order_id,
                &OrderMeta {
                    store_id: store,
                    customer_id: Some(customer_id),
                    order_number: Some("ACCT-ONLY-1".to_owned()),
                    channel: Some("web".to_owned()),
                },
                &sample_order(base_ts),
            )
            .await?;
            baskrel_orders_postgres::save_order_contact(
                tx,
                order_id,
                1,
                &sample_order_contact("linked@example.com", "50 Linked St"),
                99,
                base_ts,
            )
            .await?;
            baskrel_orders_postgres::append_note(
                tx,
                order_id,
                &OrderNote::new(
                    1,
                    NoteVisibility::Internal,
                    Stamp {
                        actor: 99,
                        at_ms: base_ts + 500,
                    },
                    "Linked account note".to_owned(),
                )
                .unwrap(),
            )
            .await?;
            baskrel_orders_postgres::apply::<Cash, i64>(
                tx,
                order_id,
                Cash::Cad,
                Command {
                    id: 10,
                    expected: 0,
                    stamp: Stamp {
                        actor: 99,
                        at_ms: base_ts + DAY_MS,
                    },
                    action: Action::Cancel(Reason::CustomerRequest),
                },
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

        transaction::<_, Error>(&mut db, async |tx| {
            // Supply ONLY account_id (no customer_id, no email).
            let subject = PrivacySubject {
                customer_id: None,
                account_id: Some(account_id),
                email: None,
            };

            let exported = export_personal_data(tx, store, &subject).await?;
            assert_eq!(exported.customer_id, Some(customer_id));
            assert!(exported.account.is_some());
            assert_eq!(exported.orders.len(), 1);
            assert_eq!(exported.orders[0].order_id, order_id);

            let report =
                erase_personal_data(tx, store, "acct-only-erasure", &subject, 99, erasure_now_ms)
                    .await?;
            assert_eq!(report.accounts_erased, 1);
            assert_eq!(report.orders_scrubbed, 1);
            assert_eq!(report.order_contact_revisions_scrubbed, 1);
            assert_eq!(report.order_notes_scrubbed, 1);

            let c = baskrel_orders_postgres::load_order_contact(tx, store, order_id)
                .await?
                .unwrap();
            assert_eq!(c.contact, None);
            assert_eq!(c.scrubbed_at_ms, Some(erasure_now_ms));
            Ok(())
        })
        .await
        .unwrap();
    }
}
