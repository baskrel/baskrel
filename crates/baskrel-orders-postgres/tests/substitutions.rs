#![cfg(feature = "inventory")]

use baskrel_cart::{Kind, Line, Promotion, Quote, quote};
use baskrel_inventory_postgres::{self as stock, Key};
use baskrel_orders::{Action, Order, Reason, Stamp};
use baskrel_orders_postgres::{self as orders, Command, Currency, Error, SubstitutionReceipt};
use baskrel_postgres::transaction;
use baskrel_tax::{RoundAt, Treatment};
use baskrel_values::{Money, Quantity};
use sqlx::{Connection, PgConnection, Postgres, Transaction};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cash;
impl Currency for Cash {
    fn code(self) -> &'static str {
        "AAA"
    }
}

fn product(line: u64, unit: i64, price: i64) -> Quote<Cash, i64> {
    quote(
        &[Line {
            id: line,
            kind: Kind::Product {
                unit_price: Money::from_minor(price, Cash).per(unit),
                quantity: Quantity::from_thousandths(1000, unit),
                eligible: false,
            },
            treatment: Treatment::ZeroRated,
        }],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap()
}

async fn connect() -> PgConnection {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    sqlx::query("SET statement_timeout='10s'")
        .execute(&mut db)
        .await
        .unwrap();
    db
}

async fn held(id: i64, key: &str) -> PgConnection {
    let mut db = connect().await;
    orders::migrate(&mut db).await.unwrap();
    stock::migrate(&mut db).await.unwrap();
    sqlx::query(
        "INSERT INTO baskrel_inventory.balances(location_id,variant_id,on_hand)
                 VALUES ($1,31,1000),($1,32,1000)",
    )
    .bind(id)
    .execute(&mut db)
    .await
    .unwrap();
    let order = Order::new(
        product(1, 31, 400),
        Stamp {
            actor: 1,
            at_ms: 10,
        },
    )
    .unwrap();
    let q = Quantity::from_thousandths(
        1000,
        Key {
            location: id,
            variant: 31,
        },
    );
    transaction(&mut db, async |tx| {
        orders::accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await
        .unwrap();
        stock::reserve(tx, key, "web", i64::MAX, &[q]).await
    })
    .await
    .unwrap();
    db
}

async fn swap(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
    key: &str,
) -> Result<SubstitutionReceipt, Error> {
    let command = Command {
        id: 7,
        expected: 0,
        stamp: Stamp {
            actor: 2,
            at_ms: 20,
        },
        action: Action::Add {
            quote: Box::new(product(2, 32, 650)),
            replace: Some((1, Quantity::from_thousandths(1000, 31))),
            reason: Reason::OutOfStock,
        },
    };
    orders::substitute(tx, id, Cash, key, 0, command, |_, variant| Key {
        location: id,
        variant,
    })
    .await
}

async fn verify(db: &mut PgConnection, id: i64, key: &str, swapped: bool) {
    let order: Order<Cash, i64> = transaction(db, async |tx| orders::load(tx, id, Cash).await)
        .await
        .unwrap();
    assert_eq!(order.original(), &product(1, 31, 400));
    assert_eq!(order.history().len(), usize::from(swapped));
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT variant_id,remaining,quarantined
        FROM baskrel_inventory.claim_lines WHERE request_key=$1 ORDER BY variant_id",
    )
    .bind(key)
    .fetch_all(db)
    .await
    .unwrap();
    if swapped {
        assert_eq!(order.totals().gross.minor, 650);
        assert_eq!(order.remaining(1).unwrap().thousandths, 0);
        assert_eq!(order.remaining(2).unwrap().thousandths, 1000);
        assert_eq!(rows, [(31, 0, 1000), (32, 1000, 0)]);
    } else {
        assert_eq!(order.totals().gross.minor, 400);
        assert_eq!(order.remaining(1).unwrap().thousandths, 1000);
        assert_eq!(rows, [(31, 1000, 0)]);
    }
}

async fn pid(db: &mut PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(db)
        .await
        .unwrap()
}

async fn unblock_after_contention(mut gate: Transaction<'_, Postgres>, workers: [i32; 2]) {
    let start = Instant::now();
    loop {
        let blocked: bool = sqlx::query_scalar(
            "SELECT bool_and(cardinality(pg_blocking_pids(pid))>0)
            FROM unnest($1::int[]) workers(pid)",
        )
        .bind(&workers[..])
        .fetch_one(&mut *gate)
        .await
        .unwrap();
        if blocked {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "workers never contended"
        );
    }
    gate.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_substitution_and_another_customer_contend_for_the_last_unit() {
    let id = 190001;
    let key = "swap-race";
    let mut db = held(id, key).await;
    let mut staff = connect().await;
    let mut web = connect().await;
    let workers = [pid(&mut staff).await, pid(&mut web).await];
    let mut gate = db.begin().await.unwrap();
    sqlx::query(
        "SELECT on_hand FROM baskrel_inventory.balances
        WHERE location_id=$1 AND variant_id=32 FOR UPDATE",
    )
    .bind(id)
    .fetch_one(&mut *gate)
    .await
    .unwrap();
    let q = Quantity::from_thousandths(
        1000,
        Key {
            location: id,
            variant: 32,
        },
    );
    let (edit, competing, ()) = tokio::join!(
        transaction(&mut staff, async |tx| swap(tx, id, key).await),
        transaction(&mut web, async |tx| stock::reserve(
            tx,
            "competing-customer",
            "web",
            i64::MAX,
            &[q]
        )
        .await),
        unblock_after_contention(gate, workers)
    );
    let swapped = match (edit, competing) {
        (Ok(_), Err(stock::Error::Inventory(baskrel_inventory::Error::Shortage))) => true,
        (Err(Error::Stock(stock::Error::Inventory(baskrel_inventory::Error::Shortage))), Ok(_)) => {
            false
        }
        _ => panic!("expected one committed reservation and one inventory shortage"),
    };
    verify(&mut db, id, key, swapped).await;
    let winners: Vec<String> = sqlx::query_scalar(
        "SELECT request_key FROM baskrel_inventory.claim_lines
         WHERE location_id=$1 AND variant_id=32 AND remaining=1000",
    )
    .bind(id)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(winners, [if swapped { key } else { "competing-customer" }]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn rollback_after_both_writes_preserves_the_original_and_retry_commits_once() {
    let id = 190002;
    let key = "swap-failure";
    let mut db = held(id, key).await;
    let failed = transaction(&mut db, async |tx| {
        let receipt = swap(tx, id, key).await?;
        assert_eq!((receipt.order_revision, receipt.stock_revision), (1, 1));
        Err::<(), _>(Error::Invalid)
    })
    .await;
    assert!(matches!(failed, Err(Error::Invalid)));
    db.close().await.unwrap();
    let mut fresh = connect().await;
    verify(&mut fresh, id, key, false).await;
    for replay in [false, true] {
        let r = transaction(&mut fresh, async |tx| swap(tx, id, key).await)
            .await
            .unwrap();
        assert_eq!(
            (r.order_revision, r.stock_revision, r.replayed),
            (1, 1, replay)
        );
        fresh.close().await.unwrap();
        fresh = connect().await;
    }
    verify(&mut fresh, id, key, true).await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn matching_receipts_from_unrelated_reservations_do_not_authorize_replay() {
    let id = 190003;
    let key = "bound-swap";
    let mut db = held(id, key).await;
    sqlx::query("UPDATE baskrel_inventory.balances SET on_hand=2000 WHERE location_id=$1")
        .bind(id)
        .execute(&mut db)
        .await
        .unwrap();
    transaction(&mut db, async |tx| swap(tx, id, key).await)
        .await
        .unwrap();
    // An independent request can legitimately reuse a command number.
    let qty = |variant| {
        Quantity::from_thousandths(
            1000,
            Key {
                location: id,
                variant,
            },
        )
    };
    let other = "unrelated";
    transaction(&mut db, async |tx| {
        stock::reserve(tx, other, "web", i64::MAX, &[qty(31)]).await?;
        stock::substitute(
            tx,
            other,
            stock::Substitution {
                command: 7,
                expected: 0,
                remove: qty(31),
                add: qty(32),
                disposition: baskrel_inventory::Disposition::Missing,
            },
        )
        .await
    })
    .await
    .unwrap();
    let retry = transaction(&mut db, async |tx| swap(tx, id, other).await).await;
    assert!(matches!(retry, Err(Error::Conflict)));
    assert!(
        transaction(&mut db, async |tx| swap(tx, id, key).await)
            .await
            .unwrap()
            .replayed
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_later_customer_swap_releases_its_source_but_keeps_the_first_shortage() {
    let id = 190004;
    let key = "successive";
    let mut db = held(id, key).await;
    sqlx::query(
        "INSERT INTO baskrel_inventory.balances(location_id,variant_id,on_hand) VALUES($1,33,1000)",
    )
    .bind(id)
    .execute(&mut db)
    .await
    .unwrap();
    transaction(&mut db, async |tx| swap(tx, id, key).await)
        .await
        .unwrap();
    let next = || Command {
        id: 8,
        expected: 1,
        stamp: Stamp {
            actor: 2,
            at_ms: 21,
        },
        action: Action::Add {
            quote: Box::new(product(3, 33, 725)),
            replace: Some((2, Quantity::from_thousandths(1000, 32))),
            reason: Reason::CustomerRequest,
        },
    };
    let map = |_, variant| Key {
        location: id,
        variant,
    };
    let stale = transaction(&mut db, async |tx| {
        orders::substitute(tx, id, Cash, key, 0, next(), map).await
    })
    .await;
    assert!(matches!(stale, Err(Error::Stock(stock::Error::Stale))));
    verify(&mut db, id, key, true).await;
    let receipt = transaction(&mut db, async |tx| {
        orders::substitute(tx, id, Cash, key, 1, next(), map).await
    })
    .await
    .unwrap();
    assert_eq!((receipt.order_revision, receipt.stock_revision), (2, 2));
    let mut fresh = connect().await;
    assert!(
        transaction(&mut fresh, async |tx| swap(tx, id, key).await)
            .await
            .unwrap()
            .replayed
    );
    let saved: Order<Cash, i64> =
        transaction(&mut fresh, async |tx| orders::load(tx, id, Cash).await)
            .await
            .unwrap();
    assert_eq!(saved.totals().gross.minor, 725);
    assert_eq!(saved.remaining(2).unwrap().thousandths, 0);
    assert_eq!(saved.remaining(3).unwrap().thousandths, 1000);
    let lines: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT variant_id,remaining,quarantined
        FROM baskrel_inventory.claim_lines WHERE request_key=$1 ORDER BY variant_id",
    )
    .bind(key)
    .fetch_all(&mut fresh)
    .await
    .unwrap();
    assert_eq!(lines, [(31, 0, 1000), (32, 0, 0), (33, 1000, 0)]);
    transaction(&mut fresh, async |tx| {
        stock::reserve(
            tx,
            "released-second",
            "web",
            i64::MAX,
            &[Quantity::from_thousandths(1000, map(2, 32))],
        )
        .await
    })
    .await
    .unwrap();
}

mod cancellation {
    use super::*;
    use baskrel_inventory::{Action as Physical, Adjustment, Error::Conflict, State};
    use baskrel_orders::Status;

    async fn cancel(
        db: &mut PgConnection,
        id: i64,
        key: &str,
    ) -> Result<orders::CancellationReceipt, Error> {
        let cmd = Command::<Cash, i64> {
            id: 8,
            expected: 0,
            stamp: Stamp {
                actor: 2,
                at_ms: 20,
            },
            action: Action::Cancel(Reason::CustomerRequest),
        };
        transaction(db, async |tx| {
            orders::cancel(tx, id, Cash, key, 0, cmd).await
        })
        .await
    }

    async fn capture(db: &mut PgConnection, key: &str) -> Result<State, stock::Error> {
        transaction(db, async |tx| {
            stock::transition(tx, key, Physical::Capture).await
        })
        .await
    }

    fn units(id: i64, n: i64) -> Quantity<Key> {
        Quantity::from_thousandths(
            n,
            Key {
                location: id,
                variant: 31,
            },
        )
    }

    async fn physical(db: &mut PgConnection, key: &str) -> (i64, Vec<i64>) {
        let on_hand = sqlx::query_scalar(
            "SELECT on_hand FROM baskrel_inventory.balances
            JOIN baskrel_inventory.lines USING(location_id,variant_id) WHERE request_key=$1",
        )
        .bind(key)
        .fetch_one(&mut *db)
        .await
        .unwrap();
        let movements = sqlx::query_scalar(
            "SELECT delta FROM baskrel_inventory.stock_history
            WHERE request_key=$1 ORDER BY delta",
        )
        .bind(key)
        .fetch_all(db)
        .await
        .unwrap();
        (on_hand, movements)
    }

    #[tokio::test]
    #[ignore = "requires disposable PostgreSQL"]
    async fn cancellation_and_fulfillment_cannot_both_win_the_reservation() {
        let id = 200001;
        let key = "cancel-vs-capture";
        let mut db = held(id, key).await;
        let mut customer = connect().await;
        let mut warehouse = connect().await;
        let workers = [pid(&mut customer).await, pid(&mut warehouse).await];
        let mut gate = db.begin().await.unwrap();
        sqlx::query(
            "SELECT state FROM baskrel_inventory.reservations WHERE request_key=$1 FOR UPDATE",
        )
        .bind(key)
        .fetch_one(&mut *gate)
        .await
        .unwrap();
        let (cancelled, sold, ()) = tokio::join!(
            cancel(&mut customer, id, key),
            capture(&mut warehouse, key),
            unblock_after_contention(gate, workers)
        );
        let saved: Order<Cash, i64> =
            transaction(&mut db, async |tx| orders::load(tx, id, Cash).await)
                .await
                .unwrap();
        match (cancelled, sold) {
            (Ok(receipt), Err(stock::Error::Inventory(Conflict))) => {
                assert_eq!(receipt.state, State::Released);
                assert!(!receipt.replayed);
                assert_eq!(saved.status(), Status::Cancelled);
                assert_eq!(saved.history().len(), 1);
                assert_eq!(saved.totals().gross.minor, 0);
                assert_eq!(physical(&mut db, key).await, (1000, vec![]));
                transaction(&mut db, async |tx| {
                    stock::reserve(tx, "cancel-next", "web", i64::MAX, &[units(id, 1000)]).await
                })
                .await
                .unwrap();
            }
            (Err(Error::Stock(stock::Error::Inventory(Conflict))), Ok(State::Captured)) => {
                assert_eq!(saved.status(), Status::Open);
                assert!(saved.history().is_empty());
                assert_eq!(saved.totals().gross.minor, 400);
                assert_eq!(physical(&mut db, key).await, (0, vec![-1000]));
            }
            results => panic!("expected exactly one winner, got {results:?}"),
        }
    }

    #[tokio::test]
    #[ignore = "requires disposable PostgreSQL"]
    async fn a_cancel_after_capture_cannot_restock_without_a_verified_return() {
        let id = 200002;
        let key = "capture-first";
        let mut db = held(id, key).await;
        assert_eq!(capture(&mut db, key).await.unwrap(), State::Captured);
        assert!(matches!(
            cancel(&mut db, id, key).await,
            Err(Error::Stock(stock::Error::Inventory(Conflict)))
        ));
        let mut fresh = connect().await;
        verify(&mut fresh, id, key, false).await;
        assert_eq!(physical(&mut fresh, key).await, (0, vec![-1000]));

        let received = stock::Edit {
            command: 9,
            expected: 0,
            state: State::Captured,
            kind: Adjustment::Return,
            quantity: units(id, 375),
        };
        for replay in [false, true] {
            let receipt = transaction(&mut fresh, async |tx| {
                stock::adjust(tx, key, received).await
            })
            .await
            .unwrap();
            assert_eq!(receipt.replayed, replay);
        }
        assert_eq!(physical(&mut db, key).await, (375, vec![-1000, 375]));
    }

    #[tokio::test]
    #[ignore = "requires disposable PostgreSQL"]
    async fn a_late_capture_and_replayed_cancellation_cannot_disturb_the_next_buyer() {
        let id = 200003;
        let key = "release-first";
        let next = "new-owner";
        let mut db = held(id, key).await;
        let receipt = cancel(&mut db, id, key).await.unwrap();
        assert_eq!(receipt.state, State::Released);
        assert!(!receipt.replayed);
        transaction(&mut db, async |tx| {
            stock::reserve(tx, next, "web", i64::MAX, &[units(id, 1000)]).await
        })
        .await
        .unwrap();
        let mut fresh = connect().await;
        assert!(matches!(
            capture(&mut fresh, key).await,
            Err(stock::Error::Inventory(Conflict))
        ));
        assert!(cancel(&mut fresh, id, key).await.unwrap().replayed);
        let saved: Order<Cash, i64> =
            transaction(&mut db, async |tx| orders::load(tx, id, Cash).await)
                .await
                .unwrap();
        assert_eq!(saved.history().len(), 1);
        assert_eq!(saved.status(), Status::Cancelled);
        assert_eq!(physical(&mut fresh, key).await, (1000, vec![]));
        assert_eq!(capture(&mut db, next).await.unwrap(), State::Captured);
        assert_eq!(physical(&mut fresh, next).await, (0, vec![-1000]));
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cancelling_a_substituted_order_cannot_release_a_different_reservation() {
    let id = 200004;
    let key = "cancel-replacement";
    let other = "keep-other-order";
    let mut db = held(id, key).await;
    let mut another = held(200005, other).await;
    transaction(&mut db, async |tx| swap(tx, id, key).await)
        .await
        .unwrap();
    let stop = || Command::<Cash, i64> {
        id: 9,
        expected: 1,
        stamp: Stamp {
            actor: 2,
            at_ms: 30,
        },
        action: Action::Cancel(Reason::CustomerRequest),
    };
    let wrong = transaction(&mut db, async |tx| {
        orders::cancel(tx, id, Cash, other, 0, stop()).await
    })
    .await;
    assert!(matches!(wrong, Err(Error::Conflict)));
    verify(&mut db, id, key, true).await;
    let receipt = transaction(&mut db, async |tx| {
        orders::cancel(tx, id, Cash, key, 1, stop()).await
    })
    .await
    .unwrap();
    assert_eq!((receipt.stock_revision, receipt.order_revision), (1, 2));
    let q = |variant| {
        Quantity::from_thousandths(
            1000,
            Key {
                location: id,
                variant,
            },
        )
    };
    transaction(&mut db, async |tx| {
        stock::reserve(tx, "reclaim-replacement", "web", i64::MAX, &[q(32)]).await
    })
    .await
    .unwrap();
    let missing = transaction(&mut db, async |tx| {
        stock::reserve(tx, "resell-missing", "web", i64::MAX, &[q(31)]).await
    })
    .await;
    assert!(matches!(
        missing,
        Err(stock::Error::Inventory(baskrel_inventory::Error::Shortage))
    ));
    let state = transaction(&mut another, async |tx| {
        stock::transition(tx, other, baskrel_inventory::Action::Capture).await
    })
    .await
    .unwrap();
    assert_eq!(state, baskrel_inventory::State::Captured);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn substituting_a_custom_source_line_fails_and_leaves_product_reservation_untouched() {
    let id = 200006;
    let key = "custom-source-swap";
    let mut db = connect().await;
    orders::migrate(&mut db).await.unwrap();
    stock::migrate(&mut db).await.unwrap();
    sqlx::query(
        "INSERT INTO baskrel_inventory.balances(location_id,variant_id,on_hand)
                 VALUES ($1,31,1000),($1,32,1000)",
    )
    .bind(id)
    .execute(&mut db)
    .await
    .unwrap();
    let mixed = quote(
        &[
            Line {
                id: 1,
                kind: Kind::Product {
                    unit_price: Money::from_minor(400, Cash).per(31),
                    quantity: Quantity::from_thousandths(1000, 31),
                    eligible: false,
                },
                treatment: Treatment::ZeroRated,
            },
            Line {
                id: 10,
                kind: Kind::Custom {
                    unit_price: Money::from_minor(500, Cash).per(31),
                    quantity: Quantity::from_thousandths(1000, 31),
                    discountable: false,
                    returnable: false,
                },
                treatment: Treatment::ZeroRated,
            },
        ],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    let order = Order::new(
        mixed.clone(),
        Stamp {
            actor: 1,
            at_ms: 10,
        },
    )
    .unwrap();
    let q = Quantity::from_thousandths(
        1000,
        Key {
            location: id,
            variant: 31,
        },
    );
    transaction(&mut db, async |tx| {
        orders::accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await
        .unwrap();
        stock::reserve(tx, key, "web", i64::MAX, &[q]).await
    })
    .await
    .unwrap();

    // Attempting to substitute the non-stock-bearing Custom line (id 10) must fail
    // and must NOT release or touch the existing reservation on product variant 31.
    let cmd = Command {
        id: 7,
        expected: 0,
        stamp: Stamp {
            actor: 2,
            at_ms: 20,
        },
        action: Action::Add {
            quote: Box::new(product(2, 32, 650)),
            replace: Some((10, Quantity::from_thousandths(1000, 31))),
            reason: Reason::CustomerRequest,
        },
    };
    let rejected = transaction(&mut db, async |tx| {
        orders::substitute(tx, id, Cash, key, 0, cmd, |_, variant| Key {
            location: id,
            variant,
        })
        .await
    })
    .await;
    assert!(matches!(rejected, Err(Error::Invalid)));

    let loaded: Order<Cash, i64> =
        transaction(&mut db, async |tx| orders::load(tx, id, Cash).await)
            .await
            .unwrap();
    assert_eq!(loaded.original(), &mixed);
    assert!(loaded.history().is_empty());
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT variant_id,remaining,quarantined
         FROM baskrel_inventory.claim_lines WHERE request_key=$1 ORDER BY variant_id",
    )
    .bind(key)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(rows, [(31, 1000, 0)]);
}

#[path = "orders/increases.rs"]
mod increases;

fn new_shirt(size: &str) -> orders::LineChoices {
    [(
        2,
        Some(orders::Purchase {
            variant: 4101,
            sku: "SHIRT".into(),
            selection: baskrel_cart::selections::Selection {
                product: 41,
                revision: 1,
                values: [
                    ("size".into(), size.into()),
                    ("colour".into(), "blue".into()),
                ]
                .into(),
            },
            display: vec![
                ("size".into(), "Size".into(), size.into()),
                ("colour".into(), "Colour".into(), "Blue".into()),
            ],
        }),
    )]
    .into()
}

fn component(id: i64, line_id: u64, variant_id: i64) -> orders::StockComponent {
    orders::StockComponent {
        line_id,
        location_id: id,
        variant_id,
        quantity_thousandths: 1000,
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn substitution_replays_original_selection() {
    let id = 190005;
    let key = "selected-swap";
    let mut db = held(id, key).await;
    let source = [component(id, 1, 31)];
    transaction(&mut db, async |tx| {
        orders::save_stock_components_classified(tx, id, 0, &source, &[]).await
    })
    .await
    .unwrap();
    let map = |_, variant| Key {
        location: id,
        variant,
    };
    let command = |n: i64, action| Command {
        id: n + 7,
        expected: n as usize,
        stamp: Stamp {
            actor: 2,
            at_ms: n + 20,
        },
        action,
    };
    let swap = || {
        command(
            0,
            Action::Add {
                quote: Box::new(product(2, 32, 0)),
                replace: Some((1, Quantity::from_thousandths(1000, 31))),
                reason: Reason::CustomerRequest,
            },
        )
    };
    let lines = new_shirt("XL");
    let labels = [orders::PurchaseLabel {
        line_id: 2,
        name: "Oxford".into(),
        variant: Some("XL".into()),
    }];
    let same = |line, _| map(line, 31);
    let same_key = transaction(&mut db, async |tx| {
        orders::substitute_selected(tx, id, Cash, key, 0, swap(), same, &lines).await
    })
    .await;
    let receipt = transaction(&mut db, async |tx| {
        orders::substitute_described(tx, id, Cash, key, 0, swap(), map, &lines, &labels).await
    })
    .await
    .unwrap();
    assert_eq!(
        (
            receipt.order_revision,
            receipt.stock_revision,
            receipt.replayed
        ),
        (1, 1, false)
    );
    let swapped_retry = transaction(&mut db, async |tx| {
        orders::substitute_selected(tx, id, Cash, key, 0, swap(), map, &new_shirt("S")).await
    })
    .await;
    assert!(same_key.is_err() && swapped_retry.is_err());
    assert!(matches!(swapped_retry, Err(Error::Conflict)));
    let after_substitution = transaction(&mut db, async |tx| {
        assert_eq!(orders::load_stock_components(tx, id, 0).await?, source);
        assert_eq!(
            orders::load_stock_components(tx, id, 1).await?,
            [component(id, 2, 32)]
        );
        orders::line_history(tx, id, 1).await
    })
    .await
    .unwrap();
    assert_eq!(after_substitution, [(1, 2, lines[&2].clone().unwrap())]);

    transaction(&mut db, async |tx| {
        orders::apply(tx, id, Cash, command(1, Action::Complete)).await?;
        stock::transition(tx, key, baskrel_inventory::Action::Capture)
            .await
            .map_err(Error::Stock)
    })
    .await
    .unwrap();
    transaction(&mut db, async |tx| {
        orders::return_line(
            tx,
            id,
            Cash,
            key,
            1,
            baskrel_inventory::ReturnDisposition::Restock,
            command(
                2,
                Action::Return {
                    line_id: 2,
                    quantity: Quantity::from_thousandths(500, 32),
                },
            ),
            map,
        )
        .await
    })
    .await
    .unwrap();
    let after_return = transaction(&mut db, async |tx| {
        let replay =
            orders::substitute_described(tx, id, Cash, key, 0, swap(), map, &lines, &labels)
                .await?;
        assert_eq!(
            orders::purchase_labels(tx, id, 3).await?,
            [(1, labels[0].clone())]
        );
        assert_eq!(
            replay,
            SubstitutionReceipt {
                replayed: true,
                ..receipt
            }
        );
        let order: Order<Cash, i64> = orders::load(tx, id, Cash).await?;
        assert_eq!(order.remaining(2)?.thousandths, 500);
        orders::line_history(tx, id, 3).await
    })
    .await
    .unwrap();
    assert_eq!(after_return, after_substitution);
    let legacy = transaction(&mut db, async |tx| {
        orders::substitute(tx, id, Cash, key, 0, swap(), map).await
    })
    .await;
    assert!(matches!(legacy, Err(Error::Conflict)));
    let remap = |line, variant| map(line, variant + 1);
    let changed_mapping = transaction(&mut db, async |tx| {
        orders::substitute_described(tx, id, Cash, key, 0, swap(), remap, &lines, &labels).await
    })
    .await;
    assert!(changed_mapping.is_err());
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn selected_substitution_cannot_consume_stock_from_another_line() {
    let id = 190006;
    let key = "selected-source";
    let mut db = connect().await;
    orders::migrate(&mut db).await.unwrap();
    stock::migrate(&mut db).await.unwrap();
    let map = |variant| Key {
        location: id,
        variant,
    };
    let original = [1, 3].map(|line| Line {
        id: line,
        kind: Kind::Product {
            unit_price: Money::from_minor(400, Cash).per(31),
            quantity: Quantity::from_thousandths(1000, 31),
            eligible: false,
        },
        treatment: Treatment::ZeroRated,
    });
    let stamp = Stamp {
        actor: 1,
        at_ms: 10,
    };
    let order = Order::<Cash, i64>::new(
        quote(&original, Promotion::None, RoundAt::Line).unwrap(),
        stamp,
    )
    .unwrap();
    let source = [component(id, 1, 31), component(id, 3, 32)];
    let amounts = [31, 32].map(|variant| Quantity::from_thousandths(1000, map(variant)));
    transaction(&mut db, async |tx| {
        orders::accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        orders::save_stock_components_classified(tx, id, 0, &source, &[]).await?;
        stock::load_opening(tx, &[amounts[0], Quantity::from_thousandths(2000, map(32))])
            .await
            .map_err(Error::Stock)?;
        stock::reserve(tx, key, "web", i64::MAX, &amounts)
            .await
            .map_err(Error::Stock)
    })
    .await
    .unwrap();
    let swap = Command {
        id: 7,
        expected: 0,
        stamp,
        action: Action::Add {
            quote: Box::new(product(2, 31, 400)),
            replace: Some((3, Quantity::from_thousandths(1000, 31))),
            reason: Reason::CustomerRequest,
        },
    };
    let result = transaction(&mut db, async |tx| {
        orders::substitute_selected(
            tx,
            id,
            Cash,
            key,
            0,
            swap,
            |line, _| map(if line == 3 { 31 } else { 32 }),
            &new_shirt("M"),
        )
        .await
    })
    .await;
    assert!(matches!(result, Err(Error::Invalid)), "{result:?}");
}
