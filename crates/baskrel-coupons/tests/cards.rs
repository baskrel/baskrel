use baskrel_coupons::*;
use baskrel_values::Money;
fn cash(n: i64) -> Money<u8> {
    Money::from_minor(n, 1)
}

#[test]
fn reservations_lock_value_and_retries_cannot_reopen_or_redebit() {
    let mut card = GiftCard::new(42, cash(1000), Some(50)).unwrap();
    assert_eq!(card.reserve(1, cash(600), 49), Ok(State::Held));
    assert_eq!(card.reserve(1, cash(600), 50), Ok(State::Held));
    assert_eq!(card.reserve(1, cash(599), 49), Err(Error::Conflict));
    assert_eq!(card.reserve(2, cash(401), 49), Err(Error::Insufficient));
    assert_eq!(card.reserve(2, cash(400), 49), Ok(State::Held));
    assert_eq!(card.available(), cash(0));
    assert_eq!(card.capture(1), Ok(()));
    assert_eq!(card.capture(1), Ok(()));
    assert_eq!(card.release(1), Err(Error::Conflict));
    assert_eq!(card.reserve(1, cash(600), 51), Ok(State::Captured));
    assert_eq!(card.balance(), cash(400));
    assert_eq!(card.available(), cash(0));
    assert_eq!(card.release(2), Ok(()));
    assert_eq!(card.release(2), Ok(()));
    assert_eq!(card.capture(2), Err(Error::Conflict));
    assert_eq!(card.reserve(2, cash(400), 49), Ok(State::Released));
    assert_eq!(card.available(), cash(400));
    assert_eq!(card.reserve(3, cash(1), 50), Err(Error::Expired));
}

#[test]
fn zero_imported_balance_cannot_be_spent_and_negative_credit_is_rejected() {
    assert!(GiftCard::new(42, cash(-1), None).is_err());
    let mut card = GiftCard::new(42, cash(0), None).unwrap();
    assert_eq!(card.reserve(1, cash(1), 0), Err(Error::Insufficient));
    let mut card = GiftCard::new(42, cash(i64::MAX), None).unwrap();
    for amount in [cash(-1), cash(0), Money::from_minor(1, 2)] {
        assert_eq!(card.reserve(1, amount, 0), Err(Error::InvalidEvidence));
    }
    assert_eq!(card.reserve(1, cash(i64::MAX), 0), Ok(State::Held));
    assert_eq!(card.reserve(2, cash(1), 0), Err(Error::Insufficient));
    assert_eq!(card.capture(1), Ok(()));
    assert_eq!(card.balance(), cash(0));
}
