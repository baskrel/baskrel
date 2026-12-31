use super::*;
use baskrel_inventory::State;
use baskrel_inventory_postgres::{self as stock, Key};
use baskrel_orders_postgres::{CancellationReceipt, cancel};
#[cfg(feature = "payments")]
use baskrel_orders_postgres::{Commitment, commitment};

fn qty(id: i64, n: i64) -> Quantity<Key> {
    Quantity::from_thousandths(
        n,
        Key {
            location: id,
            variant: 3,
        },
    )
}

#[cfg(all(feature = "mcp", feature = "payments"))]
#[path = "mcp_cancellation.rs"]
mod mcp_cancellation;

async fn held(id: i64, key: &str) -> PgConnection {
    held_at(id, key, 1000).await
}

async fn held_at(id: i64, key: &str, price: i64) -> PgConnection {
    let mut db = db().await;
    stock::migrate(&mut db).await.unwrap();
    sqlx::query(
        "INSERT INTO baskrel_inventory.balances(location_id,variant_id,on_hand) VALUES($1,3,1375)",
    )
    .bind(id)
    .execute(&mut db)
    .await
    .unwrap();
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &basket(price),
        )
        .await
        .unwrap();
        stock::reserve(tx, key, "web", i64::MAX, &[qty(id, 375), qty(id, 1000)]).await
    })
    .await
    .unwrap();
    db
}

fn stop(expected: usize) -> Command<Cash, i64> {
    command(80, expected, Action::Cancel(Reason::CustomerRequest))
}

async fn reload(db: &mut PgConnection, id: i64) -> Order<Cash, i64> {
    transaction(db, async |tx| load(tx, id, Cash::A).await)
        .await
        .unwrap()
}

async fn state(db: &mut PgConnection, key: &str) -> String {
    sqlx::query_scalar("SELECT state FROM baskrel_inventory.reservations WHERE request_key=$1")
        .bind(key)
        .fetch_one(db)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn rollback_and_exact_retry_bind_the_order_and_hold_once() {
    let id = 200101;
    let key = "release-once";
    let mut a = held(id, key).await;
    let failed = transaction(&mut a, async |tx| {
        let receipt = cancel(tx, id, Cash::A, key, 0, stop(0)).await?;
        assert_eq!(
            receipt,
            CancellationReceipt {
                order_revision: 1,
                stock_revision: 0,
                state: State::Released,
                replayed: false
            }
        );
        Err::<(), _>(Error::Invalid)
    })
    .await;
    assert!(matches!(failed, Err(Error::Invalid)));
    a.close().await.unwrap();
    let mut b = db().await;
    assert_eq!(reload(&mut b, id).await.status(), Status::Open);
    assert_eq!(state(&mut b, key).await, "held");
    let mut c = db().await;
    let (first, second) = tokio::join!(
        transaction(&mut b, async |tx| cancel(tx, id, Cash::A, key, 0, stop(0))
            .await),
        transaction(&mut c, async |tx| cancel(tx, id, Cash::A, key, 0, stop(0))
            .await)
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_ne!(first.replayed, second.replayed);
    assert_eq!(first.order_revision, second.order_revision);
    let saved = reload(&mut b, id).await;
    assert_eq!(saved.history().len(), 1);
    assert_eq!(saved.status(), Status::Cancelled);
    assert_eq!(saved.totals().gross.minor, 0);
    assert_eq!(state(&mut b, key).await, "released");
    transaction(&mut c, async |tx| {
        stock::reserve(tx, "next-buyer", "web", i64::MAX, &[qty(id, 1375)]).await
    })
    .await
    .unwrap();
    for (request, version) in [("next-buyer", 0), (key, 1)] {
        assert!(matches!(
            transaction(&mut c, async |tx| cancel(
                tx,
                id,
                Cash::A,
                request,
                version,
                stop(0)
            )
            .await)
            .await,
            Err(Error::Conflict)
        ));
    }
    assert_eq!(state(&mut c, "next-buyer").await, "held");
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_shortage_requires_a_recorded_count_and_the_approved_stock_revision() {
    let id = 200102;
    let key = "short-cancel";
    let mut a = held(id, key).await;
    let missing = || command(81, 0, Action::Cancel(Reason::OutOfStock));
    assert!(matches!(
        transaction(&mut a, async |tx| cancel(
            tx,
            id,
            Cash::A,
            key,
            0,
            missing()
        )
        .await)
        .await,
        Err(Error::Stock(stock::Error::Inventory(
            baskrel_inventory::Error::Conflict
        )))
    ));
    assert!(reload(&mut a, id).await.history().is_empty());
    let shortage = stock::Edit {
        command: 1,
        expected: 0,
        state: State::Held,
        kind: baskrel_inventory::Adjustment::Missing,
        quantity: qty(id, 375),
    };
    transaction(&mut a, async |tx| stock::adjust(tx, key, shortage).await)
        .await
        .unwrap();
    assert!(matches!(
        transaction(&mut a, async |tx| cancel(
            tx,
            id,
            Cash::A,
            key,
            0,
            missing()
        )
        .await)
        .await,
        Err(Error::Stock(stock::Error::Stale))
    ));
    let mut b = db().await;
    assert!(reload(&mut b, id).await.history().is_empty());
    assert_eq!(state(&mut b, key).await, "held");
    let receipt = transaction(&mut b, async |tx| {
        cancel(tx, id, Cash::A, key, 1, missing()).await
    })
    .await
    .unwrap();
    assert_eq!(receipt.stock_revision, 1);
    assert!(matches!(
        transaction(&mut b, async |tx| stock::reserve(
            tx,
            "too-many",
            "web",
            i64::MAX,
            &[qty(id, 1001)]
        )
        .await)
        .await,
        Err(stock::Error::Inventory(baskrel_inventory::Error::Shortage))
    ));
    transaction(&mut b, async |tx| {
        stock::reserve(tx, "exact-remainder", "web", i64::MAX, &[qty(id, 1000)]).await
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn expiry_is_preserved_on_retry_and_unpaired_cancellations_do_not_release_stock() {
    let id = 200103;
    let key = "expired-before-cancel";
    let mut a = held(id, key).await;
    sqlx::query(
        "UPDATE baskrel_inventory.reservations SET created_ms=1, expires_ms=2 WHERE request_key=$1",
    )
    .bind(key)
    .execute(&mut a)
    .await
    .unwrap();
    for replayed in [false, true] {
        let r = transaction(&mut a, async |tx| {
            cancel(tx, id, Cash::A, key, 0, stop(0)).await
        })
        .await
        .unwrap();
        assert_eq!((r.state, r.replayed), (State::Expired, replayed));
    }
    let id = 200104;
    let key = "order-only-cancel";
    let mut b = held(id, key).await;
    transaction(&mut b, async |tx| apply(tx, id, Cash::A, stop(0)).await)
        .await
        .unwrap();
    assert!(matches!(
        transaction(&mut b, async |tx| cancel(tx, id, Cash::A, key, 0, stop(0))
            .await)
        .await,
        Err(Error::Conflict)
    ));
    assert_eq!(state(&mut b, key).await, "held");
}

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_late_payment_after_cancellation_is_refundable_without_reopening_the_hold() {
    use baskrel_orders::{
        Balance,
        payments::{Attempt, Outcome, Resolution},
    };
    let id = 200105;
    let key = "paid-after-cancel";
    let mut a = held(id, key).await;
    baskrel_payments_postgres::migrate(&mut a).await.unwrap();
    let amount = basket(1000).totals().gross;
    let attempt = Attempt {
        id: 200105,
        account: "cancel/shop".into(),
        amount,
    };
    transaction(&mut a, async |tx| {
        apply(
            tx,
            id,
            Cash::A,
            command(1, 0, Action::RequestCapture(attempt.clone())),
        )
        .await
    })
    .await
    .unwrap();
    let receipt = transaction(&mut a, async |tx| {
        cancel(tx, id, Cash::A, key, 0, stop(1)).await
    })
    .await
    .unwrap();
    assert_eq!(receipt.order_revision, 2);
    let mut b = db().await;
    let pending = reload(&mut b, id).await;
    assert_eq!(pending.pending_capture(), Some(&attempt));
    assert_eq!(pending.balance(), Balance::Settled);
    let result = Resolution {
        attempt,
        occurred_ms: 11,
        outcome: Outcome::Captured {
            reference: "late-sale".into(),
        },
    };
    for cmd in [3, 4] {
        let r = transaction(&mut b, async |tx| {
            baskrel_orders_postgres::reconcile::<Cash, i64>(tx, id, cmd, stamp(20), result.clone())
                .await
        })
        .await
        .unwrap();
        assert_eq!((r.revision, r.replayed), (3, cmd == 4));
    }
    let replay = transaction(&mut a, async |tx| {
        cancel(tx, id, Cash::A, key, 0, stop(1)).await
    })
    .await
    .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.order_revision, 2);
    let order = reload(&mut a, id).await;
    assert_eq!(order.status(), Status::Cancelled);
    assert_eq!(order.balance(), Balance::Refund(amount));
    assert_eq!(order.history().len(), 3);
    assert_eq!(state(&mut a, key).await, "released");
    let refunded: i64 =
        sqlx::query_scalar("SELECT refunded_minor FROM baskrel_payments.events WHERE order_id=$1")
            .bind(id)
            .fetch_one(&mut a)
            .await
            .unwrap();
    assert_eq!(refunded, 0);
}

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn unpaid_timeout_rechecks_payments_and_releases_only_the_due_hold() {
    use baskrel_orders::payments::{Attempt, Kind, Payment};
    use baskrel_orders_postgres::{cancel_if_unpaid, request_authorize, unpaid_candidates};

    let id = i64::MAX - 3;
    let key = "unpaid-timeout";
    let mut db = held(id, key).await;
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let others = ["pending-capture", "partial-payment", "pending-authorize"];
    for (offset, request) in (1..).zip(others) {
        held(id + offset, request).await.close().await.unwrap();
    }

    let timeout = 60_000;
    let due = 10 + timeout;
    let sweep = |now| Command {
        id: 90,
        expected: 0,
        stamp: stamp(now),
        action: Action::<Cash, i64>::Cancel(Reason::Correction),
    };
    transaction(&mut db, async |tx| {
        assert!(
            unpaid_candidates(tx, 1, Cash::A, due - 1, timeout, id - 1, 4)
                .await?
                .is_empty()
        );
        assert!(
            cancel_if_unpaid(tx, 1, id, Cash::A, key, 0, timeout, sweep(due - 1))
                .await?
                .is_none()
        );
        assert_eq!(
            unpaid_candidates(tx, 1, Cash::A, due, timeout, id - 1, 4).await?,
            [id, id + 1, id + 2, id + 3]
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // These arrive after discovery, before the cancellation worker locks each order.
    let amount = Money::from_minor(100, Cash::A);
    transaction(&mut db, async |tx| {
        apply(
            tx,
            id + 1,
            Cash::A,
            command(
                1,
                0,
                Action::RequestCapture(Attempt {
                    id: 200107,
                    account: "timeout/shop".into(),
                    amount,
                }),
            ),
        )
        .await?;
        apply(
            tx,
            id + 2,
            Cash::A,
            command(
                1,
                0,
                Action::Payment(Payment {
                    id: 200108,
                    kind: Kind::Capture,
                    amount,
                }),
            ),
        )
        .await?;
        request_authorize::<_, i64>(
            tx,
            id + 3,
            Cash::A,
            200109,
            "timeout/shop",
            amount,
            "timeout-order",
            11,
            due + 1,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let missing_attempt = transaction(&mut db, async |tx| {
        sqlx::query("DELETE FROM baskrel_payments.attempts WHERE order_id=$1")
            .bind(id + 1)
            .execute(&mut **tx)
            .await?;
        commitment(tx, 1, id + 1).await
    })
    .await;
    assert!(matches!(missing_attempt, Err(Error::Invalid)));

    for (offset, request) in (1..).zip(others) {
        let result = transaction(&mut db, async |tx| {
            assert!(matches!(
                commitment(tx, 1, id + offset).await?,
                Commitment::Committed { .. }
            ));
            cancel_if_unpaid(tx, 1, id + offset, Cash::A, request, 0, timeout, sweep(due)).await
        })
        .await
        .unwrap();
        assert_eq!(result, None);
        assert_eq!(state(&mut db, request).await, "held");
        assert_eq!(reload(&mut db, id + offset).await.status(), Status::Open);
    }
    transaction(&mut db, async |tx| {
        use baskrel_payments::{ProviderReference, gateway::GatewayOutcome};
        let approved = GatewayOutcome::Approved {
            provider_ref: ProviderReference::new("timeout-order", "timeout-txn").unwrap(),
            occurred_ms: 12,
        };
        baskrel_payments_postgres::resolve_authorize(tx, 200109, "AAA", Cash::A, &approved).await
    })
    .await
    .unwrap()
    .unwrap();
    let result = transaction(&mut db, async |tx| {
        assert_eq!(
            unpaid_candidates(tx, 1, Cash::A, due, timeout, id - 1, 1).await?,
            [id]
        );
        assert!(
            unpaid_candidates(tx, 1, Cash::A, due, timeout, id, 3)
                .await?
                .is_empty()
        );
        cancel_if_unpaid(tx, 1, id, Cash::A, key, 0, timeout, sweep(due)).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result.state, State::Released);
    let replay = transaction(&mut db, async |tx| {
        assert!(
            unpaid_candidates(tx, 1, Cash::A, due, timeout, id - 1, 4)
                .await?
                .is_empty()
        );
        cancel_if_unpaid(tx, 1, id, Cash::A, key, 0, timeout, sweep(due)).await
    })
    .await
    .unwrap()
    .unwrap();
    assert!(replay.replayed);
    assert_eq!(reload(&mut db, id).await.status(), Status::Cancelled);
    assert_eq!(state(&mut db, key).await, "released");

    // Cross-store cancel_if_unpaid MUST fail closed BEFORE the replay fallback
    let cross_store = transaction(&mut db, async |tx| {
        cancel_if_unpaid(tx, 2, id, Cash::A, key, 0, timeout, sweep(due)).await
    })
    .await;
    assert!(matches!(cross_store, Err(Error::Invalid)));
}

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn unpaid_candidates_enforces_store_scope_zero_gross_and_global_backfill_guard() {
    use baskrel_orders_postgres::{
        OrderMeta, cancel_if_unpaid, rebuild_order_summary, unpaid_candidates,
    };

    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("set BASKREL_TEST_DATABASE_URL");
    let mut admin = PgConnection::connect(&url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(
        "DROP DATABASE IF EXISTS baskrel_unpaid_scope",
    ))
    .execute(&mut admin)
    .await
    .unwrap();
    sqlx::query(sqlx::AssertSqlSafe("CREATE DATABASE baskrel_unpaid_scope"))
        .execute(&mut admin)
        .await
        .unwrap();
    admin.close().await.unwrap();

    let db_url = url.replacen("/postgres?", "/baskrel_unpaid_scope?", 1);
    let mut conn = PgConnection::connect(&db_url).await.unwrap();
    baskrel_orders_postgres::migrate(&mut conn).await.unwrap();
    stock::migrate(&mut conn).await.unwrap();
    baskrel_payments_postgres::migrate(&mut conn).await.unwrap();

    let zero_order = Order::new(
        baskrel_cart::quote(
            &[baskrel_cart::Line {
                id: 1,
                kind: baskrel_cart::Kind::Product {
                    unit_price: Money::from_minor(0, Cash::A).per(9_i64),
                    quantity: Quantity::from_thousandths(1000, 9_i64),
                    eligible: true,
                },
                treatment: baskrel_tax::Treatment::ZeroRated,
            }],
            baskrel_cart::Promotion::None,
            baskrel_tax::RoundAt::Line,
        )
        .unwrap(),
        stamp(10),
    )
    .unwrap();

    transaction(&mut conn, async |tx| {
        accept(tx, 700_001, &OrderMeta::for_store(10), &basket(1000)).await?;
        accept(tx, 700_002, &OrderMeta::for_store(20), &basket(1000)).await?;
        accept(tx, 700_003, &OrderMeta::for_store(10), &zero_order).await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let timeout = 60_000;
    let due = 10 + timeout;
    // Store 10 sees only 700_001 (excludes store 20's 700_002 and zero-gross 700_003)
    assert_eq!(
        transaction(&mut conn, async |tx| {
            unpaid_candidates(tx, 10, Cash::A, due, timeout, 0, 10).await
        })
        .await
        .unwrap(),
        vec![700_001]
    );
    assert_eq!(
        transaction(&mut conn, async |tx| {
            unpaid_candidates(tx, 20, Cash::A, due, timeout, 0, 10).await
        })
        .await
        .unwrap(),
        vec![700_002]
    );

    // Mark 700_002 as an unbackfilled legacy row (placeholder store_id = 1)
    sqlx::query(
        "UPDATE baskrel_orders.orders SET store_id = 1, summary_revision = -1 WHERE order_id = $1",
    )
    .bind(700_002_i64)
    .execute(&mut conn)
    .await
    .unwrap();

    let sweep_cmd = Command {
        id: 91,
        expected: 0,
        stamp: stamp(due),
        action: Action::<Cash, i64>::Cancel(Reason::Correction),
    };
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            unpaid_candidates(tx, 20, Cash::A, due, timeout, 0, 10).await
        })
        .await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            cancel_if_unpaid(tx, 20, 700_002, Cash::A, "k-700002", 0, timeout, sweep_cmd).await
        })
        .await,
        Err(Error::Invalid)
    ));

    // After backfill, store 20 sees 700_002 again
    transaction(&mut conn, async |tx| {
        rebuild_order_summary::<Cash, i64>(tx, 700_002, Cash::A, Some(&OrderMeta::for_store(20)))
            .await
    })
    .await
    .unwrap();
    assert_eq!(
        transaction(&mut conn, async |tx| {
            unpaid_candidates(tx, 20, Cash::A, due, timeout, 0, 10).await
        })
        .await
        .unwrap(),
        vec![700_002]
    );
}

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cancellation_binds_hold_changes_even_without_an_order_revision() {
    use baskrel_orders_postgres::request_authorize;
    use baskrel_payments::{ProviderReference, gateway::GatewayOutcome};
    use baskrel_payments_postgres::{
        resolve_authorize, resolve_void_authorization, start_void_authorization,
    };
    let id = 200110;
    let mut db = held(id, "review-hold").await;
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let approved = |txn, occurred_ms| GatewayOutcome::Approved {
        provider_ref: ProviderReference::new("review-order", txn).unwrap(),
        occurred_ms,
    };
    let review = async |db: &mut PgConnection| {
        transaction(db, async |tx| commitment(tx, 1, id).await)
            .await
            .unwrap()
    };
    assert!(matches!(
        transaction(&mut db, async |tx| commitment(tx, 2, id).await).await,
        Err(Error::Invalid)
    ));
    let initial = review(&mut db).await;
    assert!(matches!(initial, Commitment::Unpaid { .. }));
    transaction(&mut db, async |tx| {
        request_authorize::<_, i64>(
            tx,
            id,
            Cash::A,
            200110,
            "review/shop",
            Money::from_minor(100, Cash::A),
            "review-order",
            11,
            100,
        )
        .await
    })
    .await
    .unwrap();
    let pending = review(&mut db).await;
    assert!(matches!(
        pending,
        Commitment::Committed {
            pending_authorization: true,
            ..
        }
    ));
    transaction(&mut db, async |tx| {
        resolve_authorize(tx, 200110, "AAA", Cash::A, &approved("hold", 12)).await
    })
    .await
    .unwrap()
    .unwrap();
    let open = review(&mut db).await;
    assert!(matches!(
        open,
        Commitment::Committed {
            open_authorization: true,
            pending_authorization: false,
            ..
        }
    ));
    assert_eq!(open, review(&mut db).await);
    let missing_hold = transaction(&mut db, async |tx| {
        sqlx::query("DELETE FROM baskrel_payments.authorizations WHERE order_id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        commitment(tx, 1, id).await
    })
    .await;
    assert!(matches!(missing_hold, Err(Error::Invalid)));
    transaction(&mut db, async |tx| {
        start_void_authorization(tx, 200110, 200111, "AAA", 13).await
    })
    .await
    .unwrap();
    assert!(matches!(
        review(&mut db).await,
        Commitment::Committed {
            pending_void: true,
            ..
        }
    ));
    transaction(&mut db, async |tx| {
        resolve_void_authorization(
            tx,
            200111,
            &GatewayOutcome::Declined {
                occurred_ms: 14,
                code: None,
            },
        )
        .await
    })
    .await
    .unwrap();
    let after_decline = review(&mut db).await;
    assert!(matches!(
        after_decline,
        Commitment::Committed {
            open_authorization: true,
            pending_void: false,
            ..
        }
    ));
    assert_ne!(open, after_decline);
    transaction(&mut db, async |tx| {
        start_void_authorization(tx, 200110, 200112, "AAA", 15).await?;
        resolve_void_authorization(tx, 200112, &approved("void", 16)).await
    })
    .await
    .unwrap();
    let released = review(&mut db).await;
    assert!(matches!(released, Commitment::Unpaid { .. }));
    assert_ne!(released, initial);
    for change in [
        "DELETE FROM baskrel_payments.authorization_operations WHERE operation_id = 200112",
        "UPDATE baskrel_payments.authorization_operations
         SET provider_txn_number = 'other-void' WHERE operation_id = 200112",
    ] {
        let inconsistent_void = transaction(&mut db, async |tx| {
            sqlx::query(change).execute(&mut **tx).await?;
            commitment(tx, 1, id).await
        })
        .await;
        assert!(matches!(inconsistent_void, Err(Error::Invalid)));
        assert_eq!(review(&mut db).await, released);
    }
    assert!(reload(&mut db, id).await.history().is_empty());
}

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cancellation_requires_payment_evidence_even_after_a_full_refund() {
    use baskrel_orders::payments::{Attempt, Outcome, Resolution};
    use baskrel_orders_postgres::{OrderMeta, reconcile, reconcile_refund};

    let id = 200113;
    let mut db = db().await;
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let attempt = |id| Attempt {
        id,
        account: "cancel/history".into(),
        amount: Money::from_minor(1, Cash::A),
    };
    transaction(&mut db, async |tx| {
        // The fractional line rounds to zero and keeps the order open.
        accept(tx, id, &OrderMeta::for_store(1), &basket(1)).await?;
        apply(
            tx,
            id,
            Cash::A,
            command(1, 0, Action::RequestCapture(attempt(200113))),
        )
        .await?;
        let before_inquiry = commitment(tx, 1, id).await?;
        assert!(matches!(before_inquiry, Commitment::Committed { .. }));
        baskrel_payments_postgres::seed_attempt_inquiry(tx, 200113, 11)
            .await
            .map_err(Error::Payment)?;
        assert_ne!(commitment(tx, 1, id).await?, before_inquiry);
        reconcile::<_, i64>(
            tx,
            id,
            2,
            stamp(12),
            Resolution {
                attempt: attempt(200113),
                occurred_ms: 12,
                outcome: Outcome::Captured {
                    reference: "sale-history".into(),
                },
            },
        )
        .await?;
        let remove = Action::Reduce {
            line_id: 11,
            quantity: Quantity::from_thousandths(1000, 3),
            reason: Reason::CustomerRequest,
        };
        apply(tx, id, Cash::A, command(3, 2, remove)).await?;
        let refund = Action::RequestRefund {
            capture_id: 200113,
            attempt: attempt(200114),
        };
        apply(tx, id, Cash::A, command(4, 3, refund)).await?;
        let pending = commitment(tx, 1, id).await?;
        assert!(matches!(pending, Commitment::Committed { .. }));
        reconcile_refund::<_, i64>(
            tx,
            id,
            5,
            stamp(15),
            200113,
            Resolution {
                attempt: attempt(200114),
                occurred_ms: 15,
                outcome: Outcome::Refunded {
                    reference: "refund-history".into(),
                },
            },
        )
        .await?;
        let history = commitment(tx, 1, id).await?;
        assert!(matches!(history, Commitment::Committed { .. }));
        assert_ne!(pending, history);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    assert_eq!(reload(&mut db, id).await.net_captured().minor, 0);
    let missing_refund = transaction(&mut db, async |tx| {
        sqlx::query(
            "DELETE FROM baskrel_payments.events WHERE order_id=$1 AND capture_id IS NOT NULL",
        )
        .bind(id)
        .execute(&mut **tx)
        .await?;
        commitment(tx, 1, id).await
    })
    .await;
    assert!(matches!(missing_refund, Err(Error::Invalid)));
}

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn unpaid_timeout_leaves_orders_awaiting_an_offline_payment() {
    use baskrel_orders_postgres::{
        cancel_if_unpaid, choose_offline_method, clear_offline_method, unpaid_candidates,
    };
    use baskrel_payments::offline::OfflineMethod;

    let (id, key) = (200_130, "awaiting-transfer");
    let mut db = held(id, key).await;
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let (timeout, due) = (60_000, 60_010);
    let sweep = || Command {
        id: 90,
        expected: 0,
        stamp: stamp(due),
        action: Action::<Cash, i64>::Cancel(Reason::Correction),
    };
    transaction(&mut db, async |tx| {
        assert_eq!(
            unpaid_candidates(tx, 1, Cash::A, due, timeout, id - 1, 1).await?,
            [id]
        );
        // The choice lands after discovery, before the worker locks the order.
        let method = OfflineMethod::new("bank_transfer", "Transfer", "Pay us.", None).unwrap();
        choose_offline_method(tx, 1, id, &method, None, stamp(11)).await?;
        assert_eq!(
            cancel_if_unpaid(tx, 1, id, Cash::A, key, 0, timeout, sweep()).await?,
            None
        );
        assert!(
            !unpaid_candidates(tx, 1, Cash::A, due, timeout, id - 1, 1)
                .await?
                .contains(&id)
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    assert_eq!(state(&mut db, key).await, "held");

    let receipt = transaction(&mut db, async |tx| {
        clear_offline_method(tx, 1, id).await?;
        cancel_if_unpaid(tx, 1, id, Cash::A, key, 0, timeout, sweep()).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(receipt.state, State::Released);
}
