use super::*;
use baskrel_cart::grouped_basket::ReturnTarget::*;
use baskrel_checkout_postgres::grouped as web;
use baskrel_pos_postgres::checkout::grouped::{Adjustment, Effect, adjust};
use grouped_case::Cad;
#[path = "../../../baskrel-checkout-postgres/tests/grouped/seed.rs"]
mod seed;
fn scenario(location: i64, seed: Option<u32>) -> orders::grouped::Sale {
    use baskrel_cart::grouped_basket::OwnedTreatment;
    use baskrel_catalog::bundle::*;
    let mut input = grouped_case::sale(location, 2);
    let Some(seed) = seed else { return input };
    let price = i64::from(seed % 50) * 2 + 101;
    input.remaining[0].1 = 5000;
    use baskrel_cart::grouped::{Discount, DiscountScope};

    input.definitions[0].pricing = GroupedPricing::Fixed {
        minor: price,
        currency: *b"CAD",
    };
    let mut second = grouped_case::sale(location, 3).items.remove(0);
    second.id = 2;
    input.items.push(second);
    let mut child = input.definitions[0].clone();
    child.parent_variant_id = 5;
    child.pricing = GroupedPricing::Dynamic;
    child.max_slots = 2;
    child.groups[0].max_slots = 2;
    for choice in &mut child.groups[0].choices {
        choice.max_count = 2;
    }
    input.definitions[0].groups[0].choices = vec![GroupedChoice {
        variant_id: 5,
        max_count: 1,
        target: ChoiceTarget::Grouped,
    }];
    input.definitions[0].return_policy = GroupedReturnPolicy::Component;
    input.definitions.push(child);
    input.eligible.insert(5);
    for item in &mut input.items {
        let mut nested = item.selection.clone();
        nested.parent_variant_id = 5;
        nested.picks[0].count = 2;
        item.selection.picks[0].variant_id = 5;
        item.selection.picks[0].nested = Some(Box::new(nested));
        let mut t = item.terms.clone();
        t.charges[0].price.minor = price;
        t.revisions.push((5, 1));
        t.allocations.push(baskrel_cart::grouped::FixedAllocation {
            path: vec![],
            weights: vec![baskrel_cart::grouped::LeafWeight {
                path: vec![0, 0],
                weight: 1,
            }],
        });
        t.discounts.push(Discount {
            id: 8,
            scope: DiscountScope::Parent(vec![]),
            basis_points: 5000,
            allow_stack: false,
        });
        t.offer_revisions.push((8, 2));
        t.charges[0].treatment = OwnedTreatment::Taxable(vec![baskrel_tax::Rate {
            revision_id: 4,
            code: Some("GST".into()),
            ppm: 100000,
            compound: false,
        }]);
        item.terms = t;
    }
    input
}

#[path = "../../../baskrel-checkout-postgres/examples/grouped_checkout/case.rs"]
mod grouped_case;

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn mixed_sale_and_generated_parity() {
    let mut seed = 1652027u32;
    for index in 0..4 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        eprintln!("seed 1652027 case {index}: {seed}");
        compare(998001 + index, (index != 0).then_some(seed)).await;
    }
}
async fn compare(location: i64, seed: Option<u32>) {
    let mut db = connect_all().await;
    let store = location as u64;
    let register_id = location as u64;

    let variant = 4_i64;
    let session_id = location as u64;
    let cfg = RegisterConfig {
        store,
        register_id,
        location_id: location,
        code: "GP-REG-1".into(),
        label: "Read Model Register".into(),
        currency: *b"CAD",
    };
    let catalog = tender_catalog();
    let coupons = FakeCouponUsage::default();
    let gift_cards = FakeGiftCards::default();
    let t0 = db_now_ms(&mut db).await;
    let stock_exp = t0 + 600_000;

    sqlx::query(
        "INSERT INTO baskrel_inventory.balances(location_id, variant_id, on_hand) VALUES ($1, $2, 10000)",
    )
    .bind(location)
    .bind(variant)
    .execute(&mut db)
    .await
    .unwrap();

    transaction(&mut db, async |tx| {
        register_device(tx, &cfg).await?;
        open_session(
            tx,
            &OpenSessionRequest {
                session_id,
                config: &cfg,
                actor: 7,
                at_ms: t0,
                local_day: "2026-12-30",
                opening_float_minor: None,
                request_key: "gp-open-1",
            },
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let sale = scenario(location, seed);
    let s1_stamp = Stamp {
        actor: 7,
        at_ms: t0,
    };
    let ord1 = sale.order(grouped_case::Cad, s1_stamp).unwrap();
    let e1 = [TenderSplitEntry {
        tender_code: "cash".into(),
        amount_minor: ord1.totals().gross.minor,
        external_ref: None,
        gift_card_digest: None,
        payment_id: store * 10,
    }];

    let request = format!("gp-sale-{store}");
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Attempt {
        Fresh,
        Denied,
        Stale,
        Rollback,
        Replay,
        Swap,
        Underpaid,
        Rounded,
        WebKey,
    }
    use Attempt::*;
    let submit = async |db: &mut PgConnection, who: u64, attempt: Attempt| {
        transaction(db, async |tx| {
            let mut entries = e1.clone();
            if attempt == Underpaid {
                entries[0].amount_minor -= 1;
            }
            let mut reviewed = sale.clone();
            if attempt == Swap {
                reviewed.items[0].selection.picks[0].variant_id = 3;
            }
            let permission = if attempt == Denied {
                PosPermission::LookupItem
            } else {
                PosPermission::Checkout
            };
            let result = baskrel_pos_postgres::checkout::commit_grouped_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id,
                    session_id,
                    basket_id: None,
                    expected_basket_revision: None,
                    order_id: location,
                    order_number: None,
                    order: &ord1,
                    line_metadata: &[],
                    channel: "pos",
                    stock_lines: &[],
                    bundle_lines: &[],
                    stock_expires_ms: stock_exp,
                    shortfall_overrides: &[],
                    coupon: None,
                    coupon_rule: None,
                    tier_purchase: None,
                    entries: &entries,
                    catalog: &catalog,
                    rounding: if attempt == Rounded {
                        CashRoundingPolicy::NearestIncrement { increment_minor: 5 }
                    } else {
                        CashRoundingPolicy::Exact
                    },
                    base_command_id: 1,
                    stamp: s1_stamp,
                    request_key: if attempt == WebKey {
                        "web:998001"
                    } else {
                        &request
                    },
                },
                &coupons,
                &gift_cards,
                &DenyAllBundles,
                &reviewed,
                cashier(store, who, permission),
                async |_| {
                    assert!(!matches!(attempt, Replay | Swap));
                    let mut live = scenario(location, seed);
                    if attempt == Stale {
                        live.loose[0].unit_price.minor += 1;
                    }
                    Ok(live)
                },
            )
            .await?;
            if attempt == Rollback {
                return Err(Error::Stale);
            }
            Ok(result)
        })
        .await
    };
    assert!(submit(&mut db, store + 1, Fresh).await.is_err());
    assert!(matches!(
        submit(&mut db, store, Stale).await,
        Err(Error::Stale)
    ));
    assert!(
        submit(&mut db, store, Fresh).await.is_err(),
        "operator has not started a shift"
    );
    transaction(&mut db, async |tx| {
        record_shift_start(
            tx,
            store,
            &OperatorShift {
                store,
                register_id,
                session_id,
                operator_person: 7,
                started_at_ms: t0,
                ended_at_ms: None,
            },
            "grouped-shift",
        )
        .await
    })
    .await
    .unwrap();
    for attempt in [Denied, Underpaid, Rounded, WebKey] {
        assert!(submit(&mut db, store, attempt).await.is_err());
    }
    assert!(matches!(
        submit(&mut db, store, Rollback).await,
        Err(Error::Stale)
    ));
    let key = StockKey { location, variant };
    let available = async |db: &mut PgConnection| {
        stock::availability(db, "pos", &[key]).await.unwrap()[&key]
            .on_hand
            .thousandths
    };
    assert_eq!(available(&mut db).await, 10000);
    let mut other = connect_all().await;
    let (a, b) = tokio::join!(
        submit(&mut db, store, Fresh),
        submit(&mut other, store, Fresh)
    );
    assert_ne!(a.unwrap().replayed, b.unwrap().replayed);
    assert!(submit(&mut db, store, Replay).await.unwrap().replayed);
    if seed.is_none() {
        assert!(submit(&mut db, store, Swap).await.is_err());
    }
    let sold = if seed.is_some() { 5000 } else { 2000 };
    assert_eq!(available(&mut db).await, 10000 - sold);
    use baskrel_pos_postgres::receipts::{Choice, Request, prepare};
    for first in [true, false] {
        let delivery = transaction(&mut db, async |tx| {
            prepare(
                tx,
                cashier(store, store, PosPermission::Checkout),
                Request::Once(
                    Choice {
                        print: true,
                        email: false,
                    },
                    None,
                ),
            )
            .await
        })
        .await
        .unwrap();
        assert_eq!(delivery.is_some(), first);
    }
    let web_id = location + 1000;
    baskrel_catalog_postgres::migrate(&mut db).await.unwrap();
    baskrel_checkout_postgres::migrate(&mut db).await.unwrap();
    seed::seed_product_and_variants(&mut db, store).await;
    let web_cmd = web::Command {
        id: web_id,
        meta: orders::OrderMeta::for_store(store),
        stamp: s1_stamp,
        sale: sale.clone(),
        expires_ms: stock_exp,
        terms_revision: 1,
    };
    let mut tx = db.begin().await.unwrap();
    for d in sale.definitions.iter().rev() {
        baskrel_catalog_postgres::upsert_grouped(&mut tx, store, d, true, None, 7, t0)
            .await
            .unwrap();
    }
    for replay in [false, true] {
        let w = web::checkout(&mut tx, Cad, &web_cmd, async |_| {
            assert!(!replay);
            Ok((scenario(location, seed), 1))
        })
        .await
        .unwrap();
        assert_eq!(w.replayed, replay);
    }
    let web_key = format!("web:{web_id}");
    stock::transition(&mut tx, &web_key, baskrel_inventory::Action::Capture)
        .await
        .unwrap();
    use baskrel_orders::{
        Action,
        payments::{Kind, Payment},
    };
    for (expected, action) in [
        Action::<_, i64>::Payment(Payment {
            id: store * 10 + 1,
            kind: Kind::Capture,
            amount: ord1.totals().gross,
        }),
        Action::Complete,
    ]
    .into_iter()
    .enumerate()
    {
        orders::apply(
            &mut tx,
            web_id,
            Cad,
            orders::Command {
                id: expected as i64 + 1,
                expected,
                stamp: s1_stamp,
                action,
            },
        )
        .await
        .unwrap();
    }
    let history = orders::grouped::grouped_history(&mut tx, location, Cad)
        .await
        .unwrap()
        .unwrap();
    let website = orders::grouped::grouped_history(&mut tx, web_id, Cad)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(history.sale, website.sale);
    assert_eq!(history.financial_ids, website.financial_ids);
    assert_eq!(
        serde_json::to_value(&history.receipt.grouped).unwrap(),
        serde_json::to_value(&website.receipt.grouped).unwrap()
    );
    let original = orders::load::<_, i64>(&mut tx, location, Cad)
        .await
        .unwrap();
    let online = orders::load::<_, i64>(&mut tx, web_id, Cad).await.unwrap();
    assert_eq!(original.original(), online.original());
    if seed.is_some() {
        assert!(original.original().totals.discount.minor > 0 && original.totals().tax.minor > 0);
    }
    assert_eq!(
        stock::reservation_snapshot(&mut tx, &request)
            .await
            .unwrap(),
        stock::reservation_snapshot(&mut tx, &web_key)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert_eq!(available(&mut db).await, 10000 - 2 * sold);
    let targets = if let Some(seed) = seed {
        let line = 1 + u64::from(seed & 1);
        vec![
            Part {
                line,
                unit: 0,
                path: vec![0, 0],
                occurrence: vec![0, (seed >> 1) & 1],
            },
            Unit { line, unit: 0 },
            Line(3 - line),
        ]
    } else {
        vec![Line(1)]
    };
    let mut returned = vec![];
    let mut total = 0;
    let mut restored = 0;
    let execute = async |db: &mut PgConnection, a: &Adjustment| {
        transaction(db, async |tx| {
            adjust(tx, Cad, mint_permit(store, 7, a.clone()), &catalog).await
        })
        .await
    };
    for (i, target) in targets.into_iter().enumerate() {
        let plan = history.receipt.credit(&returned, &target).unwrap();
        let amount = plan
            .shares
            .iter()
            .map(|s| s.allocation.original.gross.minor)
            .sum::<i64>();
        total += amount;
        let quantity = if i == 2 { 2000 } else { 1000 };
        restored += quantity;
        let cmd = orders::GroupedReturn {
            id: 30 + i as i64,
            expected: 2 + i,
            stamp: s1_stamp,
            target: target.clone(),
            stock_revision: i as i64,
            disposition: ReturnDisposition::Restock,
            received: vec![(key, quantity, 901 + i as i64)],
        };
        let credit = Adjustment {
            store,
            register_id,
            session_id,
            order_id: location,
            currency: *b"CAD",
            amount_minor: amount,
            effect: Effect::Credit(cmd.clone()),
        };
        let unrelated = Adjustment {
            order_id: web_id,
            ..credit.clone()
        };
        assert!(execute(&mut db, &unrelated).await.is_err());
        let mut missing = cmd.clone();
        missing.received[0].1 -= 1;
        assert!(
            execute(
                &mut db,
                &Adjustment {
                    effect: Effect::Credit(missing),
                    ..credit.clone()
                }
            )
            .await
            .is_err()
        );
        let wrong = Adjustment {
            amount_minor: amount + 1,
            ..credit.clone()
        };
        assert!(execute(&mut db, &wrong).await.is_err());
        for replay in [false, true] {
            assert_eq!(execute(&mut db, &credit).await.unwrap().replayed, replay);
        }
        assert_eq!(
            available(&mut db).await,
            10000 - 2 * sold + 2 * restored - quantity
        );
        let mut tx = db.begin().await.unwrap();
        for replay in [false, true] {
            assert_eq!(
                orders::return_grouped(&mut tx, web_id, Cad, &cmd)
                    .await
                    .unwrap()
                    .replayed,
                replay
            );
        }
        let counter = orders::load::<_, i64>(&mut tx, location, Cad)
            .await
            .unwrap();
        let online = orders::load::<_, i64>(&mut tx, web_id, Cad).await.unwrap();
        assert_eq!(counter.totals(), online.totals());
        assert_eq!(counter.balance(), online.balance());
        assert_eq!(counter.grouped_returns(), online.grouped_returns());
        assert_eq!(
            counter.balance(),
            OrderBalance::Refund(baskrel_values::Money::from_minor(total, Cad))
        );
        tx.commit().await.unwrap();
        returned.push(target);
    }
    assert_eq!(available(&mut db).await, 8000);
    assert_eq!(total, ord1.totals().gross.minor - 50);
    let refund = Adjustment {
        store,
        register_id,
        session_id,
        order_id: location,
        currency: *b"CAD",
        amount_minor: total,
        effect: Effect::Refund {
            id: 55,
            expected: 2 + returned.len(),
            stamp: s1_stamp,
            capture: store * 10,
            payment: store * 10 + 2,
            tender: "cash".into(),
        },
    };
    assert!(
        execute(
            &mut db,
            &Adjustment {
                amount_minor: total + 1,
                ..refund.clone()
            }
        )
        .await
        .is_err()
    );
    let mut unrelated = refund.clone();
    if let Effect::Refund { capture, .. } = &mut unrelated.effect {
        *capture += 1;
    }
    assert!(execute(&mut db, &unrelated).await.is_err());
    for replay in [false, true] {
        assert_eq!(execute(&mut db, &refund).await.unwrap().replayed, replay);
    }
    let mut tx = db.begin().await.unwrap();
    let session = load_session(&mut tx, store, session_id).await.unwrap();
    assert_eq!(session.cash_refunds_minor(), total);
    assert_eq!(session.cash_sales_minor(), total + 50);
    assert_eq!(
        orders::load::<_, i64>(&mut tx, location, Cad)
            .await
            .unwrap()
            .balance(),
        OrderBalance::Settled
    );
    tx.commit().await.unwrap();
    transaction(&mut db, async |tx| {
        record_shift_end(tx, store, store, t0 + 1).await
    })
    .await
    .unwrap();
    assert!(submit(&mut db, store, Replay).await.unwrap().replayed);
    assert!(execute(&mut db, &refund).await.unwrap().replayed);
}
