//! Keep a rational base through every compound step. Round only the final
//! components to the reference engine's intermediate precision.
use super::{Error, Mode, Rate};
use baskrel_values::ExactAmount;
use num_bigint::BigUint;

const PPM: u64 = 1_000_000;

struct Base {
    numerator: BigUint,
    denominator: BigUint,
}

impl Base {
    fn component(&self, ppm: u32, divisor: u64, precision: u64) -> Result<i128, Error> {
        let den = &self.denominator * divisor;
        let scaled = &self.numerator * (2 * u64::from(ppm) * precision);
        let rounded = (scaled + &den) / (den * 2u32);
        i128::try_from(rounded)
            .ok()
            .and_then(|n| n.checked_mul(i128::from(PPM / precision)))
            .ok_or(Error::Overflow)
    }
}

pub(super) fn micros<C>(
    amount: ExactAmount<C>,
    mode: Mode,
    rates: &[Rate],
) -> Result<Vec<i128>, Error> {
    let mut result = vec![0; rates.len()];
    let mut base = Base {
        numerator: BigUint::try_from(amount.scaled()).map_err(|_| Error::Amount)?,
        denominator: BigUint::from(ExactAmount::<C>::SCALE as u128),
    };
    let ordinary = rates.iter().enumerate().filter(|(_, r)| !r.compound);
    let compounds = rates.iter().enumerate().filter(|(_, r)| r.compound);
    let combined = ordinary.clone().try_fold(PPM, |sum, (_, r)| {
        sum.checked_add(u64::from(r.ppm)).ok_or(Error::Overflow)
    })?;
    if mode == Mode::Inclusive {
        for (i, rate) in compounds.rev() {
            base.denominator *= PPM + u64::from(rate.ppm);
            result[i] = base.component(rate.ppm, 1, PPM)?;
            base.numerator *= PPM;
        }
        for (i, rate) in ordinary {
            result[i] = base.component(rate.ppm, combined, PPM)?;
        }
    } else {
        // Shipping is evaluated in major units for two-decimal currencies.
        let precision = if mode == Mode::Shipping { 10_000 } else { PPM };
        for (i, rate) in ordinary {
            result[i] = base.component(rate.ppm, PPM, precision)?;
        }
        base.numerator *= combined;
        base.denominator *= PPM;
        for (i, rate) in compounds {
            result[i] = base.component(rate.ppm, PPM, precision)?;
            base.numerator *= PPM + u64::from(rate.ppm);
            base.denominator *= PPM;
        }
    }
    Ok(result)
}
