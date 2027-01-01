use super::*;
mod history;
use baskrel_customer_accounts_postgres as accounts;
use baskrel_orders_postgres as pg;
use baskrel_orders_postgres::{
    BuyerSession, OrderMeta, PurchaseRef::*, accept_for_buyer, buyer_order,
};

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn paid_completed_purchase_can_still_need_a_refund() {
    use baskrel_orders::payments::{Attempt, Kind, Outcome, Payment, Resolution};
    let buyer = session(14003, 1);
    let mut db = setup(buyer.store).await;
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let id = 140003;
    let money = |n| Money::from_minor(n, Cash::A);
    transaction(&mut db, async |tx| {
        accept_for_buyer(
            tx,
            id,
            &OrderMeta::for_store(buyer.store),
            &basket(1000),
            &LineChoices::from([(10, None), (11, None)]),
            &[],
            buyer,
            None,
        )
        .await?;
        let attempt = Attempt {
            id: 140003,
            account: "private-account".into(),
            amount: money(1444),
        };
        pg::apply(
            tx,
            id,
            Cash::A,
            command(1, 0, Action::RequestCapture(attempt.clone())),
        )
        .await?;
        let pending = pg::buyer_status(tx, buyer, Id(id)).await?.unwrap();
        assert!(pending.pending_capture);
        assert_eq!(pending.captured_minor, 0);
        pg::reconcile::<_, i64>(
            tx,
            id,
            2,
            stamp(12),
            Resolution {
                attempt,
                occurred_ms: 12,
                outcome: Outcome::Captured {
                    reference: "private-reference".into(),
                },
            },
        )
        .await?;
        pg::apply(tx, id, Cash::A, command(3, 2, Action::Complete)).await?;
        pg::apply(
            tx,
            id,
            Cash::A,
            command(
                4,
                3,
                Action::Return {
                    line_id: 11,
                    quantity: Quantity::from_thousandths(500, 3),
                },
            ),
        )
        .await?;
        let owing = pg::buyer_status(tx, buyer, Id(id)).await?.unwrap();
        assert_eq!(owing.order.status, pg::OrderStatus::Completed);
        assert_eq!(owing.order.balance_minor, -525);
        assert_eq!(owing.refunded_minor, 0);
        pg::apply(
            tx,
            id,
            Cash::A,
            command(
                5,
                4,
                Action::Payment(Payment {
                    id: 140004,
                    kind: Kind::Refund { capture_id: 140003 },
                    amount: money(525),
                }),
            ),
        )
        .await?;
        let detail = pg::buyer_detail(tx, buyer, Id(id), Cash::A).await?.unwrap();
        assert!(!format!("{detail:?}").contains("private-"));
        assert_eq!(detail.status.order.balance_minor, 0);
        assert_eq!(detail.status.refunded_minor, 525);
        assert_eq!(detail.original.lines[1].assessment.tax, money(50));
        assert_eq!(detail.changes[3].credits[0].amount.tax, money(-25));
        use pg::BuyerChange::*;
        assert_eq!(
            detail
                .changes
                .into_iter()
                .map(|r| r.change)
                .collect::<Vec<_>>(),
            [
                CaptureRequested(money(1444)),
                Paid(money(1444)),
                Completed,
                Returned,
                Refunded(money(525))
            ]
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn detail_preserves_sale_and_substitution_before_cancellation() {
    let buyer = session(14002, 1);
    let mut db = setup(buyer.store).await;
    let id = 140002;
    let money = |n| Money::from_minor(n, Cash::A);
    let product = |id, price| Line {
        id,
        kind: Kind::Product {
            unit_price: money(price).per(3i64),
            quantity: Quantity::from_thousandths(1000, 3),
            eligible: true,
        },
        treatment: Treatment::ZeroRated,
    };
    let shipping = Line {
        id: 20,
        kind: Kind::Shipping(money(80)),
        treatment: Treatment::ZeroRated,
    };
    let order = Order::new(
        quote(
            &[product(10, 1000), shipping],
            Promotion::Fixed(money(100)),
            RoundAt::Line,
        )
        .unwrap(),
        stamp(10),
    )
    .unwrap();
    let label = |line_id, name: &str| pg::PurchaseLabel {
        line_id,
        name: name.into(),
        variant: Some("Loose".into()),
    };
    transaction(&mut db, async |tx| {
        accept_for_buyer(
            tx,
            id,
            &OrderMeta::for_store(buyer.store),
            &order,
            &LineChoices::from([(10, None)]),
            &[label(10, "Tea")],
            buyer,
            None,
        )
        .await?;
        let change = Action::Add {
            quote: Box::new(quote(&[product(11, 800)], Promotion::None, RoundAt::Line).unwrap()),
            replace: Some((10, Quantity::from_thousandths(1000, 3))),
            reason: Reason::OutOfStock,
        };
        pg::apply_described(
            tx,
            id,
            Cash::A,
            command(1, 0, change),
            &LineChoices::from([(11, None)]),
            &[label(11, "Mint")],
        )
        .await?;
        pg::apply(
            tx,
            id,
            Cash::A,
            command(2, 1, Action::Cancel(Reason::CustomerRequest)),
        )
        .await?;
        let detail = pg::buyer_detail(tx, buyer, Id(id), Cash::A).await?.unwrap();
        assert_eq!(detail.original.totals, order.original().totals);
        assert_eq!(detail.original.fixed_coupon, Some(money(100)));
        assert_eq!(detail.original.lines[0].discount, money(100));
        assert_eq!(detail.original.lines[0].label, Some(label(10, "Tea")));
        assert_eq!(detail.original.totals.shipping, money(80));
        assert_eq!(detail.changes.len(), 2);
        let pg::BuyerChange::Substituted(replacement) = &detail.changes[0].change else {
            panic!()
        };
        assert_eq!(replacement.lines[0].label, Some(label(11, "Mint")));
        assert_eq!(detail.changes[0].credits[0].amount.gross, money(-900));
        assert_eq!(detail.changes[0].totals.gross, money(880));
        assert_eq!(detail.changes[1].change, pg::BuyerChange::Cancelled);
        assert_eq!(detail.status.order.gross_minor, 0);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn status_shows_only_recorded_dispatch_and_customer_pickup_updates() {
    use baskrel_orders::{NoteVisibility::*, OrderNote};
    let buyer = session(14001, 1);
    let mut db = setup(buyer.store).await;
    let id = 140001;
    transaction(&mut db, async |tx| {
        accept_for_buyer(
            tx,
            id,
            &OrderMeta::for_store(buyer.store),
            &basket(1000),
            &LineChoices::from([(10, None), (11, None)]),
            &[],
            buyer,
            None,
        )
        .await?;
        let initial = pg::buyer_status(tx, buyer, Id(id)).await?.unwrap();
        assert!(initial.notes.is_empty() && initial.parcels.is_empty());
        assert_eq!(initial.order.balance_minor, 1444);
        for (n, visibility, body) in [
            (1, Internal, "supplier margin"),
            (2, CustomerVisible, "Tea ready for pickup"),
        ] {
            pg::append_note(tx, id, &OrderNote::new(n, visibility, stamp(20), body)?).await?;
        }
        pg::record_shipment(
            tx,
            id,
            Cash::A,
            &pg::Shipment {
                id: 1,
                expected: 0,
                stamp: stamp(21),
                carrier: "Parcel".into(),
                tracking_number: "ABC".into(),
                items: [(11, Quantity::from_thousandths(500, 3))].into(),
            },
        )
        .await?;
        let status = pg::buyer_status(tx, buyer, Id(id)).await?.unwrap();
        assert_eq!(status.notes, vec![(20, "Tea ready for pickup".into())]);
        assert_eq!(status.parcels.len(), 1);
        assert_eq!(status.parcels[0].tracking_number.as_deref(), Some("ABC"));
        assert_eq!(status.parcels[0].items[&11].thousandths, 500);
        assert_eq!(status.order.status, pg::OrderStatus::Open);
        assert_eq!(
            pg::buyer_detail(tx, buyer, Id(id), Cash::A)
                .await?
                .unwrap()
                .status,
            status
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

fn session(store: u64, account: u64) -> BuyerSession {
    BuyerSession {
        store,
        account,
        revision: 1,
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn failed_checkout_is_invisible_and_retries_and_reads_recheck_standing() {
    let store = 13604;
    let mut db = setup(store).await;
    let a = session(store, 1);
    let checkout = async |db: &mut PgConnection, buyer, abort: bool| {
        transaction(db, async |tx| {
            let created = accept_for_buyer(
                tx,
                136006,
                &OrderMeta::for_store(store),
                &basket(1000),
                &LineChoices::from([(10, None), (11, None)]),
                &[],
                buyer,
                None,
            )
            .await?;
            if abort {
                return Err(Error::Invalid);
            }
            Ok(created)
        })
        .await
    };
    assert!(matches!(
        checkout(&mut db, a, true).await,
        Err(Error::Invalid)
    ));
    assert_eq!(
        transaction(&mut db, async |tx| buyer_order(tx, a, Id(136006)).await)
            .await
            .unwrap(),
        None
    );
    assert!(checkout(&mut db, a, false).await.unwrap());
    let blocked = transaction(&mut db, async |tx| {
        accounts::block_account(tx, store, 1, 1, None, 1, 10).await
    })
    .await
    .unwrap();
    for viewer in [
        a,
        BuyerSession {
            revision: blocked.revision,
            ..a
        },
    ] {
        assert!(matches!(
            checkout(&mut db, viewer, false).await,
            Err(Error::Unauthorized)
        ));
        assert!(matches!(
            transaction(&mut db, async |tx| buyer_order(tx, viewer, Id(136006))
                .await)
            .await,
            Err(Error::Unauthorized)
        ));
    }
    assert!(
        transaction(&mut db, async |tx| buyer_order(
            tx,
            session(store, 3),
            Id(136006)
        )
        .await)
        .await
        .unwrap()
        .is_some()
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn company_purchases_are_not_personal_and_retries_bind_membership() {
    use baskrel_companies::*;
    let store = 13605;
    let mut db = setup(store).await;
    let a = session(store, 1);
    let company = |id| {
        let buyer = Buyer { store, person: 24 };
        let validity = Period {
            from_ms: 1,
            until_ms: None,
        };
        Directory::new(
            &[Company {
                store,
                id: 10,
                revision: 1,
                standing: Standing::Active,
                terms: Some(Agreement {
                    id: 9,
                    revision: 1,
                    validity,
                }),
            }],
            &[Membership {
                id,
                buyer,
                revision: 1,
                company: 10,
                validity,
                revoked_at_ms: None,
                permissions: &[Permission::Buy],
                approval: Approval {
                    actor: Buyer { store, person: 25 },
                    manager: 4,
                    evidence: 5,
                    at_ms: 1,
                },
            }],
            10,
        )
        .purchase(buyer, Choice::Company(10))
        .unwrap()
    };
    let checkout = async |db: &mut PgConnection, scope| {
        transaction(db, async |tx| {
            accept_for_buyer(
                tx,
                136007,
                &OrderMeta::for_store(store),
                &basket(1000),
                &LineChoices::from([(10, None), (11, None)]),
                &[],
                a,
                scope,
            )
            .await
        })
        .await
    };
    assert!(checkout(&mut db, Some(company(7))).await.unwrap());
    let personal = transaction(&mut db, async |tx| {
        baskrel_orders_postgres::list_buyer_orders(tx, a, &Default::default(), None).await
    })
    .await
    .unwrap();
    assert_eq!(personal.total, 0);
    assert_eq!(
        transaction(&mut db, async |tx| buyer_order(tx, a, Id(136007)).await)
            .await
            .unwrap(),
        None
    );
    for changed in [None, Some(company(8))] {
        assert!(matches!(
            checkout(&mut db, changed).await,
            Err(Error::Conflict)
        ));
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn acceptance_binds_the_original_account_and_never_claims_an_existing_guest_sale() {
    let store = 13603;
    let mut db = setup(store).await;
    let a = session(store, 1);
    let order = basket(1000);
    let lines = LineChoices::from([(10, None), (11, None)]);
    let meta = OrderMeta {
        customer_id: Some(21),
        ..OrderMeta::for_store(store)
    };
    let sell = async |db: &mut PgConnection, id, buyer| {
        transaction(db, async |tx| {
            accept_for_buyer(tx, id, &meta, &order, &lines, &[], buyer, None).await
        })
        .await
    };
    assert!(sell(&mut db, 136004, a).await.unwrap());
    assert!(!sell(&mut db, 136004, a).await.unwrap());
    for buyer in [session(store, 2), session(store, 3)] {
        assert!(matches!(
            sell(&mut db, 136004, buyer).await,
            Err(Error::Conflict)
        ));
    }
    assert!(matches!(
        transaction(&mut db, async |tx| accept(tx, 136004, &meta, &order).await).await,
        Err(Error::Conflict)
    ));
    transaction(&mut db, async |tx| accept(tx, 136005, &meta, &order).await)
        .await
        .unwrap();
    assert!(matches!(
        sell(&mut db, 136005, a).await,
        Err(Error::Conflict)
    ));
    assert_eq!(
        transaction(&mut db, async |tx| buyer_order(tx, a, Id(136005)).await)
            .await
            .unwrap(),
        None
    );
}

async fn setup(store: u64) -> PgConnection {
    let mut db = db().await;
    accounts::migrate(&mut db).await.unwrap();
    transaction(&mut db, async |tx| {
        accounts::upsert_tier_def(
            tx,
            store,
            accounts::TierDefInput {
                tier_key: "basic".into(),
                active: true,
                approval_required: false,
            },
            None,
            1,
            1,
        )
        .await?;
        for (account_id, customer_id) in [(1, 21), (2, 22), (3, 21)] {
            let input = accounts::RegistrationInput {
                account_id,
                customer_id,
                request_key: format!("buyer-{account_id}"),
                tier_key: "basic".into(),
                profile: Default::default(),
            };
            if account_id == 3 {
                accounts::register_verified_account(tx, store, &input, 1, 1).await?;
            } else {
                accounts::register_account(tx, store, &input, 1, 1).await?;
            }
        }
        Ok::<_, accounts::Error>(())
    })
    .await
    .unwrap();
    db
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn buyers_see_only_their_own_personal_purchases() {
    let mut db = setup(13601).await;
    setup(13602).await;
    let a = session(13601, 1);
    let b = session(13601, 2);
    let other = session(13602, 1);
    transaction(&mut db, async |tx| {
        for (buyer, id, number) in [(a, 136001, "A"), (b, 136002, "B"), (other, 136003, "A")] {
            let meta = OrderMeta {
                order_number: Some(number.into()),
                customer_id: Some(77),
                ..OrderMeta::for_store(buyer.store)
            };
            assert!(
                accept_for_buyer(
                    tx,
                    id,
                    &meta,
                    &basket(1000),
                    &LineChoices::from([(10, None), (11, None)]),
                    &[],
                    buyer,
                    None
                )
                .await?
            );
            let commercial = baskrel_orders_postgres::get_order_summary(tx, buyer.store, id)
                .await?
                .unwrap();
            assert_eq!((commercial.actor, commercial.customer_id), (5, Some(77)));
            let own = buyer_order(tx, buyer, Number(number)).await?.unwrap();
            assert_eq!(
                (own.order_id, own.gross_minor, own.tax_minor),
                (id, 1444, 69)
            );
            assert_eq!(buyer_order(tx, buyer, Id(id)).await?, Some(own));
        }
        for (viewer, foreign, number) in [(a, 136002, "B"), (b, 136001, "A"), (other, 136001, "B")]
        {
            for key in [Id(foreign), Number(number), Id(136099), Number("missing")] {
                assert_eq!(buyer_order(tx, viewer, key).await?, None);
                assert!(
                    baskrel_orders_postgres::buyer_detail(tx, viewer, key, Cash::A)
                        .await?
                        .is_none()
                );
                assert!(
                    baskrel_orders_postgres::buyer_status(tx, viewer, key)
                        .await?
                        .is_none()
                );
            }
        }
        assert_eq!(
            buyer_order(tx, session(13601, 3), Number("A"))
                .await?
                .unwrap()
                .order_id,
            136001
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}
