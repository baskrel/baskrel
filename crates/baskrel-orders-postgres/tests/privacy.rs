use baskrel_access::{Access, Actor, Challenge, Outcome, Profile, Request, Verifier};
use baskrel_cart::{Kind, Line, Promotion, quote};
use baskrel_orders::{Action, NoteVisibility, Order, OrderNote, Reason, Stamp};
use baskrel_orders_postgres::{
    Command, Currency, Error, OrderContact, OrderContactCommand, OrderContactPermission, OrderMeta,
    OrderRetentionReason, OrderStatus, RetainedOrder, Shipment, accept, append_note, apply,
    erase_order_personal_data, export_order_personal_data, get_order_summary, list_notes,
    list_shipments, load, load_order_contact, load_order_contact_history, migrate, record_shipment,
    save_order_contact, scrub_orders_older_than, update_order_contact,
};
use baskrel_postgres::transaction;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{ContactDetails, Money, PostalAddress, Quantity};
use sqlx::{Connection, PgConnection};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Cash {
    Cad,
}

impl Currency for Cash {
    fn code(self) -> &'static str {
        "CAD"
    }
}

struct AcceptAllProof;
impl Verifier for AcceptAllProof {
    type Proof = ();
    fn verify(&self, _challenge: Challenge, _proof: &Self::Proof) -> bool {
        true
    }
}

async fn connect_fresh() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    migrate(&mut db).await.unwrap();
    #[cfg(feature = "payments")]
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    db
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

fn sample_contact(email: &str, line1: &str) -> OrderContact {
    OrderContact {
        contact: ContactDetails {
            email: email.into(),
            name: Some("Alice Buyer".into()),
            phone: Some("+1-514-555-0100".into()),
        },
        billing: Some(PostalAddress {
            recipient_name: Some("Alice Buyer".into()),
            company: None,
            line1: line1.into(),
            line2: None,
            city: "Montreal".into(),
            region: Some("QC".into()),
            postal_code: Some("H2X 1Y4".into()),
            country: "CA".into(),
            phone: None,
        }),
        shipping: None,
    }
}

#[cfg(feature = "buyers")]
#[tokio::test]
#[ignore]
async fn guest_access_is_one_purchase_until_the_exclusive_deadline() {
    use baskrel_orders_postgres::guest::*;
    let mut db = connect_fresh().await;
    let (guest, proof, link) = transaction::<_, Error>(&mut db, async |tx| {
        let id = 87500481;
        let store = 875004;
        let meta = OrderMeta {
            channel: Some("online".into()),
            ..OrderMeta::for_store(store)
        };
        accept(tx, id, &meta, &sample_order(1000)).await?;
        save_order_contact(
            tx,
            id,
            1,
            &sample_contact("first@example.org", "123 Example"),
            17,
            1000,
        )
        .await?;
        let guest = Guest { store, id };
        let link = guest.issue(tx, Default::default(), || 1000).await?.unwrap();
        assert_eq!(link.destination(), "first@example.org");
        assert_eq!(format!("{link:?}"), "[redacted]");
        let view = guest
            .track(tx, link.secret(), || 2_592_000_999)
            .await?
            .unwrap();
        assert_eq!((view.gross_minor, view.items[0].thousandths), (2100, 2000));
        assert!(!format!("{view:?}").contains("Example"));
        assert!(
            guest
                .track(tx, link.secret(), || 2_592_001_000)
                .await?
                .is_none()
        );
        assert!(
            Guest { id: id + 1, store }
                .track(tx, link.secret(), || 1000)
                .await?
                .is_none()
        );
        assert!(
            guest
                .track(tx, "first@example.org", || 1000)
                .await?
                .is_none()
        );
        let edited = sample_contact("changed@example.org", "456 Example");
        let permit = mint_confirmed_permit(
            store,
            17,
            OrderContactCommand::new(store, id, 0, 2, &edited, None).unwrap(),
        );
        update_order_contact(tx, id, 0, 2, &edited, None, permit, 2000).await?;
        assert!(
            guest
                .challenge(tx, "changed@example.org", || 3000)
                .await?
                .is_none()
        );
        let proof = guest
            .challenge(tx, "first@example.org", || 3000)
            .await?
            .unwrap();
        assert_eq!(proof.destination(), "first@example.org");
        assert!(
            guest
                .replace(tx, link.secret(), Default::default(), || 4000)
                .await?
                .is_none()
        );
        assert!(guest.track(tx, link.secret(), || 4000).await?.is_some());
        Ok((guest, proof, link))
    })
    .await
    .unwrap();
    let mut db2 = connect_fresh().await;
    let rotate = async |conn: &mut PgConnection| {
        transaction::<_, Error>(conn, async |tx| {
            guest
                .replace(tx, proof.secret(), Lifetime(1.try_into().unwrap()), || 5000)
                .await
        })
        .await
        .unwrap()
    };
    let (a, b) = tokio::join!(rotate(&mut db), rotate(&mut db2));
    assert_ne!(a.is_some(), b.is_some());
    let new = a.or(b).unwrap();
    transaction::<_, Error>(&mut db, async |tx| {
        assert!(guest.track(tx, link.secret(), || 6000).await?.is_none());
        assert!(guest.track(tx, new.secret(), || 6000).await?.is_some());
        assert!(
            guest
                .track(tx, new.secret(), || 86_405_000)
                .await?
                .is_none()
        );
        let proof = guest
            .challenge(tx, "first@example.org", || 6000)
            .await?
            .unwrap();
        erase_order_personal_data(tx, guest.store, None, Some("first@example.org"), 0, 7000)
            .await?;
        assert!(guest.track(tx, new.secret(), || 7001).await?.is_none());
        assert!(
            guest
                .replace(tx, proof.secret(), Default::default(), || 7001)
                .await?
                .is_none()
        );
        assert!(
            guest
                .challenge(tx, "first@example.org", || 7001)
                .await?
                .is_none()
        );
        assert!(
            guest
                .issue(tx, Default::default(), || 7001)
                .await?
                .is_none()
        );
        Ok(())
    })
    .await
    .unwrap();
}

fn parcel(at_ms: i64, tracking_number: &str) -> Shipment {
    Shipment {
        id: 1,
        expected: 0,
        stamp: Stamp { actor: 17, at_ms },
        carrier: "Test Express".into(),
        tracking_number: tracking_number.into(),
        items: [(1, Quantity::from_thousandths(1_000, 1))].into(),
    }
}

fn mint_confirmed_permit(
    store_id: u64,
    person: u64,
    command: OrderContactCommand,
) -> baskrel_access::Authorized<OrderContactCommand> {
    let mut access = Access::bootstrap(
        store_id,
        person,
        [OrderContactPermission::Edit],
        1001,
        AcceptAllProof,
    );
    let actor = Actor {
        store: store_id,
        person,
        profile: Profile::Admin,
        client: 1,
    };
    let session = access.sign_in(actor, 100, 10_000).unwrap();
    let challenge = access
        .propose(session, 101, 5_000, Request::Perform(command.clone()))
        .unwrap();
    match access
        .confirm(session, 102, challenge, &(), Request::Perform(command))
        .unwrap()
    {
        Outcome::Permit(permit) => permit,
        other => panic!("expected permit, got {other:?}"),
    }
}

#[tokio::test]
#[ignore]
async fn export_and_erase_orders_enforce_retention_and_preserve_ledger() {
    let mut db = connect_fresh().await;
    let store = 87_601;
    let other_store = 87_602;
    let customer_id = 87_601_001u64;
    let gross_minor = sample_order(1_000).original().totals.gross.minor;

    let id_eligible = 87_601_001i64;
    let id_open = 87_601_002i64;
    let id_in_window = 87_601_003i64;
    let id_other_store = 87_602_001i64;

    transaction::<_, Error>(&mut db, async |tx| {
        let meta = |s: u64, num: &str| OrderMeta {
            store_id: s,
            customer_id: Some(customer_id),
            order_number: Some(num.to_owned()),
            channel: Some("web".to_owned()),
        };

        // 1. Eligible closed & settled order (cancelled_ms = 2_000 < cutoff 10_000).
        accept(
            tx,
            id_eligible,
            &meta(store, "PRIV-1"),
            &sample_order(1_000),
        )
        .await?;
        save_order_contact(
            tx,
            id_eligible,
            1,
            &sample_contact("alice@example.com", "100 Old St"),
            17,
            1_000,
        )
        .await?;
        let edited_contact = sample_contact("alice.edited@example.com", "200 New St");
        let permit = mint_confirmed_permit(
            store,
            17,
            OrderContactCommand::new(store, id_eligible, 0, 2, &edited_contact, Some("typo_fix"))
                .unwrap(),
        );
        update_order_contact(
            tx,
            id_eligible,
            0,
            2,
            &edited_contact,
            Some("typo_fix"),
            permit,
            1_100,
        )
        .await?;
        append_note(
            tx,
            id_eligible,
            &OrderNote::new(
                1,
                NoteVisibility::Internal,
                Stamp {
                    actor: 17,
                    at_ms: 1_200,
                },
                "VIP customer private note".to_owned(),
            )?,
        )
        .await?;
        append_note(
            tx,
            id_eligible,
            &OrderNote::new(
                2,
                NoteVisibility::CustomerVisible,
                Stamp {
                    actor: 17,
                    at_ms: 1_300,
                },
                "Leave at side door".to_owned(),
            )?,
        )
        .await?;
        apply::<Cash, i64>(
            tx,
            id_eligible,
            Cash::Cad,
            Command {
                id: 10,
                expected: 0,
                stamp: Stamp {
                    actor: 17,
                    at_ms: 2_000,
                },
                action: Action::Cancel(Reason::CustomerRequest),
            },
        )
        .await?;

        // 2. Open order -> retained (OpenOrder).
        accept(tx, id_open, &meta(store, "PRIV-2"), &sample_order(1_000)).await?;
        save_order_contact(
            tx,
            id_open,
            1,
            &sample_contact("alice@example.com", "100 Open St"),
            17,
            1_000,
        )
        .await?;

        // 3. Closed & settled order inside accounting retention window (cancelled_ms = 12_000 >= cutoff 10_000).
        accept(
            tx,
            id_in_window,
            &meta(store, "PRIV-3"),
            &sample_order(11_000),
        )
        .await?;
        save_order_contact(
            tx,
            id_in_window,
            1,
            &sample_contact("alice@example.com", "100 Window St"),
            17,
            11_000,
        )
        .await?;
        apply::<Cash, i64>(
            tx,
            id_in_window,
            Cash::Cad,
            Command {
                id: 10,
                expected: 0,
                stamp: Stamp {
                    actor: 17,
                    at_ms: 12_000,
                },
                action: Action::Cancel(Reason::CustomerRequest),
            },
        )
        .await?;

        // 4. Same customer in another store -> isolated!
        accept(
            tx,
            id_other_store,
            &meta(other_store, "PRIV-OTHER"),
            &sample_order(1_000),
        )
        .await?;
        save_order_contact(
            tx,
            id_other_store,
            1,
            &sample_contact("alice@example.com", "999 Other St"),
            17,
            1_000,
        )
        .await?;
        apply::<Cash, i64>(
            tx,
            id_other_store,
            Cash::Cad,
            Command {
                id: 10,
                expected: 0,
                stamp: Stamp {
                    actor: 17,
                    at_ms: 2_000,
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
        // Export by email (matches even edited historical email via revisions!) + customer_id.
        let exported =
            export_order_personal_data(tx, store, Some(customer_id), Some("ALICE@example.com"))
                .await?;
        assert_eq!(exported.len(), 3);
        assert_eq!(exported[0].order_id, id_eligible);
        assert_eq!(exported[0].status, OrderStatus::Cancelled);
        assert_eq!(exported[0].balance_minor, 0);
        assert_eq!(exported[0].contact_history.len(), 2);
        assert_eq!(exported[0].notes.len(), 2);

        // Redacted Debug must not leak emails, street addresses, or note bodies.
        let dbg = format!("{exported:?}");
        assert!(!dbg.contains("alice@example.com"));
        assert!(!dbg.contains("alice.edited@example.com"));
        assert!(!dbg.contains("100 Old St"));
        assert!(!dbg.contains("VIP customer private note"));

        // Erase with accounting_cutoff_ms = 10_000.
        let report = erase_order_personal_data(
            tx,
            store,
            Some(customer_id),
            Some("alice@example.com"),
            10_000,
            20_000,
        )
        .await?;
        assert_eq!(report.orders_scrubbed, 1);
        assert_eq!(report.contact_revisions_scrubbed, 2);
        assert_eq!(report.notes_scrubbed, 2);
        assert_eq!(
            report.retained_orders,
            vec![
                RetainedOrder {
                    order_id: id_open,
                    reason: OrderRetentionReason::OpenOrder,
                },
                RetainedOrder {
                    order_id: id_in_window,
                    reason: OrderRetentionReason::AccountingRetentionWindow,
                },
            ]
        );

        // Order 1's contacts, contact revisions, and notes are scrubbed.
        let c1 = load_order_contact(tx, store, id_eligible).await?.unwrap();
        assert_eq!(c1.contact, None);
        assert_eq!(c1.billing, None);
        assert_eq!(c1.scrubbed_at_ms, Some(20_000));
        let h1 = load_order_contact_history(tx, store, id_eligible).await?;
        assert_eq!(h1.len(), 2);
        assert!(h1.iter().all(|r| {
            r.contact.is_none() && r.reason.is_none() && r.scrubbed_at_ms == Some(20_000)
        }));
        let n1 = list_notes(tx, id_eligible).await?;
        assert_eq!(n1.len(), 2);
        assert!(n1.iter().all(|n| n.body == "[redacted]"));

        // Order 1's immutable accounting ledger and summary are completely untouched.
        let summary = get_order_summary(tx, store, id_eligible).await?.unwrap();
        assert_eq!(summary.status, OrderStatus::Cancelled);
        assert_eq!(summary.balance_minor, 0);
        let replayed = load::<Cash, i64>(tx, id_eligible, Cash::Cad).await?;
        assert_eq!(replayed.original().totals.gross.minor, gross_minor);

        // Retained orders keep their contacts untouched.
        for retained in &report.retained_orders {
            let c = load_order_contact(tx, store, retained.order_id)
                .await?
                .unwrap();
            assert!(c.contact.is_some());
            assert_eq!(c.scrubbed_at_ms, None);
        }

        // Other store order completely untouched.
        let other = load_order_contact(tx, other_store, id_other_store)
            .await?
            .unwrap();
        assert!(other.contact.is_some());

        // Idempotent second erase scrubs 0 and reports same retained orders.
        let report2 = erase_order_personal_data(
            tx,
            store,
            Some(customer_id),
            Some("alice@example.com"),
            10_000,
            21_000,
        )
        .await?;
        assert_eq!(report2.orders_scrubbed, 0);
        assert_eq!(report2.contact_revisions_scrubbed, 0);
        assert_eq!(report2.notes_scrubbed, 0);
        assert_eq!(report2.retained_orders, report.retained_orders);
        Ok(())
    })
    .await
    .unwrap();
}

#[cfg(feature = "payments")]
mod payments_privacy_tests {
    use super::*;
    use baskrel_orders::payments::{
        Attempt, Kind as PaymentKind, Outcome as PaymentOutcome, Payment, Resolution,
    };

    #[tokio::test]
    #[ignore]
    async fn erase_retains_unsettled_balance_and_pending_payment_while_scrubbing_completed() {
        let mut db = connect_fresh().await;
        let store = 87_620;
        let customer_id = 87_620_001u64;
        let gross_minor = sample_order(1_000).original().totals.gross.minor;

        let id_completed = 87_620_001i64;
        let id_unsettled = 87_620_002i64;
        let id_pending_refund = 87_620_003i64;
        let id_pending_capture = 87_620_004i64;

        transaction::<_, Error>(&mut db, async |tx| {
            let meta = |num: &str| OrderMeta {
                store_id: store,
                customer_id: Some(customer_id),
                order_number: Some(num.to_owned()),
                channel: Some("web".to_owned()),
            };

            // 1. Completed & settled outside retention window -> scrubbed.
            accept(tx, id_completed, &meta("PAY-1"), &sample_order(1_000)).await?;
            save_order_contact(
                tx,
                id_completed,
                1,
                &sample_contact("pay@example.com", "1 Paid St"),
                17,
                1_000,
            )
            .await?;
            apply::<Cash, i64>(
                tx,
                id_completed,
                Cash::Cad,
                Command {
                    id: 10,
                    expected: 0,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: 1_500,
                    },
                    action: Action::Payment(Payment {
                        id: 1,
                        kind: PaymentKind::Capture,
                        amount: Money::from_minor(gross_minor, Cash::Cad),
                    }),
                },
            )
            .await?;
            apply::<Cash, i64>(
                tx,
                id_completed,
                Cash::Cad,
                Command {
                    id: 11,
                    expected: 1,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: 2_000,
                    },
                    action: Action::Complete,
                },
            )
            .await?;

            // 2. Completed + partial return leaving refund balance owed -> UnsettledBalance.
            accept(tx, id_unsettled, &meta("PAY-2"), &sample_order(1_000)).await?;
            save_order_contact(
                tx,
                id_unsettled,
                1,
                &sample_contact("pay@example.com", "2 Return St"),
                17,
                1_000,
            )
            .await?;
            apply::<Cash, i64>(
                tx,
                id_unsettled,
                Cash::Cad,
                Command {
                    id: 10,
                    expected: 0,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: 1_500,
                    },
                    action: Action::Payment(Payment {
                        id: 2,
                        kind: PaymentKind::Capture,
                        amount: Money::from_minor(gross_minor, Cash::Cad),
                    }),
                },
            )
            .await?;
            apply::<Cash, i64>(
                tx,
                id_unsettled,
                Cash::Cad,
                Command {
                    id: 11,
                    expected: 1,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: 2_000,
                    },
                    action: Action::Complete,
                },
            )
            .await?;
            apply::<Cash, i64>(
                tx,
                id_unsettled,
                Cash::Cad,
                Command {
                    id: 12,
                    expected: 2,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: 2_100,
                    },
                    action: Action::Return {
                        line_id: 1,
                        quantity: Quantity::from_thousandths(1_000, 1),
                    },
                },
            )
            .await?;

            // 3. Completed & settled with pending refund attempt -> PendingPayment.
            accept(tx, id_pending_refund, &meta("PAY-3"), &sample_order(1_000)).await?;
            save_order_contact(
                tx,
                id_pending_refund,
                1,
                &sample_contact("pay@example.com", "3 Pending St"),
                17,
                1_000,
            )
            .await?;
            let cap_attempt = Attempt {
                id: 30,
                account: "merchant-1".to_owned(),
                amount: Money::from_minor(gross_minor, Cash::Cad),
            };
            apply::<Cash, i64>(
                tx,
                id_pending_refund,
                Cash::Cad,
                Command {
                    id: 10,
                    expected: 0,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: 1_400,
                    },
                    action: Action::RequestCapture(cap_attempt.clone()),
                },
            )
            .await?;
            apply::<Cash, i64>(
                tx,
                id_pending_refund,
                Cash::Cad,
                Command {
                    id: 11,
                    expected: 1,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: 1_500,
                    },
                    action: Action::ResolveCapture(Resolution {
                        attempt: cap_attempt,
                        occurred_ms: 1_500,
                        outcome: PaymentOutcome::Captured {
                            reference: "cap-ref-30".to_owned(),
                        },
                    }),
                },
            )
            .await?;
            apply::<Cash, i64>(
                tx,
                id_pending_refund,
                Cash::Cad,
                Command {
                    id: 12,
                    expected: 2,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: 2_000,
                    },
                    action: Action::Complete,
                },
            )
            .await?;
            apply::<Cash, i64>(
                tx,
                id_pending_refund,
                Cash::Cad,
                Command {
                    id: 13,
                    expected: 3,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: 2_050,
                    },
                    action: Action::Return {
                        line_id: 1,
                        quantity: Quantity::from_thousandths(1_000, 1),
                    },
                },
            )
            .await?;
            apply::<Cash, i64>(
                tx,
                id_pending_refund,
                Cash::Cad,
                Command {
                    id: 14,
                    expected: 4,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: 2_100,
                    },
                    action: Action::RequestRefund {
                        capture_id: 30,
                        attempt: Attempt {
                            id: 50,
                            account: "merchant-1".to_owned(),
                            amount: Money::from_minor(500, Cash::Cad),
                        },
                    },
                },
            )
            .await?;

            accept(tx, id_pending_capture, &meta("PAY-4"), &sample_order(1_000)).await?;
            save_order_contact(
                tx,
                id_pending_capture,
                1,
                &sample_contact("pay@example.com", "4 Pending St"),
                17,
                1_000,
            )
            .await?;
            apply::<Cash, i64>(
                tx,
                id_pending_capture,
                Cash::Cad,
                Command {
                    id: 10,
                    expected: 0,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: 1_400,
                    },
                    action: Action::RequestCapture(Attempt {
                        id: 60,
                        account: "merchant-1".to_owned(),
                        amount: Money::from_minor(gross_minor, Cash::Cad),
                    }),
                },
            )
            .await?;
            apply::<Cash, i64>(
                tx,
                id_pending_capture,
                Cash::Cad,
                Command {
                    id: 11,
                    expected: 1,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: 2_000,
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
            let report = erase_order_personal_data(
                tx,
                store,
                Some(customer_id),
                Some("pay@example.com"),
                10_000,
                20_000,
            )
            .await?;
            assert_eq!(report.orders_scrubbed, 1);
            assert_eq!(report.contact_revisions_scrubbed, 1);
            assert_eq!(
                report.retained_orders,
                vec![
                    RetainedOrder {
                        order_id: id_unsettled,
                        reason: OrderRetentionReason::UnsettledBalance,
                    },
                    RetainedOrder {
                        order_id: id_pending_refund,
                        reason: OrderRetentionReason::PendingPayment,
                    },
                    RetainedOrder {
                        order_id: id_pending_capture,
                        reason: OrderRetentionReason::PendingPayment,
                    },
                ]
            );

            let sweep = scrub_orders_older_than(tx, store, 10_000, 21_000).await?;
            assert_eq!(sweep.orders_scrubbed, 0);
            assert!(sweep.retained_orders.is_empty());
            for id in [id_unsettled, id_pending_refund, id_pending_capture] {
                assert_eq!(
                    load_order_contact(tx, store, id)
                        .await?
                        .unwrap()
                        .scrubbed_at_ms,
                    None
                );
            }

            // Completed order accounting summary preserved intact.
            let summary = get_order_summary(tx, store, id_completed).await?.unwrap();
            assert_eq!(summary.gross_minor, gross_minor);
            assert_eq!(summary.captured_minor, gross_minor);
            assert_eq!(summary.balance_minor, 0);
            assert_eq!(
                load_order_contact(tx, store, id_completed)
                    .await?
                    .unwrap()
                    .scrubbed_at_ms,
                Some(20_000)
            );
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn erase_and_sweep_retain_open_authorization_and_pending_auth_operation() {
        let mut db = connect_fresh().await;
        let store = 87_621;
        let customer_id = 87_621_001u64;
        let gross_minor = sample_order(1_000).original().totals.gross.minor;

        let id_open_auth = 87_621_001i64;
        let id_pending_auth_op = 87_621_002i64;

        transaction::<_, Error>(&mut db, async |tx| {
            let meta = |num: &str| OrderMeta {
                store_id: store,
                customer_id: Some(customer_id),
                order_number: Some(num.to_owned()),
                channel: Some("web".to_owned()),
            };

            // 1. Cancelled & settled order outside retention window with an OPEN authorization.
            accept(tx, id_open_auth, &meta("AUTH-OPEN"), &sample_order(1_000)).await?;
            save_order_contact(
                tx,
                id_open_auth,
                1,
                &sample_contact("auth@example.com", "1 Open Auth St"),
                17,
                1_000,
            )
            .await?;
            baskrel_orders_postgres::request_authorize::<Cash, i64>(
                tx,
                id_open_auth,
                Cash::Cad,
                87_621_101,
                "merchant-auth",
                Money::from_minor(gross_minor, Cash::Cad),
                "prov-open-1",
                1_200,
                50_000,
            )
            .await?;
            let approved = baskrel_payments::gateway::GatewayOutcome::Approved {
                provider_ref: baskrel_payments::ProviderReference::new("prov-open-1", "txn-open-1")
                    .unwrap(),
                occurred_ms: 1_300,
            };
            baskrel_payments_postgres::resolve_authorize(
                tx,
                87_621_101,
                "CAD",
                Cash::Cad,
                &approved,
            )
            .await
            .map_err(Error::Payment)?;
            apply::<Cash, i64>(
                tx,
                id_open_auth,
                Cash::Cad,
                Command {
                    id: 10,
                    expected: 0,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: 2_000,
                    },
                    action: Action::Cancel(Reason::CustomerRequest),
                },
            )
            .await?;

            // 2. Cancelled & settled order outside retention window with a PENDING authorization operation.
            accept(
                tx,
                id_pending_auth_op,
                &meta("AUTH-PENDING"),
                &sample_order(1_000),
            )
            .await?;
            save_order_contact(
                tx,
                id_pending_auth_op,
                1,
                &sample_contact("auth@example.com", "2 Pending Auth Op St"),
                17,
                1_000,
            )
            .await?;
            baskrel_orders_postgres::request_authorize::<Cash, i64>(
                tx,
                id_pending_auth_op,
                Cash::Cad,
                87_621_102,
                "merchant-auth",
                Money::from_minor(gross_minor, Cash::Cad),
                "prov-pend-1",
                1_200,
                50_000,
            )
            .await?;
            apply::<Cash, i64>(
                tx,
                id_pending_auth_op,
                Cash::Cad,
                Command {
                    id: 10,
                    expected: 0,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: 2_000,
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
            // erase_order_personal_data must retain BOTH as PendingPayment and scrub 0.
            let report = erase_order_personal_data(
                tx,
                store,
                Some(customer_id),
                Some("auth@example.com"),
                10_000,
                20_000,
            )
            .await?;
            assert_eq!(report.orders_scrubbed, 0);
            assert_eq!(report.contact_revisions_scrubbed, 0);
            assert_eq!(
                report.retained_orders,
                vec![
                    RetainedOrder {
                        order_id: id_open_auth,
                        reason: OrderRetentionReason::PendingPayment,
                    },
                    RetainedOrder {
                        order_id: id_pending_auth_op,
                        reason: OrderRetentionReason::PendingPayment,
                    },
                ]
            );

            // scrub_orders_older_than must skip BOTH and scrub 0.
            let sweep = scrub_orders_older_than(tx, store, 10_000, 20_000).await?;
            assert_eq!(sweep.orders_scrubbed, 0);
            assert_eq!(sweep.contact_revisions_scrubbed, 0);

            for oid in [id_open_auth, id_pending_auth_op] {
                let c = load_order_contact(tx, store, oid).await?.unwrap();
                assert!(c.contact.is_some());
                assert_eq!(c.scrubbed_at_ms, None);
            }
            Ok(())
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
#[ignore]
async fn scrub_orders_older_than_and_notes_db_check() {
    let mut db = connect_fresh().await;
    let store = 87_610;
    let id_old_cancelled = 87_610_001i64;
    let id_new_cancelled = 87_610_002i64;

    transaction::<_, Error>(&mut db, async |tx| {
        accept(
            tx,
            id_old_cancelled,
            &OrderMeta::for_store(store),
            &sample_order(1_000),
        )
        .await?;
        save_order_contact(
            tx,
            id_old_cancelled,
            1,
            &sample_contact("old@example.com", "1 Old Ln"),
            17,
            1_000,
        )
        .await?;
        append_note(
            tx,
            id_old_cancelled,
            &OrderNote::new(
                1,
                NoteVisibility::Internal,
                Stamp {
                    actor: 17,
                    at_ms: 1_100,
                },
                "Cancelled because customer moved".to_owned(),
            )?,
        )
        .await?;
        apply::<Cash, i64>(
            tx,
            id_old_cancelled,
            Cash::Cad,
            Command {
                id: 10,
                expected: 0,
                stamp: Stamp {
                    actor: 17,
                    at_ms: 2_000,
                },
                action: Action::Cancel(Reason::CustomerRequest),
            },
        )
        .await?;

        accept(
            tx,
            id_new_cancelled,
            &OrderMeta::for_store(store),
            &sample_order(8_000),
        )
        .await?;
        save_order_contact(
            tx,
            id_new_cancelled,
            1,
            &sample_contact("new@example.com", "2 New Ln"),
            17,
            8_000,
        )
        .await?;
        append_note(
            tx,
            id_new_cancelled,
            &OrderNote::new(
                1,
                NoteVisibility::Internal,
                Stamp {
                    actor: 17,
                    at_ms: 8_100,
                },
                "Recent cancel note".to_owned(),
            )?,
        )
        .await?;
        apply::<Cash, i64>(
            tx,
            id_new_cancelled,
            Cash::Cad,
            Command {
                id: 10,
                expected: 0,
                stamp: Stamp {
                    actor: 17,
                    at_ms: 9_000,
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
        // Validation checks.
        assert!(matches!(
            export_order_personal_data(tx, store, None, None).await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            export_order_personal_data(tx, 0, Some(1), None).await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            scrub_orders_older_than(tx, store, -1, 15_000).await,
            Err(Error::Invalid)
        ));

        let report = scrub_orders_older_than(tx, store, 5_000, 15_000).await?;
        assert_eq!(report.orders_scrubbed, 1);
        assert_eq!(report.contact_revisions_scrubbed, 1);
        assert_eq!(report.notes_scrubbed, 1);
        assert!(report.retained_orders.is_empty());

        assert_eq!(
            load_order_contact(tx, store, id_old_cancelled)
                .await?
                .unwrap()
                .scrubbed_at_ms,
            Some(15_000)
        );
        assert_eq!(
            list_notes(tx, id_old_cancelled).await?[0].body,
            "[redacted]"
        );
        assert_eq!(
            load_order_contact(tx, store, id_new_cancelled)
                .await?
                .unwrap()
                .scrubbed_at_ms,
            None
        );

        // DB CHECK prevents setting notes.scrubbed_at_ms while keeping unredacted body.
        let check_err = sqlx::query(
            "UPDATE baskrel_orders.notes
             SET scrubbed_at_ms = 16000
             WHERE order_id = $1",
        )
        .bind(id_new_cancelled)
        .execute(&mut **tx)
        .await;
        assert!(check_err.is_err());

        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn sweep_finds_isolated_contact_history_and_note_and_respects_cutoff() {
    let mut db = connect_fresh().await;
    #[cfg(not(feature = "payments"))]
    assert!(
        sqlx::query_scalar::<_, Option<String>>("SELECT to_regnamespace('baskrel_payments')::text")
            .fetch_one(&mut db)
            .await
            .unwrap()
            .is_none()
    );
    let store = 87_660;
    let other_store = 87_661;
    let customer = 87_660_001;
    let current_contact = 87_660_001i64;
    let contact_history = 87_660_002i64;
    let note_only = 87_660_003i64;
    let at_cutoff = 87_660_004i64;
    let after_cutoff = 87_660_005i64;
    let other_store_order = 87_661_001i64;

    transaction::<_, Error>(&mut db, async |tx| {
        for (id, order_store, closed) in [
            (current_contact, store, 9_999),
            (contact_history, store, 9_999),
            (note_only, store, 9_999),
            (at_cutoff, store, 10_000),
            (after_cutoff, store, 10_001),
            (other_store_order, other_store, 9_999),
        ] {
            let meta = OrderMeta {
                customer_id: Some(customer),
                ..OrderMeta::for_store(order_store)
            };
            accept(tx, id, &meta, &sample_order(1_000)).await?;
            if id == note_only {
                append_note(
                    tx,
                    id,
                    &OrderNote::new(
                        1,
                        NoteVisibility::Internal,
                        Stamp {
                            actor: 17,
                            at_ms: 1_100,
                        },
                        "private note".to_owned(),
                    )?,
                )
                .await?;
            } else {
                save_order_contact(
                    tx,
                    id,
                    1,
                    &sample_contact("only@example.com", "1 Test St"),
                    17,
                    1_000,
                )
                .await?;
            }
            apply::<Cash, i64>(
                tx,
                id,
                Cash::Cad,
                Command {
                    id: 10,
                    expected: 0,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: closed,
                    },
                    action: Action::Cancel(Reason::CustomerRequest),
                },
            )
            .await?;
        }
        // Construct legal partial-redaction states to isolate the two contact sources.
        sqlx::query(
            "UPDATE baskrel_orders.order_contact_revisions
             SET email = NULL, name = NULL, phone = NULL, billing_json = NULL,
                 shipping_json = NULL, scrubbed_at_ms = 9000
             WHERE order_id = $1",
        )
        .bind(current_contact)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "UPDATE baskrel_orders.order_contacts
             SET email = NULL, email_lower = NULL, name = NULL, phone = NULL,
                 billing_json = NULL, shipping_json = NULL, scrubbed_at_ms = 9000
             WHERE order_id = $1",
        )
        .bind(contact_history)
        .execute(&mut **tx)
        .await?;

        let report = scrub_orders_older_than(tx, store, 10_000, 20_000).await?;
        assert_eq!(
            (
                report.orders_scrubbed,
                report.contact_revisions_scrubbed,
                report.notes_scrubbed
            ),
            (3, 1, 1),
        );
        assert!(report.retained_orders.is_empty());
        assert_eq!(
            load_order_contact(tx, store, current_contact)
                .await?
                .unwrap()
                .scrubbed_at_ms,
            Some(20_000),
        );
        assert_eq!(
            load_order_contact_history(tx, store, contact_history).await?[0].scrubbed_at_ms,
            Some(20_000),
        );
        assert_eq!(list_notes(tx, note_only).await?[0].body, "[redacted]");
        for id in [at_cutoff, after_cutoff] {
            assert_eq!(
                load_order_contact(tx, store, id)
                    .await?
                    .unwrap()
                    .scrubbed_at_ms,
                None
            );
        }
        assert_eq!(
            load_order_contact(tx, other_store, other_store_order)
                .await?
                .unwrap()
                .scrubbed_at_ms,
            None,
        );
        let rerun = scrub_orders_older_than(tx, store, 10_000, 21_000).await?;
        assert_eq!(
            (
                rerun.orders_scrubbed,
                rerun.contact_revisions_scrubbed,
                rerun.notes_scrubbed
            ),
            (0, 0, 0),
        );
        let erased =
            erase_order_personal_data(tx, store, Some(customer), None, 10_000, 22_000).await?;
        assert_eq!(
            erased.retained_orders,
            vec![
                RetainedOrder {
                    order_id: at_cutoff,
                    reason: OrderRetentionReason::AccountingRetentionWindow
                },
                RetainedOrder {
                    order_id: after_cutoff,
                    reason: OrderRetentionReason::AccountingRetentionWindow
                },
            ],
        );
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn superseded_historical_email_match_isolates_export_and_erasure() {
    let mut db = connect_fresh().await;
    let store = 87_630;
    let bob_customer_id = 87_630_200u64;
    let id_eligible = 87_630_001i64;
    let id_in_window = 87_630_002i64;

    transaction::<_, Error>(&mut db, async |tx| {
        let bob_meta = |num: &str| OrderMeta {
            store_id: store,
            customer_id: Some(bob_customer_id),
            order_number: Some(num.to_owned()),
            channel: Some("web".to_owned()),
        };

        // 1. Eligible old cancelled order: initially entered with Alice's email by typo,
        //    then corrected to Bob's contact + Bob's note.
        accept(tx, id_eligible, &bob_meta("TYPO-OLD"), &sample_order(1_000)).await?;
        record_shipment(tx, id_eligible, Cash::Cad, &parcel(1_000, "BOB-PKG")).await?;
        save_order_contact(
            tx,
            id_eligible,
            1,
            &sample_contact("alice.typo@example.com", "10 Alice Typo Ave"),
            17,
            1_000,
        )
        .await?;
        let bob_contact = sample_contact("bob.real@example.com", "20 Bob Real Blvd");
        let permit = mint_confirmed_permit(
            store,
            29,
            OrderContactCommand::new(
                store,
                id_eligible,
                0,
                2,
                &bob_contact,
                Some("corrected_buyer"),
            )
            .unwrap(),
        );
        update_order_contact(
            tx,
            id_eligible,
            0,
            2,
            &bob_contact,
            Some("corrected_buyer"),
            permit,
            1_100,
        )
        .await?;
        append_note(
            tx,
            id_eligible,
            &OrderNote::new(
                1,
                NoteVisibility::Internal,
                Stamp {
                    actor: 29,
                    at_ms: 1_200,
                },
                "Bob private delivery code 9999".to_owned(),
            )?,
        )
        .await?;
        apply::<Cash, i64>(
            tx,
            id_eligible,
            Cash::Cad,
            Command {
                id: 10,
                expected: 0,
                stamp: Stamp {
                    actor: 29,
                    at_ms: 2_000,
                },
                action: Action::Cancel(Reason::CustomerRequest),
            },
        )
        .await?;

        // 2. Open order with Alice typo corrected to Bob -> retained when Alice requests erasure.
        accept(
            tx,
            id_in_window,
            &bob_meta("TYPO-OPEN"),
            &sample_order(1_000),
        )
        .await?;
        save_order_contact(
            tx,
            id_in_window,
            1,
            &sample_contact("alice.typo@example.com", "11 Alice Typo Ave"),
            17,
            1_000,
        )
        .await?;
        let permit2 = mint_confirmed_permit(
            store,
            29,
            OrderContactCommand::new(
                store,
                id_in_window,
                0,
                2,
                &bob_contact,
                Some("corrected_buyer"),
            )
            .unwrap(),
        );
        update_order_contact(
            tx,
            id_in_window,
            0,
            2,
            &bob_contact,
            Some("corrected_buyer"),
            permit2,
            1_100,
        )
        .await?;
        Ok(())
    })
    .await
    .unwrap();

    transaction::<_, Error>(&mut db, async |tx| {
        // Alice exports by email: MUST see ONLY her superseded rev 0, never Bob's current contact, rev 1, or notes.
        let exported =
            export_order_personal_data(tx, store, None, Some("alice.typo@example.com")).await?;
        assert_eq!(exported.len(), 2);
        for item in &exported {
            assert_eq!(item.contact, None);
            assert!(item.notes.is_empty());
            assert!(item.shipments.is_empty());
            assert_eq!(item.contact_history.len(), 1);
            assert_eq!(item.contact_history[0].revision, 0);
            assert_eq!(
                item.contact_history[0].contact.as_ref().unwrap().email,
                "alice.typo@example.com"
            );
        }

        // Alice erases by email: MUST scrub ONLY her superseded rev 0 on id_eligible,
        // leaving Bob's current order_contacts, Bob's rev 1, and Bob's notes completely untouched,
        // while retaining id_in_window as OpenOrder.
        let report = erase_order_personal_data(
            tx,
            store,
            None,
            Some("alice.typo@example.com"),
            10_000,
            20_000,
        )
        .await?;
        assert_eq!(report.orders_scrubbed, 1);
        assert_eq!(report.contact_revisions_scrubbed, 1);
        assert_eq!(report.notes_scrubbed, 0);
        assert_eq!(
            report.retained_orders,
            vec![RetainedOrder {
                order_id: id_in_window,
                reason: OrderRetentionReason::OpenOrder,
            }]
        );

        // Verify Bob's current contact, rev 1, notes and parcel on id_eligible are untouched!
        assert_eq!(report.shipments_scrubbed, 0);
        assert_eq!(
            list_shipments(tx, id_eligible).await?,
            [parcel(1_000, "BOB-PKG")]
        );
        let bob_current = load_order_contact(tx, store, id_eligible).await?.unwrap();
        assert_eq!(bob_current.scrubbed_at_ms, None);
        assert_eq!(
            bob_current.contact.as_ref().unwrap().email,
            "bob.real@example.com"
        );
        assert_eq!(
            bob_current.billing.as_ref().unwrap().line1,
            "20 Bob Real Blvd"
        );

        let history = load_order_contact_history(tx, store, id_eligible).await?;
        assert_eq!(history.len(), 2);
        // rev 0 (Alice's typo) is scrubbed:
        assert_eq!(history[0].revision, 0);
        assert_eq!(history[0].scrubbed_at_ms, Some(20_000));
        assert_eq!(history[0].contact, None);
        assert_eq!(history[0].billing, None);
        assert_eq!(history[0].reason, None);
        // rev 1 (Bob's real contact) is untouched:
        assert_eq!(history[1].revision, 1);
        assert_eq!(history[1].scrubbed_at_ms, None);
        assert_eq!(
            history[1].contact.as_ref().unwrap().email,
            "bob.real@example.com"
        );
        assert_eq!(history[1].reason.as_deref(), Some("corrected_buyer"));

        let notes = list_notes(tx, id_eligible).await?;
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].body, "Bob private delivery code 9999");

        // Second export for Alice no longer returns id_eligible (only retained id_in_window).
        let exported_after =
            export_order_personal_data(tx, store, None, Some("alice.typo@example.com")).await?;
        assert_eq!(exported_after.len(), 1);
        assert_eq!(exported_after[0].order_id, id_in_window);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn concurrent_contact_correction_and_erasure_rechecks_matched_directly_post_lock() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut setup_db = connect_fresh().await;
    let store = 87_631;
    let order_id = 87_631_001i64;

    transaction::<_, Error>(&mut setup_db, async |tx| {
        accept(
            tx,
            order_id,
            &OrderMeta {
                store_id: store,
                customer_id: None,
                order_number: Some("RACE-CONTACT-1".to_owned()),
                channel: Some("web".to_owned()),
            },
            &sample_order(1_000),
        )
        .await?;
        save_order_contact(
            tx,
            order_id,
            1,
            &sample_contact("alice.race@example.com", "10 Alice Race St"),
            17,
            1_000,
        )
        .await?;
        append_note(
            tx,
            order_id,
            &OrderNote::new(
                1,
                NoteVisibility::Internal,
                Stamp {
                    actor: 17,
                    at_ms: 1_200,
                },
                "Bob private delivery note".to_owned(),
            )?,
        )
        .await?;
        apply::<Cash, i64>(
            tx,
            order_id,
            Cash::Cad,
            Command {
                id: 10,
                expected: 0,
                stamp: Stamp {
                    actor: 17,
                    at_ms: 2_000,
                },
                action: Action::Cancel(Reason::CustomerRequest),
            },
        )
        .await?;
        Ok(())
    })
    .await
    .unwrap();

    // Tx2 holds orders FOR UPDATE via update_order_contact (Alice -> Bob) without modifying orders.
    let mut conn_edit = PgConnection::connect(&url).await.unwrap();
    let mut tx2 = conn_edit.begin().await.unwrap();
    let bob_contact = sample_contact("bob.race@example.com", "20 Bob Race Blvd");
    let permit = mint_confirmed_permit(
        store,
        29,
        OrderContactCommand::new(store, order_id, 0, 2, &bob_contact, Some("fix_buyer")).unwrap(),
    );
    update_order_contact(
        &mut tx2,
        order_id,
        0,
        2,
        &bob_contact,
        Some("fix_buyer"),
        permit,
        2_500,
    )
    .await
    .unwrap();

    // Tx1 runs erase_order_personal_data for Alice on a second connection and blocks on orders FOR UPDATE.
    let mut conn_erase = PgConnection::connect(&url).await.unwrap();
    let erase_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut conn_erase)
        .await
        .unwrap();
    let erase_task = tokio::spawn(async move {
        transaction::<_, Error>(&mut conn_erase, async |tx1| {
            erase_order_personal_data(
                tx1,
                store,
                None,
                Some("alice.race@example.com"),
                10_000,
                20_000,
            )
            .await
        })
        .await
    });

    // Wait deterministically until Tx1 has evaluated its pre-lock snapshot and is waiting on the lock.
    let mut waiting = false;
    for _ in 0..200 {
        let blocked: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE pid = $1 AND NOT granted)",
        )
        .bind(erase_pid)
        .fetch_one(&mut setup_db)
        .await
        .unwrap();
        if blocked {
            waiting = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        waiting,
        "erase_order_personal_data did not block on orders lock"
    );

    // Commit Tx2 (Alice -> Bob), unblocking Tx1.
    tx2.commit().await.unwrap();
    let report = erase_task.await.unwrap().unwrap();
    assert_eq!(report.orders_scrubbed, 1);
    assert_eq!(report.contact_revisions_scrubbed, 1);
    assert_eq!(report.notes_scrubbed, 0);

    // Verify Bob's current contact, rev 1, and order note are untouched while Alice's rev 0 is scrubbed.
    transaction::<_, Error>(&mut setup_db, async |tx| {
        let current = load_order_contact(tx, store, order_id).await?.unwrap();
        assert_eq!(current.scrubbed_at_ms, None);
        assert_eq!(
            current.contact.as_ref().unwrap().email,
            "bob.race@example.com"
        );
        assert_eq!(current.billing.as_ref().unwrap().line1, "20 Bob Race Blvd");

        let history = load_order_contact_history(tx, store, order_id).await?;
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].revision, 0);
        assert_eq!(history[0].scrubbed_at_ms, Some(20_000));
        assert_eq!(history[0].contact, None);
        assert_eq!(history[0].reason, None);

        assert_eq!(history[1].revision, 1);
        assert_eq!(history[1].scrubbed_at_ms, None);
        assert_eq!(
            history[1].contact.as_ref().unwrap().email,
            "bob.race@example.com"
        );
        assert_eq!(history[1].reason.as_deref(), Some("fix_buyer"));

        let notes = list_notes(tx, order_id).await?;
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].body, "Bob private delivery note");
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn guest_order_null_customer_id_exports_and_erases_when_customer_id_and_email_both_supplied()
{
    let mut db = connect_fresh().await;
    let store = 87_632;
    let caller_customer_id = 87_632_999u64;
    let guest_direct_id = 87_632_001i64;
    let guest_superseded_id = 87_632_002i64;

    transaction::<_, Error>(&mut db, async |tx| {
        // 1. Guest order (customer_id = None) directly matching alice.guest@example.com.
        accept(
            tx,
            guest_direct_id,
            &OrderMeta::for_store(store),
            &sample_order(1_000),
        )
        .await?;
        save_order_contact(
            tx,
            guest_direct_id,
            1,
            &sample_contact("alice.guest@example.com", "1 Guest St"),
            17,
            1_000,
        )
        .await?;
        apply::<Cash, i64>(
            tx,
            guest_direct_id,
            Cash::Cad,
            Command {
                id: 10,
                expected: 0,
                stamp: Stamp {
                    actor: 17,
                    at_ms: 2_000,
                },
                action: Action::Cancel(Reason::CustomerRequest),
            },
        )
        .await?;

        // 2. Guest order (customer_id = None) matching alice.guest@example.com ONLY on superseded rev 0.
        accept(
            tx,
            guest_superseded_id,
            &OrderMeta::for_store(store),
            &sample_order(1_000),
        )
        .await?;
        save_order_contact(
            tx,
            guest_superseded_id,
            1,
            &sample_contact("alice.guest@example.com", "2 Guest Typo St"),
            17,
            1_000,
        )
        .await?;
        let bob = sample_contact("bob.guest@example.com", "3 Bob Guest St");
        let permit = mint_confirmed_permit(
            store,
            29,
            OrderContactCommand::new(
                store,
                guest_superseded_id,
                0,
                2,
                &bob,
                Some("fix_guest_typo"),
            )
            .unwrap(),
        );
        update_order_contact(
            tx,
            guest_superseded_id,
            0,
            2,
            &bob,
            Some("fix_guest_typo"),
            permit,
            1_500,
        )
        .await?;
        apply::<Cash, i64>(
            tx,
            guest_superseded_id,
            Cash::Cad,
            Command {
                id: 10,
                expected: 0,
                stamp: Stamp {
                    actor: 17,
                    at_ms: 2_000,
                },
                action: Action::Cancel(Reason::CustomerRequest),
            },
        )
        .await?;
        Ok(())
    })
    .await
    .unwrap();

    // Supply BOTH customer_id = Some(...) AND email = Some("alice.guest@example.com").
    // Guest orders have SQL NULL customer_id and MUST decode cleanly without NULL-bool error.
    transaction::<_, Error>(&mut db, async |tx| {
        let exported = export_order_personal_data(
            tx,
            store,
            Some(caller_customer_id),
            Some("alice.guest@example.com"),
        )
        .await?;
        assert_eq!(exported.len(), 2);
        assert_eq!(exported[0].order_id, guest_direct_id);
        assert!(exported[0].contact.is_some());
        assert_eq!(exported[1].order_id, guest_superseded_id);
        assert_eq!(exported[1].contact, None);
        assert_eq!(exported[1].contact_history.len(), 1);
        assert_eq!(exported[1].contact_history[0].revision, 0);

        let report = erase_order_personal_data(
            tx,
            store,
            Some(caller_customer_id),
            Some("alice.guest@example.com"),
            10_000,
            20_000,
        )
        .await?;
        assert_eq!(report.orders_scrubbed, 2);
        assert_eq!(report.contact_revisions_scrubbed, 2);

        // Guest direct order fully scrubbed; guest superseded order keeps Bob's current contact & rev 1.
        assert_eq!(
            load_order_contact(tx, store, guest_direct_id)
                .await?
                .unwrap()
                .scrubbed_at_ms,
            Some(20_000)
        );
        let bob_current = load_order_contact(tx, store, guest_superseded_id)
            .await?
            .unwrap();
        assert_eq!(bob_current.scrubbed_at_ms, None);
        assert_eq!(
            bob_current.contact.as_ref().unwrap().email,
            "bob.guest@example.com"
        );
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn tracking_numbers_are_exported_erased_and_swept() {
    let mut db = connect_fresh().await;
    let store = 87_640;
    let customer_id = 87_640_001u64;
    // No contact or note, so the tracking number is the only personal data on each order.
    let (id_old, id_open, id_guest) = (87_640_001i64, 87_640_002i64, 87_640_003i64);

    transaction::<_, Error>(&mut db, async |tx| {
        let owned = OrderMeta {
            customer_id: Some(customer_id),
            ..OrderMeta::for_store(store)
        };
        for (id, meta) in [
            (id_old, &owned),
            (id_open, &owned),
            (id_guest, &OrderMeta::for_store(store)),
        ] {
            accept(tx, id, meta, &sample_order(1_000)).await?;
            record_shipment(tx, id, Cash::Cad, &parcel(1_100, &format!("PKG-{id}"))).await?;
        }
        for id in [id_old, id_guest] {
            apply::<Cash, i64>(
                tx,
                id,
                Cash::Cad,
                Command {
                    id: 10,
                    expected: 0,
                    stamp: Stamp {
                        actor: 17,
                        at_ms: 2_000,
                    },
                    action: Action::Cancel(Reason::CustomerRequest),
                },
            )
            .await?;
        }
        Ok(())
    })
    .await
    .unwrap();

    transaction::<_, Error>(&mut db, async |tx| {
        let exported = export_order_personal_data(tx, store, Some(customer_id), None).await?;
        assert_eq!(exported.len(), 2);
        let shipment = &exported[0].shipments[0];
        assert_eq!(shipment.shipment_id, 1);
        assert_eq!(shipment.shipped_ms, 1_100);
        assert_eq!(shipment.carrier, "Test Express");
        assert_eq!(shipment.tracking_number, format!("PKG-{id_old}"));
        assert_eq!(shipment.scrubbed_at_ms, None);
        assert!(!format!("{exported:?} {shipment:?}").contains("PKG-"));

        let report =
            erase_order_personal_data(tx, store, Some(customer_id), None, 10_000, 20_000).await?;
        assert_eq!((report.orders_scrubbed, report.shipments_scrubbed), (1, 1));
        assert_eq!(report.retained_orders.len(), 1);

        // Only the tracking number goes. Carrier, quantities and dispatch time remain.
        assert_eq!(
            list_shipments(tx, id_old).await?,
            [parcel(1_100, "[redacted]")]
        );
        assert_eq!(
            list_shipments(tx, id_open).await?,
            [parcel(1_100, &format!("PKG-{id_open}"))]
        );
        let exported = export_order_personal_data(tx, store, Some(customer_id), None).await?;
        assert_eq!(exported[0].shipments[0].scrubbed_at_ms, Some(20_000));

        // A late retry must not restore the number or send another notice.
        assert!(matches!(
            record_shipment(
                tx,
                id_old,
                Cash::Cad,
                &parcel(1_100, &format!("PKG-{id_old}"))
            )
            .await,
            Err(Error::Conflict)
        ));

        // The marker is reserved for erasure: neither a new parcel nor a retry may supply it.
        for id in [id_open, id_old] {
            assert!(matches!(
                record_shipment(tx, id, Cash::Cad, &parcel(1_100, "[redacted]")).await,
                Err(Error::Invalid)
            ));
        }

        // The sweep finds a guest order through its parcel alone, then has nothing left to do.
        for expected in [1, 0] {
            let sweep = scrub_orders_older_than(tx, store, 10_000, 21_000).await?;
            assert_eq!(sweep.orders_scrubbed, expected);
            assert_eq!(sweep.shipments_scrubbed, expected);
        }
        assert_eq!(
            list_shipments(tx, id_guest).await?[0].tracking_number,
            "[redacted]"
        );

        // DB CHECK refuses a scrubbed row that keeps its tracking number.
        assert!(
            sqlx::query("UPDATE baskrel_orders.shipments SET scrubbed_at_ms=1 WHERE order_id=$1")
                .bind(id_open)
                .execute(&mut **tx)
                .await
                .is_err()
        );
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn payment_references_are_exported_erased_and_swept() {
    let mut db = connect_fresh().await;
    let store = 87_650;
    let customer_id = 87_650_001u64;
    // The payment reference is the only personal data on each order.
    let (id_old, id_open, id_guest) = (87_650_001i64, 87_650_002i64, 87_650_003i64);

    transaction::<_, Error>(&mut db, async |tx| {
        let owned = OrderMeta {
            customer_id: Some(customer_id),
            ..OrderMeta::for_store(store)
        };
        for (id, meta) in [
            (id_old, &owned),
            (id_open, &owned),
            (id_guest, &OrderMeta::for_store(store)),
        ] {
            accept(tx, id, meta, &sample_order(1_000)).await?;
            sqlx::query(
                "INSERT INTO baskrel_orders.payment_references(payment_id,order_id,reference)
                 VALUES ($1::bigint::numeric,$1,'TRF-' || $1::text)",
            )
            .bind(id)
            .execute(&mut **tx)
            .await?;
        }
        for id in [id_old, id_guest] {
            let stamp = Stamp {
                actor: 17,
                at_ms: 2_000,
            };
            let command = Command {
                id: 10,
                expected: 0,
                stamp,
                action: Action::Cancel(Reason::CustomerRequest),
            };
            apply::<Cash, i64>(tx, id, Cash::Cad, command).await?;
        }

        let exported = export_order_personal_data(tx, store, Some(customer_id), None).await?;
        let saved = &exported[0].payment_references[0];
        assert_eq!(saved.payment_id, id_old as u64);
        assert_eq!(saved.reference, format!("TRF-{id_old}"));
        assert_eq!(saved.scrubbed_at_ms, None);
        assert!(!format!("{exported:?} {saved:?}").contains("TRF-"));

        let report =
            erase_order_personal_data(tx, store, Some(customer_id), None, 10_000, 20_000).await?;
        assert_eq!(
            (report.orders_scrubbed, report.payment_references_scrubbed),
            (1, 1)
        );
        assert_eq!(report.retained_orders.len(), 1);
        let exported = export_order_personal_data(tx, store, Some(customer_id), None).await?;
        assert_eq!(exported[0].payment_references[0].reference, "[redacted]");
        assert_eq!(
            exported[0].payment_references[0].scrubbed_at_ms,
            Some(20_000)
        );
        assert_eq!(
            exported[1].payment_references[0].reference,
            format!("TRF-{id_open}")
        );

        // The sweep finds a guest order through its reference alone, then has nothing left.
        for expected in [1, 0] {
            let sweep = scrub_orders_older_than(tx, store, 10_000, 21_000).await?;
            assert_eq!(
                (sweep.orders_scrubbed, sweep.payment_references_scrubbed),
                (expected, expected)
            );
        }

        // DB CHECK refuses a scrubbed row that keeps its reference.
        assert!(
            sqlx::query(
                "UPDATE baskrel_orders.payment_references SET scrubbed_at_ms=1 WHERE order_id=$1"
            )
            .bind(id_open)
            .execute(&mut **tx)
            .await
            .is_err()
        );
        Ok(())
    })
    .await
    .unwrap();
}
