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
    use baskrel_cart::grouped::{Discount, DiscountScope};
    let mut db = db().await;
    let meta = OrderMeta::for_store(1);
    let seed = 1641u32;
    for case in 0..8 {
        let mut tx = db.begin().await.unwrap();
        let mut input = sale(2);
        let price = i64::from((seed + case * 12) % 80) * 2 + 1;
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
