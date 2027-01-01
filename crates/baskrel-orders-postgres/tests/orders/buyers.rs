use super::*;
mod history;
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
