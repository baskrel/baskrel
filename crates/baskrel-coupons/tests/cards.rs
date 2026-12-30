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

#[test]
fn interleaved_orders_conserve_gift_card_value_across_retries() {
    for case in 1..=512_u32 {
        let mut seed = case;
        let mut draw = |limit: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % limit
        };
        let issued = 1 + draw(1000) as i64;
        let mut card = GiftCard::new(42, cash(issued), None).unwrap();
        let mut holds: Vec<(u64, i64)> = vec![];
        let mut captures: Vec<(u64, i64)> = vec![];
        let mut available = issued;
        for step in 1..=48 {
            let context = format!("case={case}, step={step}");
            match draw(5) {
                0 | 1 if !holds.is_empty() => {
                    let (id, amount) = holds.swap_remove(draw(holds.len()));
                    if draw(3) == 0 {
                        assert_eq!(card.release(id), Ok(()), "{context}");
                        assert_eq!(card.release(id), Ok(()), "{context}");
                    } else {
                        assert_eq!(card.capture(id), Ok(()), "{context}");
                        assert_eq!(card.capture(id), Ok(()), "{context}");
                        captures.push((id, amount));
                    }
                }
                2 if !captures.is_empty() => {
                    let index = draw(captures.len());
                    let (id, refundable) = captures[index];
                    assert_eq!(
                        card.refund(id, step, cash(refundable + 1), 0),
                        Err(Error::Insufficient),
                        "{context}"
                    );
                    let amount = 1 + draw(refundable as usize) as i64;
                    for replay in [false, true] {
                        let result = card.refund(id, step, cash(amount), 0);
                        assert_eq!(
                            result.map(|credit| credit.replayed),
                            Ok(replay),
                            "{context}"
                        );
                    }
                    captures[index].1 -= amount;
                    if amount == refundable {
                        captures.swap_remove(index);
                    }
                }
                _ => {
                    let amount = 1 + draw(issued as usize) as i64;
                    let result = card.reserve(step, cash(amount), 0);
                    if amount > available {
                        assert_eq!(result, Err(Error::Insufficient), "{context}");
                    } else {
                        assert_eq!(result, Ok(State::Held), "{context}");
                        assert_eq!(card.reserve(step, cash(amount), 0), result, "{context}");
                        holds.push((step, amount));
                    }
                }
            }
            let spent: i64 = captures.iter().map(|(_, n)| n).sum();
            let held: i64 = holds.iter().map(|(_, n)| n).sum();
            assert_eq!(card.balance(), cash(issued - spent), "{context}");
            available = issued - spent - held;
            assert_eq!(card.available(), cash(available), "{context}");
        }
    }
}
