use super::*;
use baskrel_access::{Access, Actor, Challenge, Outcome, Profile, Request, Verifier};
use baskrel_orders_postgres::{
    BuyerCorrection, BuyerPermission, CorrectionReason, correct_buyer, get_order_summary,
};

struct Verified;
impl Verifier for Verified {
    type Proof = ();
    fn verify(&self, _: Challenge, _: &()) -> bool {
        true
    }
}

fn permit(command: BuyerCorrection) -> baskrel_access::Authorized<BuyerCorrection> {
    let store = command.store_id;
    let mut access = Access::bootstrap(store, 7, [BuyerPermission::Correct], 14, Verified);
    let session = access
        .sign_in(
            Actor {
                store,
                person: 7,
                profile: Profile::Admin,
                client: 1,
            },
            100,
            10000,
        )
        .unwrap();
    let request = Request::Perform(command);
    let challenge = access.propose(session, 101, 5000, request.clone()).unwrap();
    match access
        .confirm(session, 102, challenge, &(), request)
        .unwrap()
    {
        Outcome::Permit(permit) => permit,
        _ => panic!(),
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn correction_moves_only_visibility_after_commit_and_binds_replay() {
    let store = 14101;
    let id = 141001;
    let mut writer = setup(store).await;
    let mut reader = db().await;
    let sell = async |db: &mut PgConnection, buyer| {
        transaction(db, async |tx| {
            accept_for_buyer(
                tx,
                id,
                &OrderMeta::for_store(store),
                &basket(1000),
                &LineChoices::from([(10, None), (11, None)]),
                &[],
                buyer,
                None,
            )
            .await
        })
        .await
    };
    let a = session(store, 1);
    let b = session(store, 2);
    assert!(sell(&mut writer, a).await.unwrap());
    let command = BuyerCorrection {
        store_id: store,
        order_id: id,
        command_id: 1,
        expected_revision: 0,
        customer_id: 22,
        company: None,
        reason: CorrectionReason::WrongCustomer,
    };
    let mut denied = Access::bootstrap(store, 7, [], 15, Verified);
    let staff = denied
        .sign_in(
            Actor {
                store,
                person: 7,
                profile: Profile::Admin,
                client: 1,
            },
            100,
            10000,
        )
        .unwrap();
    assert!(
        denied
            .propose(staff, 101, 5000, Request::Perform(command))
            .is_err()
    );
    let read = async |db: &mut PgConnection, buyer| {
        transaction(db, async |tx| buyer_order(tx, buyer, Id(id)).await)
            .await
            .unwrap()
    };
    let original = read(&mut reader, a).await.unwrap();
    let summary = transaction(&mut reader, async |tx| {
        get_order_summary(tx, store, id).await
    })
    .await
    .unwrap();
    transaction(&mut writer, async |tx| {
        assert!(correct_buyer(tx, permit(command), 123).await?);
        assert!(read(&mut reader, a).await.is_some());
        assert!(read(&mut reader, b).await.is_none());
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    assert_eq!(read(&mut reader, a).await, None);
    assert_eq!(read(&mut reader, b).await, Some(original));
    let visible = async |db: &mut PgConnection, viewer, expected: bool| {
        transaction(db, async |tx| {
            let page = pg::list_buyer_orders(tx, viewer, &pg::BuyerQuery::default(), None).await?;
            assert_eq!(page.total, i64::from(expected));
            assert_eq!(
                pg::buyer_status(tx, viewer, Id(id)).await?.is_some(),
                expected
            );
            assert_eq!(
                pg::buyer_detail(tx, viewer, Id(id), Cash::A)
                    .await?
                    .is_some(),
                expected
            );
            Ok::<_, Error>(())
        })
        .await
        .unwrap()
    };
    visible(&mut reader, a, false).await;
    visible(&mut reader, b, true).await;
    assert!(!sell(&mut writer, a).await.unwrap());
    assert!(matches!(sell(&mut writer, b).await, Err(Error::Conflict)));
    let correct = async |db: &mut PgConnection, c| {
        transaction(db, async |tx| correct_buyer(tx, permit(c), 124).await).await
    };
    assert!(!correct(&mut writer, command).await.unwrap());
    assert!(matches!(
        correct(
            &mut writer,
            BuyerCorrection {
                command_id: 3,
                expected_revision: 1,
                customer_id: 999,
                ..command
            }
        )
        .await,
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        correct(
            &mut writer,
            BuyerCorrection {
                customer_id: 21,
                ..command
            }
        )
        .await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        correct(
            &mut writer,
            BuyerCorrection {
                command_id: 2,
                ..command
            }
        )
        .await,
        Err(Error::Stale)
    ));
    assert!(matches!(
        correct(
            &mut writer,
            BuyerCorrection {
                store_id: 14102,
                ..command
            }
        )
        .await,
        Err(Error::Unauthorized)
    ));
    assert_eq!(
        transaction(&mut reader, async |tx| get_order_summary(tx, store, id)
            .await)
        .await
        .unwrap(),
        summary
    );
    use baskrel_orders_postgres::{erase_order_personal_data, export_buyer_assignments};
    transaction(&mut writer, async |tx| {
        let past = export_buyer_assignments(tx, store, 21).await?;
        assert_eq!(past.len(), 1);
        assert_eq!(
            (past[0].revision, past[0].account_id, past[0].current),
            (0, Some(1), false)
        );
        let current = export_buyer_assignments(tx, store, 22).await?;
        assert_eq!((current[0].revision, current[0].current), (1, true));
        erase_order_personal_data(tx, store, Some(21), None, 0, 150).await?;
        assert!(export_buyer_assignments(tx, store, 21).await?.is_empty());
        assert!(buyer_order(tx, b, Id(id)).await?.is_some());
        erase_order_personal_data(tx, store, Some(22), None, 0, 151).await?;
        assert!(export_buyer_assignments(tx, store, 22).await?.is_empty());
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    assert_eq!(read(&mut reader, b).await, None);
    visible(&mut reader, b, false).await;
    assert!(matches!(sell(&mut writer, a).await, Err(Error::Conflict)));
    assert!(matches!(
        correct(
            &mut writer,
            BuyerCorrection {
                command_id: 2,
                expected_revision: 1,
                ..command
            }
        )
        .await,
        Err(Error::Stale)
    ));
}

#[cfg(all(feature = "payments", feature = "inventory"))]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn competing_company_corrections_preserve_settlement_and_stock() {
    use baskrel_inventory_postgres as stock;
    use baskrel_orders::payments::{Kind, Payment};
    use baskrel_orders_postgres::{
        Promise, export_buyer_assignments, reserve_reviewed, scrub_orders_older_than,
    };
    let store = 14102;
    let id = 141002;
    let mut first = setup(store).await;
    let mut second = db().await;
    stock::migrate(&mut first).await.unwrap();
    baskrel_payments_postgres::migrate(&mut first)
        .await
        .unwrap();
    let key = stock::Key {
        location: 14102,
        variant: 3,
    };
    transaction(&mut first, async |tx| {
        stock::load_opening(tx, &[Quantity::from_thousandths(2000, key)]).await
    })
    .await
    .unwrap();
    let before = transaction(&mut first, async |tx| {
        accept_for_buyer(
            tx,
            id,
            &OrderMeta::for_store(store),
            &basket(1000),
            &LineChoices::from([(10, None), (11, None)]),
            &[],
            session(store, 1),
            None,
        )
        .await?;
        reserve_reviewed(
            tx,
            id,
            "assignment-sale",
            "web",
            i64::MAX,
            &[(10, 375), (11, 1000)].map(|(line_id, now)| Promise {
                line_id,
                key,
                now,
                later: 0,
                obligation: None,
            }),
        )
        .await?;
        apply(
            tx,
            id,
            Cash::A,
            command(
                1,
                0,
                Action::Payment(Payment {
                    id: 141002,
                    kind: Kind::Capture,
                    amount: Money::from_minor(1444, Cash::A),
                }),
            ),
        )
        .await?;
        apply(tx, id, Cash::A, command(2, 1, Action::Complete)).await?;
        get_order_summary(tx, store, id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        (before.gross_minor, before.tax_minor, before.captured_minor),
        (1444, 69, 1444)
    );
    let change = async |conn: &mut PgConnection, command_id| {
        transaction(conn, async |tx| {
            correct_buyer(
                tx,
                permit(BuyerCorrection {
                    store_id: store,
                    order_id: id,
                    command_id,
                    expected_revision: 0,
                    customer_id: 22,
                    company: Some((10, command_id as u64)),
                    reason: CorrectionReason::WrongContext,
                }),
                123,
            )
            .await
        })
        .await
    };
    let results = tokio::join!(change(&mut first, 1), change(&mut second, 2));
    assert!(matches!(
        results,
        (Ok(true), Err(Error::Stale)) | (Err(Error::Stale), Ok(true))
    ));
    transaction(&mut first, async |tx| {
        for account in [1, 2] {
            assert_eq!(
                buyer_order(tx, session(store, account), Id(id)).await?,
                None
            );
        }
        assert_eq!(
            export_buyer_assignments(tx, store, 22).await?[0].company_id,
            Some(10)
        );
        assert_eq!(
            scrub_orders_older_than(tx, store, 10000, 10001)
                .await?
                .orders_scrubbed,
            1
        );
        for customer in [21, 22] {
            assert!(
                export_buyer_assignments(tx, store, customer)
                    .await?
                    .is_empty()
            );
        }
        assert_eq!(get_order_summary(tx, store, id).await?.unwrap(), before);
        let held = stock::reservation_snapshot(tx, "assignment-sale")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(held.demand, [Quantity::from_thousandths(1375, key)]);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}
#[cfg(feature = "assistant")]
#[path = "assistant.rs"]
mod assistant;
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
async fn review_company_orders_requires_a_live_explicit_grant_on_every_read() {
    use baskrel_companies::{Period, Permission::*, Standing};
    use baskrel_companies_postgres as companies;
    use baskrel_orders_postgres::{BuyerQuery, buyer_detail, buyer_status, list_buyer_orders};
    let store = 13609;
    let mut db = setup(store).await;
    companies::migrate(&mut db).await.unwrap();
    let validity = Period {
        from_ms: 1,
        until_ms: None,
    };
    let legacy = [Buy, ManageMembers, ViewInvoices, ApproveOrders];
    transaction(&mut db, async |tx| {
        for company_id in [10, 11] {
            companies::upsert_company(
                tx,
                store,
                companies::CompanyInput {
                    company_id,
                    standing: Standing::Active,
                    terms: None,
                },
                None,
                25,
                1,
            )
            .await?;
            companies::bootstrap_initial_manager(
                tx,
                store,
                companies::BootstrapManagerInput {
                    company_id,
                    membership_id: company_id,
                    buyer_person: 21,
                    validity,
                    permissions: legacy.to_vec(),
                },
                25,
                company_id,
                1,
            )
            .await?;
        }
        Ok::<_, companies::Error>(())
    })
    .await
    .unwrap();
    let a = session(store, 1);
    let review = a.company_orders(10, 10);
    let query = BuyerQuery {
        search: Some("sale".into()),
        limit: 1,
        ..Default::default()
    };
    transaction(&mut db, async |tx| {
        for (id, number, customer, scope) in [
            (136091, "sale-former", 22, Some((10, 7))),
            (136092, "sale-self", 21, Some((10, 10))),
            (136093, "sale-other", 22, Some((11, 8))),
            (136094, "sale-personal", 22, None),
        ] {
            accept_for_buyer(
                tx,
                id,
                &OrderMeta {
                    order_number: Some(number.into()),
                    ..OrderMeta::for_store(store)
                },
                &basket(1000),
                &LineChoices::from([(10, None), (11, None)]),
                &[],
                session(store, customer - 20),
                None,
            )
            .await?;
            if scope.is_some() {
                correct_buyer(
                    tx,
                    permit(BuyerCorrection {
                        store_id: store,
                        order_id: id,
                        command_id: id,
                        expected_revision: 0,
                        customer_id: customer,
                        company: scope,
                        reason: CorrectionReason::WrongContext,
                    }),
                    123,
                )
                .await?;
            }
        }
        assert!(matches!(
            list_buyer_orders(tx, review, &query, None).await,
            Err(Error::Unauthorized)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let grant =
        async |db: &mut PgConnection, revision, permissions: &[baskrel_companies::Permission]| {
            transaction(db, async |tx| {
                companies::update_membership(
                    tx,
                    store,
                    10,
                    revision,
                    permissions,
                    validity,
                    25,
                    revision as i64 + 1,
                )
                .await
            })
            .await
            .unwrap();
        };
    grant(&mut db, 1, &[ViewCompanyOrders]).await;
    let cursor = transaction(&mut db, async |tx| {
        let page = list_buyer_orders(tx, review, &query, None).await?;
        assert_eq!(page.total, 2);
        assert_eq!(
            list_buyer_orders(tx, a.company(10, 10), &query, None)
                .await?
                .total,
            1
        );
        assert!(matches!(
            buyer_order(tx, a.company_orders(11, 11), Id(136093)).await,
            Err(Error::Unauthorized)
        ));
        for (key, visible) in [
            (Number("sale-former"), true),
            (Id(136093), false),
            (Number("sale-personal"), false),
        ] {
            assert_eq!(
                buyer_detail(tx, review, key, Cash::A).await?.is_some(),
                visible
            );
            assert_eq!(buyer_status(tx, review, key).await?.is_some(), visible);
        }
        Ok::<_, Error>(page.next_cursor.unwrap())
    })
    .await
    .unwrap();
    #[cfg(feature = "assistant")]
    assistant::company_grants(&mut db, store).await;
    grant(&mut db, 2, &legacy).await;
    #[cfg(feature = "assistant")]
    assistant::lost_authority(&mut db, store).await;
    transaction(&mut db, async |tx| {
        assert!(matches!(
            list_buyer_orders(tx, review, &query, Some(&cursor)).await,
            Err(Error::Unauthorized)
        ));
        assert!(matches!(
            buyer_detail(tx, review, Id(136091), Cash::A).await,
            Err(Error::Unauthorized)
        ));
        assert!(matches!(
            buyer_status(tx, review, Id(136091)).await,
            Err(Error::Unauthorized)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn company_purchases_are_not_personal_and_retries_bind_membership() {
    use baskrel_companies::*;
    let store = 13605;
    let mut db = setup(store).await;
    let a = session(store, 1);
    let company = |id, person| {
        let buyer = Buyer { store, person };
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
    use baskrel_companies_postgres as companies;
    companies::migrate(&mut db).await.unwrap();
    transaction(&mut db, async |tx| {
        companies::upsert_company(
            tx,
            store,
            companies::CompanyInput {
                company_id: 10,
                standing: Standing::Active,
                terms: Some(Agreement {
                    id: 9,
                    revision: 1,
                    validity: Period {
                        from_ms: 1,
                        until_ms: None,
                    },
                }),
            },
            None,
            25,
            1,
        )
        .await?;
        companies::bootstrap_initial_manager(
            tx,
            store,
            companies::BootstrapManagerInput {
                company_id: 10,
                membership_id: 7,
                buyer_person: 21,
                validity: Period {
                    from_ms: 1,
                    until_ms: None,
                },
                permissions: vec![Permission::Buy],
            },
            25,
            5,
            1,
        )
        .await?;
        Ok::<_, companies::Error>(())
    })
    .await
    .unwrap();
    for denied in [company(7, 24), company(8, 21)] {
        assert!(matches!(
            checkout(&mut db, Some(denied)).await,
            Err(Error::Unauthorized)
        ));
    }
    assert!(checkout(&mut db, Some(company(7, 21))).await.unwrap());
    assert!(!checkout(&mut db, Some(company(7, 21))).await.unwrap());
    assert!(matches!(
        checkout(&mut db, Some(company(8, 21))).await,
        Err(Error::Unauthorized)
    ));
    transaction(&mut db, async |tx| {
        let work = a.company(10, 7);
        assert_eq!(
            baskrel_orders_postgres::list_buyer_orders(tx, work, &Default::default(), None)
                .await?
                .total,
            1
        );
        assert!(buyer_order(tx, work, Id(136007)).await?.is_some());
        for denied in [session(store, 2).company(10, 7), a.company(10, 8)] {
            assert!(matches!(
                buyer_order(tx, denied, Id(136007)).await,
                Err(Error::Unauthorized)
            ));
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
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
    assert!(matches!(
        checkout(&mut db, None).await,
        Err(Error::Conflict)
    ));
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
