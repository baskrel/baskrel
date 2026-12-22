use baskrel_pricing::{QuantityError, QuantitySchedule, QuantityTier, SellingUnit};
use baskrel_values::{ArithmeticError, Money, Quantity, Rounding};

fn tier(
    offer: u32,
    minimum: i64,
    maximum: Option<i64>,
    minor: i64,
) -> QuantityTier<&'static str, u32> {
    QuantityTier {
        offer,
        minimum,
        maximum,
        price: Money::from_minor(minor, "CAD"),
    }
}

#[test]
fn changing_case_count_reprices_the_whole_line_in_both_directions() {
    let unit = SellingUnit::new("case", 1_000, 24).unwrap();
    let bands = [
        tier(41, 2_000, Some(4_000), 900),
        tier(42, 5_000, Some(9_000), 800),
        tier(43, 10_000, None, 750),
    ];
    let schedule = QuantitySchedule::new(unit, &bands).unwrap();
    for (cases, offer, price) in [
        (2, 41, 900),
        (5, 42, 800),
        (10, 43, 750),
        (21, 43, 750),
        (9, 42, 800),
        (4, 41, 900),
    ] {
        let quantity = Quantity::from_thousandths(cases * 1_000, "case");
        let quote = schedule.quote(quantity, Rounding::Exact).unwrap();
        assert_eq!(quote.offer, offer);
        assert_eq!(quote.unit_price, Money::from_minor(price, "CAD"));
        assert_eq!(quote.total, Money::from_minor(cases * price, "CAD"));
        assert_eq!(quote.quantity, quantity);
        assert_eq!(quote.pieces, Quantity::from_thousandths(cases * 24_000, ()));
    }
}

#[test]
fn invalid_units_or_unusable_schedules_are_rejected_at_construction() {
    for (step, contents) in [(0, 1), (-1, 1), (1, 0), (1, -1)] {
        assert_eq!(
            SellingUnit::new("pack", step, contents),
            Err(QuantityError::InvalidUnit)
        );
    }
    let unit = SellingUnit::new("pack", 1_000, 5).unwrap();
    let first = tier(7, 1_000, Some(3_000), 500);
    let next = tier(8, 4_000, None, 400);
    for invalid in [
        vec![],
        vec![tier(7, 0, None, 500)],
        vec![tier(7, -1_000, None, 500)],
        vec![tier(7, 1_500, None, 500)],
        vec![tier(7, 1_000, Some(2_500), 500)],
        vec![tier(7, 3_000, Some(2_000), 500)],
        vec![tier(7, 1_000, None, 0)],
        vec![tier(7, 1_000, None, -1)],
        vec![first, tier(8, 3_000, None, 400)],
        vec![next, first],
        vec![next, tier(9, 8_000, None, 300)],
        vec![
            first,
            tier(8, 4_000, Some(5_000), 400),
            tier(7, 6_000, None, 300),
        ],
    ] {
        assert_eq!(
            QuantitySchedule::new(unit, &invalid).unwrap_err(),
            QuantityError::InvalidSchedule,
            "{invalid:?}"
        );
    }
    let foreign = QuantityTier {
        price: Money::from_minor(400, "USD"),
        ..next
    };
    assert_eq!(
        QuantitySchedule::new(unit, &[first, foreign]).unwrap_err(),
        QuantityError::CurrencyMismatch
    );
}

#[test]
fn missing_ranges_never_fall_back_to_a_neighbouring_offer() {
    let unit = SellingUnit::new("pack", 1_000, 8).unwrap();
    let bands = [
        tier(1, 2_000, Some(2_000), 500),
        tier(2, 4_000, Some(6_000), 425),
    ];
    let schedule = QuantitySchedule::new(unit, &bands).unwrap();
    let quote = |units| schedule.quote(Quantity::from_thousandths(units, "pack"), Rounding::Exact);
    assert_eq!(quote(2_000).unwrap().offer, 1);
    assert_eq!(quote(6_000).unwrap().offer, 2);
    for units in [1_000, 3_000, 7_000] {
        assert_eq!(quote(units), Err(QuantityError::NoMatchingTier));
    }
    for units in [0, -1_000, 4_500] {
        assert_eq!(quote(units), Err(QuantityError::InvalidQuantity));
    }
    assert_eq!(
        schedule.quote(Quantity::from_thousandths(2_000, "piece"), Rounding::Exact),
        Err(QuantityError::Arithmetic(ArithmeticError::UnitMismatch))
    );
}

#[test]
fn fractional_sales_respect_step_and_settle_only_with_explicit_rounding() {
    let unit = SellingUnit::new("kg", 125, 1_000).unwrap();
    let bands = [tier(1, 125, Some(875), 399), tier(2, 1_000, None, 330)];
    let schedule = QuantitySchedule::new(unit, &bands).unwrap();
    let kg = |qty| Quantity::from_thousandths(qty, "kg");
    assert_eq!(
        schedule.quote(kg(126), Rounding::NearestTiesAwayFromZero),
        Err(QuantityError::InvalidQuantity)
    );
    assert_eq!(
        schedule.quote(kg(125), Rounding::Exact),
        Err(QuantityError::Arithmetic(
            ArithmeticError::FractionalMinorUnit
        ))
    );
    let quote = schedule
        .quote(kg(125), Rounding::NearestTiesAwayFromZero)
        .unwrap();
    assert_eq!(quote.total.minor, 50);
    assert_eq!(quote.pieces.thousandths, 125_000);
    assert_eq!(
        schedule
            .quote(kg(1_500), Rounding::Exact)
            .unwrap()
            .total
            .minor,
        495
    );
}

#[test]
fn neither_contents_nor_charges_can_wrap() {
    for (contents, price) in [(i64::MAX, 1), (1, i64::MAX)] {
        let unit = SellingUnit::new("pack", 1_000, contents).unwrap();
        let bands = [tier(1, 1_000, None, price)];
        let schedule = QuantitySchedule::new(unit, &bands).unwrap();
        assert_eq!(
            schedule.quote(Quantity::from_thousandths(2_000, "pack"), Rounding::Exact),
            Err(QuantityError::Arithmetic(ArithmeticError::Overflow))
        );
    }
}
