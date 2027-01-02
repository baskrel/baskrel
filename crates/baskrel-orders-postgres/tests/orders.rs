use baskrel_cart::{Kind, Line, Promotion, quote, selections::Selection};
use baskrel_orders::{Order, Stamp};
use baskrel_orders_postgres::{
    Currency, Error, LineChoices, Purchase, accept, accept_selected, line_history, load,
};
use baskrel_postgres::transaction;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};
use sqlx::{Connection, PgConnection};

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn purchased_labels_survive_catalogue_removal_and_bind_retries() {
    use baskrel_orders_postgres::{OrderMeta, PurchaseLabel, accept_described, purchase_labels};
    let mut db = db().await;
    let order = basket(1000);
    let meta = OrderMeta::for_store(1);
    let lines = LineChoices::from([(10, None), (11, None)]);
    let mut catalogue = vec![PurchaseLabel {
        line_id: 10,
        name: "Tea".into(),
        variant: Some("Loose".into()),
    }];
    let sell = async |db: &mut PgConnection, labels: &[PurchaseLabel]| {
        transaction(db, async |tx| {
            accept_described(tx, 13701, &meta, &order, &lines, labels).await
        })
        .await
    };
    let aborted = transaction(&mut db, async |tx| {
        accept_described(tx, 13701, &meta, &order, &lines, &catalogue).await?;
        Err::<(), _>(Error::Stale)
    })
    .await;
    assert!(matches!(aborted, Err(Error::Stale)));
    assert!(matches!(
        sell(&mut db, &[catalogue[0].clone(), catalogue[0].clone()]).await,
        Err(Error::Invalid)
    ));
    assert!(sell(&mut db, &catalogue).await.unwrap());
    assert!(!sell(&mut db, &catalogue).await.unwrap());
    catalogue[0].name = "Coffee".into();
    assert!(matches!(
        sell(&mut db, &catalogue).await,
        Err(Error::Conflict)
    ));
    catalogue.clear();
    assert!(matches!(
        sell(&mut db, &catalogue).await,
        Err(Error::Conflict)
    ));
    transaction(&mut db, async |tx| {
        let stored: Order<Cash, i64> = load(tx, 13701, Cash::A).await?;
        assert_eq!(stored.original(), order.original());
        assert_eq!(
            purchase_labels(tx, 13701, 0).await?,
            vec![(
                0,
                PurchaseLabel {
                    line_id: 10,
                    name: "Tea".into(),
                    variant: Some("Loose".into()),
                }
            )]
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Cash {
    A,
    B,
}
impl Currency for Cash {
    fn code(self) -> &'static str {
        match self {
            Self::A => "AAA",
            Self::B => "BBB",
        }
    }
}
fn stamp(t: i64) -> Stamp {
    Stamp { actor: 5, at_ms: t }
}
fn basket(price: i64) -> Order<Cash, i64> {
    let rates = [Rate {
        revision_id: 7,
        code: None,
        ppm: 50_000,
        compound: false,
    }];
    let line = |id, n| Line {
        id,
        kind: Kind::Product {
            unit_price: Money::from_minor(price, Cash::A).per(3),
            quantity: Quantity::from_thousandths(n, 3),
            eligible: false,
        },
        treatment: Treatment::Taxable(&rates),
    };
    Order::new(
        quote(
            &[line(10, 375), line(11, 1000)],
            Promotion::None,
            RoundAt::Line,
        )
        .unwrap(),
        stamp(10),
    )
    .unwrap()
}
async fn db() -> PgConnection {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    baskrel_orders_postgres::migrate(&mut db).await.unwrap();
    db
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn acceptance_keeps_terms_and_rejects_identity_or_currency_conflicts() {
    let mut a = db().await;
    let order = basket(1000);
    assert!(
        transaction(&mut a, async |tx| accept(
            tx,
            10001,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order
        )
        .await)
        .await
        .unwrap()
    );
    let mut b = db().await;
    assert!(
        !transaction(&mut b, async |tx| accept(
            tx,
            10001,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order
        )
        .await)
        .await
        .unwrap()
    );
    let reloaded: Order<Cash, i64> = transaction(&mut b, async |tx| load(tx, 10001, Cash::A).await)
        .await
        .unwrap();
    assert_eq!(reloaded.original(), order.original());
    assert_eq!(reloaded.accepted(), order.accepted());
    assert!(matches!(
        transaction(&mut b, async |tx| accept(
            tx,
            10001,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &basket(999)
        )
        .await)
        .await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        transaction(&mut b, async |tx| load::<_, i64>(tx, 10001, Cash::B).await).await,
        Err(Error::Invalid)
    ));
}

use baskrel_orders::{Action, Reason, Status};
use baskrel_orders_postgres::{Command, Receipt, apply};

fn command(id: i64, expected: usize, action: Action<Cash, i64>) -> Command<Cash, i64> {
    Command {
        id,
        expected,
        stamp: stamp(11 + expected as i64),
        action,
    }
}
fn reduce(n: i64) -> Action<Cash, i64> {
    Action::Reduce {
        line_id: 10,
        quantity: Quantity::from_thousandths(n, 3),
        reason: Reason::OutOfStock,
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn an_edit_replays_its_receipt_after_later_edits_and_rejects_a_changed_command() {
    let mut a = db().await;
    let order = basket(1000);
    transaction(&mut a, async |tx| {
        accept(
            tx,
            10002,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        let r = apply(tx, 10002, Cash::A, command(7, 0, reduce(125))).await?;
        assert_eq!(
            r,
            Receipt {
                revision: 1,
                replayed: false
            }
        );
        apply(
            tx,
            10002,
            Cash::A,
            command(8, 1, Action::Cancel(Reason::CustomerRequest)),
        )
        .await
    })
    .await
    .unwrap();
    let mut b = db().await;
    let mut retry = command(7, 0, reduce(125));
    retry.stamp.at_ms = 999;
    assert_eq!(
        transaction(&mut b, async |tx| apply(tx, 10002, Cash::A, retry).await)
            .await
            .unwrap(),
        Receipt {
            revision: 1,
            replayed: true
        }
    );
    for change in [
        command(7, 0, reduce(126)),
        command(7, 1, reduce(125)),
        Command {
            stamp: Stamp {
                actor: 8,
                at_ms: 11,
            },
            ..command(7, 0, reduce(125))
        },
    ] {
        assert!(matches!(
            transaction(&mut b, async |tx| apply(tx, 10002, Cash::A, change).await).await,
            Err(Error::Conflict)
        ));
    }
    assert!(matches!(
        transaction(&mut b, async |tx| apply(
            tx,
            10002,
            Cash::A,
            command(9, 1, reduce(1))
        )
        .await)
        .await,
        Err(Error::Stale)
    ));
    let reloaded: Order<Cash, i64> = transaction(&mut b, async |tx| load(tx, 10002, Cash::A).await)
        .await
        .unwrap();
    assert_eq!(reloaded.history().len(), 2);
    assert_eq!(reloaded.history()[0].credits[0].amount.gross.minor, -131);
    assert_eq!(reloaded.status(), Status::Cancelled);
    assert_eq!(reloaded.totals().gross.minor, 0);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn generated_edits_and_delayed_retries_reload_like_uninterrupted_orders() {
    let mut writer = db().await;
    let mut reader = db().await;
    for id in 17900..17908 {
        let mut seed = id as u32;
        let mut draw = |limit: i64| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            i64::from(seed >> 8) % limit
        };
        let mut order = basket(1 + draw(5000));
        transaction(&mut writer, async |tx| {
            accept(
                tx,
                id,
                &baskrel_orders_postgres::OrderMeta::for_store(1),
                &order,
            )
            .await
        })
        .await
        .unwrap();
        let mut remaining = [375, 1000];
        let cancel = 3 + draw(4);
        for step in 0..=cancel {
            let action = if step == cancel {
                Action::Cancel(Reason::CustomerRequest)
            } else {
                let i = draw(2) as usize;
                let amount = 1 + draw(remaining[i] / 2);
                remaining[i] -= amount;
                Action::Reduce {
                    line_id: 10 + i as u64,
                    quantity: Quantity::from_thousandths(amount, 3),
                    reason: Reason::OutOfStock,
                }
            };
            order
                .apply(step as usize, stamp(11 + step), action)
                .unwrap();
            for (rev, replay, db) in [
                (step, false, &mut writer),
                (draw(step + 1), true, &mut reader),
            ] {
                let action = order.history()[rev as usize].action.clone();
                let cmd = command(rev + 1, rev as usize, action);
                let receipt = transaction(db, async |tx| apply(tx, id, Cash::A, cmd).await)
                    .await
                    .unwrap();
                assert_eq!(receipt.revision, rev + 1, "{id}/{step}");
                assert_eq!(receipt.replayed, replay, "{id}/{step}");
            }
            let saved: Order<Cash, i64> =
                transaction(&mut reader, async |tx| load(tx, id, Cash::A).await)
                    .await
                    .unwrap();
            assert_eq!(saved.history().len(), order.history().len(), "{id}/{step}");
            assert_eq!(saved.totals(), order.totals(), "{id}/{step}");
            assert_eq!(saved.status(), order.status(), "{id}/{step}");
            for line in [10, 11] {
                assert_eq!(saved.remaining(line), order.remaining(line), "{id}/{step}");
            }
        }
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_substitution_restores_its_own_price_and_replay_checks_stored_totals() {
    let mut a = db().await;
    let mut extra = basket(500).original().clone();
    extra.lines[0].id = 20;
    extra.lines[1].id = 21;
    let add = Action::Add {
        quote: Box::new(extra),
        replace: Some((10, Quantity::from_thousandths(375, 3))),
        reason: Reason::CustomerRequest,
    };
    transaction(&mut a, async |tx| {
        accept(
            tx,
            10003,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &basket(1000),
        )
        .await?;
        apply(tx, 10003, Cash::A, command(1, 0, add.clone())).await
    })
    .await
    .unwrap();
    let order: Order<Cash, i64> = transaction(&mut a, async |tx| load(tx, 10003, Cash::A).await)
        .await
        .unwrap();
    assert_eq!(order.history()[0].action, add);
    let mut retry = add.clone();
    if let Action::Add { quote, .. } = &mut retry {
        for line in &mut quote.lines {
            line.assessment.components[0].rate.code = Some("FED".into());
        }
    }
    assert!(
        transaction(&mut a, async |tx| apply(
            tx,
            10003,
            Cash::A,
            command(1, 0, retry)
        )
        .await)
        .await
        .unwrap()
        .replayed
    );
    assert_eq!(order.remaining(10).unwrap().thousandths, 0);
    assert_eq!(order.remaining(20).unwrap().thousandths, 375);
    sqlx::query("UPDATE baskrel_orders.revisions SET net=net+1,gross=gross+1 WHERE order_id=10003")
        .execute(&mut a)
        .await
        .unwrap();
    assert!(matches!(
        transaction(&mut a, async |tx| load::<_, i64>(tx, 10003, Cash::A).await).await,
        Err(Error::Invalid)
    ));
}

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn settlement_reloads_confirmed_tenders_refunds_and_original_completion_time() {
    use baskrel_orders::{
        Balance,
        payments::{Kind, Payment},
    };
    use baskrel_orders_postgres::{PurchaseLabel, accept_described, purchase_labels};
    let mut a = db().await;
    baskrel_payments_postgres::migrate(&mut a).await.unwrap();
    let pay = |id, kind, n| {
        Action::Payment(Payment {
            id,
            kind,
            amount: Money::from_minor(n, Cash::A),
        })
    };
    let events = [
        pay(101, Kind::Capture, 500),
        pay(102, Kind::Capture, 944),
        reduce(125),
        pay(103, Kind::Refund { capture_id: 101 }, 131),
        Action::Complete,
        Action::Return {
            line_id: 11,
            quantity: Quantity::from_thousandths(500, 3),
        },
    ];
    let labels = [PurchaseLabel {
        line_id: 11,
        name: "Tin".into(),
        variant: None,
    }];
    transaction(&mut a, async |tx| {
        accept_described(
            tx,
            10004,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &basket(1000),
            &[(10, None), (11, None)].into(),
            &labels,
        )
        .await?;
        for (i, event) in events.iter().enumerate() {
            apply(
                tx,
                10004,
                Cash::A,
                command(101 + i as i64, i, event.clone()),
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let mut b = db().await;
    let order: Order<Cash, i64> = transaction(&mut b, async |tx| load(tx, 10004, Cash::A).await)
        .await
        .unwrap();
    assert_eq!(order.status(), Status::Completed(stamp(15)));
    assert_eq!(order.original(), basket(1000).original());
    assert_eq!(
        transaction(&mut b, async |tx| purchase_labels(tx, 10004, 6).await)
            .await
            .unwrap(),
        [(0, labels[0].clone())]
    );
    assert_eq!(
        order.balance(),
        Balance::Refund(Money::from_minor(525, Cash::A))
    );
    for (event, revision) in events.iter().zip(order.history()) {
        assert_eq!(event, &revision.action);
    }
    assert!(
        transaction(&mut b, async |tx| apply(
            tx,
            10004,
            Cash::A,
            command(101, 0, events[0].clone())
        )
        .await)
        .await
        .unwrap()
        .replayed
    );
}

#[cfg(feature = "payments")]
mod recovery {
    use super::*;
    use baskrel_orders::{
        Balance,
        payments::{Attempt, Outcome, Resolution},
    };
    use baskrel_orders_postgres::reconcile;

    fn attempt(order: i64) -> Attempt<Cash> {
        Attempt {
            id: order as u64,
            account: "store-a".into(),
            amount: basket(1000).totals().gross,
        }
    }

    async fn pending(id: i64) -> PgConnection {
        let mut a = db().await;
        baskrel_payments_postgres::migrate(&mut a).await.unwrap();
        transaction(&mut a, async |tx| {
            accept(
                tx,
                id,
                &baskrel_orders_postgres::OrderMeta::for_store(1),
                &basket(1000),
            )
            .await?;
            apply(
                tx,
                id,
                Cash::A,
                command(1, 0, Action::RequestCapture(attempt(id))),
            )
            .await
        })
        .await
        .unwrap();
        a
    }

    async fn confirm(
        db: &mut PgConnection,
        id: i64,
        cmd: i64,
        evidence: Resolution<Cash>,
    ) -> Result<Receipt, Error> {
        transaction(db, async |tx| {
            reconcile::<Cash, i64>(tx, id, cmd, stamp(15), evidence).await
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires disposable PostgreSQL"]
    async fn concurrent_confirmation_and_lookup_record_one_settlement_even_after_rollback_and_edits()
     {
        let id = 10005;
        let mut a = pending(id).await;
        transaction(&mut a, async |tx| {
            apply(tx, id, Cash::A, command(2, 1, reduce(125))).await
        })
        .await
        .unwrap();
        let evidence = Resolution {
            attempt: attempt(id),
            occurred_ms: 11,
            outcome: Outcome::Captured {
                reference: "settled".into(),
            },
        };
        let failed = transaction(&mut a, async |tx| {
            let receipt = reconcile::<Cash, i64>(tx, id, 3, stamp(14), evidence.clone()).await?;
            assert_eq!(receipt.revision, 3);
            Err::<(), _>(Error::Invalid)
        })
        .await;
        assert!(matches!(failed, Err(Error::Invalid)));
        let mut b = db().await;
        let saved = transaction(&mut b, async |tx| load::<_, i64>(tx, id, Cash::A).await)
            .await
            .unwrap();
        assert_eq!(saved.pending_capture(), Some(&attempt(id)));
        let (x, y) = tokio::join!(
            confirm(&mut a, id, 3, evidence.clone()),
            confirm(&mut b, id, 4, evidence.clone())
        );
        let (x, y) = (x.unwrap(), y.unwrap());
        assert_ne!(x.replayed, y.replayed);
        assert_eq!((x.revision, y.revision), (3, 3));
        let mut later = command(5, 3, reduce(125));
        later.stamp = stamp(16);
        transaction(&mut a, async |tx| apply(tx, id, Cash::A, later).await)
            .await
            .unwrap();
        assert_eq!(
            confirm(&mut b, id, 6, evidence.clone()).await.unwrap(),
            Receipt {
                revision: 3,
                replayed: true
            }
        );
        let conflict = Resolution {
            outcome: Outcome::Declined,
            ..evidence
        };
        assert!(confirm(&mut b, id, 7, conflict).await.is_err());
        let order = transaction(&mut b, async |tx| load::<_, i64>(tx, id, Cash::A).await)
            .await
            .unwrap();
        assert_eq!(order.history().len(), 4);
        assert_eq!(
            order.balance(),
            Balance::Refund(Money::from_minor(263, Cash::A))
        );
    }

    #[tokio::test]
    #[ignore = "requires disposable PostgreSQL"]
    async fn a_decline_survives_reconnect_and_only_a_fresh_attempt_can_proceed() {
        let id = 10006;
        let mut a = pending(id).await;
        let decline = Resolution {
            attempt: attempt(id),
            occurred_ms: 12,
            outcome: Outcome::Declined,
        };
        confirm(&mut a, id, 2, decline.clone()).await.unwrap();
        let mut b = db().await;
        let mut retry = command(
            3,
            2,
            Action::RequestCapture(Attempt {
                id: 10007,
                ..attempt(id)
            }),
        );
        retry.stamp = stamp(16);
        transaction(&mut b, async |tx| apply(tx, id, Cash::A, retry).await)
            .await
            .unwrap();
        assert!(confirm(&mut b, id, 4, decline).await.unwrap().replayed);
        let saved = transaction(&mut a, async |tx| load::<_, i64>(tx, id, Cash::A).await)
            .await
            .unwrap();
        assert_eq!(saved.pending_capture().unwrap().id, 10007);
        assert_eq!(saved.balance(), Balance::Due(attempt(id).amount));
    }

    async fn with_credit(id: i64) -> (PgConnection, Attempt<Cash>) {
        let mut a = pending(id).await;
        transaction(&mut a, async |tx| {
            let result = Resolution {
                attempt: attempt(id),
                occurred_ms: 11,
                outcome: Outcome::Captured {
                    reference: format!("sale-{id}"),
                },
            };
            reconcile::<Cash, i64>(tx, id, 2, stamp(12), result).await?;
            apply(tx, id, Cash::A, command(3, 2, reduce(125))).await
        })
        .await
        .unwrap();
        let request = Attempt {
            id: id as u64 + 100,
            amount: Money::from_minor(100, Cash::A),
            ..attempt(id)
        };
        (a, request)
    }

    fn refund_command(id: i64, request: Attempt<Cash>) -> Command<Cash, i64> {
        command(
            4,
            3,
            Action::RequestRefund {
                capture_id: id as u64,
                attempt: request,
            },
        )
    }

    async fn settle(
        db: &mut PgConnection,
        id: i64,
        cmd: i64,
        result: Resolution<Cash>,
    ) -> Result<Receipt, Error> {
        transaction(db, async |tx| {
            baskrel_orders_postgres::reconcile_refund::<Cash, i64>(
                tx,
                id,
                cmd,
                stamp(20),
                id as u64,
                result,
            )
            .await
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires disposable PostgreSQL"]
    async fn refund_after_a_second_shortage_survives_rollback_and_duplicate_delivery() {
        let id = 10100;
        let (mut a, request) = with_credit(id).await;
        transaction(&mut a, async |tx| {
            apply(tx, id, Cash::A, refund_command(id, request.clone())).await
        })
        .await
        .unwrap();
        let mut b = db().await;
        let receipt = transaction(&mut b, async |tx| {
            apply(tx, id, Cash::A, refund_command(id, request.clone())).await
        })
        .await
        .unwrap();
        assert!(receipt.replayed);
        transaction(&mut b, async |tx| {
            apply(tx, id, Cash::A, command(5, 4, reduce(125))).await
        })
        .await
        .unwrap();
        let result = Resolution {
            attempt: request.clone(),
            occurred_ms: 14,
            outcome: Outcome::Refunded {
                reference: "partial-1".into(),
            },
        };
        let failure = transaction(&mut b, async |tx| {
            baskrel_orders_postgres::reconcile_refund::<Cash, i64>(
                tx,
                id,
                6,
                stamp(16),
                id as u64,
                result.clone(),
            )
            .await
            .unwrap();
            Err::<(), _>(Error::Invalid)
        })
        .await;
        assert!(matches!(failure, Err(Error::Invalid)));
        let saved = transaction(&mut a, async |tx| load::<_, i64>(tx, id, Cash::A).await)
            .await
            .unwrap();
        assert_eq!(saved.pending_refund(), Some((id as u64, &request)));
        assert_eq!(
            saved.balance(),
            Balance::Refund(Money::from_minor(263, Cash::A))
        );
        let (x, y) = tokio::join!(
            settle(&mut a, id, 6, result.clone()),
            settle(&mut b, id, 7, result.clone())
        );
        let (x, y) = (x.unwrap(), y.unwrap());
        assert_ne!(x.replayed, y.replayed);
        assert_eq!((x.revision, y.revision), (6, 6));
        assert!(confirm(&mut a, id, 8, result.clone()).await.is_err());
        assert!(
            settle(
                &mut b,
                id,
                9,
                Resolution {
                    outcome: Outcome::Declined,
                    ..result.clone()
                }
            )
            .await
            .is_err()
        );
        let mut fresh = db().await;
        let order = transaction(&mut fresh, async |tx| load::<_, i64>(tx, id, Cash::A).await)
            .await
            .unwrap();
        assert_eq!(order.pending_refund(), None);
        assert_eq!(
            order.balance(),
            Balance::Refund(Money::from_minor(163, Cash::A))
        );
        let total:i64=sqlx::query_scalar("SELECT refunded_minor FROM baskrel_payments.events WHERE order_id=$1 AND capture_id IS NULL")
            .bind(id).fetch_one(&mut fresh).await.unwrap();
        assert_eq!(total, 100);
    }

    #[tokio::test]
    #[ignore = "requires disposable PostgreSQL"]
    async fn a_refund_decline_cannot_resolve_the_next_attempt() {
        let id = 10101;
        let (mut a, request) = with_credit(id).await;
        transaction(&mut a, async |tx| {
            apply(tx, id, Cash::A, refund_command(id, request.clone())).await
        })
        .await
        .unwrap();
        let declined = Resolution {
            attempt: request.clone(),
            occurred_ms: 15,
            outcome: Outcome::Declined,
        };
        assert!(confirm(&mut a, id, 5, declined.clone()).await.is_err());
        settle(&mut a, id, 5, declined.clone()).await.unwrap();
        let mut b = db().await;
        let next = Attempt {
            id: 10202,
            ..request
        };
        let mut retry = refund_command(id, next.clone());
        retry.id = 6;
        retry.expected = 5;
        retry.stamp = stamp(21);
        transaction(&mut b, async |tx| apply(tx, id, Cash::A, retry).await)
            .await
            .unwrap();
        assert!(settle(&mut a, id, 7, declined).await.unwrap().replayed);
        let order = transaction(&mut b, async |tx| load::<_, i64>(tx, id, Cash::A).await)
            .await
            .unwrap();
        assert_eq!(order.pending_refund(), Some((id as u64, &next)));
        assert_eq!(
            order.balance(),
            Balance::Refund(Money::from_minor(131, Cash::A))
        );
    }
}

#[cfg(feature = "inventory")]
#[path = "orders/cancellation.rs"]
mod cancellation;

fn shirt(size: &str) -> Purchase {
    Purchase {
        variant: 4101,
        sku: "SHIRT".into(),
        selection: Selection {
            product: 41,
            revision: 1,
            values: [
                ("size".into(), size.into()),
                ("colour".into(), "red".into()),
            ]
            .into(),
        },
        display: vec![
            ("size".into(), "Size".into(), size.into()),
            ("colour".into(), "Colour".into(), "Red".into()),
        ],
    }
}

fn shirt_line(id: u64) -> Line<'static, Cash, i64> {
    Line {
        id,
        kind: Kind::Product {
            unit_price: Money::from_minor(1000, Cash::A).per(3),
            quantity: Quantity::from_thousandths(1000, 3),
            eligible: false,
        },
        treatment: Treatment::ZeroRated,
    }
}

fn shirts() -> Order<Cash, i64> {
    let lines = [7, u64::MAX].map(shirt_line);
    Order::new(
        quote(&lines, Promotion::None, RoundAt::Line).unwrap(),
        stamp(10),
    )
    .unwrap()
}

async fn sell(
    db: &mut PgConnection,
    id: i64,
    order: &Order<Cash, i64>,
    lines: &LineChoices,
) -> Result<bool, Error> {
    transaction(db, async |tx| {
        accept_selected(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            order,
            lines,
        )
        .await
    })
    .await
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn selected_replay_checks_tax_codes_and_sizes() {
    use baskrel_orders_postgres::apply_selected;

    let mut db = db().await;
    let coded = |code: &str| {
        let mut quote = basket(1000).original().clone();
        for line in &mut quote.lines {
            line.assessment.components[0].rate.code = Some(code.into());
        }
        Order::new(quote, stamp(10)).unwrap()
    };
    let original = coded("BASE");
    let changed = coded("OTHER");
    let lines = [(10, Some(shirt("S"))), (11, Some(shirt("M")))].into();
    let swapped = [(10, Some(shirt("M"))), (11, Some(shirt("S")))].into();
    let add = async |db: &mut PgConnection, order: &Order<Cash, i64>, choices: &LineChoices| {
        let action = Action::Add {
            quote: Box::new(order.original().clone()),
            replace: None,
            reason: Reason::CustomerRequest,
        };
        transaction(db, async |tx| {
            apply_selected(tx, 39003, Cash::A, command(1, 0, action), choices).await
        })
        .await
    };

    assert!(sell(&mut db, 39002, &original, &lines).await.unwrap());
    transaction(&mut db, async |tx| {
        accept(
            tx,
            39003,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &shirts(),
        )
        .await
    })
    .await
    .unwrap();
    assert!(!add(&mut db, &original, &lines).await.unwrap().replayed);
    assert!(!sell(&mut db, 39002, &original, &lines).await.unwrap());
    assert!(add(&mut db, &original, &lines).await.unwrap().replayed);
    assert!(matches!(
        sell(&mut db, 39002, &changed, &lines).await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        add(&mut db, &changed, &lines).await,
        Err(Error::Conflict)
    ));

    sqlx::query(
        "UPDATE baskrel_orders.quote_components SET rate_code=NULL WHERE order_id IN (39002,39003)",
    )
    .execute(&mut db)
    .await
    .unwrap();
    assert!(!sell(&mut db, 39002, &changed, &lines).await.unwrap());
    assert!(add(&mut db, &changed, &lines).await.unwrap().replayed);
    assert!(matches!(
        sell(&mut db, 39002, &changed, &swapped).await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        add(&mut db, &changed, &swapped).await,
        Err(Error::Conflict)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn same_price_size_swap_is_a_conflict() {
    let order = shirts();
    let mut a = db().await;
    let small = shirt("S");
    let medium = shirt("M");
    let original = LineChoices::from([(7, Some(small.clone())), (u64::MAX, Some(medium.clone()))]);
    let created = sell(&mut a, 22410, &order, &original).await.unwrap();
    assert!(created);
    let remove = Action::Reduce {
        line_id: 7,
        quantity: Quantity::from_thousandths(1000, 3),
        reason: Reason::CustomerRequest,
    };
    transaction(&mut a, async |tx| {
        apply(tx, 22410, Cash::A, command(1, 0, remove)).await
    })
    .await
    .unwrap();

    let mut renamed = original.clone();
    renamed.get_mut(&7).unwrap().as_mut().unwrap().display[0].2 = "Small".into();
    assert!(matches!(
        sell(&mut a, 22410, &order, &renamed).await,
        Err(Error::Conflict)
    ));
    let exact_retry = sell(&mut a, 22410, &order, &original).await.unwrap();
    assert!(!exact_retry);
    let changed = [(7, Some(medium.clone())), (u64::MAX, Some(small.clone()))].into();
    let swapped = sell(&mut a, 22410, &order, &changed).await;
    assert!(matches!(swapped, Err(Error::Conflict)));
    let legacy_retry = transaction(&mut a, async |tx| {
        accept(
            tx,
            22410,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await
    })
    .await;
    assert!(matches!(legacy_retry, Err(Error::Conflict)));
    let history = transaction(&mut a, async |tx| line_history(tx, 22410, 1).await)
        .await
        .unwrap();
    assert_eq!(history, vec![(0, 7, small), (0, u64::MAX, medium)]);

    transaction(&mut a, async |tx| {
        accept(
            tx,
            22411,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await
    })
    .await
    .unwrap();
    assert!(matches!(
        sell(&mut a, 22411, &order, &original).await,
        Err(Error::Conflict)
    ));
    let legacy_history = transaction(&mut a, async |tx| line_history(tx, 22411, 0).await)
        .await
        .unwrap();
    assert!(legacy_history.is_empty());
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn only_merchandise_is_classified_and_custom_is_plain() {
    let mut a = db().await;
    let price = Money::from_minor(1000, Cash::A);
    let line = |id, kind| Line {
        id,
        kind,
        treatment: Treatment::ZeroRated,
    };
    let lines = [
        line(
            7,
            Kind::Product {
                unit_price: price.per(3),
                quantity: Quantity::from_thousandths(1000, 3),
                eligible: false,
            },
        ),
        line(
            8,
            Kind::Custom {
                unit_price: price.per(3),
                quantity: Quantity::from_thousandths(1000, 3),
                discountable: false,
                returnable: false,
            },
        ),
        line(9, Kind::Shipping(price)),
        line(10, Kind::Fee(price)),
    ];
    let order: Order<Cash, i64> = Order::new(
        quote(&lines, Promotion::None, RoundAt::Line).unwrap(),
        stamp(10),
    )
    .unwrap();
    for invalid in [
        LineChoices::new(),
        [(7, None)].into(),
        [(8, None)].into(),
        [(7, None), (8, None), (9, None)].into(),
        [(7, None), (8, None), (10, None)].into(),
        [(7, None), (8, Some(shirt("S")))].into(),
    ] {
        let result = sell(&mut a, 22412, &order, &invalid).await;
        assert!(
            matches!(result, Err(Error::Invalid)),
            "{invalid:?}: {result:?}"
        );
    }
    let classified = [(7, None), (8, None)].into();
    let mut duplicate = order.original().clone();
    duplicate.lines[1].id = 7;
    let duplicate = Order::new(duplicate, stamp(10)).unwrap();
    let result = sell(&mut a, 22412, &duplicate, &classified).await;
    assert!(matches!(result, Err(Error::Invalid)), "{result:?}");
    assert!(sell(&mut a, 22412, &order, &classified).await.unwrap());
    assert!(
        !transaction(&mut a, async |tx| accept(
            tx,
            22412,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order
        )
        .await)
        .await
        .unwrap()
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn malformed_purchases_cannot_be_accepted_or_read() {
    let order = shirts();
    let mut a = db().await;
    for damage in [
        (|p: &mut Purchase| p.selection.revision = 0) as fn(&mut Purchase),
        |p| p.variant = 0,
        |p| p.sku.clear(),
        |p| p.display.clear(),
        |p| p.display[1].0 = "size".into(),
        |p| p.display[1].0 = "other".into(),
        |p| p.display[0].1 = " ".into(),
        |p| p.display[0].2.clear(),
    ] {
        let mut invalid = shirt("S");
        damage(&mut invalid);
        let choices = [(7, Some(invalid)), (u64::MAX, None)].into();
        let result = sell(&mut a, 22413, &order, &choices).await;
        assert!(
            matches!(result, Err(Error::Invalid)),
            "{choices:?}: {result:?}"
        );
    }
    let choices = [(7, Some(shirt("S"))), (u64::MAX, None)].into();
    assert!(sell(&mut a, 22413, &order, &choices).await.unwrap());
    sqlx::query("UPDATE baskrel_orders.line_choices SET purchase=jsonb_set(purchase,'{display}','[]') WHERE order_id=22413")
        .execute(&mut a).await.unwrap();
    assert!(matches!(
        transaction(&mut a, async |tx| line_history(tx, 22413, 0).await).await,
        Err(Error::Invalid)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn optional_descriptions_cannot_contradict_a_sale_sku_in_either_direction() {
    use baskrel_orders_postgres::{LineMetadata, load_line_metadata, save_line_metadata};
    let order = shirts();
    let mut a = db().await;
    let choices = [(7, Some(shirt("S"))), (u64::MAX, Some(shirt("M")))].into();
    assert!(sell(&mut a, 22414, &order, &choices).await.unwrap());
    let mut items = [7, u64::MAX].map(|line_id| LineMetadata {
        line_id,
        description: "Red shirt".into(),
        sku: None,
        label: None,
    });
    items[1].sku = Some("SHIRT-RED-XL".into());
    let mismatch = transaction(&mut a, async |tx| {
        save_line_metadata(tx, 22414, 0, &items).await
    })
    .await;
    assert!(matches!(mismatch, Err(Error::Conflict)));
    items[1].sku = Some("SHIRT".into());
    transaction(&mut a, async |tx| {
        save_line_metadata(tx, 22414, 0, &items).await
    })
    .await
    .unwrap();
    assert!(!sell(&mut a, 22414, &order, &choices).await.unwrap());
    assert_eq!(
        transaction(&mut a, async |tx| load_line_metadata(tx, 22414, 0).await)
            .await
            .unwrap(),
        items
    );

    // Simulate a store whose pre-existing metadata disagrees with the original purchase.
    sqlx::query("UPDATE baskrel_orders.line_metadata SET sku='SHIRT-RED-XL' WHERE order_id=22414")
        .execute(&mut a)
        .await
        .unwrap();
    assert!(matches!(
        sell(&mut a, 22414, &order, &choices).await,
        Err(Error::Conflict)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_sizes_bind_one_winner_in_quote_order() {
    let mut a = db().await;
    let mut b = db().await;
    let mut reversed = shirts().original().clone();
    reversed.lines.reverse();
    let order = Order::new(reversed, stamp(10)).unwrap();
    let first = [(7, Some(shirt("S"))), (u64::MAX, Some(shirt("M")))].into();
    let second = [(7, Some(shirt("M"))), (u64::MAX, Some(shirt("S")))].into();
    let attempts = tokio::join!(
        sell(&mut a, 22415, &order, &first),
        sell(&mut b, 22415, &order, &second)
    );
    let (low, high) = match attempts {
        (Ok(true), Err(Error::Conflict)) => (shirt("S"), shirt("M")),
        (Err(Error::Conflict), Ok(true)) => (shirt("M"), shirt("S")),
        result => panic!("expected one winner: {result:?}"),
    };
    let history = transaction(&mut a, async |tx| line_history(tx, 22415, 0).await)
        .await
        .unwrap();
    assert_eq!(history, vec![(0, u64::MAX, high), (0, 7, low)]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn added_selection_belongs_to_creation_revision() {
    use baskrel_orders_postgres::{
        PurchaseLabel, apply_described, apply_selected, purchase_labels,
    };

    let id = 22416;
    let mut db = db().await;
    let small = shirt("S");
    let original = vec![(0, 7, small.clone())];
    let initial = [(7, Some(small)), (u64::MAX, None)].into();
    sell(&mut db, id, &shirts(), &initial).await.unwrap();
    let mut large = shirt("XL");
    large
        .selection
        .values
        .insert("colour".into(), "blue".into());
    large.display[1].2 = "Blue".into();
    let lines = LineChoices::from([(9, Some(large.clone())), (10, None)]);
    let product = shirt_line(9);
    let custom = Line {
        id: 10,
        kind: Kind::Custom {
            unit_price: Money::from_minor(200, Cash::A).per(3),
            quantity: Quantity::from_thousandths(1000, 3),
            discountable: false,
            returnable: false,
        },
        treatment: Treatment::ZeroRated,
    };
    let addition = quote(&[product, custom], Promotion::None, RoundAt::Line).unwrap();
    let add = || {
        command(
            1,
            0,
            Action::Add {
                quote: Box::new(addition.clone()),
                replace: None,
                reason: Reason::CustomerRequest,
            },
        )
    };
    for invalid in [
        [(9, None)].into(),
        [(9, None), (10, Some(large.clone()))].into(),
        [(9, None), (10, None), (7, None)].into(),
    ] {
        let result = transaction(&mut db, async |tx| {
            apply_selected(tx, id, Cash::A, add(), &invalid).await
        })
        .await;
        assert!(matches!(result, Err(Error::Invalid)));
    }
    let labels = [PurchaseLabel {
        line_id: 9,
        name: "Shirt".into(),
        variant: Some("Blue XL".into()),
    }];
    let receipt = transaction(&mut db, async |tx| {
        apply_described(tx, id, Cash::A, add(), &lines, &labels).await
    })
    .await
    .unwrap();
    assert_eq!((receipt.revision, receipt.replayed), (1, false));
    let reduce = || {
        command(
            2,
            1,
            Action::Reduce {
                line_id: 9,
                quantity: Quantity::from_thousandths(500, 3),
                reason: Reason::CustomerRequest,
            },
        )
    };
    let relabel = transaction(&mut db, async |tx| {
        apply_selected(tx, id, Cash::A, reduce(), &lines).await
    })
    .await;
    assert!(matches!(relabel, Err(Error::Invalid)));
    transaction(&mut db, async |tx| apply(tx, id, Cash::A, reduce()).await)
        .await
        .unwrap();
    let (at_zero, at_one, replay) = transaction(&mut db, async |tx| {
        let at_zero = line_history(tx, id, 0).await?;
        let at_one = line_history(tx, id, 1).await?;
        assert_eq!(line_history(tx, id, 2).await?, at_one);
        assert!(purchase_labels(tx, id, 0).await?.is_empty());
        assert_eq!(purchase_labels(tx, id, 2).await?, [(1, labels[0].clone())]);
        let replay = apply_described(tx, id, Cash::A, add(), &lines, &labels).await?;
        Ok::<_, Error>((at_zero, at_one, replay))
    })
    .await
    .unwrap();
    assert_eq!((replay.revision, replay.replayed), (1, true));
    assert_eq!(at_zero, original);
    assert_eq!(at_one.last().unwrap(), &(1, 9, large));
    let missing_label = transaction(&mut db, async |tx| {
        apply_selected(tx, id, Cash::A, add(), &lines).await
    })
    .await;
    assert!(matches!(missing_label, Err(Error::Conflict)));
    let legacy_replay = transaction(&mut db, async |tx| apply(tx, id, Cash::A, add()).await).await;
    assert!(matches!(legacy_replay, Err(Error::Conflict)));
}

#[cfg(feature = "inventory")]
mod promises {
    use super::*;
    use baskrel_inventory_postgres::{self as stock, Key};
    use baskrel_orders_postgres::{
        Promise, load_promises, load_stock_components, reserve_reviewed,
    };

    fn immediate(line_id: u64, key: Key) -> Promise {
        Promise {
            line_id,
            key,
            now: 1000,
            later: 0,
            obligation: None,
        }
    }

    fn owed(line_id: u64, key: Key, obligation: &str) -> Promise {
        Promise {
            line_id,
            key,
            now: 0,
            later: 1000,
            obligation: Some(obligation.into()),
        }
    }

    async fn checkout(
        db: &mut PgConnection,
        id: i64,
        claim: &str,
        lines: &[Promise],
    ) -> Result<(), Error> {
        let products = [shirt_line(7), shirt_line(8)];
        let quote = quote(&products[..lines.len()], Promotion::None, RoundAt::Line).unwrap();
        let order = Order::new(quote, stamp(10)).unwrap();
        let choices = [(7, Some(shirt("S"))), (8, Some(shirt("M")))]
            .into_iter()
            .take(lines.len())
            .collect();
        transaction(db, async |tx| {
            accept_selected(
                tx,
                id,
                &baskrel_orders_postgres::OrderMeta::for_store(1),
                &order,
                &choices,
            )
            .await?;
            reserve_reviewed(tx, id, claim, "web", i64::MAX, lines).await
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires disposable PostgreSQL"]
    async fn the_deferred_size_is_part_of_the_receipt() {
        let mut a = db().await;
        let mut b = db().await;
        stock::migrate(&mut a).await.unwrap();
        let key = Key {
            location: 22420,
            variant: 4101,
        };
        let last = Key {
            location: 22421,
            ..key
        };
        transaction(&mut a, async |tx| {
            stock::load_opening(
                tx,
                &[key, last].map(|k| Quantity::from_thousandths(1000, k)),
            )
            .await
        })
        .await
        .unwrap();

        let lines = [immediate(7, key), owed(8, key, "promise-red-m")];
        let strict = checkout(&mut a, 22420, "promise-red", &lines).await;
        assert!(matches!(
            strict,
            Err(Error::Stock(stock::Error::Inventory(
                baskrel_inventory::Error::Shortage
            )))
        ));
        transaction(&mut a, async |tx| {
            stock::set_backorder_allowed(tx, key, "web", true).await
        })
        .await
        .unwrap();
        let converted = checkout(
            &mut a,
            22420,
            "promise-red",
            &[
                immediate(7, key),
                Promise {
                    later: 2000,
                    ..lines[1].clone()
                },
            ],
        )
        .await;
        checkout(&mut a, 22420, "promise-red", &lines)
            .await
            .unwrap();
        let reversed = [owed(7, key, "promise-red-m"), immediate(8, key)];
        let changed_split = checkout(&mut a, 22420, "promise-red", &reversed).await;
        assert!(strict.is_err() && changed_split.is_err() && converted.is_err());
        let saved = transaction(&mut a, async |tx| {
            let components = load_stock_components(tx, 22420, 0).await?;
            assert_eq!(
                components
                    .iter()
                    .map(|c| (c.line_id, c.quantity_thousandths))
                    .collect::<Vec<_>>(),
                [(7, 1000), (8, 1000)]
            );
            let held = stock::reservation_snapshot(tx, "promise-red")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(held.demand, [Quantity::from_thousandths(1000, key)]);
            load_promises(tx, 22420).await
        })
        .await
        .unwrap();
        assert_eq!(
            saved
                .iter()
                .map(|p| (p.line_id, p.now, p.later))
                .collect::<Vec<_>>(),
            [(7, 1000, 0), (8, 0, 1000)]
        );

        checkout(
            &mut a,
            22421,
            "promise-all-later",
            &[owed(7, key, "promise-red-s")],
        )
        .await
        .unwrap();
        let allocated_obligation = transaction(&mut a, async |tx| {
            assert!(
                stock::reservation_snapshot(tx, "promise-all-later")
                    .await?
                    .is_none()
            );
            let delivery = Quantity::from_thousandths(500, key);
            stock::correct(
                tx,
                "promise-delivery",
                stock::Correction {
                    expected_on_hand: 1000,
                    on_hand: Quantity::from_thousandths(1500, key),
                    reason: "promise-delivery",
                },
            )
            .await?;
            let allocated =
                stock::allocate_restock_to_obligations(tx, "promise-delivery", delivery).await?;
            let [(obligation, units)] = allocated.value.as_slice() else {
                panic!()
            };
            assert_eq!(*units, delivery);
            let cancelled = stock::cancel_obligation(tx, obligation, 1, key, delivery).await?;
            assert_eq!(cancelled.value.remaining()?.thousandths, 0);
            stock::set_backorder_allowed(tx, key, "web", false).await?;
            Ok::<_, stock::Error>(obligation.clone())
        })
        .await
        .unwrap();
        assert_eq!(allocated_obligation, saved[1].obligation.clone().unwrap());
        checkout(&mut b, 22420, "promise-red", &lines)
            .await
            .unwrap();

        let strict_lines = [immediate(7, last)];
        let (one, two) = tokio::join!(
            checkout(&mut a, 22422, "promise-last-a", &strict_lines),
            checkout(&mut b, 22423, "promise-last-b", &strict_lines)
        );
        let loser = match (one, two) {
            (Ok(()), Err(error)) | (Err(error), Ok(())) => error,
            results => panic!("expected one successful claim, got {results:?}"),
        };
        assert!(
            matches!(
                loser,
                Error::Stock(stock::Error::Inventory(baskrel_inventory::Error::Shortage))
            ),
            "{loser:?}"
        );
    }

    #[tokio::test]
    #[ignore = "requires disposable PostgreSQL"]
    async fn deferred_lines_need_the_selected_variant_and_fresh_obligations() {
        let mut a = db().await;
        stock::migrate(&mut a).await.unwrap();
        let key = Key {
            location: 22424,
            variant: 4101,
        };
        let wrong = Key {
            variant: 4102,
            ..key
        };
        transaction(&mut a, async |tx| {
            stock::load_opening(tx, &[key, wrong].map(|k| Quantity::from_thousandths(0, k)))
                .await?;
            for unit in [key, wrong] {
                stock::set_backorder_allowed(tx, unit, "web", true).await?;
            }
            stock::record_obligation(
                tx,
                "promise-foreign",
                "web",
                Quantity::from_thousandths(1000, key),
            )
            .await
        })
        .await
        .unwrap();

        for lines in [
            vec![owed(7, wrong, "promise-new")],
            vec![Promise {
                obligation: None,
                ..owed(7, key, "unused")
            }],
            vec![owed(7, key, "promise-same"), owed(8, key, "promise-same")],
            vec![owed(7, key, "promise-foreign")],
            vec![immediate(7, key)],
        ] {
            let result = checkout(&mut a, 22424, "promise-checked", &lines).await;
            assert!(
                matches!(result, Err(Error::Invalid | Error::Conflict)),
                "{lines:?}: {result:?}"
            );
        }
        let lines = [owed(8, key, "promise-two"), owed(7, key, "promise-one")];
        checkout(&mut a, 22424, "promise-checked", &lines)
            .await
            .unwrap();
        let saved = transaction(&mut a, async |tx| load_promises(tx, 22424).await)
            .await
            .unwrap();
        assert_eq!(saved, [lines[1].clone(), lines[0].clone()]);
        checkout(&mut a, 22424, "promise-checked", &saved)
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires disposable PostgreSQL"]
    async fn a_fully_deferred_order_owns_its_claim_and_cannot_release_another_hold() {
        let mut a = db().await;
        stock::migrate(&mut a).await.unwrap();
        let key = Key {
            location: 22425,
            variant: 4101,
        };
        let available = Key {
            location: 22426,
            ..key
        };
        transaction(&mut a, async |tx| {
            stock::load_opening(
                tx,
                &[
                    Quantity::from_thousandths(0, key),
                    Quantity::from_thousandths(2000, available),
                ],
            )
            .await?;
            stock::set_backorder_allowed(tx, key, "web", true).await?;
            stock::reserve(
                tx,
                "promise-unrelated",
                "web",
                i64::MAX,
                &[Quantity::from_thousandths(1000, available)],
            )
            .await
        })
        .await
        .unwrap();
        let deferred = [owed(7, key, "promise-shirt-wait")];
        checkout(&mut a, 22425, "promise-wait", &deferred)
            .await
            .unwrap();
        let wrong = transaction(&mut a, async |tx| {
            baskrel_orders_postgres::cancel(
                tx,
                22425,
                Cash::A,
                "promise-unrelated",
                0,
                command(1, 0, Action::Cancel(Reason::CustomerRequest)),
            )
            .await
        })
        .await;
        assert!(matches!(wrong, Err(Error::Conflict)), "{wrong:?}");
        for (claim, channel, expiry) in [
            ("promise-other", "web", i64::MAX),
            ("promise-wait", "counter", i64::MAX),
            ("promise-wait", "web", 1),
        ] {
            let retry = transaction(&mut a, async |tx| {
                reserve_reviewed(tx, 22425, claim, channel, expiry, &deferred).await
            })
            .await;
            assert!(matches!(retry, Err(Error::Conflict)));
        }
        let stolen = checkout(&mut a, 22426, "promise-wait", &[immediate(7, available)]).await;
        assert!(matches!(stolen, Err(Error::Conflict)), "{stolen:?}");
        let taken = checkout(
            &mut a,
            22426,
            "promise-unrelated",
            &[immediate(7, available)],
        )
        .await;
        assert!(matches!(
            taken,
            Err(Error::Stock(stock::Error::KeyConflict))
        ));
    }

    #[tokio::test]
    #[ignore = "requires disposable PostgreSQL"]
    async fn first_promises_cannot_reopen_previously_allocated_or_edited_orders() {
        use baskrel_orders_postgres::{StockComponent, save_stock_components_classified};
        let mut a = db().await;
        stock::migrate(&mut a).await.unwrap();
        let key = Key {
            location: 22427,
            variant: 4101,
        };
        let order = shirts();
        let lines = [immediate(7, key), immediate(u64::MAX, key)];
        let components = lines.each_ref().map(|line| StockComponent {
            line_id: line.line_id,
            location_id: key.location,
            variant_id: key.variant,
            quantity_thousandths: 1000,
        });
        transaction(&mut a, async |tx| {
            stock::load_opening(tx, &[Quantity::from_thousandths(2000, key)])
                .await
                .unwrap();
            accept(
                tx,
                22427,
                &baskrel_orders_postgres::OrderMeta::for_store(1),
                &order,
            )
            .await?;
            save_stock_components_classified(tx, 22427, 0, &components, &[]).await?;
            accept(
                tx,
                22428,
                &baskrel_orders_postgres::OrderMeta::for_store(1),
                &order,
            )
            .await?;
            apply(
                tx,
                22428,
                Cash::A,
                command(1, 0, Action::Cancel(Reason::CustomerRequest)),
            )
            .await
        })
        .await
        .unwrap();
        for id in [22427, 22428] {
            let result = transaction(&mut a, async |tx| {
                reserve_reviewed(tx, id, "promise-preexisting", "web", i64::MAX, &lines).await
            })
            .await;
            assert!(matches!(result, Err(Error::Conflict)), "{result:?}");
        }
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn renamed_schedule_preserves_the_codes_on_an_accepted_order() {
    use baskrel_tax_postgres::{Jurisdiction, import_schedules_csv, resolve};

    let mut db = db().await;
    baskrel_tax_postgres::migrate(&mut db).await.unwrap();
    let place = Jurisdiction {
        country: "T39".into(),
        region: None,
        postal_prefix: None,
    };
    let mut tx = db.begin().await.unwrap();
    import_schedules_csv(&mut tx, b"country,region,postal_prefix,tax_class,kind,effective_from_ms,effective_to_ms,code,ppm,compound,priority
T39,,,standard,taxable,0,20,local,100000,true,0
T39,,,standard,taxable,0,20,base,50000,false,1
T39,,,standard,taxable,20,,renamed,120000,true,0
T39,,,standard,taxable,20,,base,50000,false,1
").await.unwrap();
    let original = resolve(&mut tx, &place, "standard", 10).await.unwrap();
    let line = Line {
        id: 1,
        kind: Kind::Product {
            unit_price: Money::from_minor(1000, Cash::A).per(3i64),
            quantity: Quantity::from_thousandths(1000, 3),
            eligible: false,
        },
        treatment: original.as_treatment(),
    };
    let order = Order::new(
        quote(&[line], Promotion::None, RoundAt::Line).unwrap(),
        stamp(10),
    )
    .unwrap();
    accept(
        &mut tx,
        39001,
        &baskrel_orders_postgres::OrderMeta::for_store(1),
        &order,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let current = resolve(&mut db, &place, "standard", 20).await.unwrap();
    assert_eq!(current.rates[1].code.as_deref(), Some("RENAMED"));
    #[cfg(feature = "revenue")]
    {
        use baskrel_orders_postgres::{
            revenue::{Basis, Query, View},
            tax,
        };
        baskrel_payments_postgres::migrate(&mut db).await.unwrap();
        let shipping = Line {
            id: 2,
            kind: Kind::Shipping(Money::from_minor(200, Cash::A)),
            treatment: original.as_treatment(),
        };
        let sale = Order::new(
            quote(&[line, shipping], Promotion::None, RoundAt::Line).unwrap(),
            stamp(10),
        )
        .unwrap();
        transaction(&mut db, async |tx| {
            accept(
                tx,
                40393,
                &baskrel_orders_postgres::OrderMeta::for_store(390),
                &sale,
            )
            .await?;
            tax::record(tx, 390, 40393, 0, "T39").await?;
            use baskrel_orders::payments::{Kind, Payment};
            let mut capture = command(
                403930,
                0,
                Action::Payment(Payment {
                    id: 403930,
                    kind: Kind::Capture,
                    amount: Money::from_minor(1386, Cash::A),
                }),
            );
            capture.stamp = stamp(15);
            apply(tx, 40393, Cash::A, capture).await?;
            let mut complete = command(403932, 1, Action::Complete);
            complete.stamp = stamp(21);
            apply(tx, 40393, Cash::A, complete).await?;
            let mut c = command(
                403931,
                2,
                Action::Return {
                    line_id: 1,
                    quantity: Quantity::from_thousandths(1000, 3),
                },
            );
            c.stamp = stamp(30);
            apply(tx, 40393, Cash::A, c).await?;
            Ok::<_, Error>(())
        })
        .await
        .unwrap();
        let mut q = Query::new(390, 0..20, 2);
        q.basis = Basis::Paid;
        let allow = |s, _, _: &str| s == 390;
        let rows = tax::read(&mut db, Cash::A, &q, allow).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (rows[0].ppm, rows[0].goods, rows[0].shipping),
            (50000, 50, 10)
        );
        assert_eq!(
            (
                rows[1].code.as_deref(),
                rows[1].place.as_deref(),
                rows[1].goods,
                rows[1].shipping
            ),
            (Some("LOCAL"), Some("T39"), 105, 21)
        );
        q.view = View::OriginalOrder;
        let rows = tax::read(&mut db, Cash::A, &q, allow).await.unwrap();
        assert_eq!(
            (rows[1].goods, rows[1].goods_credit, rows[1].net),
            (105, 105, 21)
        );
        q.view = View::Activity;
        q.period = 30..31;
        let rows = tax::read(&mut db, Cash::A, &q, allow).await.unwrap();
        assert_eq!((rows[0].net, rows[1].net), (-50, -105));
        assert_eq!(rows[1].place.as_deref(), Some("T39"));
        transaction(&mut db, async |tx| {
            tax::record(tx, 390, 40393, 0, "T39").await
        })
        .await
        .unwrap();
        assert!(matches!(
            transaction(&mut db, async |tx| tax::record(tx, 390, 40393, 0, "NEW")
                .await)
            .await,
            Err(Error::Conflict)
        ));
        assert!(matches!(
            tax::read(&mut db, Cash::A, &q, |_, id, k| id.is_none()
                || k != "place")
            .await,
            Err(Error::Unauthorized)
        ));
    }
    let saved: Order<Cash, i64> = transaction(&mut db, async |tx| load(tx, 39001, Cash::A).await)
        .await
        .unwrap();
    let assessment = &saved.original().lines[0].assessment;
    let parts: Vec<_> = assessment
        .components
        .iter()
        .map(|c| (c.rate.code.as_deref(), c.amount.minor))
        .collect();
    assert_eq!(parts, [(Some("BASE"), 50), (Some("LOCAL"), 105)]);
    let credit = assessment.credit(0, 1, 1).unwrap();
    assert_eq!(credit.components[1].rate, original.rates[1]);

    let mut retry = order.original().clone();
    retry.lines[0].assessment.components[1].rate.code = Some("OTHER".into());
    let changed = Order::new(retry, stamp(10)).unwrap();
    assert!(matches!(
        transaction(&mut db, async |tx| accept(
            tx,
            39001,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &changed
        )
        .await)
        .await,
        Err(Error::Conflict)
    ));

    // Before 0012 the same sale stored amounts and revision IDs only.
    sqlx::query("UPDATE baskrel_orders.quote_components SET rate_code=NULL WHERE order_id=39001")
        .execute(&mut db)
        .await
        .unwrap();
    assert!(
        !transaction(&mut db, async |tx| accept(
            tx,
            39001,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order
        )
        .await)
        .await
        .unwrap()
    );
    let legacy: Order<Cash, i64> = transaction(&mut db, async |tx| load(tx, 39001, Cash::A).await)
        .await
        .unwrap();
    assert!(
        legacy.original().lines[0]
            .assessment
            .components
            .iter()
            .all(|part| part.rate.code.is_none())
    );
}

#[path = "orders/shipments.rs"]
mod shipments;

#[cfg(feature = "buyers")]
#[path = "orders/buyers.rs"]
mod buyers;

#[path = "orders/classification.rs"]
mod classification;

#[cfg(feature = "revenue")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn tax_preserves_unknowns_and_rejects_mixed_currency() {
    use baskrel_orders_postgres::{
        OrderMeta,
        revenue::{Basis, Query},
        tax,
    };
    let mut db = db().await;
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let meta = OrderMeta::for_store(4039);
    transaction(&mut db, async |tx| {
        accept(tx, 40391, &meta, &basket(1000)).await
    })
    .await
    .unwrap();
    let mut q = Query::new(4039, 0..20, 2);
    q.basis = Basis::Accepted;
    let allow = |s, _, _: &str| s == 4039;
    let rows = tax::read(&mut db, Cash::A, &q, allow).await.unwrap();
    assert_eq!(
        (&rows[0].place, &rows[0].code, rows[0].net),
        (&None, &None, 69)
    );
    assert!(
        transaction(&mut db, async |tx| tax::record(tx, 4039, 40391, 0, "NEW")
            .await)
        .await
        .is_err()
    );
    let other = Line {
        id: 1,
        kind: Kind::Product {
            unit_price: Money::from_minor(100, Cash::B).per(3i64),
            quantity: Quantity::from_thousandths(1000, 3),
            eligible: false,
        },
        treatment: Treatment::Exempt,
    };
    let order = Order::new(
        quote(&[other], Promotion::None, RoundAt::Line).unwrap(),
        stamp(10),
    )
    .unwrap();
    transaction(&mut db, async |tx| accept(tx, 40392, &meta, &order).await)
        .await
        .unwrap();
    assert!(matches!(
        tax::read(&mut db, Cash::A, &q, allow).await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        tax::read(&mut db, Cash::A, &q, |_, _, _| false).await,
        Err(Error::Unauthorized)
    ));
}

#[cfg(feature = "revenue")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn revenue_from_stored_history() {
    use baskrel_orders::payments::{Kind, Payment};
    use baskrel_orders_postgres::revenue::{Basis, Cell, Query, View, read};
    let mut db = db().await;
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let day = 86_400_000;
    transaction(&mut db, async |tx| {
        for (id, n) in [(73001, 1444), (73002, 500), (73003, 0)] {
            let mut meta = baskrel_orders_postgres::OrderMeta::for_store(731);
            meta.channel = Some(if id == 73001 { "web" } else { "pos" }.into());
            accept(tx, id, &meta, &basket(1000)).await?;
            let mut events = vec![];
            if n > 0 {
                events.push((
                    20,
                    Action::Payment(Payment {
                        id: id as u64,
                        kind: Kind::Capture,
                        amount: Money::from_minor(n, Cash::A),
                    }),
                ));
            }
            if id == 73002 {
                events.push((day, Action::Cancel(Reason::CustomerRequest)));
            }
            if id == 73001 {
                events.push((30, Action::Complete));
                events.push((
                    day,
                    Action::Return {
                        line_id: 11,
                        quantity: Quantity::from_thousandths(500, 3),
                    },
                ));
                events.push((
                    day + 1,
                    Action::Payment(Payment {
                        id: 73004,
                        kind: Kind::Refund { capture_id: 73001 },
                        amount: Money::from_minor(525, Cash::A),
                    }),
                ));
            }
            for (i, (at, event)) in events.into_iter().enumerate() {
                let mut c = command(id * 10 + i as i64, i, event);
                c.stamp = stamp(at);
                apply(tx, id, Cash::A, c).await?;
            }
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    sqlx::query("SET default_transaction_read_only=on")
        .execute(&mut db)
        .await
        .unwrap();
    let mut q = Query::new(731, 15..day, 2);
    let allow = |s, _, _: &str| s == 731;
    let dec = read(&mut db, Cash::A, &q, allow).await.unwrap();
    assert_eq!(
        dec.revenue.totals[..4],
        [
            Cell::Number(1),
            Cell::Number(1375),
            Cell::Number(1444),
            Cell::Number(1944)
        ]
    );
    assert_eq!(dec.orders.rows.len(), 2);
    q.period = day..2 * day;
    let jan = read(&mut db, Cash::A, &q, allow).await.unwrap();
    assert_eq!(
        jan.revenue.totals[..4],
        [
            Cell::Number(0),
            Cell::Empty,
            Cell::Number(-525),
            Cell::Number(-525)
        ]
    );
    q.period = 0..day;
    q.view = View::OriginalOrder;
    q.basis = Basis::Completed;
    let adjusted = read(&mut db, Cash::A, &q, allow).await.unwrap();
    assert_eq!(
        adjusted.revenue.totals[..4],
        [
            Cell::Number(1),
            Cell::Number(875),
            Cell::Number(919),
            Cell::Number(1944)
        ]
    );

    q.view = View::Activity;
    q.basis = Basis::Accepted;
    let accepted = read(&mut db, Cash::A, &q, allow).await.unwrap();
    assert_eq!(accepted.orders.rows.len(), 3);
    assert_eq!(accepted.page(1, 1).unwrap(), &accepted.orders.rows[1..2]);
    assert!(accepted.page(0, 0).is_err());
    q.channel = Some("pos".into());
    let pos = read(&mut db, Cash::A, &q, allow).await.unwrap();
    assert_eq!(pos.revenue.totals[0], Cell::Number(2));
    let csv = baskrel_reports::render::csv(&pos.orders);
    assert!(csv.contains("73003") && !csv.contains("73001") && csv.lines().count() == 3);
    assert!(baskrel_reports::render::csv(&pos.revenue).contains("2,13.75,28.88,5.00"));
    q.period = day..2 * day;
    use baskrel_orders_postgres::revenue::compare;
    use baskrel_reports::comparisons::{Baseline, Grain};
    let run = async |db: &mut PgConnection, denied: Option<u64>| {
        compare(
            db,
            Cash::A,
            &q,
            "UTC",
            Grain::Day,
            Baseline::Previous,
            |s, id, _| s == 731 && (id.is_none() || id != denied),
        )
        .await
    };
    let comparison = run(&mut db, None).await.unwrap();
    assert_eq!(comparison.changes["gross"].absolute, -4332);
    assert_eq!(comparison.changes["gross"].basis_points, Some(-15000));
    assert_eq!(comparison.changes["refunds"].basis_points, None);
    let detail = &comparison.current.buckets[0].snapshot.orders;
    assert_eq!(detail.rows.len(), 1);
    assert_eq!(detail.totals[2], Cell::Number(-1444));
    assert_eq!(comparison.baseline.total.orders.rows, pos.orders.rows);
    assert!(matches!(
        run(&mut db, Some(73003)).await,
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        compare(
            &mut db,
            Cash::A,
            &q,
            "UTC",
            Grain::Day,
            Baseline::Previous,
            |_, _, k| k != "comparison"
        )
        .await,
        Err(Error::Unauthorized)
    ));
    assert_eq!(
        read(&mut db, Cash::A, &q, allow)
            .await
            .unwrap()
            .revenue
            .totals[2],
        Cell::Number(-1444)
    );
    for field in ["revenue", "channel", "aov", "tax"] {
        assert!(matches!(
            read(&mut db, Cash::A, &q, |_, _, k| k != field).await,
            Err(Error::Unauthorized)
        ));
    }
    assert!(matches!(
        read(&mut db, Cash::B, &q, |_, id, _| id != Some(73003)).await,
        Err(Error::Unauthorized)
    ));
    assert!(read(&mut db, Cash::B, &q, allow).await.is_err());
    q.scale = 3;
    assert!(read(&mut db, Cash::A, &q, allow).await.is_err());
    q.store = 732;
    assert!(matches!(
        read(&mut db, Cash::A, &q, allow).await,
        Err(Error::Unauthorized)
    ));
}
