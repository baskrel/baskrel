use super::*;
use baskrel_cart::{Kind, Line, Promotion, quote};
use baskrel_inventory_postgres as stock;
use baskrel_orders::{
    Action, NoteVisibility, Order, OrderNote, Stamp,
    payments::{Attempt, Outcome, Resolution},
};
use baskrel_tax::{RoundAt, Treatment};
use baskrel_values::{Money, Quantity};

pub(super) async fn seed(db: &mut Db) {
    orders::migrate(db).await.unwrap();
    stock::migrate(db).await.unwrap();
    baskrel_payments_postgres::migrate(db).await.unwrap();
    accounts::migrate(db).await.unwrap();
    shipping::migrate(db).await.unwrap();
    staff::install_private_inputs(db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let line = Line {
        id: 1,
        kind: Kind::Product {
            unit_price: Money::from_minor(1500, CAD).per(3i64),
            quantity: Quantity::from_thousandths(3000, 3),
            eligible: false,
        },
        treatment: Treatment::ZeroRated,
    };
    let quote = quote(&[line], Promotion::None, RoundAt::Line).unwrap();
    let stamp = Stamp {
        actor: 7,
        at_ms: 10,
    };
    let order = Order::new(quote, stamp).unwrap();
    let meta = orders::OrderMeta {
        store_id: STORE,
        customer_id: Some(100),
        order_number: Some("820".into()),
        channel: Some("web".into()),
    };
    orders::accept(&mut tx, ORDER, &meta, &order).await.unwrap();
    let qty = Quantity::from_thousandths(
        3000,
        stock::Key {
            location: ORDER,
            variant: 3,
        },
    );
    stock::load_opening(&mut tx, &[qty]).await.unwrap();
    stock::reserve(&mut tx, CLAIM, "web", i64::MAX, &[qty])
        .await
        .unwrap();
    orders::save_stock_components_classified(
        &mut tx,
        ORDER,
        0,
        &[orders::StockComponent {
            line_id: 1,
            location_id: ORDER,
            variant_id: 3,
            quantity_thousandths: 3000,
        }],
        &[],
    )
    .await
    .unwrap();
    let attempt = Attempt {
        id: CAPTURE,
        account: MERCHANT.into(),
        amount: Money::from_minor(2000, CAD),
    };
    orders::apply::<_, i64>(
        &mut tx,
        ORDER,
        CAD,
        orders::Command {
            id: 1,
            expected: 0,
            stamp,
            action: Action::RequestCapture(attempt.clone()),
        },
    )
    .await
    .unwrap();
    orders::reconcile::<_, i64>(
        &mut tx,
        ORDER,
        2,
        stamp,
        Resolution {
            attempt,
            outcome: Outcome::Captured {
                reference: "private-original".into(),
            },
            occurred_ms: 10,
        },
    )
    .await
    .unwrap();
    orders::append_note(
        &mut tx,
        ORDER,
        &OrderNote::new(1, NoteVisibility::CustomerVisible, stamp, "private-note").unwrap(),
    )
    .await
    .unwrap();
    accounts::upsert_tier_def(
        &mut tx,
        STORE,
        accounts::TierDefInput {
            tier_key: "retail".into(),
            approval_required: false,
            active: true,
        },
        None,
        7,
        10,
    )
    .await
    .unwrap();
    for key in ["name", "phone"] {
        accounts::upsert_profile_field_def(
            &mut tx,
            STORE,
            accounts::ProfileFieldDefInput {
                field_key: key.into(),
                required: false,
                max_len: 32,
                active: true,
            },
            None,
            7,
            10,
        )
        .await
        .unwrap();
    }
    accounts::register_account(
        &mut tx,
        STORE,
        &accounts::RegistrationInput {
            account_id: 10,
            customer_id: 100,
            request_key: "registration".into(),
            tier_key: "retail".into(),
            profile: [
                ("name".into(), "Jo".into()),
                ("phone".into(), "private-phone".into()),
            ]
            .into(),
        },
        7,
        10,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

pub(super) async fn reconcile(a: &mut Db, b: &mut Db, payment: u64) {
    let evidence = Resolution {
        attempt: Attempt {
            id: payment,
            account: MERCHANT.into(),
            amount: Money::from_minor(2000, CAD),
        },
        outcome: Outcome::Refunded {
            reference: "private-refund".into(),
        },
        occurred_ms: NOW + 1,
    };
    for (worker, command, replay) in [(a, 90, false), (&mut *b, 91, true)] {
        let mut tx = worker.begin().await.unwrap();
        let receipt = orders::reconcile_refund::<_, i64>(
            &mut tx,
            ORDER,
            command,
            Stamp {
                actor: 7,
                at_ms: NOW + 2,
            },
            CAPTURE,
            evidence.clone(),
        )
        .await
        .unwrap();
        assert_eq!((receipt.revision, receipt.replayed), (5, replay));
        tx.commit().await.unwrap();
    }
    let releases: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_orders.cancellations
         JOIN baskrel_inventory.reservations USING(request_key)
         WHERE order_id=$1 AND state='released'",
    )
    .bind(ORDER)
    .fetch_one(&mut *b)
    .await
    .unwrap();
    let allocations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_payments.events WHERE order_id=$1 AND capture_id=$2",
    )
    .bind(ORDER)
    .bind(CAPTURE as i64)
    .fetch_one(&mut *b)
    .await
    .unwrap();
    assert_eq!((releases, allocations), (1, 1));
}

pub(super) async fn verify_sensitive_terms_absent(db: &mut Db) {
    let terms: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT terms FROM baskrel_access.pending WHERE store=$1 UNION ALL
        SELECT terms FROM baskrel_access.receipts WHERE store=$1 UNION ALL
        SELECT staged FROM baskrel_access.reviews WHERE store=$1 AND staged IS NOT NULL",
    )
    .bind(STORE as i64)
    .fetch_all(db)
    .await
    .unwrap();
    assert!(!terms.is_empty());
    for bytes in terms {
        assert!(StaffCommand::decode(&bytes).is_some());
        let terms = String::from_utf8_lossy(&bytes);
        for hidden in [
            "private-", "Tender A", "Kim", "edit-1", "cancel-1", "refund-1",
        ] {
            assert!(!terms.contains(hidden));
        }
    }
}

pub(super) async fn revoke_note_grant(db: &mut Db) {
    pg::run(
        db,
        STORE,
        Fixture,
        async |_, a: &mut Access<StaffCommand, Fixture>| {
            let root = a.sign_in(
                Actor {
                    store: STORE,
                    person: 1,
                    client: 12,
                    profile: Profile::Admin,
                },
                NOW,
                NOW + 500,
            )?;
            let mut grants = support();
            grants.remove(&Grant::Orders(ReadCustomerNotes));
            let request = super::Action::Manage(Change::Replace(8, grants));
            let c = a.propose(root, NOW, NOW + 300, request.clone())?;
            a.confirm(root, NOW, c, &c, request)?;
            Ok(a.sign_out(root, NOW)?)
        },
    )
    .await
    .unwrap()
}
