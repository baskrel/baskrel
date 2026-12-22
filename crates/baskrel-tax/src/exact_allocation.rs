use super::Error;
use baskrel_values::{ExactAmount, Money};
use num_bigint::BigUint;
use std::cmp::Reverse;

/// Split a confirmed whole minor-unit discount in proportion to eligible exact prices.
/// Preserve the coupon at ExactAmount precision, awarding residual units by
/// largest remainder and breaking ties in input order. Pass the shares to
/// calculate_allocated for the separate settlement into monetary minor units.
pub fn allocate_exact_discount<C: Copy + Eq>(
    discount: Money<C>,
    eligible: &[ExactAmount<C>],
) -> Result<Vec<ExactAmount<C>>, Error> {
    if eligible.is_empty() {
        return Err(Error::Empty);
    }
    let mut total = BigUint::default();
    for line in eligible {
        if line.currency != discount.currency {
            return Err(Error::Currency);
        }
        total += BigUint::try_from(line.scaled()).map_err(|_| Error::Amount)?;
    }
    let mut remaining = ExactAmount::from(discount).scaled();
    let target = BigUint::try_from(remaining).map_err(|_| Error::Amount)?;
    if target > total {
        return Err(Error::Amount);
    }
    if remaining == 0 {
        return Ok(vec![ExactAmount::from(discount); eligible.len()]);
    }

    // The product can exceed i128 even when each final share fits comfortably.
    let mut parts = Vec::with_capacity(eligible.len());
    let mut fractions = Vec::with_capacity(eligible.len());
    for (index, line) in eligible.iter().enumerate() {
        let numerator = &target * line.scaled().unsigned_abs();
        let floor = &numerator / &total;
        let remainder = numerator - &floor * &total;
        let share = i128::try_from(floor).map_err(|_| Error::Overflow)?;
        parts.push(share);
        remaining -= share;
        fractions.push((Reverse(remainder), index));
    }
    // Only a nonintegral share can receive a residual unit. Its ceiling
    // cannot exceed the eligible price because the coupon is at most total.
    let count = usize::try_from(remaining).map_err(|_| Error::Overflow)?;
    fractions.sort_unstable();
    for (_, index) in fractions.into_iter().take(count) {
        parts[index] += 1;
    }
    parts
        .into_iter()
        .map(|n| ExactAmount::from_scaled(n, discount.currency).map_err(|_| Error::Overflow))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    const SCALE: i128 = ExactAmount::<u8>::SCALE;
    fn cash(n: i64) -> Money<u8> {
        Money::from_minor(n, 1)
    }
    fn exact(n: i128) -> ExactAmount<u8> {
        ExactAmount::from_scaled(n, 1).unwrap()
    }

    #[test]
    fn fractions_of_a_cent_participate_and_ties_use_input_order() {
        let part = exact(4 * SCALE / 10);
        assert_eq!(
            allocate_exact_discount(cash(1), &[part, exact(0), part, part]).unwrap(),
            [
                exact(SCALE / 3 + 1),
                exact(0),
                exact(SCALE / 3),
                exact(SCALE / 3)
            ]
        );
        assert_eq!(
            allocate_exact_discount(cash(1), &[exact(SCALE), exact(2 * SCALE)]).unwrap(),
            [exact(SCALE / 3), exact(2 * SCALE / 3 + 1)]
        );
    }

    #[test]
    fn maximum_coupon_and_large_fractional_bases_do_not_overflow_products() {
        let max = ExactAmount::from(cash(i64::MAX)).scaled();
        let left = exact(max - 1);
        let right = exact(1);
        assert_eq!(
            allocate_exact_discount(cash(i64::MAX), &[left, right]).unwrap(),
            [left, right]
        );
        let half = exact(max / 2);
        assert_eq!(
            allocate_exact_discount(cash(i64::MAX), &[left, left]).unwrap(),
            [half, half]
        );
    }

    #[test]
    fn reject_invalid_inputs_before_applying_a_discount() {
        assert_eq!(allocate_exact_discount(cash(0), &[]), Err(Error::Empty));
        assert_eq!(
            allocate_exact_discount(cash(0), &[exact(-1)]),
            Err(Error::Amount)
        );
        assert_eq!(
            allocate_exact_discount(cash(-1), &[exact(SCALE)]),
            Err(Error::Amount)
        );
        assert_eq!(
            allocate_exact_discount(cash(1), &[exact(SCALE - 1)]),
            Err(Error::Amount)
        );
        assert_eq!(
            allocate_exact_discount(cash(0), &[Money::from_minor(0, 2).into()]),
            Err(Error::Currency)
        );
    }

    #[test]
    fn every_quarter_cent_combination_preserves_the_coupon_and_bounds_each_share() {
        for a in 0..=8 {
            for b in 0..=8 {
                for c in 0..=8 {
                    let weights = [a, b, c];
                    let total = a + b + c;
                    let bases = weights.map(|w| exact(w * SCALE / 4));
                    for n in 0..=total / 4 {
                        let parts = allocate_exact_discount(cash(n as i64), &bases).unwrap();
                        assert_eq!(parts.len(), bases.len());
                        assert_eq!(
                            parts.iter().map(ExactAmount::scaled).sum::<i128>(),
                            n * SCALE
                        );
                        for (part, weight) in parts.iter().zip(weights) {
                            assert!((0..=weight * SCALE / 4).contains(&part.scaled()));
                            let deviation = (part.scaled() * total - n * SCALE * weight).abs();
                            assert!(total == 0 || deviation < total);
                        }
                    }
                }
            }
        }
    }
}
