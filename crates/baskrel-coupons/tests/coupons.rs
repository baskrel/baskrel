use baskrel_coupons::*;
use baskrel_values::{ExactAmount, Money};
fn cash(n: i64) -> Money<u8> {
    Money::from_minor(n, 1)
}
fn buyer() -> Context<'static, u8> {
    Context {
        now: 100,
        roles: Some(&["trade"]),
        recipient_matches: None,
        first_order: None,
        spend: cash(25000).into(),
        used: Some(2),
        used_by_customer: Some(0),
        applied: &[],
    }
}
fn offer() -> Rule<u8> {
    let mut r = Rule::new(17, 1, Benefit::Percent(1500));
    r.minimum = Some(cash(25000));
    r.maximum = Some(cash(49999));
    r.allowed_roles = vec!["trade".into()];
    r.excluded_roles = vec!["blocked".into()];
    r.individual_use = true;
    r.usage_limit = Some(3);
    r.per_customer_limit = Some(1);
    r.expires_at = Some(101);
    r
}
#[test]
fn thresholds_are_inclusive_and_a_missing_or_disallowed_fact_vetoes_the_rule() {
    let r = offer();
    let mut b = buyer();
    assert_eq!(r.check(&b), Ok(()));
    b.spend = ExactAmount::from_parts(cash(24999), 999999).unwrap();
    assert_eq!(r.check(&b), Err(Error::Spend));
    b.spend = cash(49999).into();
    assert_eq!(r.check(&b), Ok(()));
    b.spend = ExactAmount::from_parts(cash(49999), 1).unwrap();
    assert_eq!(r.check(&b), Err(Error::Spend));
    for c in [
        Context {
            roles: None,
            ..buyer()
        },
        Context {
            roles: Some(&["blocked", "trade"]),
            ..buyer()
        },
        Context {
            now: 101,
            ..buyer()
        },
        Context {
            used: Some(3),
            ..buyer()
        },
        Context {
            used_by_customer: None,
            ..buyer()
        },
        Context {
            used_by_customer: Some(1),
            ..buyer()
        },
        Context {
            applied: &[Applied {
                id: 3,
                individual_use: false,
            }],
            ..buyer()
        },
    ] {
        assert!(r.check(&c).is_err());
    }
}
#[test]
fn recipient_and_first_order_are_explicit_and_stacking_is_bidirectional() {
    let mut r = offer();
    r.individual_use = false;
    r.recipient_required = true;
    r.first_order_only = true;
    let mut c = buyer();
    assert_eq!(r.check(&c), Err(Error::Audience));
    c.recipient_matches = Some(true);
    assert_eq!(r.check(&c), Err(Error::Audience));
    c.first_order = Some(true);
    assert_eq!(r.check(&c), Ok(()));
    c.applied = &[Applied {
        id: 17,
        individual_use: false,
    }];
    assert_eq!(r.check(&c), Err(Error::Stacking));
    c.applied = &[Applied {
        id: 3,
        individual_use: true,
    }];
    assert_eq!(r.check(&c), Err(Error::Stacking));
    c.applied = &[Applied {
        id: 3,
        individual_use: false,
    }];
    assert_eq!(r.check(&c), Ok(()));
}
#[test]
fn malformed_imports_cannot_become_unrestricted_coupons() {
    for rule in [
        Rule {
            benefit: Benefit::Percent(10001),
            ..offer()
        },
        Rule {
            benefit: Benefit::FixedProduct(Money::from_minor(2, 2)),
            ..offer()
        },
        Rule {
            minimum: Some(cash(50000)),
            ..offer()
        },
        Rule {
            usage_limit: Some(0),
            ..offer()
        },
        Rule {
            excluded_categories: vec![0],
            ..offer()
        },
        Rule {
            allowed_roles: vec![String::new()],
            ..offer()
        },
    ] {
        assert_eq!(rule.validate(), Err(Error::InvalidRule));
    }
}

fn item(id: u64, n: i64) -> Line<'static, u8> {
    Line {
        id,
        product: id + 10,
        variant: id + 100,
        categories: Some(&[5, 7]),
        on_sale: Some(false),
        quantity_thousandths: 1000,
        amount: cash(n).into(),
    }
}
#[test]
fn exclusions_override_inclusions_and_unknowns_do_not_inherit_a_discount() {
    let mut r = offer();
    r.exclude_sale_items = true;
    r.products = vec![11, 102, 13, 14];
    r.categories = vec![7];
    r.excluded_categories = vec![20];
    r.excluded_products = vec![13];
    let mut lines = [
        item(1, 1),
        Line {
            categories: Some(&[20, 7]),
            ..item(2, 70)
        },
        item(3, 75),
        Line {
            on_sale: Some(true),
            ..item(4, 80)
        },
        item(5, 90),
    ];
    let quote = r.quote(&buyer(), &lines).unwrap();
    assert_eq!(
        quote.total,
        ExactAmount::from_parts(cash(0), 150000).unwrap()
    );
    assert_eq!(quote.reductions[0], quote.total);
    assert!(quote.reductions[1..].iter().all(|v| v.scaled() == 0));
    lines[0].on_sale = None;
    assert_eq!(r.quote(&buyer(), &lines), Err(Error::InvalidEvidence));
    lines[0].categories = None;
    lines[0].on_sale = Some(false);
    assert_eq!(r.quote(&buyer(), &lines), Err(Error::InvalidEvidence));
}
#[test]
fn percentage_cap_and_fixed_cart_allocation_preserve_exact_total() {
    let lines = [item(1, 300), item(2, 700)];
    let mut r = offer();
    r.cap = Some(cash(101));
    for kind in [Benefit::Percent(1500), Benefit::FixedCart(cash(300))] {
        r.benefit = kind;
        let quote = r.quote(&buyer(), &lines).unwrap();
        assert_eq!(quote.total, cash(101).into());
        assert_eq!(
            quote.reductions,
            [
                ExactAmount::from_parts(cash(30), 300000).unwrap(),
                ExactAmount::from_parts(cash(70), 700000).unwrap()
            ]
        );
    }
    r.cap = None;
    r.benefit = Benefit::FixedCart(cash(1200));
    assert_eq!(r.quote(&buyer(), &lines).unwrap().total, cash(1000).into());
}
#[test]
fn fixed_cart_shares_reconcile_across_fractional_prices_and_caps() {
    let scale = ExactAmount::<u8>::SCALE;
    let mut rule = Rule::new(17, 1, Benefit::FixedCart(cash(7)));
    rule.excluded_products = vec![12];
    for cap in [1, 6, 7, 8] {
        rule.cap = Some(cash(cap));
        for left in [0, 1, scale - 1, scale, scale + 1, 7 * scale, 19 * scale] {
            for right in 1..=16 {
                let mut lines = [item(1, 0), item(2, 100), item(3, right)];
                lines[0].amount = ExactAmount::from_scaled(left, 1).unwrap();
                let quote = rule.quote(&buyer(), &lines).unwrap();
                let eligible = left + lines[2].amount.scaled();
                let total = eligible.min(i128::from(cap.min(7)) * scale);
                // With two eligible lines the nearer integer wins, with ties going to the first.
                let first = (total * left + eligible / 2) / eligible;
                assert_eq!(quote.total.scaled(), total);
                assert_eq!(
                    quote.reductions,
                    [first, 0, total - first].map(|n| ExactAmount::from_scaled(n, 1).unwrap()),
                    "left={left}, right={right}, cap={cap}"
                );
            }
        }
    }
}
#[test]
fn item_limit_spans_eligible_rows_and_fixed_product_never_exceeds_net_price() {
    let mut r = offer();
    r.benefit = Benefit::FixedProduct(cash(100));
    r.item_limit = Some(3);
    r.excluded_products = vec![11];
    let mut lines = [
        item(1, 500),
        Line {
            quantity_thousandths: 2000,
            ..item(2, 50)
        },
        Line {
            quantity_thousandths: 4000,
            ..item(3, 500)
        },
    ];
    let quote = r.quote(&buyer(), &lines).unwrap();
    assert_eq!(
        quote.reductions,
        [cash(0).into(), cash(50).into(), cash(100).into()]
    );
    assert_eq!(quote.total, cash(150).into());
    lines[2].quantity_thousandths = 3500;
    assert_eq!(r.quote(&buyer(), &lines), Err(Error::Unsupported));
    r.item_limit = None;
    assert_eq!(r.quote(&buyer(), &lines).unwrap().total, cash(400).into());
}
#[test]
fn qualifying_bases_truncates_by_item_limit_without_clamping_fixed_product() {
    let mut r = offer();
    r.item_limit = Some(3);
    r.benefit = Benefit::FixedProduct(cash(1));
    let lines = [
        item(1, 1),
        item(2, 1),
        Line {
            quantity_thousandths: 2000,
            ..item(3, 2)
        },
    ];
    assert_eq!(
        r.qualifying_bases(&lines),
        Ok(vec![cash(1).into(), cash(1).into(), cash(1).into()])
    );

    let full_lines = [
        Line {
            quantity_thousandths: 2000,
            ..item(1, 200)
        },
        item(2, 100),
    ];
    r.item_limit = Some(1);
    r.benefit = Benefit::FixedProduct(cash(25));
    assert_eq!(
        r.qualifying_bases(&full_lines),
        Ok(vec![cash(100).into(), cash(0).into()])
    );
}
#[test]
fn credit_has_its_own_spend_ceiling_and_cannot_be_quoted_as_a_discount() {
    let mut rule = offer();
    rule.benefit = Benefit::StoreCredit;
    rule.excluded_products = vec![11];
    let lines = [item(1, 1000), item(2, 300)];
    assert_eq!(rule.quote(&buyer(), &lines), Err(Error::Unsupported));
    let card = GiftCard::new(17, cash(500), None).unwrap();
    assert_eq!(
        rule.credit_limit(&buyer(), &lines, &card, cash(700)),
        Ok(cash(300))
    );
    assert_eq!(
        rule.credit_limit(&buyer(), &lines, &card, cash(100)),
        Ok(cash(100))
    );
    let other = GiftCard::new(18, cash(500), None).unwrap();
    assert_eq!(
        rule.credit_limit(&buyer(), &lines, &other, cash(100)),
        Err(Error::InvalidEvidence)
    );
}

#[test]
fn stacked_percentage_caps_reconcile_across_eligible_units_at_fractional_prices() {
    let scale = ExactAmount::<u8>::SCALE;
    let first = Rule::new(1, 1, Benefit::Percent(1500));
    for case in 1..=512_u32 {
        let mut seed = case;
        let mut draw = |limit| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % limit
        };
        let rate = 1 + draw(10_000);
        let cap = cash(i64::from(1 + draw(500)));
        let limit = 1 + draw(16);
        let mut second = Rule::new(2, 1, Benefit::Percent(rate as u16));
        second.cap = Some(cap);
        second.item_limit = Some(limit.into());
        second.exclude_sale_items = true;
        second.excluded_products = vec![12];

        // Price each eligible unit separately after the first 15% discount.
        let mut units = Vec::new();
        let mut lines = Vec::new();
        for i in 0..6 {
            let price = i64::from(draw(301));
            let count = 1 + draw(5);
            let on_sale = draw(3) == 0;
            lines.push(Line {
                on_sale: Some(on_sale),
                quantity_thousandths: 1000 * i64::from(count),
                ..item(i + 1, price * i64::from(count))
            });
            if !on_sale && i != 1 && price > 0 {
                let discount = i128::from(price) * scale * 85 * i128::from(rate) / 1_000_000;
                units.extend((0..count).map(|_| (i, discount)));
            }
        }
        let mut expected = [0_i128; 6];
        for (i, discount) in units.into_iter().take(limit as usize) {
            expected[i as usize] += discount;
        }
        let prior = first.quote(&buyer(), &lines).unwrap();
        for (line, reduction) in lines.iter_mut().zip(prior.reductions) {
            line.amount = line.amount.checked_sub(reduction).unwrap();
        }
        let context = Context {
            applied: &[prior.applied],
            ..buyer()
        };
        let result = second.quote(&context, &lines);
        let uncapped: i128 = expected.iter().sum();
        if uncapped == 0 {
            assert_eq!(result, Err(Error::NoEligibleItems), "case={case}");
            continue;
        }
        let quote = result.unwrap_or_else(|e| panic!("case={case}: {e:?}"));
        let total = uncapped.min(i128::from(cap.minor) * scale);
        assert_eq!(quote.total.scaled(), total, "case={case}");
        assert_eq!(quote.reductions.len(), expected.len());
        let mut sum = 0;
        for (amount, basis) in quote.reductions.iter().zip(expected) {
            let share = amount.scaled();
            // Largest-remainder allocation rounds each proportional share by less than one tick.
            assert!(
                (share * uncapped - basis * total).abs() < uncapped,
                "case={case}"
            );
            sum += share;
        }
        assert_eq!(sum, total, "case={case}");
    }
}
