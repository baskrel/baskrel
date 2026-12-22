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
