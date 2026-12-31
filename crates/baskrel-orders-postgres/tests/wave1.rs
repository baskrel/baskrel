use baskrel_cart::{Kind, Line, Promotion, quote, quote_with_shipping};
use baskrel_orders::{Action, Order, Reason, Stamp, Status};
use baskrel_orders_postgres::{Command, Currency, Error, Receipt, accept, apply, load, migrate};
use baskrel_postgres::transaction;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{ExactAmount, Money, Quantity};
use sqlx::{Connection, PgConnection};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
struct Cad;

impl Currency for Cad {
    fn code(self) -> &'static str {
        "CAD"
    }
}

fn cad(minor: i64) -> Money<Cad> {
    Money::from_minor(minor, Cad)
}

fn qty(thousandths: i64) -> Quantity<i64> {
    Quantity::from_thousandths(thousandths, 1)
}

fn stamp(at_ms: i64) -> Stamp {
    Stamp { actor: 7, at_ms }
}

fn hst() -> [Rate; 1] {
    [Rate {
        revision_id: 11,
        code: None,
        ppm: 150_000,
        compound: false,
    }]
}

async fn connect() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn base_order(product_count: i64, unit_minor: i64, shipping_minor: i64) -> Order<Cad, i64> {
    let rates = hst();
    let accepted = quote(
        &[
            Line {
                id: 1,
                kind: Kind::Product {
                    unit_price: cad(unit_minor).per(1),
                    quantity: qty(product_count * 1000),
                    eligible: false,
                },
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 2,
                kind: Kind::Shipping(cad(shipping_minor)),
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 3,
                kind: Kind::Fee(cad(500)),
                treatment: Treatment::Taxable(&rates),
            },
        ],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    Order::new(accepted, stamp(10)).unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn credit_charge_persists_replays_and_survives_no_default_features() {
    let mut db = connect().await;
    let id = 94001;
    let order = base_order(1, 2_000, 1_000);
    let partial = Command {
        id: 1,
        expected: 0,
        stamp: stamp(20),
        action: Action::CreditCharge {
            line_id: 2,
            amount: cad(400),
            reason: Reason::CustomerRequest,
        },
    };
    let rest = Command {
        id: 2,
        expected: 1,
        stamp: stamp(30),
        action: Action::CreditCharge {
            line_id: 2,
            amount: cad(600),
            reason: Reason::Correction,
        },
    };

    transaction(&mut db, async |tx| {
        accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        assert_eq!(
            apply(
                tx,
                id,
                Cad,
                Command {
                    action: partial.action.clone(),
                    ..partial
                }
            )
            .await?,
            Receipt {
                revision: 1,
                replayed: false,
            }
        );
        assert_eq!(
            apply(
                tx,
                id,
                Cad,
                Command {
                    action: rest.action.clone(),
                    ..rest
                }
            )
            .await?,
            Receipt {
                revision: 2,
                replayed: false,
            }
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Reload and verify exact balances and actions.
    let reloaded: Order<Cad, i64> = transaction(&mut db, async |tx| load(tx, id, Cad).await)
        .await
        .unwrap();
    assert_eq!(reloaded.history().len(), 2);
    assert_eq!(reloaded.remaining_charge(2), Ok(cad(0)));
    assert_eq!(reloaded.remaining_charge(3), Ok(cad(500)));
    assert_eq!(reloaded.history()[0].action, partial.action);
    assert_eq!(reloaded.history()[1].action, rest.action);

    // Exact replay succeeds even after later revisions.
    let replay = transaction(&mut db, async |tx| {
        apply(
            tx,
            id,
            Cad,
            Command {
                stamp: stamp(99),
                action: partial.action.clone(),
                ..partial
            },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        replay,
        Receipt {
            revision: 1,
            replayed: true,
        }
    );

    // Conflicting replay on same command ID fails.
    let conflict = transaction(&mut db, async |tx| {
        apply(
            tx,
            id,
            Cad,
            Command {
                action: Action::CreditCharge {
                    line_id: 2,
                    amount: cad(401),
                    reason: Reason::CustomerRequest,
                },
                ..partial
            },
        )
        .await
    })
    .await;
    assert!(matches!(conflict, Err(Error::Conflict)));

    // Cancel after full shipping credit settles cleanly to zero.
    transaction(&mut db, async |tx| {
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 3,
                expected: 2,
                stamp: stamp(40),
                action: Action::<Cad, i64>::Cancel(Reason::CustomerRequest),
            },
        )
        .await
    })
    .await
    .unwrap();
    let cancelled: Order<Cad, i64> = transaction(&mut db, async |tx| load(tx, id, Cad).await)
        .await
        .unwrap();
    assert_eq!(cancelled.status(), Status::Cancelled);
    assert_eq!(cancelled.totals().gross, cad(0));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn zero_net_shipping_with_tax_cancel_persists_and_replays() {
    let mut db = connect().await;
    let id = 94003;
    let rates = hst();
    let mut lines: Vec<Line<'_, Cad, i64>> = (1..=9)
        .map(|id| Line {
            id,
            kind: Kind::Product {
                unit_price: cad(7).per(1),
                quantity: qty(1_000),
                eligible: false,
            },
            treatment: Treatment::Taxable(&rates),
        })
        .collect();
    lines.push(Line {
        id: 10,
        kind: Kind::Shipping(cad(0)),
        treatment: Treatment::Taxable(&rates),
    });
    let accepted = quote_with_shipping(
        &lines,
        Promotion::None,
        RoundAt::Subtotal,
        10,
        ExactAmount::from_parts(cad(0), 490_000).unwrap(),
    )
    .unwrap();
    let shipping = accepted.lines.iter().find(|l| l.id == 10).unwrap();
    assert_eq!(shipping.assessment.net, cad(0));
    assert!(shipping.assessment.tax.minor > 0);
    let order = Order::new(accepted, stamp(10)).unwrap();

    transaction(&mut db, async |tx| {
        accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        let r = apply(
            tx,
            id,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Cancel(Reason::CustomerRequest),
            },
        )
        .await?;
        assert_eq!(
            r,
            Receipt {
                revision: 1,
                replayed: false,
            }
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let reloaded: Order<Cad, i64> = transaction(&mut db, async |tx| load(tx, id, Cad).await)
        .await
        .unwrap();
    assert_eq!(reloaded.status(), Status::Cancelled);
    assert_eq!(reloaded.totals().net, cad(0));
    assert_eq!(reloaded.totals().tax, cad(0));
    assert_eq!(reloaded.totals().gross, cad(0));

    let replay = transaction(&mut db, async |tx| {
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(99),
                action: Action::<Cad, i64>::Cancel(Reason::CustomerRequest),
            },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        replay,
        Receipt {
            revision: 1,
            replayed: true,
        }
    );
}

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn credit_charge_persists_on_completed_order() {
    use baskrel_orders::payments::{Kind as Tender, Payment};
    let mut db = connect().await;
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let id = 94002;
    let order = base_order(1, 2_000, 1_000);
    let gross = order.totals().gross;
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Payment(Payment {
                    id: 940021,
                    kind: Tender::Capture,
                    amount: gross,
                }),
            },
        )
        .await?;
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await?;
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 3,
                expected: 2,
                stamp: stamp(40),
                action: Action::<Cad, i64>::CreditCharge {
                    line_id: 2,
                    amount: cad(300),
                    reason: Reason::CustomerRequest,
                },
            },
        )
        .await
    })
    .await
    .unwrap();
    let reloaded: Order<Cad, i64> = transaction(&mut db, async |tx| load(tx, id, Cad).await)
        .await
        .unwrap();
    assert!(matches!(reloaded.status(), Status::Completed(_)));
    assert_eq!(reloaded.remaining_charge(2), Ok(cad(700)));
}

#[cfg(all(feature = "inventory", feature = "payments"))]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn return_line_orchestrates_order_and_inventory_atomically() {
    use baskrel_inventory::{Action as StockAction, ReturnDisposition};
    use baskrel_inventory_postgres::{self as stock, Key};
    use baskrel_orders_postgres::return_line;

    let mut db = connect().await;
    stock::migrate(&mut db).await.unwrap();
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();

    let id = 94101;
    let key = "wave1-ret-order";
    let unit = Key {
        location: id,
        variant: 1,
    };
    let rates = hst();
    let accepted = quote(
        &[
            Line {
                id: 1,
                kind: Kind::Product {
                    unit_price: cad(1_000).per(1),
                    quantity: qty(3_000),
                    eligible: false,
                },
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 2,
                kind: Kind::Custom {
                    unit_price: cad(500).per(1),
                    quantity: qty(1_000),
                    discountable: false,
                    returnable: true,
                },
                treatment: Treatment::Taxable(&rates),
            },
        ],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    let order = Order::new(accepted, stamp(10)).unwrap();
    let opening = Quantity::from_thousandths(3_000, unit);
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        stock::load_opening(tx, &[opening]).await.unwrap();
        stock::reserve(tx, key, "web", i64::MAX, &[opening])
            .await
            .unwrap();
        stock::transition(tx, key, StockAction::Capture)
            .await
            .unwrap();
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Settle and complete order, then verify return_line orchestration end-to-end.
    {
        use baskrel_orders::payments::{Kind as Tender, Payment};
        let gross = order.totals().gross;
        transaction(&mut db, async |tx| {
            apply(
                tx,
                id,
                Cad,
                Command {
                    id: 1,
                    expected: 0,
                    stamp: stamp(20),
                    action: Action::<Cad, i64>::Payment(Payment {
                        id: 941011,
                        kind: Tender::Capture,
                        amount: gross,
                    }),
                },
            )
            .await?;
            apply(
                tx,
                id,
                Cad,
                Command {
                    id: 2,
                    expected: 1,
                    stamp: stamp(30),
                    action: Action::<Cad, i64>::Complete,
                },
            )
            .await
        })
        .await
        .unwrap();

        let map = |_line_id: u64, variant: i64| Key {
            location: id,
            variant,
        };

        // Non-stock-bearing returnable Custom line must be rejected by return_line.
        let rejected = transaction(&mut db, async |tx| {
            return_line(
                tx,
                id,
                Cad,
                key,
                0,
                ReturnDisposition::Restock,
                Command {
                    id: 10,
                    expected: 2,
                    stamp: stamp(40),
                    action: Action::Return {
                        line_id: 2,
                        quantity: qty(1_000),
                    },
                },
                map,
            )
            .await
        })
        .await;
        assert!(matches!(rejected, Err(Error::Invalid)));

        // Discard -> Quarantine -> Restock end-to-end.
        let r1 = transaction(&mut db, async |tx| {
            return_line(
                tx,
                id,
                Cad,
                key,
                0,
                ReturnDisposition::Discard,
                Command {
                    id: 11,
                    expected: 2,
                    stamp: stamp(41),
                    action: Action::Return {
                        line_id: 1,
                        quantity: qty(1_000),
                    },
                },
                map,
            )
            .await
        })
        .await
        .unwrap();
        assert_eq!(
            (r1.order_revision, r1.stock_revision, r1.replayed),
            (3, 1, false)
        );

        let r2 = transaction(&mut db, async |tx| {
            return_line(
                tx,
                id,
                Cad,
                key,
                1,
                ReturnDisposition::Quarantine,
                Command {
                    id: 12,
                    expected: 3,
                    stamp: stamp(42),
                    action: Action::Return {
                        line_id: 1,
                        quantity: qty(1_000),
                    },
                },
                map,
            )
            .await
        })
        .await
        .unwrap();
        assert_eq!(
            (r2.order_revision, r2.stock_revision, r2.replayed),
            (4, 2, false)
        );

        let restock_cmd = Command {
            id: 13,
            expected: 4,
            stamp: stamp(43),
            action: Action::Return {
                line_id: 1,
                quantity: qty(1_000),
            },
        };
        let r3 = transaction(&mut db, async |tx| {
            return_line(
                tx,
                id,
                Cad,
                key,
                2,
                ReturnDisposition::Restock,
                Command {
                    action: restock_cmd.action.clone(),
                    ..restock_cmd
                },
                map,
            )
            .await
        })
        .await
        .unwrap();
        assert_eq!(
            (r3.order_revision, r3.stock_revision, r3.replayed),
            (5, 3, false)
        );

        // Exact replay succeeds.
        let replay = transaction(&mut db, async |tx| {
            return_line(
                tx,
                id,
                Cad,
                key,
                2,
                ReturnDisposition::Restock,
                Command {
                    action: restock_cmd.action.clone(),
                    ..restock_cmd
                },
                map,
            )
            .await
        })
        .await
        .unwrap();
        assert_eq!(
            (
                replay.order_revision,
                replay.stock_revision,
                replay.replayed
            ),
            (5, 3, true)
        );

        // Mismatched disposition on replay fails with Conflict.
        let mismatch = transaction(&mut db, async |tx| {
            return_line(
                tx,
                id,
                Cad,
                key,
                2,
                ReturnDisposition::Discard,
                Command {
                    action: restock_cmd.action.clone(),
                    ..restock_cmd
                },
                map,
            )
            .await
        })
        .await;
        assert!(matches!(mismatch, Err(Error::Conflict)));

        let pos = stock::availability(&mut db, "web", &[unit]).await.unwrap()[&unit];
        assert_eq!(pos.on_hand.thousandths, 2_000);
        assert_eq!(pos.quarantined.thousandths, 1_000);
        assert_eq!(pos.available.thousandths, 1_000);

        let state: String = sqlx::query_scalar(
            "SELECT state FROM baskrel_inventory.reservations WHERE request_key=$1",
        )
        .bind(key)
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(state, "captured");
    }
}

#[cfg(feature = "inventory")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn return_line_rejects_multi_component_and_handles_inventory_only_zero_balance() {
    use baskrel_inventory::{Action as StockAction, ReturnDisposition};
    use baskrel_inventory_postgres::{self as stock, Key};
    use baskrel_orders_postgres::{StockComponent, return_line, save_stock_components};

    let mut db = connect().await;
    stock::migrate(&mut db).await.unwrap();

    let id = 94151;
    let key = "wave1-inv-only-zero";
    let unit = Key {
        location: id,
        variant: 1,
    };
    let rates = hst();
    let accepted = quote(
        &[
            Line {
                id: 1,
                kind: Kind::Product {
                    unit_price: cad(500).per(1),
                    quantity: qty(2_000),
                    eligible: true,
                },
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 2,
                kind: Kind::Product {
                    unit_price: cad(500).per(1),
                    quantity: qty(1_000),
                    eligible: true,
                },
                treatment: Treatment::Taxable(&rates),
            },
        ],
        Promotion::Fixed(cad(1_500)),
        RoundAt::Line,
    )
    .unwrap();
    let order = Order::new(accepted, stamp(10)).unwrap();
    assert_eq!(order.totals().gross, cad(0));

    let opening1 = Quantity::from_thousandths(2_000, unit);
    let unit2 = Key {
        location: id,
        variant: 2,
    };
    let opening2 = Quantity::from_thousandths(1_000, unit2);
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        save_stock_components(
            tx,
            id,
            0,
            &[
                StockComponent {
                    line_id: 2,
                    location_id: id,
                    variant_id: 1,
                    quantity_thousandths: 500,
                },
                StockComponent {
                    line_id: 2,
                    location_id: id,
                    variant_id: 2,
                    quantity_thousandths: 500,
                },
            ],
        )
        .await?;
        stock::load_opening(tx, &[opening1, opening2])
            .await
            .unwrap();
        stock::reserve(tx, key, "web", i64::MAX, &[opening1, opening2])
            .await
            .unwrap();
        stock::transition(tx, key, StockAction::Capture)
            .await
            .unwrap();
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let map = |_line_id: u64, variant: i64| Key {
        location: id,
        variant,
    };

    // Multi-component line 2 must be rejected without mutating order or inventory.
    let multi_err = transaction(&mut db, async |tx| {
        return_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 2,
                    quantity: qty(1_000),
                },
            },
            map,
        )
        .await
    })
    .await;
    assert!(matches!(multi_err, Err(Error::Invalid)));

    // Single-component mismatch also rejects cleanly.
    let id_mismatch = 94152;
    let key_mismatch = "wave1-inv-mismatch";
    let single_order = Order::new(
        quote(
            &[Line {
                id: 1,
                kind: Kind::Product {
                    unit_price: cad(500).per(1),
                    quantity: qty(1_000),
                    eligible: true,
                },
                treatment: Treatment::ZeroRated,
            }],
            Promotion::Fixed(cad(500)),
            RoundAt::Line,
        )
        .unwrap(),
        stamp(10),
    )
    .unwrap();
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id_mismatch,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &single_order,
        )
        .await?;
        save_stock_components(
            tx,
            id_mismatch,
            0,
            &[StockComponent {
                line_id: 1,
                location_id: id_mismatch,
                variant_id: 99,
                quantity_thousandths: 1_000,
            }],
        )
        .await?;
        let item = Quantity::from_thousandths(
            1_000,
            Key {
                location: id_mismatch,
                variant: 1,
            },
        );
        stock::load_opening(tx, &[item]).await.unwrap();
        stock::reserve(tx, key_mismatch, "web", i64::MAX, &[item])
            .await
            .unwrap();
        stock::transition(tx, key_mismatch, StockAction::Capture)
            .await
            .unwrap();
        apply(
            tx,
            id_mismatch,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await
    })
    .await
    .unwrap();
    let mismatch_err = transaction(&mut db, async |tx| {
        return_line(
            tx,
            id_mismatch,
            Cad,
            key_mismatch,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            |_line_id, variant| Key {
                location: id_mismatch,
                variant,
            },
        )
        .await
    })
    .await;
    assert!(matches!(mismatch_err, Err(Error::Invalid)));

    // Verify zero order or stock mutation occurred on multi-component order.
    let unchanged: Order<Cad, i64> = transaction(&mut db, async |tx| load(tx, id, Cad).await)
        .await
        .unwrap();
    assert_eq!(unchanged.history().len(), 1);
    let pos_before = stock::availability(&mut db, "web", &[unit]).await.unwrap()[&unit];
    assert_eq!(pos_before.on_hand.thousandths, 0);

    // Unmapped single product line 1 on zero-balance completed order returns and restocks cleanly.
    let ok = transaction(&mut db, async |tx| {
        return_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 3,
                expected: 1,
                stamp: stamp(31),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            map,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        (ok.order_revision, ok.stock_revision, ok.replayed),
        (2, 1, false)
    );
    let pos_after = stock::availability(&mut db, "web", &[unit]).await.unwrap()[&unit];
    assert_eq!(pos_after.on_hand.thousandths, 1_000);
    assert_eq!(pos_after.available.thousandths, 1_000);
}

#[cfg(feature = "inventory")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn return_line_rejects_classified_pack_multiplier_without_mutation() {
    use baskrel_inventory::{Action as StockAction, ReturnDisposition};
    use baskrel_inventory_postgres::{self as stock, Key};
    use baskrel_orders_postgres::{StockComponent, return_line, save_stock_components_classified};

    let mut db = connect().await;
    stock::migrate(&mut db).await.unwrap();

    let id = 94153;
    let key = "wave1-pack-multiplier";
    let component_key = Key {
        location: id,
        variant: 7,
    };
    let order = Order::new(
        quote(
            &[Line {
                id: 1,
                kind: Kind::Product {
                    unit_price: cad(500).per(1),
                    quantity: qty(1_000),
                    eligible: true,
                },
                treatment: Treatment::ZeroRated,
            }],
            Promotion::Fixed(cad(500)),
            RoundAt::Line,
        )
        .unwrap(),
        stamp(10),
    )
    .unwrap();
    assert_eq!(order.totals().gross, cad(0));

    let opening = Quantity::from_thousandths(6_000, component_key);
    let completed = transaction(&mut db, async |tx| {
        accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        save_stock_components_classified(
            tx,
            id,
            0,
            &[StockComponent {
                line_id: 1,
                location_id: id,
                variant_id: 7,
                quantity_thousandths: 6_000,
            }],
            &[],
        )
        .await?;
        stock::load_opening(tx, &[opening]).await.unwrap();
        stock::reserve(tx, key, "web", i64::MAX, &[opening])
            .await
            .unwrap();
        stock::transition(tx, key, StockAction::Capture)
            .await
            .unwrap();
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(completed.revision, 1);

    let rejected = transaction(&mut db, async |tx| {
        return_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            |_line_id, _variant| component_key,
        )
        .await
    })
    .await;
    assert!(matches!(rejected, Err(Error::Invalid)));

    let unchanged: Order<Cad, i64> = transaction(&mut db, async |tx| load(tx, id, Cad).await)
        .await
        .unwrap();
    assert_eq!(unchanged.history().len(), 1);

    let pos = stock::availability(&mut db, "web", &[component_key])
        .await
        .unwrap()[&component_key];
    assert_eq!(pos.on_hand.thousandths, 0);
    assert_eq!(pos.available.thousandths, 0);

    let state: String =
        sqlx::query_scalar("SELECT state FROM baskrel_inventory.reservations WHERE request_key=$1")
            .bind(key)
            .fetch_one(&mut db)
            .await
            .unwrap();
    assert_eq!(state, "captured");
}

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn request_capture_from_authorization_and_reconcile_end_to_end() {
    use baskrel_orders::payments::{Attempt, Outcome, Resolution};
    use baskrel_orders_postgres::{reconcile, request_capture_from_authorization};
    use baskrel_payments::gateway::GatewayOutcome;
    use baskrel_payments::{AuthorizationStatus, OverCapturePolicy, ProviderReference};
    use baskrel_payments_postgres as pay;

    let mut db = connect().await;
    pay::migrate(&mut db).await.unwrap();

    let policy = OverCapturePolicy {
        max_over_capture_bps: 1_000,
        max_over_capture_minor: Some(1_500),
    };

    let product_quote = |line_id: u64, minor: i64| {
        quote(
            &[Line {
                id: line_id,
                kind: Kind::Product {
                    unit_price: cad(minor).per(1),
                    quantity: qty(1_000),
                    eligible: false,
                },
                treatment: Treatment::ZeroRated,
            }],
            Promotion::None,
            RoundAt::Line,
        )
        .unwrap()
    };

    let setup_auth = async |db: &mut PgConnection,
                            order_id: i64,
                            auth_id: u64,
                            order_gross_minor: i64,
                            auth_minor: i64| {
        let initial = Order::new(product_quote(1, order_gross_minor), stamp(10)).unwrap();
        transaction(db, async |tx| {
            accept(
                tx,
                order_id,
                &baskrel_orders_postgres::OrderMeta::for_store(1),
                &initial,
            )
            .await?;
            pay::start_authorize(
                tx,
                order_id,
                auth_id,
                "store-a",
                "CAD",
                cad(auth_minor),
                cad(order_gross_minor),
                0,
                &format!("ord-{order_id}"),
                100,
                10_000,
            )
            .await
            .unwrap();
            pay::resolve_authorize(
                tx,
                auth_id,
                "CAD",
                Cad,
                &GatewayOutcome::Approved {
                    provider_ref: ProviderReference::new(
                        format!("ord-{order_id}"),
                        format!("txn-{auth_id}"),
                    )
                    .unwrap(),
                    occurred_ms: 120,
                },
            )
            .await
            .unwrap();
            Ok::<_, Error>(())
        })
        .await
        .unwrap();
    };

    // Case 1: Under-capture after Add revision raising gross, replay checks, and reconcile.
    let order1 = 94201;
    let auth1 = 9420101u64;
    let auth2_wrong = 9420199u64;
    setup_auth(&mut db, order1, auth1, 10_000, 10_000).await;

    transaction(&mut db, async |tx| {
        apply(
            tx,
            order1,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::Add {
                    quote: Box::new(product_quote(2, 2_000)),
                    replace: None,
                    reason: Reason::CustomerRequest,
                },
            },
        )
        .await
    })
    .await
    .unwrap();

    // Expired auth rejected at command.stamp.at_ms >= expires_ms (10_000).
    let expired_capture = transaction(&mut db, async |tx| {
        request_capture_from_authorization(
            tx,
            order1,
            Cad,
            auth1,
            policy,
            Command {
                id: 19,
                expected: 1,
                stamp: stamp(10_000),
                action: Action::<Cad, i64>::RequestCapture(Attempt {
                    id: 9420100,
                    account: "store-a".into(),
                    amount: cad(9_000),
                }),
            },
        )
        .await
    })
    .await;
    assert!(matches!(
        expired_capture,
        Err(Error::Payment(pay::Error::InvalidState))
    ));

    // Excess over policy (max_capturable = 11_000) is rejected.
    let over_policy = transaction(&mut db, async |tx| {
        request_capture_from_authorization(
            tx,
            order1,
            Cad,
            auth1,
            policy,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::<Cad, i64>::RequestCapture(Attempt {
                    id: 9420102,
                    account: "store-a".into(),
                    amount: cad(11_001),
                }),
            },
        )
        .await
    })
    .await;
    assert!(matches!(
        over_policy,
        Err(Error::Payment(pay::Error::OverCaptureLimit))
    ));

    // Under-capture (9_000) succeeds.
    let cap_attempt = Attempt {
        id: 9420103,
        account: "store-a".into(),
        amount: cad(9_000),
    };
    let receipt = transaction(&mut db, async |tx| {
        request_capture_from_authorization(
            tx,
            order1,
            Cad,
            auth1,
            policy,
            Command {
                id: 3,
                expected: 1,
                stamp: stamp(31),
                action: Action::<Cad, i64>::RequestCapture(cap_attempt.clone()),
            },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        receipt,
        Receipt {
            revision: 2,
            replayed: false,
        }
    );

    // Exact replay returns replayed = true.
    let replay = transaction(&mut db, async |tx| {
        request_capture_from_authorization(
            tx,
            order1,
            Cad,
            auth1,
            policy,
            Command {
                id: 3,
                expected: 1,
                stamp: stamp(99),
                action: Action::<Cad, i64>::RequestCapture(cap_attempt.clone()),
            },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        replay,
        Receipt {
            revision: 2,
            replayed: true,
        }
    );

    // Replay with wrong authorization_id fails with Conflict.
    let wrong_link = transaction(&mut db, async |tx| {
        request_capture_from_authorization(
            tx,
            order1,
            Cad,
            auth2_wrong,
            policy,
            Command {
                id: 3,
                expected: 1,
                stamp: stamp(31),
                action: Action::<Cad, i64>::RequestCapture(cap_attempt.clone()),
            },
        )
        .await
    })
    .await;
    assert!(matches!(wrong_link, Err(Error::Conflict)));

    // Linked capture rejects plain non-composite ref, wrong order_id, and echoed auth txn_number.
    for (bad_ref, is_conflict) in [
        ("cap-9420103".to_string(), false),
        (
            ProviderReference::new("ord-other", "cap-9420103")
                .unwrap()
                .encode(),
            true,
        ),
        (
            ProviderReference::new(format!("ord-{order1}"), format!("txn-{auth1}"))
                .unwrap()
                .encode(),
            true,
        ),
    ] {
        let res = transaction(&mut db, async |tx| {
            reconcile::<Cad, i64>(
                tx,
                order1,
                4,
                stamp(40),
                Resolution {
                    attempt: cap_attempt.clone(),
                    occurred_ms: 200,
                    outcome: Outcome::Captured { reference: bad_ref },
                },
            )
            .await
        })
        .await;
        if is_conflict {
            assert!(matches!(res, Err(Error::Payment(pay::Error::Conflict))));
        } else {
            assert!(matches!(res, Err(Error::Payment(pay::Error::Invalid))));
        }
    }

    // Reconcile closes the authorization atomically with canonical composite reference.
    transaction(&mut db, async |tx| {
        reconcile::<Cad, i64>(
            tx,
            order1,
            4,
            stamp(40),
            Resolution {
                attempt: cap_attempt,
                occurred_ms: 200,
                outcome: Outcome::Captured {
                    reference: ProviderReference::new(format!("ord-{order1}"), "cap-9420103")
                        .unwrap()
                        .encode(),
                },
            },
        )
        .await
    })
    .await
    .unwrap();

    let closed = transaction(&mut db, async |tx| {
        pay::load_authorization(tx, auth1, "CAD", Cad).await
    })
    .await
    .unwrap();
    assert_eq!(closed.status, AuthorizationStatus::Captured);

    // Case 2: Partial auth ($120 gross / $100 auth): over-capture rejected before upward
    // gross revision, accepted after Add raises gross to $130, then partial refund reconciled.
    let order2 = 94202;
    let auth2 = 9420201u64;
    setup_auth(&mut db, order2, auth2, 12_000, 10_000).await;
    let over_attempt = Attempt {
        id: 9420202,
        account: "store-a".into(),
        amount: cad(11_000),
    };
    let rejected_no_rev = transaction(&mut db, async |tx| {
        request_capture_from_authorization(
            tx,
            order2,
            Cad,
            auth2,
            policy,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::RequestCapture(over_attempt.clone()),
            },
        )
        .await
    })
    .await;
    assert!(matches!(
        rejected_no_rev,
        Err(Error::Payment(pay::Error::OverCaptureLimit))
    ));

    transaction(&mut db, async |tx| {
        apply(
            tx,
            order2,
            Cad,
            Command {
                id: 2,
                expected: 0,
                stamp: stamp(21),
                action: Action::Add {
                    quote: Box::new(product_quote(2, 1_000)),
                    replace: None,
                    reason: Reason::CustomerRequest,
                },
            },
        )
        .await
    })
    .await
    .unwrap();
    let r = transaction(&mut db, async |tx| {
        request_capture_from_authorization(
            tx,
            order2,
            Cad,
            auth2,
            policy,
            Command {
                id: 3,
                expected: 1,
                stamp: stamp(30),
                action: Action::<Cad, i64>::RequestCapture(over_attempt.clone()),
            },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(r.revision, 2);
    assert!(!r.replayed);

    transaction(&mut db, async |tx| {
        reconcile::<Cad, i64>(
            tx,
            order2,
            4,
            stamp(40),
            Resolution {
                attempt: over_attempt,
                occurred_ms: 210,
                outcome: Outcome::Captured {
                    reference: ProviderReference::new(format!("ord-{order2}"), "cap-9420202")
                        .unwrap()
                        .encode(),
                },
            },
        )
        .await
    })
    .await
    .unwrap();

    let closed2 = transaction(&mut db, async |tx| {
        pay::load_authorization(tx, auth2, "CAD", Cad).await
    })
    .await
    .unwrap();
    assert_eq!(closed2.status, AuthorizationStatus::Captured);

    // Cancel order2 to create refundable balance, then partial refund request -> reconcile -> verified net_captured.
    let refund_attempt = Attempt {
        id: 9420203,
        account: "store-a".into(),
        amount: cad(2_500),
    };
    transaction(&mut db, async |tx| {
        apply(
            tx,
            order2,
            Cad,
            Command {
                id: 5,
                expected: 3,
                stamp: stamp(45),
                action: Action::<Cad, i64>::Cancel(Reason::CustomerRequest),
            },
        )
        .await?;
        apply(
            tx,
            order2,
            Cad,
            Command {
                id: 6,
                expected: 4,
                stamp: stamp(50),
                action: Action::<Cad, i64>::RequestRefund {
                    capture_id: 9420202,
                    attempt: refund_attempt.clone(),
                },
            },
        )
        .await?;
        baskrel_orders_postgres::reconcile_refund::<Cad, i64>(
            tx,
            order2,
            7,
            stamp(60),
            9420202,
            Resolution {
                attempt: refund_attempt,
                occurred_ms: 260,
                outcome: Outcome::Refunded {
                    reference: ProviderReference::new(format!("ord-{order2}"), "ref-9420203")
                        .unwrap()
                        .encode(),
                },
            },
        )
        .await
    })
    .await
    .unwrap();
    let final_order: Order<Cad, i64> = transaction(&mut db, async |tx| load(tx, order2, Cad).await)
        .await
        .unwrap();
    assert_eq!(final_order.net_captured(), cad(8_500));
}

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn request_authorize_locks_order_snapshots_terms_and_checks_replay_and_conflict() {
    use baskrel_orders::payments::Attempt;
    use baskrel_orders_postgres::{request_authorize, request_capture_from_authorization};
    use baskrel_payments::gateway::GatewayOutcome;
    use baskrel_payments::{OverCapturePolicy, ProviderReference};
    use baskrel_payments_postgres as pay;

    let mut db = connect().await;
    pay::migrate(&mut db).await.unwrap();

    let product_quote = |line_id: u64, minor: i64| {
        quote(
            &[Line {
                id: line_id,
                kind: Kind::Product {
                    unit_price: cad(minor).per(1),
                    quantity: qty(1_000),
                    eligible: false,
                },
                treatment: Treatment::ZeroRated,
            }],
            Promotion::None,
            RoundAt::Line,
        )
        .unwrap()
    };

    // Non-existent order returns Error::Invalid without reserving identities.
    let missing = transaction(&mut db, async |tx| {
        request_authorize::<Cad, i64>(
            tx,
            94399,
            Cad,
            9439901,
            "store-a",
            cad(5_000),
            "ord-94399",
            100,
            10_000,
        )
        .await
    })
    .await;
    assert!(matches!(missing, Err(Error::Invalid)));
    let leaked: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM baskrel_payments.identities WHERE payment_id = $1::text::numeric)",
    )
    .bind("9439901")
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert!(!leaked, "missing order must not reserve identity");

    // Fresh order after an Add revision snapshots raised gross (12_000) and order_revision (1).
    let order_id = 94301;
    let op_id = 9430101u64;
    let initial = Order::new(product_quote(1, 10_000), stamp(10)).unwrap();
    transaction(&mut db, async |tx| {
        accept(
            tx,
            order_id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &initial,
        )
        .await?;
        apply(
            tx,
            order_id,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::Add {
                    quote: Box::new(product_quote(2, 2_000)),
                    replace: None,
                    reason: Reason::CustomerRequest,
                },
            },
        )
        .await?;
        let inserted = request_authorize::<Cad, i64>(
            tx,
            order_id,
            Cad,
            op_id,
            "store-a",
            cad(10_000),
            "ord-94301",
            100,
            10_000,
        )
        .await?;
        assert!(inserted);
        let stored: (Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT order_gross_minor, order_revision
             FROM baskrel_payments.authorization_operations
             WHERE operation_id = $1::text::numeric",
        )
        .bind(op_id.to_string())
        .fetch_one(&mut **tx)
        .await?;
        assert_eq!(stored, (Some(12_000), Some(1)));

        // Exact retry returns Ok(false).
        let replayed = request_authorize::<Cad, i64>(
            tx,
            order_id,
            Cad,
            op_id,
            "store-a",
            cad(10_000),
            "ord-94301",
            100,
            10_000,
        )
        .await?;
        assert!(!replayed);

        // Mismatched amount, provider_order_id, and expires_ms fail Conflict.
        for (amt, prov_id, exp) in [
            (cad(10_001), "ord-94301", 10_000),
            (cad(10_000), "ord-94301-other", 10_000),
            (cad(10_000), "ord-94301", 10_001),
        ] {
            let err = request_authorize::<Cad, i64>(
                tx, order_id, Cad, op_id, "store-a", amt, prov_id, 100, exp,
            )
            .await;
            assert!(matches!(err, Err(Error::Payment(pay::Error::Conflict))));
        }

        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Resolve the authorization, then add another revision so replay sees changed gross/revision.
    let auth = transaction(&mut db, async |tx| {
        pay::resolve_authorize(
            tx,
            op_id,
            "CAD",
            Cad,
            &GatewayOutcome::Approved {
                provider_ref: ProviderReference::new("ord-94301", "txn-9430101").unwrap(),
                occurred_ms: 120,
            },
        )
        .await
        .map_err(Error::Payment)?
        .ok_or(Error::Invalid)
    })
    .await
    .unwrap();
    assert_eq!(auth.authorized_order_gross, cad(12_000));
    assert_eq!(auth.authorized_order_revision, 1);

    let policy = OverCapturePolicy {
        max_over_capture_bps: 1_000,
        max_over_capture_minor: Some(1_500),
    };

    // Over-capture without any order revision after request_authorize fails OverCaptureLimit.
    let no_rev_over = transaction(&mut db, async |tx| {
        request_capture_from_authorization(
            tx,
            order_id,
            Cad,
            op_id,
            policy,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(200),
                action: Action::<Cad, i64>::RequestCapture(Attempt {
                    id: 9430102,
                    account: "store-a".into(),
                    amount: cad(11_000),
                }),
            },
        )
        .await
    })
    .await;
    assert!(matches!(
        no_rev_over,
        Err(Error::Payment(pay::Error::OverCaptureLimit))
    ));

    // After a subsequent Add revision changes gross/revision, replaying op_id fails Conflict.
    let replay_after_add = transaction(&mut db, async |tx| {
        apply(
            tx,
            order_id,
            Cad,
            Command {
                id: 3,
                expected: 1,
                stamp: stamp(210),
                action: Action::Add {
                    quote: Box::new(product_quote(3, 1_000)),
                    replace: None,
                    reason: Reason::CustomerRequest,
                },
            },
        )
        .await?;
        request_authorize::<Cad, i64>(
            tx,
            order_id,
            Cad,
            op_id,
            "store-a",
            cad(10_000),
            "ord-94301",
            100,
            10_000,
        )
        .await
    })
    .await;
    assert!(matches!(
        replay_after_add,
        Err(Error::Payment(pay::Error::Conflict))
    ));

    // Guard specifically against passing post-apply `revision` instead of pre-apply
    // `order.history().len()` in `request_capture_from_authorization`:
    // Order is at revision 1 with gross 12_000 while auth snapshot claims gross 10_000 at rev 1.
    // Pre-apply revision (1) is not > authorized_order_revision (1), so over-capture must fail.
    let order_guard = 94302;
    let auth_guard = 9430201u64;
    let initial_guard = Order::new(product_quote(1, 10_000), stamp(10)).unwrap();
    transaction(&mut db, async |tx| {
        accept(
            tx,
            order_guard,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &initial_guard,
        )
        .await?;
        apply(
            tx,
            order_guard,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::Add {
                    quote: Box::new(product_quote(2, 2_000)),
                    replace: None,
                    reason: Reason::CustomerRequest,
                },
            },
        )
        .await?;
        pay::start_authorize(
            tx,
            order_guard,
            auth_guard,
            "store-a",
            "CAD",
            cad(10_000),
            cad(10_000),
            1,
            "ord-94302",
            100,
            10_000,
        )
        .await
        .map_err(Error::Payment)?;
        pay::resolve_authorize(
            tx,
            auth_guard,
            "CAD",
            Cad,
            &GatewayOutcome::Approved {
                provider_ref: ProviderReference::new("ord-94302", "txn-9430201").unwrap(),
                occurred_ms: 120,
            },
        )
        .await
        .map_err(Error::Payment)?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let stale_rev_over = transaction(&mut db, async |tx| {
        request_capture_from_authorization(
            tx,
            order_guard,
            Cad,
            auth_guard,
            policy,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(200),
                action: Action::<Cad, i64>::RequestCapture(Attempt {
                    id: 9430202,
                    account: "store-a".into(),
                    amount: cad(11_000),
                }),
            },
        )
        .await
    })
    .await;
    assert!(matches!(
        stale_rev_over,
        Err(Error::Payment(pay::Error::OverCaptureLimit))
    ));
}

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn request_refund_seeds_attempt_inquiry_requested_ms_and_expires_on_late_poll() {
    use std::sync::Mutex;

    use baskrel_orders::payments::{Attempt, Outcome, Resolution};
    use baskrel_orders_postgres::reconcile;
    use baskrel_payments::ProviderReference;
    use baskrel_payments::gateway::{
        AuthorizeRequest, CaptureRequest, GatewayError, GatewayOutcome, PaymentGateway,
        RefundRequest, StatusInquiryRequest, StatusResult, VoidRequest,
    };
    use baskrel_payments_postgres::worker::{PaymentInquiryPolicy, poll_pending_attempts};

    struct CountingGateway {
        calls: Mutex<Vec<u64>>,
    }

    impl PaymentGateway<Cad> for CountingGateway {
        async fn authorize(
            &self,
            _request: AuthorizeRequest<Cad>,
        ) -> Result<GatewayOutcome, GatewayError> {
            unreachable!("worker must only call inquire_status")
        }

        async fn capture(
            &self,
            _request: CaptureRequest<Cad>,
        ) -> Result<GatewayOutcome, GatewayError> {
            unreachable!("worker must only call inquire_status")
        }

        async fn void(&self, _request: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
            unreachable!("worker must only call inquire_status")
        }

        async fn refund(
            &self,
            _request: RefundRequest<Cad>,
        ) -> Result<GatewayOutcome, GatewayError> {
            unreachable!("worker must only call inquire_status")
        }

        async fn inquire_status(
            &self,
            request: StatusInquiryRequest<Cad>,
        ) -> Result<StatusResult, GatewayError> {
            self.calls.lock().unwrap().push(request.attempt_id);
            Ok(StatusResult::PendingOrUnknown)
        }
    }

    let mut db = connect().await;
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();

    let order_id = 94401;
    let capture_id = 9440101u64;
    let refund_id = 9440102u64;
    let account = "wave1-refund-seed/shop";
    let accepted = quote(
        &[Line {
            id: 1,
            kind: Kind::Product {
                unit_price: cad(2_000).per(1),
                quantity: qty(1_000),
                eligible: false,
            },
            treatment: Treatment::ZeroRated,
        }],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    let order = Order::new(accepted, stamp(10)).unwrap();
    let capture_attempt = Attempt {
        id: capture_id,
        account: account.into(),
        amount: cad(2_000),
    };
    let refund_attempt = Attempt {
        id: refund_id,
        account: account.into(),
        amount: cad(2_000),
    };

    transaction(&mut db, async |tx| {
        accept(
            tx,
            order_id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        apply(
            tx,
            order_id,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::RequestCapture(capture_attempt.clone()),
            },
        )
        .await?;
        reconcile::<Cad, i64>(
            tx,
            order_id,
            2,
            stamp(30),
            Resolution {
                attempt: capture_attempt,
                occurred_ms: 30,
                outcome: Outcome::Captured {
                    reference: ProviderReference::new("ord-94401", "cap-9440101")
                        .unwrap()
                        .encode(),
                },
            },
        )
        .await?;
        apply(
            tx,
            order_id,
            Cad,
            Command {
                id: 3,
                expected: 2,
                stamp: stamp(40),
                action: Action::<Cad, i64>::Cancel(Reason::CustomerRequest),
            },
        )
        .await?;
        apply(
            tx,
            order_id,
            Cad,
            Command {
                id: 4,
                expected: 3,
                stamp: stamp(1_000),
                action: Action::<Cad, i64>::RequestRefund {
                    capture_id,
                    attempt: refund_attempt,
                },
            },
        )
        .await
    })
    .await
    .unwrap();

    let seeded_before: Option<(i64, i32)> = sqlx::query_as(
        "SELECT requested_ms, inquiry_attempts
         FROM baskrel_payments.attempt_inquiries
         WHERE payment_id = $1::text::numeric",
    )
    .bind(refund_id.to_string())
    .fetch_optional(&mut db)
    .await
    .unwrap();

    let gateway = CountingGateway {
        calls: Mutex::new(Vec::new()),
    };
    let (candidates, report) = poll_pending_attempts(
        &mut db,
        &gateway,
        account,
        "CAD",
        Cad,
        121_001,
        PaymentInquiryPolicy::moneris_default(),
    )
    .await
    .unwrap();

    let after: Option<(i64, i32)> = sqlx::query_as(
        "SELECT requested_ms, inquiry_attempts
         FROM baskrel_payments.attempt_inquiries
         WHERE payment_id = $1::text::numeric",
    )
    .bind(refund_id.to_string())
    .fetch_optional(&mut db)
    .await
    .unwrap();
    let calls = gateway.calls.lock().unwrap().clone();

    assert_eq!(
        (
            seeded_before,
            after,
            calls,
            candidates.len(),
            report.errors,
            report.escalated,
        ),
        (
            Some((1_000, 0)),
            Some((1_000, 0)),
            Vec::<u64>::new(),
            0,
            1,
            vec![refund_id],
        )
    );
}

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn request_authorize_rejects_terminal_orders_and_preserves_existing_conflict() {
    use baskrel_orders::payments::{Kind as Tender, Payment};
    use baskrel_orders_postgres::request_authorize;
    use baskrel_payments_postgres as pay;

    let mut db = connect().await;
    pay::migrate(&mut db).await.unwrap();
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");

    let product_quote = |line_id: u64, minor: i64| {
        quote(
            &[Line {
                id: line_id,
                kind: Kind::Product {
                    unit_price: cad(minor).per(1),
                    quantity: qty(1_000),
                    eligible: false,
                },
                treatment: Treatment::ZeroRated,
            }],
            Promotion::None,
            RoundAt::Line,
        )
        .unwrap()
    };

    async fn assert_no_auth_rows(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, id: u64) {
        let has_identity: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM baskrel_payments.identities WHERE payment_id = $1::text::numeric)",
        )
        .bind(id.to_string())
        .fetch_one(&mut **tx)
        .await
        .unwrap();
        let has_op: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM baskrel_payments.authorization_operations WHERE operation_id = $1::text::numeric)",
        )
        .bind(id.to_string())
        .fetch_one(&mut **tx)
        .await
        .unwrap();
        assert!(!has_identity, "unexpected identity persisted for {id}");
        assert!(!has_op, "unexpected operation persisted for {id}");
    }

    // Fresh request_authorize on a Cancelled order fails with Error::Order(State).
    let cancelled_order = 94310;
    let cancelled_op = 9431001u64;
    let initial = Order::new(product_quote(1, 5_000), stamp(10)).unwrap();
    transaction(&mut db, async |tx| {
        accept(
            tx,
            cancelled_order,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &initial,
        )
        .await?;
        apply(
            tx,
            cancelled_order,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Cancel(Reason::CustomerRequest),
            },
        )
        .await
    })
    .await
    .unwrap();
    let cancelled_err = transaction(&mut db, async |tx| {
        let res = request_authorize::<Cad, i64>(
            tx,
            cancelled_order,
            Cad,
            cancelled_op,
            "store-a",
            cad(5_000),
            "ord-94310",
            100,
            10_000,
        )
        .await;
        assert!(matches!(
            res,
            Err(Error::Order(baskrel_orders::Error::State))
        ));
        assert_no_auth_rows(tx, cancelled_op).await;
        res
    })
    .await;
    assert!(matches!(
        cancelled_err,
        Err(Error::Order(baskrel_orders::Error::State))
    ));

    // Cancellation-before-lock race: locker cancels and holds the order lock until
    // request_authorize starts waiting, then commits before request_authorize reads state.
    let race_order = 94311;
    let race_op = 9431101u64;
    transaction(&mut db, async |tx| {
        accept(
            tx,
            race_order,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &initial,
        )
        .await
    })
    .await
    .unwrap();
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let locker_url = url.clone();
    let locker = tokio::spawn(async move {
        let mut lock_db = PgConnection::connect(&locker_url).await.unwrap();
        let mut tx = lock_db.begin().await.unwrap();
        apply(
            &mut tx,
            race_order,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Cancel(Reason::CustomerRequest),
            },
        )
        .await
        .unwrap();
        let _ = ready_tx.send(());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        tx.commit().await.unwrap();
        lock_db.close().await.unwrap();
    });
    ready_rx.await.unwrap();
    let race_err = transaction(&mut db, async |tx| {
        let res = request_authorize::<Cad, i64>(
            tx,
            race_order,
            Cad,
            race_op,
            "store-a",
            cad(5_000),
            "ord-94311",
            100,
            10_000,
        )
        .await;
        assert!(matches!(
            res,
            Err(Error::Order(baskrel_orders::Error::State))
        ));
        assert_no_auth_rows(tx, race_op).await;
        res
    })
    .await;
    locker.await.unwrap();
    assert!(matches!(
        race_err,
        Err(Error::Order(baskrel_orders::Error::State))
    ));

    // Fresh request_authorize on a Completed order fails with Error::Order(State).
    let completed_order = 94312;
    let completed_op = 9431201u64;
    let gross = initial.totals().gross;
    transaction(&mut db, async |tx| {
        accept(
            tx,
            completed_order,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &initial,
        )
        .await?;
        apply(
            tx,
            completed_order,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Payment(Payment {
                    id: 9431299,
                    kind: Tender::Capture,
                    amount: gross,
                }),
            },
        )
        .await?;
        apply(
            tx,
            completed_order,
            Cad,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await
    })
    .await
    .unwrap();
    let completed_err = transaction(&mut db, async |tx| {
        let res = request_authorize::<Cad, i64>(
            tx,
            completed_order,
            Cad,
            completed_op,
            "store-a",
            cad(5_000),
            "ord-94312",
            100,
            10_000,
        )
        .await;
        assert!(matches!(
            res,
            Err(Error::Order(baskrel_orders::Error::State))
        ));
        assert_no_auth_rows(tx, completed_op).await;
        res
    })
    .await;
    assert!(matches!(
        completed_err,
        Err(Error::Order(baskrel_orders::Error::State))
    ));

    // Replaying an already-existing operation_id after cancel preserves Error::Payment(Conflict).
    let existing_order = 94313;
    let existing_op = 9431301u64;
    let replay_err = transaction(&mut db, async |tx| {
        accept(
            tx,
            existing_order,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &initial,
        )
        .await?;
        let inserted = request_authorize::<Cad, i64>(
            tx,
            existing_order,
            Cad,
            existing_op,
            "store-a",
            cad(5_000),
            "ord-94313",
            100,
            10_000,
        )
        .await?;
        assert!(inserted);
        apply(
            tx,
            existing_order,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Cancel(Reason::CustomerRequest),
            },
        )
        .await?;
        request_authorize::<Cad, i64>(
            tx,
            existing_order,
            Cad,
            existing_op,
            "store-a",
            cad(5_000),
            "ord-94313",
            100,
            10_000,
        )
        .await
    })
    .await;
    assert!(matches!(
        replay_err,
        Err(Error::Payment(pay::Error::Conflict))
    ));
}
