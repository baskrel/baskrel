use baskrel_cart::{Kind, Line, Promotion, quote, selections::Selection};
use baskrel_orders::{Order, Stamp};
use baskrel_orders_postgres::{
    Currency, Error, LineChoices, Purchase, accept, accept_selected, line_history, load,
};
use baskrel_postgres::transaction;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};
use sqlx::{Connection, PgConnection};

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
        transaction(&mut a, async |tx| accept(tx, 10001, &order).await)
            .await
            .unwrap()
    );
    let mut b = db().await;
    assert!(
        !transaction(&mut b, async |tx| accept(tx, 10001, &order).await)
            .await
            .unwrap()
    );
    let reloaded: Order<Cash, i64> = transaction(&mut b, async |tx| load(tx, 10001, Cash::A).await)
        .await
        .unwrap();
    assert_eq!(reloaded.original(), order.original());
    assert_eq!(reloaded.accepted(), order.accepted());
    assert!(matches!(
        transaction(&mut b, async |tx| accept(tx, 10001, &basket(999)).await).await,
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
        accept(tx, 10002, &order).await?;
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
        transaction(&mut writer, async |tx| accept(tx, id, &order).await)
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
        accept(tx, 10003, &basket(1000)).await?;
        apply(tx, 10003, Cash::A, command(1, 0, add.clone())).await
    })
    .await
    .unwrap();
    let order: Order<Cash, i64> = transaction(&mut a, async |tx| load(tx, 10003, Cash::A).await)
        .await
        .unwrap();
    assert_eq!(order.history()[0].action, add);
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
    transaction(&mut a, async |tx| {
        accept(tx, 10004, &basket(1000)).await?;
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
            accept(tx, id, &basket(1000)).await?;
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
    transaction(db, async |tx| accept_selected(tx, id, order, lines).await).await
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
    let legacy_retry = transaction(&mut a, async |tx| accept(tx, 22410, &order).await).await;
    assert!(matches!(legacy_retry, Err(Error::Conflict)));
    let history = transaction(&mut a, async |tx| line_history(tx, 22410, 1).await)
        .await
        .unwrap();
    assert_eq!(history, vec![(0, 7, small), (0, u64::MAX, medium)]);

    transaction(&mut a, async |tx| accept(tx, 22411, &order).await)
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
        !transaction(&mut a, async |tx| accept(tx, 22412, &order).await)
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
    use baskrel_orders_postgres::apply_selected;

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
    let receipt = transaction(&mut db, async |tx| {
        apply_selected(tx, id, Cash::A, add(), &lines).await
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
        let replay = apply_selected(tx, id, Cash::A, add(), &lines).await?;
        Ok::<_, Error>((at_zero, at_one, replay))
    })
    .await
    .unwrap();
    assert_eq!((replay.revision, replay.replayed), (1, true));
    assert_eq!(at_zero, original);
    assert_eq!(at_one.last().unwrap(), &(1, 9, large));
    let legacy_replay = transaction(&mut db, async |tx| apply(tx, id, Cash::A, add()).await).await;
    assert!(matches!(legacy_replay, Err(Error::Conflict)));
}
