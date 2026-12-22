use baskrel_values::{ArithmeticError as Error, Money, Quantity};

#[test]
fn balances_preserve_zero_and_refunds_and_reject_currency_mixing() {
    let amount = Money::from_minor(399, "CAD");
    let refund = Money::from_minor(-399, "CAD");
    let zero = Money::from_minor(0, "CAD");
    assert_eq!(amount.checked_add(refund), Ok(zero));
    assert_eq!(zero.checked_sub(amount), Ok(refund));
    let foreign = Money::from_minor(0, "USD");
    assert_eq!(zero.checked_add(foreign), Err(Error::CurrencyMismatch));
    assert_eq!(zero.checked_sub(foreign), Err(Error::CurrencyMismatch));
    assert_eq!(
        Money::from_minor(i64::MIN, "CAD").checked_sub(amount),
        Err(Error::Overflow)
    );
    assert_eq!(
        Money::from_minor(i64::MAX, "CAD").checked_add(amount),
        Err(Error::Overflow)
    );
}

#[test]
fn partial_stock_movements_preserve_unit_and_precision() {
    let stock = Quantity::from_thousandths(7250, "kg");
    let pick = Quantity::from_thousandths(125, "kg");
    let remaining = stock.checked_sub(pick).unwrap();
    assert_eq!(remaining, Quantity::from_thousandths(7125, "kg"));
    assert_eq!(remaining.checked_add(pick), Ok(stock));
    let cases = Quantity::from_thousandths(1000, "case");
    assert_eq!(stock.checked_add(cases), Err(Error::UnitMismatch));
    assert_eq!(stock.checked_sub(cases), Err(Error::UnitMismatch));
    assert_eq!(
        Quantity::from_thousandths(i64::MAX, "kg").checked_add(pick),
        Err(Error::Overflow)
    );
    assert_eq!(
        Quantity::from_thousandths(i64::MIN, "kg").checked_sub(pick),
        Err(Error::Overflow)
    );
}
