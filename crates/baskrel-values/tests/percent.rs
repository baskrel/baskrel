use baskrel_values::{ArithmeticError, Money, Rounding};

#[test]
fn basis_points_preserve_sign_require_rounding_and_handle_large_values() {
    let cents = |value| Money::from_minor(value, "CAD");
    for value in [i64::MIN, i64::MAX, 0] {
        assert_eq!(
            cents(value).basis_points(10_000, Rounding::Exact),
            Ok(cents(value))
        );
    }
    assert_eq!(
        cents(i64::MAX).basis_points(10_001, Rounding::Exact),
        Err(ArithmeticError::FractionalMinorUnit)
    );
    assert_eq!(
        cents(i64::MAX).basis_points(20_000, Rounding::Exact),
        Err(ArithmeticError::Overflow)
    );
    for amount in [-1, 1] {
        assert_eq!(
            cents(amount).basis_points(5000, Rounding::Exact),
            Err(ArithmeticError::FractionalMinorUnit)
        );
        assert_eq!(
            cents(amount).basis_points(5000, Rounding::NearestTiesAwayFromZero),
            Ok(cents(amount))
        );
    }
}

#[test]
fn every_basis_point_rate_rounds_signed_amounts_before_narrowing() {
    // A fixed seed pairs each rate with a reproducible full-width amount.
    let mut sample = 42_i64;
    for rate in 0..=u16::MAX {
        sample = sample
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        for minor in [i64::MIN, -9_999, sample, 9_999, i64::MAX] {
            let product = i128::from(minor) * i128::from(rate);
            let rounded = product.signum() * ((product.abs() + 5_000) / 10_000);
            let expected = i64::try_from(rounded)
                .map(|value| Money::from_minor(value, "CAD"))
                .map_err(|_| ArithmeticError::Overflow);
            assert_eq!(
                Money::from_minor(minor, "CAD")
                    .basis_points(rate, Rounding::NearestTiesAwayFromZero),
                expected,
                "minor={minor}, rate={rate}"
            );
        }
    }
}
