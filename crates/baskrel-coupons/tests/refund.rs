use baskrel_coupons::{Error, GiftCard, State};
use baskrel_values::Money;

fn cad(minor: i64) -> Money<&'static str> {
    Money::from_minor(minor, "CAD")
}

#[test]
fn restore_only_captured_units_and_keep_active_holds_and_original_expiry() {
    let mut card = GiftCard::new(1, cad(1000), Some(20)).unwrap();
    card.reserve(1, cad(400), 10).unwrap();
    card.reserve(2, cad(600), 10).unwrap();
    assert_eq!(card.refund(1, 7, cad(100), 11), Err(Error::Conflict));
    card.release(1).unwrap();
    assert_eq!(card.refund(1, 7, cad(100), 11), Err(Error::Conflict));
    card.capture(2).unwrap();
    card.reserve(3, cad(400), 12).unwrap();

    let credit = card.refund(2, 7, cad(100), 13).unwrap();
    assert!(!credit.replayed);
    assert_eq!(credit.refunded, cad(100));
    assert_eq!(card.balance(), cad(500));
    assert_eq!(card.available(), cad(100));
    assert_eq!(card.reserve(2, cad(600), 13), Ok(State::Captured));
    assert_eq!(card.release(2), Err(Error::Conflict));
    assert_eq!(card.refund(2, 7, cad(101), 13), Err(Error::Conflict));
    assert_eq!(card.refund(2, 8, cad(501), 13), Err(Error::Insufficient));
    let second = card.refund(2, 8, cad(500), 19).unwrap();
    assert_eq!(second.refunded, cad(600));
    let retry = card.refund(2, 7, cad(100), 20).unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.refunded, cad(600));
    card.capture(3).unwrap();
    assert_eq!(card.refund(3, 7, cad(100), 20), Err(Error::Conflict));
    assert_eq!(card.refund(3, 9, cad(400), 20), Err(Error::Expired));
    assert_eq!(card.balance(), cad(600));
    assert_eq!(card.reserve(4, cad(600), 20), Err(Error::Expired));
}

#[test]
fn fully_refunded_credit_can_be_spent_again_without_reopening_a_capture() {
    let mut card = GiftCard::new(1, cad(i64::MAX), None).unwrap();
    assert_eq!(card.refund(1, 7, cad(1), 0), Err(Error::Conflict));
    card.reserve(1, cad(i64::MAX), 0).unwrap();
    card.capture(1).unwrap();
    for (id, amount) in [
        (0, cad(1)),
        (1, cad(0)),
        (1, cad(-1)),
        (1, Money::from_minor(1, "USD")),
    ] {
        assert_eq!(card.refund(1, id, amount, 0), Err(Error::InvalidEvidence));
    }
    card.refund(1, u64::MAX, cad(1), 0).unwrap();
    assert_eq!(
        card.refund(1, 1, cad(i64::MAX), 0),
        Err(Error::Insufficient)
    );
    card.refund(1, 1, cad(i64::MAX - 1), 0).unwrap();
    card.reserve(2, cad(i64::MAX), 0).unwrap();
    card.capture(2).unwrap();
    assert_eq!(card.refund(1, 2, cad(1), 0), Err(Error::Insufficient));
    assert_eq!(
        card.refund(2, 1, cad(i64::MAX - 1), 0),
        Err(Error::Conflict)
    );
    assert_eq!(card.balance(), cad(0));
}
