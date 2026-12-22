use baskrel_values::{ArithmeticError, ExactAmount, Money, Quantity, Rounding};
fn cash(n: i64) -> Money<u8> {
    Money::from_minor(n, 1)
}
#[test]
fn measured_value_retains_its_unit_precision_and_currency_until_settlement() {
    let price = cash(99).per("kg");
    let exact = price
        .exact_total(Quantity::from_thousandths(100, "kg"))
        .unwrap();
    assert_eq!(exact, ExactAmount::from_parts(cash(9), 900_000).unwrap());
    assert_eq!(
        exact.settle(Rounding::Exact),
        Err(ArithmeticError::FractionalMinorUnit)
    );
    assert_eq!(
        exact.settle(Rounding::NearestTiesAwayFromZero),
        Ok(cash(10))
    );
    assert_eq!(
        price.exact_total(Quantity::from_thousandths(100, "lb")),
        Err(ArithmeticError::UnitMismatch)
    );
    assert_eq!(
        exact.checked_add(Money::from_minor(0, 2).into()),
        Err(ArithmeticError::CurrencyMismatch)
    );
    assert_eq!(
        exact
            .checked_sub(cash(10).into())
            .unwrap()
            .checked_add(cash(10).into()),
        Ok(exact)
    );
}
#[test]
fn reject_noncanonical_fraction_and_out_of_range_values() {
    assert!(ExactAmount::from_parts(cash(0), 1_000_000).is_err());
    let max = cash(i64::MAX);
    assert_eq!(
        ExactAmount::from(max).checked_add(cash(1).into()),
        Err(ArithmeticError::Overflow)
    );
    assert_eq!(
        max.per(())
            .exact_total(Quantity::from_thousandths(i64::MAX, ())),
        Err(ArithmeticError::Overflow)
    );
    for value in [i64::MAX, i64::MIN] {
        let measured = cash(value)
            .per(())
            .exact_total(Quantity::from_thousandths(1000, ()))
            .unwrap();
        assert_eq!(measured.settle(Rounding::Exact), Ok(cash(value)));
    }
}
