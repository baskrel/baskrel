use baskrel_pricing::{PricingError, Schedule, Tier};
use baskrel_values::{ExactAmount, Money};
fn amount(n: i64, micros: u32) -> ExactAmount<u8> {
    ExactAmount::from_parts(Money::from_minor(n, 1), micros).unwrap()
}

#[test]
fn fractional_spend_does_not_prematurely_qualify_for_a_discount() {
    let tiers = [Tier::new(0, 0), Tier::new(100, 1)];
    let schedule = Schedule::new(1, &tiers).unwrap();
    let base = amount(0, 1);
    assert_eq!(
        schedule.quote_exact(base, amount(99, 999_999)).unwrap().net,
        base
    );
    let quote = schedule.quote_exact(base, amount(100, 0)).unwrap();
    assert_eq!(quote.tier, tiers[1]);
    assert_eq!(quote.discount.scaled(), 1);
    assert_eq!(quote.net.scaled(), 9_999);
    assert_eq!(quote.net.checked_add(quote.discount), Ok(base));
    assert!(
        schedule
            .quote_exact(quote.net, quote.qualifying_spend)
            .is_err()
    );
}

#[test]
fn wrong_currency_negative_and_full_reductions() {
    let tiers = [Tier::new(0, 10000)];
    let schedule = Schedule::new(1, &tiers).unwrap();
    let max = amount(i64::MAX, 0);
    assert_eq!(schedule.quote_exact(max, max).unwrap().net, amount(0, 0));
    let foreign = Money::from_minor(0, 2).into();
    let negative = amount(0, 0).checked_sub(amount(0, 1)).unwrap();
    for (bad, error) in [
        (foreign, PricingError::CurrencyMismatch),
        (negative, PricingError::NegativeAmount),
    ] {
        assert_eq!(&schedule.quote_exact(max, bad).unwrap_err(), &error);
        assert_eq!(&schedule.quote_exact(bad, max).unwrap_err(), &error);
    }
}
