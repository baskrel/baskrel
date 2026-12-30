use baskrel_coupons::tier::{
    TierDiscountRule, WinningDiscount, select_best_tier, select_winning_discount,
};
use baskrel_coupons::{Benefit, Context, Error, Line, Rule};
use baskrel_pricing::Tier;
use baskrel_values::{ExactAmount, Money};

fn cash(minor: i64) -> Money<u8> {
    Money::from_minor(minor, 1)
}

fn line(id: u64, minor: i64, on_sale: Option<bool>) -> Line<'static, u8> {
    Line {
        id,
        product: id + 10,
        variant: id + 100,
        categories: None,
        on_sale,
        quantity_thousandths: 1000,
        amount: cash(minor).into(),
    }
}

fn rule(id: u64, company_id: u64, priority: i32, tiers: Vec<Tier>) -> TierDiscountRule<u8> {
    TierDiscountRule {
        id,
        revision: 1,
        company_id,
        currency: 1,
        priority,
        tiers,
        exclude_sale_items: false,
    }
}

#[test]
fn higher_priority_tier_beats_lower_priority_even_with_smaller_rate() {
    let lines = [line(1, 10_000, Some(false))];
    let spend = cash(10_000).into();
    let lower_prio_bigger_rate = rule(1, 42, 10, vec![Tier::new(0, 1_500)]);
    let higher_prio_smaller_rate = rule(2, 42, 20, vec![Tier::new(0, 500)]);
    let winner = select_best_tier(
        &[lower_prio_bigger_rate, higher_prio_smaller_rate],
        &[42],
        spend,
        &lines,
    )
    .unwrap()
    .unwrap();
    assert_eq!(winner.schedule_id, 2);
    assert_eq!(winner.priority, 20);
    assert_eq!(winner.tier, Tier::new(0, 500));
    assert_eq!(winner.total, cash(500).into());
    assert_eq!(winner.reductions, vec![cash(500).into()]);

    // Equal priority breaks ties by strictly larger total discount.
    let equal_prio_smaller = rule(1, 42, 20, vec![Tier::new(0, 500)]);
    let equal_prio_larger = rule(9, 42, 20, vec![Tier::new(0, 1_000)]);
    let winner = select_best_tier(
        &[equal_prio_smaller, equal_prio_larger],
        &[42],
        spend,
        &lines,
    )
    .unwrap()
    .unwrap();
    assert_eq!(winner.schedule_id, 9);
    assert_eq!(winner.total, cash(1_000).into());

    // Equal priority and equal total discount break ties by lowest schedule_id regardless of order.
    let tie_high_id = rule(9, 42, 20, vec![Tier::new(0, 1_000)]);
    let tie_low_id = rule(3, 42, 20, vec![Tier::new(0, 1_000)]);
    for rules in [
        [tie_high_id.clone(), tie_low_id.clone()],
        [tie_low_id, tie_high_id],
    ] {
        let winner = select_best_tier(&rules, &[42], spend, &lines)
            .unwrap()
            .unwrap();
        assert_eq!(winner.schedule_id, 3);
    }

    // A higher-priority rule matching a 0-bps tier yields None and does not shadow a lower-priority discount.
    let zero_rate_high_prio = rule(1, 42, 100, vec![Tier::new(0, 0), Tier::new(20_000, 2_000)]);
    let negative_prio_active = rule(5, 42, -10, vec![Tier::new(0, 500)]);
    let winner = select_best_tier(
        &[zero_rate_high_prio, negative_prio_active],
        &[42],
        spend,
        &lines,
    )
    .unwrap()
    .unwrap();
    assert_eq!(winner.schedule_id, 5);
    assert_eq!(winner.priority, -10);
}

#[test]
fn best_single_discount_and_tie_break_to_manual() {
    let lines = [line(1, 1, Some(false))];
    let spend = cash(1).into();
    let ctx = Context {
        now: 100,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend,
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };

    // 15% of 1 minor unit = 0.15 minor units (150_000 scaled units).
    let exact_frac = ExactAmount::from_parts(cash(0), 150_000).unwrap();
    let tier_15 = rule(11, 7, 10, vec![Tier::new(0, 1_500)])
        .quote(spend, &lines)
        .unwrap()
        .unwrap();
    let tier_20 = rule(12, 7, 10, vec![Tier::new(0, 2_000)])
        .quote(spend, &lines)
        .unwrap()
        .unwrap();
    assert_eq!(tier_15.total, exact_frac);

    let manual_15 = Rule::new(21, 1, Benefit::Percent(1_500))
        .quote(&ctx, &lines)
        .unwrap();
    let manual_20 = Rule::new(22, 1, Benefit::Percent(2_000))
        .quote(&ctx, &lines)
        .unwrap();
    assert_eq!(manual_15.total, exact_frac);

    assert_eq!(select_winning_discount::<u8>(None, None), Ok(None));
    assert_eq!(
        select_winning_discount(Some(tier_15.clone()), None),
        Ok(Some(WinningDiscount::Tier(tier_15.clone())))
    );
    assert_eq!(
        select_winning_discount(None, Some(manual_15.clone())),
        Ok(Some(WinningDiscount::Manual(manual_15.clone())))
    );
    assert_eq!(
        select_winning_discount(Some(tier_15.clone()), Some(manual_20.clone())),
        Ok(Some(WinningDiscount::Manual(manual_20)))
    );
    assert_eq!(
        select_winning_discount(Some(tier_20.clone()), Some(manual_15.clone())),
        Ok(Some(WinningDiscount::Tier(tier_20)))
    );
    // Exact fractional tie breaks to Manual.
    assert_eq!(
        select_winning_discount(Some(tier_15.clone()), Some(manual_15.clone())),
        Ok(Some(WinningDiscount::Manual(manual_15)))
    );

    // Currency mismatch returns InvalidEvidence.
    let other_currency_ctx = Context {
        now: 100,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: Money::from_minor(100, 2).into(),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let other_currency_line = [Line {
        amount: Money::from_minor(100, 2).into(),
        ..line(1, 100, Some(false))
    }];
    let other_manual = Rule::new(30, 2, Benefit::Percent(1_000))
        .quote(&other_currency_ctx, &other_currency_line)
        .unwrap();
    assert_eq!(
        select_winning_discount(Some(tier_15), Some(other_manual)),
        Err(Error::InvalidEvidence)
    );
}

#[test]
fn exclude_sale_items_and_validation_edges() {
    let base = rule(1, 10, 5, vec![Tier::new(0, 1_000)]);
    for bad in [
        TierDiscountRule {
            id: 0,
            ..base.clone()
        },
        TierDiscountRule {
            company_id: 0,
            ..base.clone()
        },
        TierDiscountRule {
            revision: 0,
            ..base.clone()
        },
        TierDiscountRule {
            tiers: vec![],
            ..base.clone()
        },
        TierDiscountRule {
            tiers: vec![Tier::new(100, 500)],
            ..base.clone()
        },
        TierDiscountRule {
            tiers: vec![Tier::new(0, 500), Tier::new(0, 1_000)],
            ..base.clone()
        },
        TierDiscountRule {
            tiers: vec![
                Tier::new(0, 500),
                Tier::new(500, 1_000),
                Tier::new(400, 1_500),
            ],
            ..base.clone()
        },
        TierDiscountRule {
            tiers: vec![Tier::new(0, 10_001)],
            ..base.clone()
        },
    ] {
        assert_eq!(bad.validate(), Err(Error::InvalidRule), "{bad:?}");
    }

    // select_best_tier rejects company_id == 0 even when 0 is not active.
    let zero_company = TierDiscountRule {
        company_id: 0,
        ..base.clone()
    };
    assert_eq!(
        select_best_tier(
            &[zero_company],
            &[10],
            cash(100).into(),
            &[line(1, 100, Some(false))]
        ),
        Err(Error::InvalidRule)
    );

    // Currency mismatch and invalid evidence checks.
    assert_eq!(
        base.quote(
            Money::from_minor(100, 2).into(),
            &[line(1, 100, Some(false))]
        ),
        Err(Error::InvalidEvidence)
    );
    assert_eq!(
        base.quote(cash(-1).into(), &[line(1, 100, Some(false))]),
        Err(Error::InvalidEvidence)
    );
    let wrong_currency_line = Line {
        amount: Money::from_minor(100, 2).into(),
        ..line(1, 100, Some(false))
    };
    assert_eq!(
        base.quote(cash(100).into(), &[wrong_currency_line]),
        Err(Error::InvalidEvidence)
    );
    assert_eq!(
        base.quote(
            cash(100).into(),
            &[line(1, 100, Some(false)), line(1, 200, Some(false))]
        ),
        Err(Error::InvalidEvidence)
    );
    assert_eq!(
        base.quote(cash(100).into(), &[line(0, 100, Some(false))]),
        Err(Error::InvalidEvidence)
    );
    assert_eq!(
        base.quote(cash(100).into(), &[line(1, -5, Some(false))]),
        Err(Error::InvalidEvidence)
    );
    assert_eq!(
        base.quote(
            cash(100).into(),
            &[Line {
                product: 0,
                ..line(1, 100, Some(false))
            }],
        ),
        Err(Error::InvalidEvidence)
    );
    assert_eq!(
        base.quote(
            cash(100).into(),
            &[Line {
                variant: 0,
                ..line(1, 100, Some(false))
            }],
        ),
        Err(Error::InvalidEvidence)
    );
    assert_eq!(
        base.quote(
            cash(100).into(),
            &[Line {
                quantity_thousandths: 0,
                ..line(1, 100, Some(false))
            }],
        ),
        Err(Error::InvalidEvidence)
    );

    // exclude_sale_items = false permits unknown on_sale.
    let q = base
        .quote(cash(100).into(), &[line(1, 100, None)])
        .unwrap()
        .unwrap();
    assert_eq!(q.total, cash(10).into());

    // exclude_sale_items = true rejects on_sale: None (even on zero-amount lines) and skips Some(true).
    let no_sale = TierDiscountRule {
        exclude_sale_items: true,
        ..base
    };
    assert_eq!(
        no_sale.quote(cash(100).into(), &[line(1, 0, None)]),
        Err(Error::InvalidEvidence)
    );
    let mixed = [line(1, 400, Some(true)), line(2, 600, Some(false))];
    let q = no_sale.quote(cash(1_000).into(), &mixed).unwrap().unwrap();
    assert_eq!(q.reductions, vec![cash(0).into(), cash(60).into()]);
    assert_eq!(q.total, cash(60).into());
    assert_eq!(
        no_sale.quote(cash(400).into(), &[line(1, 400, Some(true))]),
        Ok(None)
    );

    // Fractional minor unit beyond ExactAmount scale fails with Arithmetic.
    let fine_line = Line {
        amount: ExactAmount::from_scaled(1, 1).unwrap(),
        ..line(1, 0, Some(false))
    };
    assert_eq!(
        no_sale.quote(cash(100).into(), &[fine_line]),
        Err(Error::Arithmetic)
    );
}

#[test]
fn inactive_company_rules_ignored() {
    let lines = [line(1, 10_000, Some(false))];
    let spend = cash(10_000).into();
    let inactive_high = rule(1, 99, 100, vec![Tier::new(0, 5_000)]);
    let active_low = rule(2, 7, 1, vec![Tier::new(0, 500)]);

    assert_eq!(
        select_best_tier(
            &[inactive_high.clone(), active_low.clone()],
            &[],
            spend,
            &lines
        ),
        Ok(None)
    );
    let winner = select_best_tier(&[inactive_high, active_low], &[7, 8], spend, &lines)
        .unwrap()
        .unwrap();
    assert_eq!(winner.schedule_id, 2);
    assert_eq!(winner.company_id, 7);
    assert_eq!(winner.total, cash(500).into());
}
