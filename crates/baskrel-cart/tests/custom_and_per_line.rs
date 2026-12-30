use baskrel_cart::{Applied, Error, Kind, Line, LineCapabilities, Promotion, SpendBasis, quote};
use baskrel_pricing::Tier;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{ArithmeticError, ExactAmount, Money, Quantity};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cad;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Each;

fn assert_copy<T: Copy>() {}

#[test]
fn kind_and_line_remain_copy_and_custom_only_cart_quotes() {
    assert_copy::<Kind<Cad, Each>>();
    assert_copy::<Line<'_, Cad, Each>>();
    assert_copy::<LineCapabilities>();
    assert_copy::<Promotion<'_, Cad>>();
    assert_copy::<Applied<Cad>>();

    let rates = [Rate {
        revision_id: 1,
        code: None,
        ppm: 50_000,
        compound: false,
    }];
    let lines = [Line {
        id: 10,
        kind: Kind::Custom {
            unit_price: Money::from_minor(1250, Cad).per(Each),
            quantity: Quantity::from_thousandths(2000, Each),
            discountable: true,
            returnable: false,
        },
        treatment: Treatment::Taxable(&rates),
    }];
    let caps = lines[0].kind.capabilities();
    assert_eq!(
        caps,
        LineCapabilities {
            quantity_bearing: true,
            discountable: true,
            returnable: false,
            stock_bearing: false,
        }
    );

    let product_caps = Kind::Product {
        unit_price: Money::from_minor(100, Cad).per(Each),
        quantity: Quantity::from_thousandths(1000, Each),
        eligible: false,
    }
    .capabilities();
    assert_eq!(
        product_caps,
        LineCapabilities {
            quantity_bearing: true,
            discountable: false,
            returnable: true,
            stock_bearing: true,
        }
    );

    let charge_caps = LineCapabilities {
        quantity_bearing: false,
        discountable: false,
        returnable: false,
        stock_bearing: false,
    };
    assert_eq!(
        Kind::<Cad, Each>::Shipping(Money::from_minor(500, Cad)).capabilities(),
        charge_caps
    );
    assert_eq!(
        Kind::<Cad, Each>::Fee(Money::from_minor(200, Cad)).capabilities(),
        charge_caps
    );

    let q = quote(&lines, Promotion::None, RoundAt::Line).unwrap();
    assert_eq!(q.totals.merchandise, Money::from_minor(2500, Cad));
    assert_eq!(q.totals.tax, Money::from_minor(125, Cad));
    assert_eq!(q.totals.gross, Money::from_minor(2625, Cad));
}

#[test]
fn per_line_coupon_reduction_applies_exact_shares_and_rejects_invalid_targets() {
    let rates = [
        Rate {
            revision_id: 1,
            code: None,
            ppm: 50_000,
            compound: false,
        },
        Rate {
            revision_id: 2,
            code: None,
            ppm: 99_750,
            compound: false,
        },
    ];
    let lines = [
        Line {
            id: 1,
            kind: Kind::Custom {
                unit_price: Money::from_minor(1000, Cad).per(Each),
                quantity: Quantity::from_thousandths(1000, Each),
                discountable: true,
                returnable: true,
            },
            treatment: Treatment::Taxable(&rates),
        },
        Line {
            id: 2,
            kind: Kind::Custom {
                unit_price: Money::from_minor(1000, Cad).per(Each),
                quantity: Quantity::from_thousandths(1000, Each),
                discountable: false,
                returnable: true,
            },
            treatment: Treatment::Taxable(&rates),
        },
    ];
    let exact_red = ExactAmount::from(Money::from_minor(150, Cad));
    let q = quote(
        &lines,
        Promotion::PerLine {
            reductions: &[(1, exact_red)],
            settled: None,
        },
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(
        q.promotion,
        Applied::PerLine {
            total: exact_red,
            settled: None,
        }
    );
    assert_eq!(q.lines[0].reduction, exact_red);
    assert_eq!(
        q.lines[1].reduction,
        ExactAmount::from(Money::from_minor(0, Cad))
    );
    assert_eq!(q.totals.discount, Money::from_minor(150, Cad));

    // Reject reduction on non-discountable line, unknown line, duplicate line, > base, or negative.
    assert_eq!(
        quote(
            &lines,
            Promotion::PerLine {
                reductions: &[(2, exact_red)],
                settled: None,
            },
            RoundAt::Line
        ),
        Err(Error::InvalidReduction(2))
    );
    assert_eq!(
        quote(
            &lines,
            Promotion::PerLine {
                reductions: &[(99, exact_red)],
                settled: None,
            },
            RoundAt::Line
        ),
        Err(Error::InvalidReduction(99))
    );
    assert_eq!(
        quote(
            &lines,
            Promotion::PerLine {
                reductions: &[(1, exact_red), (1, exact_red)],
                settled: None,
            },
            RoundAt::Line
        ),
        Err(Error::InvalidReduction(1))
    );
    let too_big = ExactAmount::from(Money::from_minor(1001, Cad));
    assert_eq!(
        quote(
            &lines,
            Promotion::PerLine {
                reductions: &[(1, too_big)],
                settled: None,
            },
            RoundAt::Line
        ),
        Err(Error::InvalidReduction(1))
    );
    let negative = ExactAmount::from(Money::from_minor(-1, Cad));
    assert_eq!(
        quote(
            &lines,
            Promotion::PerLine {
                reductions: &[(1, negative)],
                settled: None,
            },
            RoundAt::Line
        ),
        Err(Error::InvalidReduction(1))
    );
}

#[test]
fn per_line_fixed_discount_reconciles_fractional_cents_across_lines() {
    let lines = [
        Line {
            id: 1,
            kind: Kind::Product {
                unit_price: Money::from_minor(100, Cad).per(Each),
                quantity: Quantity::from_thousandths(1000, Each),
                eligible: true,
            },
            treatment: Treatment::ZeroRated,
        },
        Line {
            id: 2,
            kind: Kind::Product {
                unit_price: Money::from_minor(100, Cad).per(Each),
                quantity: Quantity::from_thousandths(1000, Each),
                eligible: true,
            },
            treatment: Treatment::ZeroRated,
        },
    ];
    let half_cent = ExactAmount::from_parts(Money::from_minor(0, Cad), 500_000).unwrap();
    assert_eq!(half_cent.scaled(), 5_000_000_000);
    let coupon = Money::from_minor(1, Cad);
    let q = quote(
        &lines,
        Promotion::PerLine {
            reductions: &[(1, half_cent), (2, half_cent)],
            settled: Some(coupon),
        },
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(
        q.promotion,
        Applied::PerLine {
            total: ExactAmount::from(coupon),
            settled: Some(coupon),
        }
    );
    assert_eq!(q.lines[0].reduction, half_cent);
    assert_eq!(q.lines[1].reduction, half_cent);
    assert_eq!(q.totals.merchandise, Money::from_minor(200, Cad));
    assert_eq!(q.totals.discount, Money::from_minor(1, Cad));
    assert_eq!(q.totals.net, Money::from_minor(199, Cad));
    assert_eq!(q.totals.tax, Money::from_minor(0, Cad));
    assert_eq!(q.totals.gross, Money::from_minor(199, Cad));

    // Settled total that disagrees with the sum of exact reductions is rejected.
    assert_eq!(
        quote(
            &lines,
            Promotion::PerLine {
                reductions: &[(1, half_cent), (2, half_cent)],
                settled: Some(Money::from_minor(2, Cad)),
            },
            RoundAt::Line,
        ),
        Err(Error::InvalidReduction(0))
    );
    assert_eq!(
        quote(
            &lines,
            Promotion::PerLine {
                reductions: &[(1, half_cent)],
                settled: Some(Money::from_minor(1, Cad)),
            },
            RoundAt::Line,
        ),
        Err(Error::InvalidReduction(0))
    );
}

#[test]
fn per_line_reduction_rejects_currency_mismatch() {
    let rates = [Rate {
        revision_id: 1,
        code: None,
        ppm: 50_000,
        compound: false,
    }];
    let lines = [Line {
        id: 1,
        kind: Kind::Custom {
            unit_price: Money::from_minor(1000, 1u8).per(Each),
            quantity: Quantity::from_thousandths(1000, Each),
            discountable: true,
            returnable: true,
        },
        treatment: Treatment::Taxable(&rates),
    }];
    let wrong_currency = ExactAmount::from(Money::from_minor(100, 2u8));
    assert_eq!(
        quote(
            &lines,
            Promotion::PerLine {
                reductions: &[(1, wrong_currency)],
                settled: None,
            },
            RoundAt::Line
        ),
        Err(Error::Arithmetic(ArithmeticError::CurrencyMismatch))
    );
    let ok_reduction = ExactAmount::from(Money::from_minor(100, 1u8));
    assert_eq!(
        quote(
            &lines,
            Promotion::PerLine {
                reductions: &[(1, ok_reduction)],
                settled: Some(Money::from_minor(100, 2u8)),
            },
            RoundAt::Line
        ),
        Err(Error::Arithmetic(ArithmeticError::CurrencyMismatch))
    );
}

#[test]
fn custom_lines_respect_discountable_in_fixed_and_tiered_promotions_and_spend_basis() {
    let rates = [Rate {
        revision_id: 1,
        code: None,
        ppm: 50_000,
        compound: false,
    }];
    let tiers = [Tier::new(0, 1000), Tier::new(1500, 2000)];
    let lines = [
        Line {
            id: 1,
            kind: Kind::Custom {
                unit_price: Money::from_minor(1000, Cad).per(Each),
                quantity: Quantity::from_thousandths(1000, Each),
                discountable: true,
                returnable: true,
            },
            treatment: Treatment::Taxable(&rates),
        },
        Line {
            id: 2,
            kind: Kind::Custom {
                unit_price: Money::from_minor(1000, Cad).per(Each),
                quantity: Quantity::from_thousandths(1000, Each),
                discountable: false,
                returnable: false,
            },
            treatment: Treatment::Taxable(&rates),
        },
    ];

    // Fixed promotion allocates only to discountable custom lines.
    let fixed = quote(
        &lines,
        Promotion::Fixed(Money::from_minor(250, Cad)),
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(fixed.lines[0].discount, Money::from_minor(250, Cad));
    assert_eq!(fixed.lines[1].discount, Money::from_minor(0, Cad));
    assert_eq!(fixed.totals.merchandise, Money::from_minor(2000, Cad));
    assert_eq!(fixed.totals.discount, Money::from_minor(250, Cad));

    // Tiered with SpendBasis::Eligible: only line 1 (1000) counts -> 10% tier on line 1 only.
    let eligible = quote(
        &lines,
        Promotion::Tiered {
            tiers: &tiers,
            basis: SpendBasis::Eligible,
        },
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(
        eligible.promotion,
        Applied::Tiered {
            tier: tiers[0],
            basis: SpendBasis::Eligible,
            spend: ExactAmount::from(Money::from_minor(1000, Cad)),
        }
    );
    assert_eq!(eligible.lines[0].discount, Money::from_minor(100, Cad));
    assert_eq!(eligible.lines[1].discount, Money::from_minor(0, Cad));

    // Tiered with SpendBasis::Merchandise: both custom lines (2000) count -> 20% tier on line 1 only.
    let merchandise = quote(
        &lines,
        Promotion::Tiered {
            tiers: &tiers,
            basis: SpendBasis::Merchandise,
        },
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(
        merchandise.promotion,
        Applied::Tiered {
            tier: tiers[1],
            basis: SpendBasis::Merchandise,
            spend: ExactAmount::from(Money::from_minor(2000, Cad)),
        }
    );
    assert_eq!(merchandise.lines[0].discount, Money::from_minor(200, Cad));
    assert_eq!(merchandise.lines[1].discount, Money::from_minor(0, Cad));
}

#[test]
fn custom_lines_reject_zero_and_negative_quantities() {
    let rates = [Rate {
        revision_id: 1,
        code: None,
        ppm: 50_000,
        compound: false,
    }];
    for qty in [0, -1, -1000] {
        let lines = [Line {
            id: 42,
            kind: Kind::Custom {
                unit_price: Money::from_minor(500, Cad).per(Each),
                quantity: Quantity::from_thousandths(qty, Each),
                discountable: true,
                returnable: true,
            },
            treatment: Treatment::Taxable(&rates),
        }];
        assert_eq!(
            quote(&lines, Promotion::None, RoundAt::Line),
            Err(Error::InvalidQuantity(42))
        );
    }
}
