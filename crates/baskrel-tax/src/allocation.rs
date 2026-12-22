use super::{Draft, Error, ExactAmount, Money, Rounding, SCALE, add, narrow};
use std::cmp::Reverse;

/// Split a fixed reduction among eligible lines in proportion to their amounts.
/// Resolve equal remainders in input order.
pub fn allocate_discount<C: Copy + Eq>(
    discount: Money<C>,
    eligible: &[Money<C>],
) -> Result<Vec<Money<C>>, Error> {
    if eligible.is_empty() {
        return Err(Error::Empty);
    }
    let mut total = 0;
    for line in eligible {
        if line.currency != discount.currency {
            return Err(Error::Currency);
        }
        if line.minor < 0 {
            return Err(Error::Amount);
        }
        total = add(total, line.minor)?;
    }
    if !(0..=total).contains(&discount.minor) {
        return Err(Error::Amount);
    }
    let shares = eligible
        .iter()
        .map(|v| i128::from(v.minor) * i128::from(discount.minor));
    let settled = distribute(shares, i128::from(total.max(1)))?;
    Ok(settled
        .into_iter()
        .map(|v| Money::from_minor(v, discount.currency))
        .collect())
}

pub(super) fn subtotal(micros: impl Iterator<Item = i128>) -> Result<Vec<i64>, Error> {
    distribute(micros, SCALE)
}

// Round the aggregate once (half up). Allocate the residual in descending
// fractional order, preserving input order on ties.
fn distribute(parts: impl Iterator<Item = i128>, denominator: i128) -> Result<Vec<i64>, Error> {
    let mut amounts = Vec::new();
    let mut fractions = Vec::new();
    let mut remainder = denominator / 2;
    for (i, part) in parts.enumerate() {
        amounts.push(narrow(part / denominator)?);
        let fraction = part % denominator;
        remainder = remainder.checked_add(fraction).ok_or(Error::Overflow)?;
        fractions.push((Reverse(fraction), i));
    }
    let count = usize::try_from(remainder / denominator).map_err(|_| Error::Overflow)?;
    fractions.sort_unstable();
    for (_, index) in fractions.into_iter().take(count) {
        amounts[index] = add(amounts[index], 1)?;
    }
    Ok(amounts)
}

pub(super) fn reconcile<C: Copy + Eq>(
    shares: &[(ExactAmount<C>, ExactAmount<C>)],
    discount: Money<C>,
    drafts: &mut [Draft<'_>],
) -> Result<(), Error> {
    let scale = ExactAmount::<C>::SCALE;
    let mut remaining = ExactAmount::from(discount).scaled();
    let mut residual = discount.minor;
    let mut fractions = Vec::new();
    for (i, (&(price, share), draft)) in shares.iter().zip(drafts.iter_mut()).enumerate() {
        remaining = remaining
            .checked_sub(share.scaled())
            .ok_or(Error::Overflow)?;
        if remaining < 0 {
            return Err(Error::Amount);
        }
        let settled = price
            .settle(Rounding::NearestTiesAwayFromZero)
            .map_err(|_| Error::Overflow)?;
        // Fully discounted lines must settle to zero, even on a tie.
        let reduction = if price == share {
            settled.minor
        } else {
            narrow(share.scaled() / scale)?
        };
        if reduction > residual {
            return Err(Error::InconsistentRounding);
        }
        residual -= reduction;
        draft.base = settled.minor - reduction;
        let fraction = share.scaled() % scale;
        if fraction > 0 && draft.base > 0 {
            fractions.push((Reverse(fraction), i));
        }
    }
    if remaining != 0 {
        return Err(Error::Amount);
    }
    let residual = usize::try_from(residual).map_err(|_| Error::Overflow)?;
    if residual > fractions.len() {
        return Err(Error::InconsistentRounding);
    }
    fractions.sort_unstable();
    for (_, i) in fractions.into_iter().take(residual) {
        drafts[i].base -= 1;
    }
    Ok(())
}
