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
use baskrel_customer_accounts_postgres as accounts;
use baskrel_orders_postgres::{
    BuyerSession, OrderMeta, PurchaseRef::*, accept_for_buyer, buyer_order,
};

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
