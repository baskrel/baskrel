use baskrel_tax::{Error, allocate_discount};
use baskrel_values::Money;
fn cash(n: i64) -> Money<u8> {
    Money::from_minor(n, 1)
}

#[test]
fn every_small_discount_is_conserved_and_never_exceeds_an_eligible_line() {
    for a in 0..=12 {
        for b in 0..=12 {
            for c in 0..=12 {
                let total = a + b + c;
                for discount in 0..=total {
                    let shares =
                        allocate_discount(cash(discount), &[cash(a), cash(b), cash(c)]).unwrap();
                    assert_eq!(shares.iter().map(|v| v.minor).sum::<i64>(), discount);
                    for (share, base) in shares.iter().zip([a, b, c]) {
                        assert!((0..=base).contains(&share.minor));
                        assert!(
                            total == 0 || (total * share.minor - base * discount).abs() < total
                        );
                    }
                }
            }
        }
    }
    assert_eq!(
        allocate_discount(cash(2), &[cash(1); 3]).unwrap(),
        [cash(1), cash(1), cash(0)]
    );
    assert_eq!(
        allocate_discount(cash(1), &[cash(1), cash(4)]).unwrap(),
        [cash(0), cash(1)]
    );
}

#[test]
fn do_not_allocate_an_invalid_discount() {
    for (d, a) in [(-1, 1), (2, 1), (1, 0), (0, -1)] {
        assert_eq!(allocate_discount(cash(d), &[cash(a)]), Err(Error::Amount));
    }
    assert_eq!(
        allocate_discount(cash(1), &[Money::from_minor(2, 0)]),
        Err(Error::Currency)
    );
    assert_eq!(allocate_discount(cash(0), &[]), Err(Error::Empty));
    assert_eq!(
        allocate_discount(cash(i64::MAX), &[cash(i64::MAX)]).unwrap(),
        [cash(i64::MAX)]
    );
}
