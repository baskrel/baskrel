use super::*;
use baskrel_orders_postgres::{BuyerQuery, OrderStatus, PurchaseLabel, list_buyer_orders};

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn personal_cursor_requires_same_session_and_query_and_live_standing() {
    let mut db = setup(13904).await;
    setup(13905).await;
    let a = session(13904, 1);
    let query = BuyerQuery {
        limit: 1,
        ..Default::default()
    };
    let sell = async |db: &mut PgConnection, id, ms| {
        transaction(db, async |tx| {
            let order = Order::new(basket(1000).original().clone(), stamp(ms)).unwrap();
            accept_for_buyer(
                tx,
                id,
                &OrderMeta::for_store(a.store),
                &order,
                &LineChoices::from([(10, None), (11, None)]),
                &[],
                a,
                None,
            )
            .await
        })
        .await
        .unwrap()
    };
    sell(&mut db, 139011, 12).await;
    sell(&mut db, 139012, 10).await;
    sell(&mut db, 139010, 12).await;
    let read = async |db: &mut PgConnection,
                      viewer,
                      filter: &BuyerQuery,
                      after: Option<&baskrel_orders_postgres::BuyerCursor>| {
        transaction(db, async |tx| {
            list_buyer_orders(tx, viewer, filter, after).await
        })
        .await
    };
    let first = read(&mut db, a, &query, None).await.unwrap();
    assert_eq!(
        (first.total, first.items.len(), first.items[0].order_id),
        (3, 1, 139011)
    );
    let cursor = first.next_cursor.as_ref().unwrap();
    for viewer in [session(13904, 2), session(13904, 3), session(13905, 1)] {
        assert!(matches!(
            read(&mut db, viewer, &query, Some(cursor)).await,
            Err(Error::Invalid)
        ));
    }
    let changed = BuyerQuery {
        channel: Some("online".into()),
        ..query.clone()
    };
    assert!(matches!(
        read(&mut db, a, &changed, Some(cursor)).await,
        Err(Error::Invalid)
    ));
    sell(&mut db, 139013, 14).await;
    let second = read(&mut db, a, &query, Some(cursor)).await.unwrap();
    assert_eq!((second.total, second.items[0].order_id), (4, 139010));
    let last = read(
        &mut db,
        a,
        &query,
        Some(second.next_cursor.as_ref().unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(last.items[0].order_id, 139012);
    assert!(last.next_cursor.is_none());
    transaction(&mut db, async |tx| {
        accounts::block_account(tx, a.store, 1, 1, None, 1, 20).await
    })
    .await
    .unwrap();
    assert!(matches!(
        read(&mut db, a, &query, Some(cursor)).await,
        Err(Error::Unauthorized)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn historical_name_or_number_combines_with_channel_date_and_status() {
    let mut db = setup(13903).await;
    let a = session(13903, 1);
    transaction(&mut db, async |tx| {
        let mut catalogue = vec![PurchaseLabel {
            line_id: 10,
            name: "100% Green Tea".into(),
            variant: None,
        }];
        for (id, account, channel) in [
            (139007, 1, "online"),
            (139008, 1, "counter"),
            (139009, 2, "online"),
        ] {
            let meta = OrderMeta {
                channel: Some(channel.into()),
                order_number: Some(format!("R-{id}")),
                ..OrderMeta::for_store(a.store)
            };
            accept_for_buyer(
                tx,
                id,
                &meta,
                &basket(1000),
                &LineChoices::from([(10, None), (11, None)]),
                &catalogue,
                session(a.store, account),
                None,
            )
            .await?;
        }
        catalogue.clear();
        let query = BuyerQuery {
            search: Some("green tea".into()),
            channel: Some("online".into()),
            status: Some(OrderStatus::Open),
            accepted_from_ms: Some(10),
            accepted_to_ms: Some(11),
            ..Default::default()
        };
        for text in ["green tea", "R-139007", "%"] {
            let filter = BuyerQuery {
                search: Some(text.into()),
                ..query.clone()
            };
            let page = list_buyer_orders(tx, a, &filter, None).await?;
            assert_eq!(page.total, 1);
            assert_eq!(page.items[0].order_id, 139007);
        }
        for filter in [
            BuyerQuery {
                search: Some("R-139009".into()),
                ..query.clone()
            },
            BuyerQuery {
                search: Some("100_".into()),
                ..query.clone()
            },
            BuyerQuery {
                status: Some(OrderStatus::Completed),
                ..query.clone()
            },
            BuyerQuery {
                accepted_from_ms: None,
                accepted_to_ms: Some(10),
                ..query.clone()
            },
            BuyerQuery {
                accepted_from_ms: Some(11),
                accepted_to_ms: None,
                ..query.clone()
            },
        ] {
            let page = list_buyer_orders(tx, a, &filter, None).await?;
            assert_eq!(page.total, 0);
            assert!(page.items.is_empty() && page.next_cursor.is_none());
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn personal_history_counts_only_verified_purchases_across_accounts() {
    let mut db = setup(13901).await;
    setup(13902).await;
    let a = session(13901, 1);
    let b = session(13901, 2);
    let other = session(13902, 1);
    transaction(&mut db, async |tx| {
        let query = BuyerQuery::default();
        assert_eq!(list_buyer_orders(tx, a, &query, None).await?.total, 0);
        for (buyer, id, number, channel) in [
            (a, 139001, "A", "online"),
            (a, 139002, "B", "counter"),
            (b, 139003, "C", "online"),
            (other, 139004, "B", "counter"),
        ] {
            let meta = OrderMeta {
                order_number: Some(number.into()),
                channel: Some(channel.into()),
                ..OrderMeta::for_store(buyer.store)
            };
            accept_for_buyer(
                tx,
                id,
                &meta,
                &basket(1000),
                &LineChoices::from([(10, None), (11, None)]),
                &[],
                buyer,
                None,
            )
            .await?;
        }
        for (id, customer_id) in [(139005, None), (139006, Some(21))] {
            accept(
                tx,
                id,
                &OrderMeta {
                    customer_id,
                    ..OrderMeta::for_store(a.store)
                },
                &basket(1000),
            )
            .await?;
        }
        for viewer in [a, session(a.store, 3)] {
            let page = list_buyer_orders(tx, viewer, &query, None).await?;
            assert_eq!(page.total, 2);
            assert_eq!(
                page.items,
                [
                    buyer_order(tx, a, Number("B")).await?.unwrap(),
                    buyer_order(tx, a, Number("A")).await?.unwrap()
                ]
            );
            assert!(page.next_cursor.is_none());
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}
