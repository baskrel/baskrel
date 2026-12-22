use baskrel_values::{
    ArithmeticError as Error, Money, Quantity,
    Rounding::{Exact, NearestTiesAwayFromZero},
};

#[test]
fn a_price_applies_only_to_its_own_unit() {
    let price = Money::from_minor(800, "CAD").per("kg");
    assert_eq!(
        price.total(Quantity::from_thousandths(125, "kg"), Exact),
        Ok(Money::from_minor(100, "CAD"))
    );
    assert_eq!(
        price.total(Quantity::from_thousandths(1000, "box"), Exact),
        Err(Error::UnitMismatch)
    );
}

#[test]
fn fractional_minor_units_require_a_deliberate_choice_for_charges_and_refunds() {
    let half = Quantity::from_thousandths(500, "unit");
    for (cents, expected) in [(1, 1), (-1, -1), (3, 2), (-3, -2)] {
        let price = Money::from_minor(cents, "CAD").per("unit");
        assert_eq!(price.total(half, Exact), Err(Error::FractionalMinorUnit));
        assert_eq!(
            price.total(half, NearestTiesAwayFromZero),
            Ok(Money::from_minor(expected, "CAD"))
        );
    }
    let price = Money::from_minor(399, "CAD").per("unit");
    for (thousandths, minor) in [(125, 50), (-125, -50), (1, 0), (-1, 0)] {
        assert_eq!(
            price.total(
                Quantity::from_thousandths(thousandths, "unit"),
                NearestTiesAwayFromZero
            ),
            Ok(Money::from_minor(minor, "CAD"))
        );
    }
}

#[test]
fn large_intermediate_values_are_exact_and_final_overflow_is_reported() {
    for minor in [i64::MIN, i64::MAX] {
        let money = Money::from_minor(minor, "CAD");
        let price = money.per("unit");
        assert_eq!(
            price.total(Quantity::from_thousandths(1000, "unit"), Exact),
            Ok(money)
        );
        assert_eq!(
            price.total(Quantity::from_thousandths(2000, "unit"), Exact),
            Err(Error::Overflow)
        );
    }
}
