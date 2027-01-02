use baskrel_cart::grouped_basket::{AcceptedTerms, ChargeInput, GroupedItem, OwnedTreatment};
use baskrel_catalog::bundle::*;
use baskrel_orders::Stamp;
use baskrel_orders_postgres::{Currency, Error, OrderMeta, accept, grouped::*};
use baskrel_tax::RoundAt;
use baskrel_values::Money;
use sqlx::{Connection, PgConnection};

fn terms(price: i64) -> AcceptedTerms {
    AcceptedTerms {
        revisions: vec![(1, 1)],
        charges: vec![ChargeInput {
            path: vec![],
            price: Money::from_minor(price, *b"CAD"),
            quantity_thousandths: 1000,
            treatment: OwnedTreatment::ZeroRated,
            offer_revision: Some((10, 1)),
        }],
        discounts: vec![],
        offer_revisions: vec![],
        allocations: vec![],
        rounding: RoundAt::Line,
        confirmed_discount: None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cad;
impl Currency for Cad {
    fn code(self) -> &'static str {
        "CAD"
    }
}
async fn db() -> PgConnection {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    baskrel_orders_postgres::migrate(&mut db).await.unwrap();
    db
}

fn sale(pick: i64) -> Sale {
    let definitions = vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Fixed {
            minor: 100,
            currency: *b"CAD",
        },
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 1,
            max_slots: 1,
            choices: [2, 3]
                .into_iter()
                .map(|variant_id| GroupedChoice {
                    variant_id,
                    max_count: 1,
                    target: ChoiceTarget::Physical {
                        location_id: 1,
                        stock_variant_id: 4,
                        quantity_thousandths: 1000,
                    },
                })
                .collect(),
        }],
    }];
    let selection = |variant_id| GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id,
            count: 1,
            nested: None,
        }],
    };
    Sale {
        definitions,
        items: vec![GroupedItem {
            id: 1,
            selection: selection(pick),
            units: 1,
            terms: terms(100),
        }],
        loose: vec![],
        sharing: vec![],
        eligible: [1, 2, 3].into(),
        remaining: vec![((1, 4), 5000)],
    }
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn accepted_recipe_survives_reload() {
    let mut db = db().await;
    let mut tx = db.begin().await.unwrap();
    let input = sale(2);
    let order = input
        .order(
            Cad,
            Stamp {
                actor: 1,
                at_ms: 10,
            },
        )
        .unwrap();
    assert!(
        accept_grouped(
            &mut tx,
            164001,
            &OrderMeta::for_store(1),
            &order,
            &input,
            None
        )
        .await
        .unwrap()
    );
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let saved = grouped_history(&mut tx, 164001, Cad)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.sale, input);
    assert_eq!(saved.receipt.grouped[0].1.selection.picks[0].variant_id, 2);
    assert_eq!(order.original().lines[0].assessment.net.minor, 100);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn retries_bind_the_recipe_even_with_equal_demand_and_money() {
    let mut db = db().await;
    let meta = OrderMeta::for_store(1);
    let mut catalog = sale(2);
    let input = catalog.clone();
    let order = input
        .order(
            Cad,
            Stamp {
                actor: 1,
                at_ms: 10,
            },
        )
        .unwrap();
    let id = 164002;
    let mut tx = db.begin().await.unwrap();
    assert!(
        accept_grouped(&mut tx, id, &meta, &order, &input, None)
            .await
            .unwrap()
    );
    tx.rollback().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    assert!(grouped_history(&mut tx, id, Cad).await.unwrap().is_none());
    assert!(
        accept_grouped(&mut tx, id, &meta, &order, &input, None)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    catalog.definitions.clear();
    assert!(catalog.receipt().is_err());
    let mut tx = db.begin().await.unwrap();
    let seed = 164u32;
    let mut state = seed;
    for case in 0..24 {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        let pick = 2 + i64::from(state >> 31);
        let attempt = sale(pick);
        assert_eq!(
            attempt.receipt().unwrap().demand,
            input.receipt().unwrap().demand
        );
        let result = accept_grouped(&mut tx, id, &meta, &order, &attempt, None).await;
        assert!(
            matches!((pick, result), (2, Ok(false)) | (3, Err(Error::Conflict))),
            "seed {seed} case {case}, pick {pick}"
        );
        assert_eq!(
            grouped_history(&mut tx, id, Cad)
                .await
                .unwrap()
                .unwrap()
                .sale,
            input
        );
    }
    assert!(matches!(
        accept(&mut tx, id, &meta, &order).await,
        Err(Error::Conflict)
    ));
    for field in 0..6 {
        let mut changed = input.clone();
        match field {
            0 => changed.items[0].terms.revisions[0].1 += 1,
            1 => changed.items[0].terms.charges[0].offer_revision = Some((10, 7)),
            2 => changed.definitions[0].return_policy = GroupedReturnPolicy::WholeUnit,
            3 => changed.remaining[0].1 -= 1,
            4 => {
                changed.eligible.remove(&3);
            }
            _ => {
                let ChoiceTarget::Physical {
                    stock_variant_id, ..
                } = &mut changed.definitions[0].groups[0].choices[0].target
                else {
                    unreachable!()
                };
                *stock_variant_id = 9;
                changed.remaining[0].0 = (1, 9);
            }
        }
        assert!(
            matches!(
                accept_grouped(&mut tx, id, &meta, &order, &changed, None).await,
                Err(Error::Conflict)
            ),
            "changed field {field}"
        );
    }
    assert_eq!(
        grouped_history(&mut tx, id, Cad)
            .await
            .unwrap()
            .unwrap()
            .sale,
        input
    );
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn wrong_quote_rejected_and_legacy_cannot_gain_evidence() {
    let mut db = db().await;
    let mut tx = db.begin().await.unwrap();
    let meta = OrderMeta::for_store(1);
    let input = sale(2);
    let stamp = Stamp {
        actor: 1,
        at_ms: 10,
    };
    let order = input.order(Cad, stamp).unwrap();
    let mut bad = order.original().clone();
    bad.totals.gross.minor += 1;
    bad.totals.net.minor += 1;
    bad.totals.merchandise.minor += 1;
    bad.lines[0].assessment.net.minor += 1;
    bad.lines[0].assessment.gross.minor += 1;
    let wrong = baskrel_orders::Order::new(bad, stamp).unwrap();
    assert!(matches!(
        accept_grouped(&mut tx, 164003, &meta, &wrong, &input, None).await,
        Err(Error::Invalid)
    ));
    assert!(accept(&mut tx, 164003, &meta, &order).await.unwrap());
    assert!(matches!(
        accept_grouped(&mut tx, 164003, &meta, &order, &input, None).await,
        Err(Error::Conflict)
    ));
    assert!(
        grouped_history(&mut tx, 164003, Cad)
            .await
            .unwrap()
            .is_none()
    );
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn shared_discount_and_tax_residuals_reload() {
    let mut db = db().await;
    let meta = OrderMeta::for_store(1);
    let seed = 1641u32;
    for case in 0..8 {
        let mut tx = db.begin().await.unwrap();
        let price = i64::from((seed + case * 12) % 80) * 2 + 1;
        let mut input = discounted_pair(price);
        let stamp = Stamp {
            actor: 1,
            at_ms: 10,
        };
        let separate = input.order(Cad, stamp).unwrap();
        assert_eq!(separate.original().lines.len(), 2);
        input.sharing = vec![vec![1, 2]];
        let order = input
            .order(Cad, stamp)
            .unwrap_or_else(|e| panic!("seed {seed}, case {case}: {e:?}"));
        let q = order.original();
        assert_eq!(q.lines.len(), 1);
        assert_eq!(q.totals.net.minor, price);
        assert_eq!(q.totals.discount.minor, price);
        assert_eq!(q.totals.tax.minor, (price + 5) / 10);
        let id = 164010 + i64::from(case);
        accept_grouped(&mut tx, id, &meta, &order, &input, Some(7))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = db.begin().await.unwrap();
        let h = grouped_history(&mut tx, id, Cad).await.unwrap().unwrap();
        assert_eq!(h.sale, input);
        let u = &h.receipt.shared[0].units;
        assert_eq!(u.len(), 2);
        use baskrel_cart::grouped_basket::ReturnTarget;
        let part = ReturnTarget::Part {
            line: 2,
            unit: 0,
            path: vec![0, 0],
            occurrence: vec![0, 1],
        };
        let credit = h.receipt.credit(&[], &part).unwrap();
        assert_eq!(credit.goods[&(1, 4)], 1000);
        assert_eq!(credit.shares.len(), 1);
        assert_eq!(credit.shares[0].allocation.original.net.minor, price / 4);
        assert!(
            h.receipt
                .credit(std::slice::from_ref(&part), &part)
                .is_err()
        );
        let rest = h.receipt.credit(&[part], &ReturnTarget::Line(2)).unwrap();
        assert_eq!(rest.goods[&(1, 4)], 1000);
        assert_eq!(rest.shares[0].quantity, 1000);
        for unit in u {
            let d = unit.charge.quoted.discount.minor;
            assert_eq!(
                unit.allocations
                    .iter()
                    .map(|a| a.discount.minor)
                    .collect::<Vec<_>>(),
                [(d + 1) / 2, d / 2]
            );
            let mut sums = [0; 4];
            for a in &unit.allocations {
                for (sum, v) in sums.iter_mut().zip([
                    a.discount.minor,
                    a.original.net.minor,
                    a.original.tax.minor,
                    a.original.gross.minor,
                ]) {
                    assert!(v >= 0);
                    *sum += v;
                }
            }
            assert_eq!(
                sums,
                [
                    d,
                    unit.assessment.net.minor,
                    unit.assessment.tax.minor,
                    unit.assessment.gross.minor
                ]
            );
        }
        assert_eq!(
            u.iter()
                .map(|x| x.charge.quoted.discount.minor)
                .sum::<i64>(),
            price
        );
        assert_eq!(
            u.iter()
                .flat_map(|x| &x.allocations)
                .map(|a| a.original.gross.minor)
                .sum::<i64>(),
            price + (price + 5) / 10
        );
    }
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn ordinary_reductions_cannot_split_a_group() {
    use baskrel_orders::{Action, Reason};
    use baskrel_orders_postgres::{Command, apply};
    let mut db = db().await;
    let mut tx = db.begin().await.unwrap();
    let meta = OrderMeta::for_store(1);
    let input = sale(2);
    let stamp = Stamp {
        actor: 1,
        at_ms: 10,
    };
    let order = input.order(Cad, stamp).unwrap();
    let id = 164004;
    accept_grouped(&mut tx, id, &meta, &order, &input, None)
        .await
        .unwrap();
    let command = Command {
        id: 1,
        expected: 0,
        stamp,
        action: Action::Reduce {
            line_id: 1,
            quantity: baskrel_values::Quantity::from_thousandths(1000, 1i64),
            reason: Reason::CustomerRequest,
        },
    };
    assert!(matches!(
        apply(&mut tx, id, Cad, command).await,
        Err(Error::Invalid)
    ));
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn nested_mixed_receipt_links_contributions_without_counting_loose_goods_twice() {
    use baskrel_cart::grouped_basket::{LooseDemand, LooseItem};
    let mut db = db().await;
    let mut tx = db.begin().await.unwrap();
    let meta = OrderMeta::for_store(1);
    let mut input = sale(2);
    let stamp = Stamp {
        actor: 1,
        at_ms: 10,
    };
    let mut child = input.definitions[0].clone();
    child.parent_variant_id = 5;
    child.pricing = GroupedPricing::Dynamic;
    let root = &mut input.definitions[0];
    root.pricing = GroupedPricing::BasePlus {
        minor: 100,
        currency: *b"CAD",
    };
    root.groups[0].choices = vec![GroupedChoice {
        variant_id: 5,
        max_count: 1,
        target: ChoiceTarget::Grouped,
    }];
    input.definitions.push(child);
    input.eligible.insert(5);
    let item = &mut input.items[0];
    item.id = 10;
    let nested = item.selection.clone();
    item.selection.picks[0].variant_id = 5;
    item.selection.picks[0].nested = Some(Box::new(GroupedSelection {
        parent_variant_id: 5,
        ..nested
    }));
    item.terms.revisions.push((5, 9));
    let mut leaf = item.terms.charges[0].clone();
    leaf.path = vec![0, 0];
    leaf.quantity_thousandths = 500;
    leaf.price.minor = 101;
    leaf.treatment = OwnedTreatment::Taxable(vec![baskrel_tax::Rate {
        revision_id: 6,
        code: Some("VAT".into()),
        ppm: 100000,
        compound: false,
    }]);
    item.terms.charges.push(leaf);
    input.loose.push(LooseItem {
        id: 1,
        demand: LooseDemand {
            variant_id: 2,
            location_id: 1,
            stock_variant_id: 4,
            quantity_thousandths: 1000,
        },
        unit_price: Money::from_minor(10, *b"CAD"),
        treatment: OwnedTreatment::Exempt,
    });
    let order = input.order(Cad, stamp).unwrap();
    let id = 164005;
    accept_grouped(&mut tx, id, &meta, &order, &input, None)
        .await
        .unwrap();
    let history = grouped_history(&mut tx, id, Cad).await.unwrap().unwrap();
    assert_eq!(history.sale, input);
    assert_eq!(history.financial_ids, [2, 3]);
    assert_eq!(history.receipt.demand[&(1, 4)], 2000);
    let q = &history.receipt.grouped[0].1;
    assert_eq!(q.charges[1].path, [0, 0]);
    assert_eq!(q.charges[1].quoted.base.scaled(), 505_000_000_000);
    let summary = baskrel_orders_postgres::get_order_summary(&mut tx, 1, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (summary.net_minor, summary.tax_minor, summary.gross_minor),
        (161, 5, 166)
    );
}
#[test]
fn one_definition_or_offer_cannot_have_two_current_revisions() {
    let mut input = sale(2);
    let mut second = sale(3).items.remove(0);
    second.id = 2;
    input.items.push(second);
    input.items[1].terms.revisions[0].1 = 2;
    assert!(input.receipt().is_err());
    input.items[1].terms.revisions[0].1 = 1;
    input.items[1].terms.charges[0].offer_revision = Some((10, 2));
    assert!(input.receipt().is_err());
}

#[cfg(all(feature = "inventory", feature = "payments"))]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn verified_grouped_returns_replay_and_refund_separately() {
    use baskrel_cart::grouped_basket::ReturnTarget;
    use baskrel_inventory::{Action as Move, ReturnDisposition};
    use baskrel_inventory_postgres::{self as stock, Key};
    use baskrel_orders::{
        Action, Balance,
        payments::{Kind, Payment},
    };
    use baskrel_orders_postgres::{Command, GroupedReturn, apply, load, return_grouped};
    use baskrel_values::Quantity;
    let mut db = db().await;
    stock::migrate(&mut db).await.unwrap();
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let stamp = Stamp {
        actor: 7,
        at_ms: 40,
    };
    let mut tx = db.begin().await.unwrap();
    let id = 165001;
    let input = sale(2);
    let order = input.order(Cad, stamp).unwrap();
    accept_grouped(&mut tx, id, &OrderMeta::for_store(1), &order, &input, None)
        .await
        .unwrap();
    let key = Key {
        location: 1,
        variant: 4,
    };
    let goods = [Quantity::from_thousandths(1000, key)];
    stock::load_opening(&mut tx, &goods).await.unwrap();
    stock::reserve(&mut tx, "web:165001", "web", i64::MAX, &goods)
        .await
        .unwrap();
    let payment = |id, kind| {
        Action::<Cad, i64>::Payment(Payment {
            id,
            kind,
            amount: Money::from_minor(100, Cad),
        })
    };
    for (expected, action) in [payment(165001, Kind::Capture), Action::Complete]
        .into_iter()
        .enumerate()
    {
        apply(
            &mut tx,
            id,
            Cad,
            Command {
                id: expected as i64 + 1,
                expected,
                stamp,
                action,
            },
        )
        .await
        .unwrap();
    }
    let mut cmd = GroupedReturn {
        id: 3,
        expected: 2,
        stamp,
        target: ReturnTarget::Line(1),
        stock_revision: 0,
        disposition: ReturnDisposition::Restock,
        received: vec![(key, 1000, 10)],
    };
    assert!(return_grouped(&mut tx, id, Cad, &cmd).await.is_err());
    stock::transition(&mut tx, "web:165001", Move::Capture)
        .await
        .unwrap();
    cmd.target = ReturnTarget::Unit { line: 1, unit: 0 };
    assert!(return_grouped(&mut tx, id, Cad, &cmd).await.is_err());
    cmd.target = ReturnTarget::Line(1);
    cmd.received[0].1 = 999;
    assert!(return_grouped(&mut tx, id, Cad, &cmd).await.is_err());
    cmd.received[0].1 = 1000;
    assert!(
        !return_grouped(&mut tx, id, Cad, &cmd)
            .await
            .unwrap()
            .replayed
    );
    let after = load::<_, i64>(&mut tx, id, Cad).await.unwrap();
    assert_eq!(
        after.balance(),
        Balance::Refund(Money::from_minor(100, Cad))
    );
    apply(
        &mut tx,
        id,
        Cad,
        Command {
            id: 4,
            expected: 3,
            stamp,
            action: payment(165002, Kind::Refund { capture_id: 165001 }),
        },
    )
    .await
    .unwrap();
    assert!(
        return_grouped(&mut tx, id, Cad, &cmd)
            .await
            .unwrap()
            .replayed
    );
    cmd.disposition = ReturnDisposition::Discard;
    assert!(matches!(
        return_grouped(&mut tx, id, Cad, &cmd).await,
        Err(Error::Conflict)
    ));
    let after = load::<_, i64>(&mut tx, id, Cad).await.unwrap();
    assert_eq!(after.history().len(), 4);
    assert_eq!(after.balance(), Balance::Settled);
}

fn add_empty_base(input: &mut Sale, price: i64) {
    let mut empty = sale(2).definitions.remove(0);
    empty.parent_variant_id = 6;
    empty.min_slots = 0;
    empty.groups[0].min_slots = 0;
    empty.pricing = GroupedPricing::BasePlus {
        minor: price,
        currency: *b"CAD",
    };
    input.definitions.push(empty);
    input.eligible.insert(6);
    let root = &mut input.definitions[0];
    root.max_slots += 1;
    root.groups[0].max_slots += 1;
    root.groups[0].choices.push(GroupedChoice {
        variant_id: 6,
        max_count: 1,
        target: ChoiceTarget::Grouped,
    });
    for item in &mut input.items {
        let index = item.selection.picks.len();
        item.selection.picks.push(GroupPick {
            group_id: 10,
            variant_id: 6,
            count: 1,
            nested: Some(Box::new(GroupedSelection {
                parent_variant_id: 6,
                picks: vec![],
            })),
        });
        item.terms.revisions.push((6, 1));
        let mut charge = terms(price).charges.remove(0);
        charge.path = vec![index];
        charge.treatment = OwnedTreatment::Taxable(vec![baskrel_tax::Rate {
            revision_id: 4,
            code: Some("GST".into()),
            ppm: 100000,
            compound: false,
        }]);
        item.terms.charges.push(charge);
    }
}

#[test]
fn empty_nested_base_follows_unit_completion_not_sibling_completion() {
    use baskrel_cart::grouped_basket::ReturnTarget::*;
    let mut input = sale(2);
    let mut child = sale(3).definitions.remove(0);
    child.parent_variant_id = 5;
    child.pricing = GroupedPricing::BasePlus {
        minor: 7,
        currency: *b"CAD",
    };
    input.definitions.push(child);
    input.eligible.insert(5);
    let root = &mut input.definitions[0];
    root.pricing = GroupedPricing::Dynamic;
    root.return_policy = GroupedReturnPolicy::Component;
    root.max_slots = 2;
    root.groups[0].max_slots = 2;
    root.groups[0].choices.push(GroupedChoice {
        variant_id: 5,
        max_count: 1,
        target: ChoiceTarget::Grouped,
    });
    let item = &mut input.items[0];
    item.units = 2;
    let mut nested = sale(3).items.remove(0).selection;
    nested.parent_variant_id = 5;
    item.selection.picks.push(GroupPick {
        group_id: 10,
        variant_id: 5,
        count: 1,
        nested: Some(Box::new(nested)),
    });
    item.terms.revisions.push((5, 1));
    item.terms.charges = [(vec![0], 11), (vec![1], 7), (vec![1, 0], 13)]
        .into_iter()
        .map(|(path, n)| {
            let mut c = terms(n).charges.remove(0);
            c.path = path;
            c
        })
        .collect();
    add_empty_base(&mut input, 31);
    let receipt = input.receipt().unwrap();
    assert_eq!(
        (receipt.net.minor, receipt.tax.minor, receipt.gross.minor),
        (124, 6, 130)
    );
    let amounts = |prior: &[_], target| {
        let credit = receipt.credit(prior, &target).unwrap();
        let mut result = [0, 0, 0];
        for share in credit.shares {
            let a = &share.allocation.original;
            result[0] += a.net.minor;
            result[1] += a.tax.minor;
            result[2] += a.gross.minor;
        }
        result
    };
    assert_eq!(amounts(&[], Line(1)), [124, 6, 130]);
    let part = |unit| Part {
        line: 1,
        unit,
        path: vec![1, 0],
        occurrence: vec![0, 0],
    };
    let last = Part {
        line: 1,
        unit: 0,
        path: vec![0],
        occurrence: vec![0],
    };
    // The populated child completes immediately (13+7); the empty one waits.
    assert_eq!(amounts(&[], part(0)), [20, 0, 20]);
    assert_eq!(amounts(&[part(0)], part(1)), [20, 0, 20]);
    assert_eq!(amounts(&[part(0), part(1)], last.clone()), [42, 3, 45]);
    assert_eq!(
        amounts(&[part(0), part(1), last.clone()], Line(1)),
        [42, 3, 45]
    );
    assert!(
        receipt
            .credit(&[part(0), part(1), last, Line(1)], &Line(1))
            .is_err()
    );
}

fn discounted_pair(price: i64) -> Sale {
    use baskrel_cart::grouped::{Discount, DiscountScope};
    let mut input = sale(2);

    input.definitions[0].pricing = GroupedPricing::Fixed {
        minor: price,
        currency: *b"CAD",
    };
    let mut second = sale(3).items.remove(0);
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
        let mut t = terms(price);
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

#[cfg(all(feature = "inventory", feature = "payments"))]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn generated_interleaved_returns_and_racing_completion() {
    use baskrel_cart::grouped_basket::{LooseDemand, LooseItem, ReturnTarget::*};
    use baskrel_inventory::{Action as Move, ReturnDisposition::*};
    use baskrel_inventory_postgres::{self as stock, Key};
    use baskrel_orders::{
        Action,
        payments::{Kind, Payment},
    };
    use baskrel_orders_postgres::{Command, GroupedReturn, apply, load, return_grouped};
    use baskrel_values::Quantity;
    let mut db = db().await;
    use baskrel_reports_postgres::composition as costs;
    baskrel_reports_postgres::migrate(&mut db).await.unwrap();
    let mut other = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    stock::migrate(&mut db).await.unwrap();
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let stamp = Stamp {
        actor: 7,
        at_ms: 40,
    };
    let mut seed = 1652027u32;
    for case in 0..6 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        eprintln!("seed 1652027 case {case} input {seed}");
        let id = 165100 + case;
        let request = format!("web:{id}");
        let price = i64::from(seed % 50) * 2 + 1;
        let mut input = discounted_pair(price);
        input.sharing = vec![vec![1, 2]];
        let base = case % 2 == 1;
        if base {
            input.sharing.clear();
            input.definitions[0].pricing = GroupedPricing::BasePlus {
                minor: price,
                currency: *b"CAD",
            };
            for item in &mut input.items {
                let t = &mut item.terms;
                t.allocations.clear();
                t.discounts.clear();
                t.offer_revisions.clear();
                let mut leaf = t.charges[0].clone();
                leaf.price.minor = 11;
                leaf.path = vec![0, 0];
                leaf.treatment = OwnedTreatment::ZeroRated;
                t.charges.push(leaf);
            }
            if case > 1 {
                add_empty_base(&mut input, 11 + i64::from((seed >> 8) % 40));
            }
        }
        for c in &mut input.definitions[1].groups[0].choices {
            if let ChoiceTarget::Physical { location_id, .. } = &mut c.target {
                *location_id = id;
            }
        }
        input.remaining = vec![((id, 4), 5000)];
        input.loose.push(LooseItem {
            id: 5,
            demand: LooseDemand {
                variant_id: 2,
                location_id: id,
                stock_variant_id: 4,
                quantity_thousandths: 1000,
            },
            unit_price: Money::from_minor(19, *b"CAD"),
            treatment: OwnedTreatment::ZeroRated,
        });
        let mut tx = db.begin().await.unwrap();
        let order = input.order(Cad, stamp).unwrap();
        accept_grouped(&mut tx, id, &OrderMeta::for_store(1), &order, &input, None)
            .await
            .unwrap();
        let basket = costs::Basket {
            store: 1,
            order: id,
        };
        costs::snapshot(&mut tx, basket, Cad, |s| {
            Some(costs::Rate {
                minor: match s {
                    costs::Source::Stock(4) => 301,
                    costs::Source::Parent(1) => 100,
                    _ => 0,
                },
                currency: "CAD".into(),
                unit: "each".into(),
            })
        })
        .await
        .unwrap();
        let key = Key {
            location: id,
            variant: 4,
        };
        let goods = [Quantity::from_thousandths(5000, key)];
        stock::load_opening(&mut tx, &goods).await.unwrap();
        stock::reserve(&mut tx, &request, "web", i64::MAX, &goods)
            .await
            .unwrap();
        stock::transition(&mut tx, &request, Move::Capture)
            .await
            .unwrap();
        let gross = order.totals().gross;
        let capture = Action::<Cad, i64>::Payment(Payment {
            id: id as u64,
            kind: Kind::Capture,
            amount: gross,
        });
        for (expected, action) in [capture, Action::Complete].into_iter().enumerate() {
            apply(
                &mut tx,
                id,
                Cad,
                Command {
                    id: expected as i64 + 1,
                    expected,
                    stamp,
                    action,
                },
            )
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let a = 1 + u64::from((seed >> 5) & 1);
        let b = 3 - a;
        let part = |line, n| Part {
            line,
            unit: 0,
            path: vec![0, 0],
            occurrence: vec![0, n],
        };
        let n = seed % 2;
        let mut saved = vec![];
        for (i, target) in [
            part(a, n),
            part(b, 1 - n),
            Unit { line: a, unit: 0 },
            Line(b),
        ]
        .into_iter()
        .enumerate()
        {
            let cmd = GroupedReturn {
                id: i as i64 + 3,
                expected: i + 2,
                stamp,
                target,
                stock_revision: i as i64,
                disposition: [Restock, Discard, Quarantine, Restock][i],
                received: vec![(key, 1000, i as i64 + 1)],
            };
            if i == 0 {
                let mut tx = db.begin().await.unwrap();
                return_grouped(&mut tx, id, Cad, &cmd).await.unwrap();
                tx.rollback().await.unwrap();
                assert_eq!(
                    stock::availability(&mut db, "web", &[key]).await.unwrap()[&key]
                        .available
                        .thousandths,
                    0
                );
            }
            if i == 3 {
                let mut rival = cmd.clone();
                rival.id += 10;
                rival.received[0].2 += 10;
                let run = async |db: &mut PgConnection, c: &GroupedReturn| {
                    baskrel_postgres::transaction(db, async |tx| {
                        return_grouped(tx, id, Cad, c).await
                    })
                    .await
                };
                let (x, y) = tokio::join!(run(&mut db, &cmd), run(&mut other, &rival));
                assert_ne!(x.is_ok(), y.is_ok());
                saved.push(if x.is_ok() { cmd } else { rival });
            } else {
                let mut tx = db.begin().await.unwrap();
                return_grouped(&mut tx, id, Cad, &cmd).await.unwrap();
                tx.commit().await.unwrap();
                saved.push(cmd);
            }
            let mut tx = db.begin().await.unwrap();
            let report = costs::read(&mut tx, basket, Cad, |_, _| true)
                .await
                .unwrap();
            assert_eq!(report.total, Some(1404));
            let returned: Vec<_> = report
                .parts
                .iter()
                .filter(|p| p.returned.is_some())
                .collect();
            assert_eq!(returned.len(), i + 1);
            let first = returned
                .iter()
                .find(|p| p.returned.as_ref().unwrap().revision == 3)
                .unwrap();
            assert_eq!(
                (first.id.line, first.id.occurrence.as_slice(), first.cost),
                (a, &[0, n][..], Some(301))
            );
            assert_eq!(first.returned.as_ref().unwrap().disposition, "restock");
            let current = load::<_, i64>(&mut tx, id, Cad).await.unwrap();
            if base && i < 2 {
                assert_eq!(
                    current.totals().gross.minor,
                    gross.minor - 11 * (i as i64 + 1)
                );
            }
            if base && i == 2 {
                // One of two equal kits completed. Only the other kit's first
                // leaf has been credited; the 19-cent loose product remains.
                assert_eq!(
                    current.totals().gross.minor,
                    (gross.minor - 19) / 2 - 11 + 19
                );
            }
            assert_eq!(current.history().len(), i + 3);
            assert!(
                return_grouped(&mut tx, id, Cad, &saved[0])
                    .await
                    .unwrap()
                    .replayed
            );
            let mut dup = saved[0].clone();
            dup.id = 100;
            dup.expected = i + 3;
            dup.stock_revision = i as i64 + 1;
            dup.received[0].2 = 100;
            assert!(return_grouped(&mut tx, id, Cad, &dup).await.is_err());
            if i == 3 {
                assert_eq!(current.totals().gross.minor, 19);
                let summary = baskrel_orders_postgres::get_order_summary(&mut tx, 1, id)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    (summary.net_minor, summary.tax_minor, summary.gross_minor),
                    (19, 0, 19)
                );
                let stock = stock::availability(&mut tx, "web", &[key]).await.unwrap()[&key];
                assert_eq!(
                    (stock.available.thousandths, stock.quarantined.thousandths),
                    (2000, 1000)
                );
            }
        }
    }
}

#[test]
fn whole_unit_opt_in_does_not_allow_part_credits() {
    use baskrel_cart::grouped_basket::ReturnTarget::*;
    let mut input = discounted_pair(101);
    input.items.truncate(1);
    input.items[0].units = 2;
    input.definitions[0].return_policy = GroupedReturnPolicy::WholeUnit;
    let receipt = input.receipt().unwrap();
    let target = Unit { line: 1, unit: 1 };
    assert!(
        receipt
            .credit(
                &[],
                &Part {
                    line: 1,
                    unit: 1,
                    path: vec![0, 0],
                    occurrence: vec![0, 0]
                }
            )
            .is_err()
    );
    let first = receipt.credit(&[], &target).unwrap();
    assert_eq!(first.goods[&(1, 4)], 2000);
    assert_eq!(
        first
            .shares
            .iter()
            .map(|s| s.allocation.original.gross.minor)
            .sum::<i64>(),
        56
    );
    let rest = receipt.credit(&[target], &Line(1)).unwrap();
    assert_eq!(rest.goods[&(1, 4)], 2000);
    assert!(rest.shares.iter().all(|s| s.allocation.unit == 0));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn assortment_cost_at_acceptance() {
    use baskrel_reports_postgres::composition::*;
    let mut db = db().await;
    baskrel_reports_postgres::migrate(&mut db).await.unwrap();
    for (pick, expected) in [(2, 700), (3, 1200)] {
        let mut tx = db.begin().await.unwrap();
        let mut input = sale(pick);
        input.items[0].terms = terms(2000);
        input.definitions[0].pricing = GroupedPricing::Fixed {
            minor: 2000,
            currency: *b"CAD",
        };
        for choice in &mut input.definitions[0].groups[0].choices {
            choice.target = ChoiceTarget::Physical {
                location_id: 1,
                stock_variant_id: choice.variant_id,
                quantity_thousandths: 500,
            };
        }
        input.remaining = vec![((1, 2), 5000), ((1, 3), 5000)];
        let order = input
            .order(
                Cad,
                Stamp {
                    actor: 1,
                    at_ms: 10,
                },
            )
            .unwrap();
        let key = Basket {
            store: 1,
            order: 164090 + pick,
        };
        accept_grouped(
            &mut tx,
            key.order,
            &OrderMeta::for_store(1),
            &order,
            &input,
            None,
        )
        .await
        .unwrap();
        snapshot(&mut tx, key, Cad, |source| {
            Some(Rate {
                minor: match source {
                    Source::Parent(1) => 100,
                    Source::Stock(2) => 1200,
                    Source::Stock(3) => 2200,
                    _ => panic!(),
                },
                currency: "CAD".into(),
                unit: "each".into(),
            })
        })
        .await
        .unwrap();
        let result = read(&mut tx, key, Cad, |_, _| true).await.unwrap();
        assert_eq!(result.total, Some(expected));
        assert_eq!(result.parts.len(), 2);
        assert!(
            read(&mut tx, key, Cad, |_, g| g != Field::Cost)
                .await
                .is_err()
        );
        assert!(
            read(&mut tx, Basket { store: 2, ..key }, Cad, |_, _| true)
                .await
                .is_err()
        );
    }
}

#[cfg(all(feature = "inventory", feature = "payments"))]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn shared_nested_halves_keep_their_cent_and_missing_cost() {
    use baskrel_reports_postgres::composition::*;
    let mut db = db().await;
    baskrel_reports_postgres::migrate(&mut db).await.unwrap();
    let mut input = discounted_pair(101);
    input.sharing = vec![vec![1, 2]];
    for c in &mut input.definitions[1].groups[0].choices {
        if let ChoiceTarget::Physical {
            quantity_thousandths,
            ..
        } = &mut c.target
        {
            *quantity_thousandths = 500;
        }
    }
    let order = input
        .order(
            Cad,
            Stamp {
                actor: 1,
                at_ms: 10,
            },
        )
        .unwrap();
    let key = Basket {
        store: 1,
        order: 164095,
    };
    let mut tx = db.begin().await.unwrap();
    accept_grouped(
        &mut tx,
        key.order,
        &OrderMeta::for_store(1),
        &order,
        &input,
        None,
    )
    .await
    .unwrap();
    let rate = |s| match s {
        Source::Parent(5) => None,
        _ => Some(Rate {
            minor: 1,
            currency: "CAD".into(),
            unit: "each".into(),
        }),
    };
    snapshot(&mut tx, key, Cad, rate).await.unwrap();
    snapshot(&mut tx, key, Cad, rate).await.unwrap();
    assert!(snapshot(&mut tx, key, Cad, |_| None).await.is_err());
    let result = read(&mut tx, key, Cad, |_, _| true).await.unwrap();
    assert_eq!(result.total, None);
    assert_eq!(
        result.parts.iter().map(|p| p.cost).collect::<Vec<_>>(),
        [
            Some(1),
            None,
            Some(1),
            Some(0),
            Some(1),
            None,
            Some(1),
            Some(0)
        ]
    );
}
