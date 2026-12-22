use baskrel_pricing::{PricingError, Schedule, Tier};
use baskrel_values::{ArithmeticError, Money, Rounding};

fn amount(n: i64) -> Money<&'static str> {
    Money::from_minor(n, "CAD")
}

#[test]
fn selects_inclusive_spend_floor_but_applies_rate_only_to_the_eligible_base() {
    let tiers = [
        Tier::new(0, 0),
        Tier::new(12_000, 1250),
        Tier::new(18_000, 2500),
    ];
    let schedule = Schedule::new("CAD", &tiers).unwrap();
    for (spend, index, discount) in [
        (11999, 0, 0),
        (12000, 1, 1000),
        (17999, 1, 1000),
        (18000, 2, 2000),
    ] {
        let q = schedule
            .quote(amount(8000), amount(spend), Rounding::Exact)
            .unwrap();
        assert_eq!(q.tier, tiers[index]);
        assert_eq!(q.qualifying_spend, amount(spend));
        assert_eq!(q.base, amount(8000));
        assert_eq!(q.discount, amount(discount));
        assert_eq!(q.net, amount(8000 - discount));
    }
}

#[test]
fn rejects_ambiguous_or_unbounded_discounts() {
    for invalid in [
        &[][..],
        &[Tier::new(1, 10)],
        &[Tier::new(0, 10001)],
        &[Tier::new(0, 10), Tier::new(0, 20)],
        &[Tier::new(0, 0), Tier::new(12, 10), Tier::new(11, 20)],
    ] {
        assert!(matches!(
            Schedule::new("CAD", invalid),
            Err(PricingError::InvalidSchedule)
        ));
    }
}

#[test]
fn rejects_negative_or_mixed_currency_inputs_even_at_zero() {
    let tiers = [Tier::new(0, 0)];
    let schedule = Schedule::new("CAD", &tiers).unwrap();
    let foreign = Money::from_minor(0, "USD");
    for (base, spend) in [
        (foreign, amount(0)),
        (amount(0), foreign),
        (foreign, foreign),
    ] {
        assert_eq!(
            schedule.quote(base, spend, Rounding::Exact),
            Err(PricingError::CurrencyMismatch)
        );
    }
    for (base, spend) in [(amount(-1), amount(10)), (amount(10), amount(-1))] {
        assert_eq!(
            schedule.quote(base, spend, Rounding::Exact),
            Err(PricingError::NegativeAmount)
        );
    }
}

#[test]
fn rounds_discount_once_and_preserves_the_base_including_free_orders() {
    let tiers = [Tier::new(0, 5000), Tier::new(100, 10000)];
    let schedule = Schedule::new("CAD", &tiers).unwrap();
    assert_eq!(
        schedule.quote(amount(1), amount(1), Rounding::Exact),
        Err(PricingError::Arithmetic(
            ArithmeticError::FractionalMinorUnit
        ))
    );
    for n in [0, 1, 3, 100, i64::MAX] {
        let q = schedule
            .quote(amount(n), amount(n), Rounding::NearestTiesAwayFromZero)
            .unwrap();
        assert_eq!(q.net.checked_add(q.discount), Ok(amount(n)));
        assert_eq!(q.net, amount(if n == 3 { 1 } else { 0 }));
    }
}
