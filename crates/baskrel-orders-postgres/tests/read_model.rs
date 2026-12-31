use baskrel_cart::{Kind, Line, Promotion, quote};
use baskrel_orders::{Action, Order, Reason, Stamp, Status};
use baskrel_orders_postgres::{
    Currency, Error, OrderMeta, OrderStatus, apply, load, migrate, rebuild_order_summary,
};
use baskrel_postgres::transaction;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};
use sqlx::{Connection, PgConnection};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Cash {
    A,
}

impl Currency for Cash {
    fn code(self) -> &'static str {
        "CAD"
    }
}

fn cash(n: i64) -> Money<Cash> {
    Money::from_minor(n, Cash::A)
}

fn qty(n: i64) -> Quantity<i64> {
    Quantity::from_thousandths(n, 9)
}

fn at(t: i64) -> Stamp {
    Stamp {
        actor: 11,
        at_ms: t,
    }
}

fn order_with(price: i64, accepted_ms: i64) -> Order<Cash, i64> {
    let rates = [Rate {
        revision_id: 71,
        code: Some("GST".into()),
        ppm: 100_000,
        compound: false,
    }];
    let accepted = quote(
        &[
            Line {
                id: 1,
                kind: Kind::Product {
                    unit_price: cash(price).per(9),
                    quantity: qty(2000),
                    eligible: true,
                },
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 2,
                kind: Kind::Shipping(cash(500)),
                treatment: Treatment::Taxable(&rates),
            },
        ],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    Order::new(accepted, at(accepted_ms)).unwrap()
}

fn add_quote(line_id: u64, price: i64) -> baskrel_cart::Quote<Cash, i64> {
    quote(
        &[Line {
            id: line_id,
            kind: Kind::Product {
                unit_price: cash(price).per(9),
                quantity: qty(1000),
                eligible: true,
            },
            treatment: Treatment::ZeroRated,
        }],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap()
}

async fn db() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("set BASKREL_TEST_DATABASE_URL");
    let mut conn = PgConnection::connect(&url).await.unwrap();
    migrate(&mut conn).await.unwrap();
    #[cfg(feature = "payments")]
    baskrel_payments_postgres::migrate(&mut conn).await.unwrap();
    #[cfg(feature = "inventory")]
    baskrel_inventory_postgres::migrate(&mut conn)
        .await
        .unwrap();
    conn
}

/// Isolated database inside the disposable test cluster for tests that
/// temporarily inject `summary_revision = -1` rows (which trigger the global
/// backfill guard across the entire database).
async fn isolated_db(name: &str) -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("set BASKREL_TEST_DATABASE_URL");
    let mut admin = PgConnection::connect(&url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {name}"
    )))
    .execute(&mut admin)
    .await
    .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    admin.close().await.unwrap();
    let db_url = url.replacen("/postgres?", &format!("/{name}?"), 1);
    let mut conn = PgConnection::connect(&db_url).await.unwrap();
    migrate(&mut conn).await.unwrap();
    #[cfg(feature = "payments")]
    baskrel_payments_postgres::migrate(&mut conn).await.unwrap();
    #[cfg(feature = "inventory")]
    baskrel_inventory_postgres::migrate(&mut conn)
        .await
        .unwrap();
    conn
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn accept_validates_meta_enforces_replay_and_unique_order_number_per_store() {
    let mut conn = db().await;
    let order = order_with(1000, 1000);

    // Invalid metadata rejected
    for bad in [
        OrderMeta {
            store_id: 0,
            customer_id: None,
            order_number: None,
            channel: None,
        },
        OrderMeta {
            store_id: 1,
            customer_id: Some(0),
            order_number: None,
            channel: None,
        },
        OrderMeta {
            store_id: 1,
            customer_id: None,
            order_number: Some(" ".into()),
            channel: None,
        },
        OrderMeta {
            store_id: 1,
            customer_id: None,
            order_number: Some(" ORD-1".into()),
            channel: None,
        },
        OrderMeta {
            store_id: 1,
            customer_id: None,
            order_number: Some("ORD\n1".into()),
            channel: None,
        },
        OrderMeta {
            store_id: 1,
            customer_id: None,
            order_number: None,
            channel: Some("".into()),
        },
    ] {
        let res = transaction(&mut conn, async |tx| {
            baskrel_orders_postgres::accept(tx, 540_001, &bad, &order).await
        })
        .await;
        assert!(matches!(res, Err(Error::Invalid)), "bad meta: {bad:?}");
    }

    let meta = OrderMeta {
        store_id: 5401,
        customer_id: Some(901),
        order_number: Some("RM-1001".into()),
        channel: Some("web".into()),
    };

    // First accept succeeds
    assert!(
        transaction(&mut conn, async |tx| {
            baskrel_orders_postgres::accept(tx, 540_001, &meta, &order).await
        })
        .await
        .unwrap()
    );

    // Exact retry with same order_number succeeds with false
    assert!(
        !transaction(&mut conn, async |tx| {
            baskrel_orders_postgres::accept(tx, 540_001, &meta, &order).await
        })
        .await
        .unwrap()
    );

    // Retry with altered metadata conflicts
    let altered = OrderMeta {
        channel: Some("pos".into()),
        ..meta.clone()
    };
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            baskrel_orders_postgres::accept(tx, 540_001, &altered, &order).await
        })
        .await,
        Err(Error::Conflict)
    ));

    // Different order_id with duplicate (store_id, order_number) conflicts
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            baskrel_orders_postgres::accept(tx, 540_002, &meta, &order).await
        })
        .await,
        Err(Error::Conflict)
    ));

    // Same order_number in a different store succeeds
    let other_store = OrderMeta {
        store_id: 5402,
        ..meta.clone()
    };
    assert!(
        transaction(&mut conn, async |tx| {
            baskrel_orders_postgres::accept(tx, 540_002, &other_store, &order).await
        })
        .await
        .unwrap()
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn write_through_updates_projection_and_load_detects_drift() {
    let mut conn = db().await;
    let id = 540_010;
    let meta = OrderMeta {
        store_id: 5410,
        customer_id: Some(77),
        order_number: Some("RM-DRIFT-1".into()),
        channel: Some("web".into()),
    };
    let order = order_with(1000, 1000);
    transaction(&mut conn, async |tx| {
        baskrel_orders_postgres::accept(tx, id, &meta, &order).await
    })
    .await
    .unwrap();

    // Add + Reduce + CreditCharge + Cancel
    transaction(&mut conn, async |tx| {
        apply(
            tx,
            id,
            Cash::A,
            baskrel_orders_postgres::Command {
                id: 1,
                expected: 0,
                stamp: at(1010),
                action: Action::Add {
                    quote: Box::new(add_quote(3, 800)),
                    replace: None,
                    reason: Reason::CustomerRequest,
                },
            },
        )
        .await?;
        apply::<Cash, i64>(
            tx,
            id,
            Cash::A,
            baskrel_orders_postgres::Command {
                id: 2,
                expected: 1,
                stamp: at(1020),
                action: Action::CreditCharge {
                    line_id: 2,
                    amount: cash(200),
                    reason: Reason::Correction,
                },
            },
        )
        .await?;
        apply::<Cash, i64>(
            tx,
            id,
            Cash::A,
            baskrel_orders_postgres::Command {
                id: 3,
                expected: 2,
                stamp: at(1030),
                action: Action::Cancel(Reason::CustomerRequest),
            },
        )
        .await
    })
    .await
    .unwrap();

    let loaded = transaction(&mut conn, async |tx| {
        load::<Cash, i64>(tx, id, Cash::A).await
    })
    .await
    .unwrap();
    assert_eq!(loaded.status(), Status::Cancelled);

    // Tamper with projected updated_ms directly in SQL -> load() must fail closed
    sqlx::query("UPDATE baskrel_orders.orders SET updated_ms = 999999 WHERE order_id = $1")
        .bind(id)
        .execute(&mut conn)
        .await
        .unwrap();
    assert!(matches!(
        transaction(&mut conn, async |tx| load::<Cash, i64>(tx, id, Cash::A)
            .await)
        .await,
        Err(Error::Invalid)
    ));

    // Rebuild restores projection consistency and load() succeeds again
    let rebuilt = transaction(&mut conn, async |tx| {
        rebuild_order_summary::<Cash, i64>(tx, id, Cash::A, None).await
    })
    .await
    .unwrap();
    assert_eq!(rebuilt.status, OrderStatus::Cancelled);
    assert_eq!(rebuilt.cancelled_ms, Some(1030));
    assert_eq!(rebuilt.updated_ms, 1030);
    assert_eq!(rebuilt.line_count, 3);
    assert_eq!(rebuilt.gross_minor, 0);

    transaction(&mut conn, async |tx| {
        load::<Cash, i64>(tx, id, Cash::A).await
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn legacy_unbackfilled_row_fails_closed_before_replay_and_rebuilds_once() {
    let mut conn = isolated_db("baskrel_rm_legacy_writes").await;
    let id = 540_020;
    let initial_meta = OrderMeta {
        store_id: 1,
        customer_id: None,
        order_number: None,
        channel: None,
    };
    let order = order_with(1000, 2000);
    transaction(&mut conn, async |tx| {
        baskrel_orders_postgres::accept(tx, id, &initial_meta, &order).await?;
        apply(
            tx,
            id,
            Cash::A,
            baskrel_orders_postgres::Command {
                id: 10,
                expected: 0,
                stamp: at(2010),
                action: Action::Reduce {
                    line_id: 1,
                    quantity: qty(1000),
                    reason: Reason::Correction,
                },
            },
        )
        .await
    })
    .await
    .unwrap();

    // Simulate pre-0.45 migrated legacy row
    sqlx::query(
        "UPDATE baskrel_orders.orders
         SET store_id = 1, customer_id = NULL, order_number = NULL, channel = NULL, summary_revision = -1
         WHERE order_id = $1",
    )
    .bind(id)
    .execute(&mut conn)
    .await
    .unwrap();

    // accept retry must fail closed with Invalid (not Conflict or Ok(false))
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            baskrel_orders_postgres::accept(tx, id, &initial_meta, &order).await
        })
        .await,
        Err(Error::Invalid)
    ));

    // apply replay of an already-recorded command_id must fail closed BEFORE check_replay
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            apply(
                tx,
                id,
                Cash::A,
                baskrel_orders_postgres::Command {
                    id: 10,
                    expected: 0,
                    stamp: at(2010),
                    action: Action::Reduce {
                        line_id: 1,
                        quantity: qty(1000),
                        reason: Reason::Correction,
                    },
                },
            )
            .await
        })
        .await,
        Err(Error::Invalid)
    ));

    // apply fresh command must fail closed
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            apply::<Cash, i64>(
                tx,
                id,
                Cash::A,
                baskrel_orders_postgres::Command {
                    id: 11,
                    expected: 1,
                    stamp: at(2020),
                    action: Action::Cancel(Reason::CustomerRequest),
                },
            )
            .await
        })
        .await,
        Err(Error::Invalid)
    ));

    // rebuild_order_summary without meta fails closed on -1
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            rebuild_order_summary::<Cash, i64>(tx, id, Cash::A, None).await
        })
        .await,
        Err(Error::Invalid)
    ));

    // rebuild_order_summary with true store_2_meta restores attribution once
    let store_2_meta = OrderMeta {
        store_id: 5420,
        customer_id: Some(888),
        order_number: Some("LEGACY-2".into()),
        channel: Some("pos".into()),
    };
    let summary = transaction(&mut conn, async |tx| {
        rebuild_order_summary::<Cash, i64>(tx, id, Cash::A, Some(&store_2_meta)).await
    })
    .await
    .unwrap();
    assert_eq!(summary.store_id, 5420);
    assert_eq!(summary.customer_id, Some(888));
    assert_eq!(summary.order_number.as_deref(), Some("LEGACY-2"));
    assert_eq!(summary.channel.as_deref(), Some("pos"));
    assert_eq!(summary.revision, 1);

    // Repeating rebuild with identical meta succeeds; different meta conflicts
    transaction(&mut conn, async |tx| {
        rebuild_order_summary::<Cash, i64>(tx, id, Cash::A, Some(&store_2_meta)).await
    })
    .await
    .unwrap();
    let changed_meta = OrderMeta {
        store_id: 5421,
        ..store_2_meta.clone()
    };
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            rebuild_order_summary::<Cash, i64>(tx, id, Cash::A, Some(&changed_meta)).await
        })
        .await,
        Err(Error::Conflict)
    ));

    // Now replay of command 10 succeeds normally
    let receipt = transaction(&mut conn, async |tx| {
        apply(
            tx,
            id,
            Cash::A,
            baskrel_orders_postgres::Command {
                id: 10,
                expected: 0,
                stamp: at(2010),
                action: Action::Reduce {
                    line_id: 1,
                    quantity: qty(1000),
                    reason: Reason::Correction,
                },
            },
        )
        .await
    })
    .await
    .unwrap();
    assert!(receipt.replayed);
}

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn payments_write_through_and_request_authorize_legacy_guard() {
    use baskrel_orders::payments::{Attempt, Outcome, Resolution};
    use baskrel_orders_postgres::{reconcile, reconcile_refund, request_authorize};

    let mut conn = isolated_db("baskrel_rm_legacy_payments").await;
    let id = 540_030;
    let meta = OrderMeta {
        store_id: 5430,
        customer_id: Some(33),
        order_number: Some("PAY-30".into()),
        channel: Some("web".into()),
    };
    let order = order_with(1000, 3000);
    transaction(&mut conn, async |tx| {
        baskrel_orders_postgres::accept(tx, id, &meta, &order).await
    })
    .await
    .unwrap();

    // Pending capture -> reconcile captured -> complete -> return -> pending refund -> reconcile refund
    let cap = Attempt {
        id: 5_400_301,
        account: "acct-rm".into(),
        amount: cash(2750),
    };
    transaction(&mut conn, async |tx| {
        apply::<Cash, i64>(
            tx,
            id,
            Cash::A,
            baskrel_orders_postgres::Command {
                id: 1,
                expected: 0,
                stamp: at(3010),
                action: Action::RequestCapture(cap.clone()),
            },
        )
        .await
    })
    .await
    .unwrap();
    let pending_flag: bool = sqlx::query_scalar(
        "SELECT has_pending_capture FROM baskrel_orders.orders WHERE order_id = $1",
    )
    .bind(id)
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert!(pending_flag);

    transaction(&mut conn, async |tx| {
        reconcile::<Cash, i64>(
            tx,
            id,
            2,
            at(3020),
            Resolution {
                attempt: cap,
                outcome: Outcome::Captured {
                    reference: "rm-cap-1".into(),
                },
                occurred_ms: 3019,
            },
        )
        .await?;
        apply::<Cash, i64>(
            tx,
            id,
            Cash::A,
            baskrel_orders_postgres::Command {
                id: 3,
                expected: 2,
                stamp: at(3030),
                action: Action::Complete,
            },
        )
        .await?;
        apply(
            tx,
            id,
            Cash::A,
            baskrel_orders_postgres::Command {
                id: 4,
                expected: 3,
                stamp: at(3040),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1000),
                },
            },
        )
        .await
    })
    .await
    .unwrap();

    let (status, captured, balance): (String, i64, i64) = sqlx::query_as(
        "SELECT status, captured_minor, balance_minor FROM baskrel_orders.orders WHERE order_id = $1",
    )
    .bind(id)
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(status, "completed");
    assert_eq!(captured, 2750);
    assert_eq!(balance, -1100);

    let ref_attempt = Attempt {
        id: 5_400_302,
        account: "acct-rm".into(),
        amount: cash(1100),
    };
    transaction(&mut conn, async |tx| {
        apply::<Cash, i64>(
            tx,
            id,
            Cash::A,
            baskrel_orders_postgres::Command {
                id: 5,
                expected: 4,
                stamp: at(3050),
                action: Action::RequestRefund {
                    capture_id: 5_400_301,
                    attempt: ref_attempt.clone(),
                },
            },
        )
        .await?;
        reconcile_refund::<Cash, i64>(
            tx,
            id,
            6,
            at(3060),
            5_400_301,
            Resolution {
                attempt: ref_attempt,
                outcome: Outcome::Refunded {
                    reference: "rm-ref-1".into(),
                },
                occurred_ms: 3059,
            },
        )
        .await
    })
    .await
    .unwrap();

    let rebuilt = transaction(&mut conn, async |tx| {
        rebuild_order_summary::<Cash, i64>(tx, id, Cash::A, None).await
    })
    .await
    .unwrap();
    assert_eq!(rebuilt.captured_minor, 2750);
    assert_eq!(rebuilt.refunded_minor, 1100);
    assert_eq!(rebuilt.net_captured_minor, 1650);
    assert_eq!(rebuilt.balance_minor, 0);
    assert!(!rebuilt.has_pending_refund);

    // request_authorize must fail closed on summary_revision = -1 without touching identities
    let legacy_id = 540_031;
    transaction(&mut conn, async |tx| {
        baskrel_orders_postgres::accept(
            tx,
            legacy_id,
            &OrderMeta {
                store_id: 5430,
                customer_id: None,
                order_number: None,
                channel: None,
            },
            &order,
        )
        .await
    })
    .await
    .unwrap();
    sqlx::query("UPDATE baskrel_orders.orders SET summary_revision = -1 WHERE order_id = $1")
        .bind(legacy_id)
        .execute(&mut conn)
        .await
        .unwrap();
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            request_authorize::<Cash, i64>(
                tx,
                legacy_id,
                Cash::A,
                5_400_311,
                "acct-rm",
                cash(2750),
                "prov-ord-31",
                3100,
                4100,
            )
            .await
        })
        .await,
        Err(Error::Invalid)
    ));
    let reserved: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM baskrel_payments.identities WHERE payment_id = $1)",
    )
    .bind(5_400_311_i64)
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert!(!reserved);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn list_orders_acceptance_scenario_and_store_isolation() {
    use baskrel_orders_postgres::{
        OrderCursor, OrderFilter, OrderSort, get_order_summary, get_order_summary_by_number,
        list_orders,
    };

    let mut conn = db().await;
    // Accept 3 orders in store 6001 at distinct timestamps, plus 1 in store 6002
    let meta = |store_id: u64, num: &str| OrderMeta {
        store_id,
        customer_id: Some(100),
        order_number: Some(num.into()),
        channel: Some("web".into()),
    };
    transaction(&mut conn, async |tx| {
        baskrel_orders_postgres::accept(tx, 600_001, &meta(6001, "ORD-A"), &order_with(1000, 1000))
            .await?;
        baskrel_orders_postgres::accept(tx, 600_002, &meta(6001, "ORD-B"), &order_with(1000, 2000))
            .await?;
        baskrel_orders_postgres::accept(tx, 600_003, &meta(6001, "ORD-C"), &order_with(1000, 3000))
            .await?;
        baskrel_orders_postgres::accept(tx, 600_004, &meta(6002, "ORD-A"), &order_with(1000, 1500))
            .await?;
        // Cancel order 600_002
        apply::<Cash, i64>(
            tx,
            600_002,
            Cash::A,
            baskrel_orders_postgres::Command {
                id: 1,
                expected: 0,
                stamp: at(2500),
                action: Action::Cancel(Reason::CustomerRequest),
            },
        )
        .await
    })
    .await
    .unwrap();

    // List open orders in date order (AcceptedAsc) with page size 1
    let mut asc_ids = Vec::new();
    let mut cursor: Option<OrderCursor> = None;
    loop {
        let mut filter = OrderFilter::for_store(6001);
        filter.status = Some(OrderStatus::Open);
        filter.sort = OrderSort::AcceptedAsc;
        filter.after = cursor;
        filter.limit = 1;
        let page = transaction(&mut conn, async |tx| list_orders(tx, &filter).await)
            .await
            .unwrap();
        for item in &page.items {
            asc_ids.push(item.order_id);
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(asc_ids, vec![600_001, 600_003]);

    // AcceptedDesc with page size 1
    let mut desc_ids = Vec::new();
    let mut cursor: Option<OrderCursor> = None;
    loop {
        let mut filter = OrderFilter::for_store(6001);
        filter.status = Some(OrderStatus::Open);
        filter.sort = OrderSort::AcceptedDesc;
        filter.after = cursor;
        filter.limit = 1;
        let page = transaction(&mut conn, async |tx| list_orders(tx, &filter).await)
            .await
            .unwrap();
        for item in &page.items {
            desc_ids.push(item.order_id);
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(desc_ids, vec![600_003, 600_001]);

    // Failure case: caller scoped to another store gets none
    let other_page = transaction(&mut conn, async |tx| {
        list_orders(tx, &OrderFilter::for_store(6099)).await
    })
    .await
    .unwrap();
    assert!(other_page.items.is_empty());
    assert!(other_page.next_cursor.is_none());

    // Single-order and order-number lookups enforce store scoping
    assert!(
        transaction(&mut conn, async |tx| get_order_summary(tx, 6002, 600_001)
            .await)
        .await
        .unwrap()
        .is_none()
    );
    let found = transaction(&mut conn, async |tx| {
        get_order_summary_by_number(tx, 6002, "ORD-A").await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(found.order_id, 600_004);
    assert_eq!(found.store_id, 6002);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn list_orders_keyset_pagination_with_equal_timestamps() {
    use baskrel_orders_postgres::{OrderCursor, OrderFilter, OrderSort, list_orders};

    let mut conn = db().await;
    let store = 6010;
    let meta = OrderMeta::for_store(store);
    transaction(&mut conn, async |tx| {
        for id in [601_001, 601_002, 601_003] {
            baskrel_orders_postgres::accept(tx, id, &meta, &order_with(500, 5000)).await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    for (sort, expected) in [
        (OrderSort::AcceptedAsc, vec![601_001, 601_002, 601_003]),
        (OrderSort::AcceptedDesc, vec![601_003, 601_002, 601_001]),
    ] {
        let mut seen = Vec::new();
        let mut after: Option<OrderCursor> = None;
        loop {
            let mut filter = OrderFilter::for_store(store);
            filter.sort = sort;
            filter.after = after;
            filter.limit = 1;
            let page = transaction(&mut conn, async |tx| list_orders(tx, &filter).await)
                .await
                .unwrap();
            seen.extend(page.items.iter().map(|i| i.order_id));
            after = page.next_cursor;
            if after.is_none() {
                break;
            }
        }
        assert_eq!(seen, expected);
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn list_orders_filters_literal_prefix_search_and_invalid_inputs() {
    use baskrel_orders_postgres::{
        BalanceFilter, OrderCursor, OrderFilter, OrderNumberQuery, list_orders,
    };

    let mut conn = db().await;
    let store = 6020;
    let zero_order = Order::new(add_quote(1, 0), at(1500)).unwrap();

    transaction(&mut conn, async |tx| {
        baskrel_orders_postgres::accept(
            tx,
            602_001,
            &OrderMeta {
                store_id: store,
                customer_id: Some(42),
                order_number: Some("CAFÉ-100%_\\-01".into()),
                channel: Some("pos".into()),
            },
            &order_with(1000, 1000),
        )
        .await?;
        baskrel_orders_postgres::accept(
            tx,
            602_002,
            &OrderMeta {
                store_id: store,
                customer_id: Some(42),
                order_number: Some("CAFÉ-100XY-02".into()),
                channel: Some("web".into()),
            },
            &zero_order,
        )
        .await?;
        baskrel_orders_postgres::accept(
            tx,
            602_003,
            &OrderMeta {
                store_id: store,
                customer_id: Some(99),
                order_number: Some("OTHER-03".into()),
                channel: Some("pos".into()),
            },
            &order_with(500, 2000),
        )
        .await
    })
    .await
    .unwrap();

    // Literal prefix with %, _, \, and UTF-8 must match ONLY 602_001 (not 602_002)
    let mut filter = OrderFilter::for_store(store);
    filter.order_number = Some(OrderNumberQuery::Prefix("CAFÉ-100%_\\".into()));
    let page = transaction(&mut conn, async |tx| list_orders(tx, &filter).await)
        .await
        .unwrap();
    assert_eq!(
        page.items.iter().map(|i| i.order_id).collect::<Vec<_>>(),
        vec![602_001]
    );

    // Exact number + customer + channel + currency + balance + date range [1000, 2000)
    let mut filter = OrderFilter::for_store(store);
    filter.customer_id = Some(42);
    filter.channel = Some("web".into());
    filter.currency = Some("CAD".into());
    filter.balance = Some(BalanceFilter::Settled);
    filter.has_pending_payment = Some(false);
    filter.accepted_from_ms = Some(1000);
    filter.accepted_to_ms = Some(2000);
    let page = transaction(&mut conn, async |tx| list_orders(tx, &filter).await)
        .await
        .unwrap();
    assert_eq!(
        page.items.iter().map(|i| i.order_id).collect::<Vec<_>>(),
        vec![602_002]
    );

    // Due balance filter excludes zero-gross 602_002
    let mut filter = OrderFilter::for_store(store);
    filter.balance = Some(BalanceFilter::Due);
    let page = transaction(&mut conn, async |tx| list_orders(tx, &filter).await)
        .await
        .unwrap();
    assert_eq!(
        page.items.iter().map(|i| i.order_id).collect::<Vec<_>>(),
        vec![602_003, 602_001]
    );

    // Exact order_id filter
    let mut filter = OrderFilter::for_store(store);
    filter.order_id = Some(602_003);
    let page = transaction(&mut conn, async |tx| list_orders(tx, &filter).await)
        .await
        .unwrap();
    assert_eq!(
        page.items.iter().map(|i| i.order_id).collect::<Vec<_>>(),
        vec![602_003]
    );

    // Invalid filter inputs fail closed with Error::Invalid
    let invalid_filters = vec![
        OrderFilter::for_store(0),
        OrderFilter {
            limit: 0,
            ..OrderFilter::for_store(store)
        },
        OrderFilter {
            limit: 201,
            ..OrderFilter::for_store(store)
        },
        OrderFilter {
            accepted_from_ms: Some(2000),
            accepted_to_ms: Some(2000),
            ..OrderFilter::for_store(store)
        },
        OrderFilter {
            accepted_from_ms: Some(-1),
            ..OrderFilter::for_store(store)
        },
        OrderFilter {
            customer_id: Some(0),
            ..OrderFilter::for_store(store)
        },
        OrderFilter {
            order_id: Some(0),
            ..OrderFilter::for_store(store)
        },
        OrderFilter {
            order_number: Some(OrderNumberQuery::Prefix("".into())),
            ..OrderFilter::for_store(store)
        },
        OrderFilter {
            after: Some(OrderCursor {
                accepted_ms: 0,
                order_id: 0,
            }),
            ..OrderFilter::for_store(store)
        },
    ];
    for bad in invalid_filters {
        let res = transaction(&mut conn, async |tx| list_orders(tx, &bad).await).await;
        assert!(
            matches!(res, Err(Error::Invalid)),
            "expected Invalid for {bad:?}"
        );
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn global_backfill_guard_blocks_all_reads_for_legacy_store_2_order() {
    use baskrel_orders_postgres::{
        OrderFilter, get_order_summary, get_order_summary_by_number, list_orders,
    };

    let mut conn = isolated_db("baskrel_rm_legacy_reads").await;
    let id = 603_001;
    transaction(&mut conn, async |tx| {
        baskrel_orders_postgres::accept(tx, id, &OrderMeta::for_store(1), &order_with(500, 1000))
            .await
    })
    .await
    .unwrap();

    // Mark as legacy unbackfilled row (placeholder store_id=1, order_number=NULL)
    sqlx::query(
        "UPDATE baskrel_orders.orders
         SET store_id = 1, order_number = NULL, summary_revision = -1
         WHERE order_id = $1",
    )
    .bind(id)
    .execute(&mut conn)
    .await
    .unwrap();

    // All read APIs fail closed even when querying store 2 or searching by number in store 1
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            list_orders(tx, &OrderFilter::for_store(6032)).await
        })
        .await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        transaction(&mut conn, async |tx| get_order_summary(tx, 6032, id).await).await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            get_order_summary_by_number(tx, 1, "ORD-6032").await
        })
        .await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            get_order_summary_by_number(tx, 6032, "ORD-6032").await
        })
        .await,
        Err(Error::Invalid)
    ));

    // Backfill with true store 6032 metadata
    let store_2_meta = OrderMeta {
        store_id: 6032,
        customer_id: Some(777),
        order_number: Some("ORD-6032".into()),
        channel: Some("web".into()),
    };
    transaction(&mut conn, async |tx| {
        rebuild_order_summary::<Cash, i64>(tx, id, Cash::A, Some(&store_2_meta)).await
    })
    .await
    .unwrap();

    // Store 6032 now sees the order; store 1 does not
    let page_2 = transaction(&mut conn, async |tx| {
        list_orders(tx, &OrderFilter::for_store(6032)).await
    })
    .await
    .unwrap();
    assert_eq!(page_2.items.len(), 1);
    assert_eq!(page_2.items[0].order_id, id);
    assert_eq!(
        transaction(&mut conn, async |tx| {
            get_order_summary_by_number(tx, 6032, "ORD-6032").await
        })
        .await
        .unwrap()
        .unwrap()
        .order_id,
        id
    );
    assert!(
        transaction(&mut conn, async |tx| get_order_summary(tx, 1, id).await)
            .await
            .unwrap()
            .is_none()
    );
}

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn list_orders_filters_refund_balance_and_pending_payment() {
    use baskrel_orders::payments::{Attempt, Kind as PayKind, Payment};
    use baskrel_orders_postgres::{BalanceFilter, OrderFilter, list_orders};

    let mut conn = db().await;
    let store = 6040;
    let id_refund = 604_001;
    let id_pending = 604_002;
    transaction(&mut conn, async |tx| {
        baskrel_orders_postgres::accept(
            tx,
            id_refund,
            &OrderMeta::for_store(store),
            &order_with(1000, 1000),
        )
        .await?;
        apply::<Cash, i64>(
            tx,
            id_refund,
            Cash::A,
            baskrel_orders_postgres::Command {
                id: 1,
                expected: 0,
                stamp: at(1010),
                action: Action::Payment(Payment {
                    id: 6_040_011,
                    kind: PayKind::Capture,
                    amount: cash(2750),
                }),
            },
        )
        .await?;
        apply::<Cash, i64>(
            tx,
            id_refund,
            Cash::A,
            baskrel_orders_postgres::Command {
                id: 2,
                expected: 1,
                stamp: at(1020),
                action: Action::Cancel(Reason::CustomerRequest),
            },
        )
        .await?;

        baskrel_orders_postgres::accept(
            tx,
            id_pending,
            &OrderMeta::for_store(store),
            &order_with(1000, 2000),
        )
        .await?;
        apply::<Cash, i64>(
            tx,
            id_pending,
            Cash::A,
            baskrel_orders_postgres::Command {
                id: 1,
                expected: 0,
                stamp: at(2010),
                action: Action::RequestCapture(Attempt {
                    id: 6_040_021,
                    account: "acct-q".into(),
                    amount: cash(2750),
                }),
            },
        )
        .await
    })
    .await
    .unwrap();

    let mut refund_filter = OrderFilter::for_store(store);
    refund_filter.balance = Some(BalanceFilter::Refund);
    let page = transaction(&mut conn, async |tx| list_orders(tx, &refund_filter).await)
        .await
        .unwrap();
    assert_eq!(
        page.items.iter().map(|i| i.order_id).collect::<Vec<_>>(),
        vec![id_refund]
    );
    assert_eq!(page.items[0].balance_minor, -2750);

    let mut pending_filter = OrderFilter::for_store(store);
    pending_filter.has_pending_payment = Some(true);
    let page = transaction(&mut conn, async |tx| list_orders(tx, &pending_filter).await)
        .await
        .unwrap();
    assert_eq!(
        page.items.iter().map(|i| i.order_id).collect::<Vec<_>>(),
        vec![id_pending]
    );
    assert!(page.items[0].has_pending_capture);
}
