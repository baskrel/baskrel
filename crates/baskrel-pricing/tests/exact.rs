use baskrel_pricing::{PricingError, Schedule, Tier};
use baskrel_values::{ArithmeticError, ExactAmount, Money};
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
fn stacked_half_off_rejects_unrepresentable_halves() {
    let half_off = [Tier::new(0, 5_000)];
    let half = Schedule::new(1, &half_off).unwrap();
    let mut sample = 42_u64;
    for rate in 0..=10_000 {
        sample = sample
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        let micros = (sample >> 32) % 1_000_000;
        let base = amount((sample >> 1) as i64, micros as u32);
        let tiers = [Tier::new(0, rate)];
        let first = Schedule::new(1, &tiers)
            .unwrap()
            .quote_exact(base, base)
            .unwrap();
        let remaining = base.scaled() / 10_000 * i128::from(10_000 - rate);
        assert_eq!(first.net.scaled(), remaining, "rate={rate}");
        let second = half.quote_exact(first.net, base);
        if remaining % 2 == 0 {
            let quote = second.unwrap();
            assert_eq!(quote.net.scaled(), remaining / 2, "rate={rate}");
            assert_eq!(quote.discount, quote.net, "rate={rate}");
        } else {
            assert_eq!(
                second.unwrap_err(),
                PricingError::Arithmetic(ArithmeticError::FractionalMinorUnit),
                "rate={rate}"
            );
        }
    }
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
