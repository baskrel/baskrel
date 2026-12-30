#![no_main]

use baskrel_tax::{Assessment, Status};
use baskrel_values::Money;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: (u64, u64, u64)| {
    let (amount, total, split) = input;
    let total = total.max(2);
    let split = 1 + split % (total - 1);
    let gross = Money::from_minor((amount >> 1) as i64, "CAD");
    let sale = Assessment {
        status: Status::Exempt,
        net: gross,
        tax: Money::from_minor(0, "CAD"),
        gross,
        components: vec![],
    };
    let first = sale.credit(0, split, total).unwrap();
    let last = sale.credit(split, total, total).unwrap();
    assert_eq!(first.gross.minor + last.gross.minor, -gross.minor);

    // Check half-up settlement independently, even at the largest quantities.
    let numerator = u128::from(gross.minor as u64) * u128::from(split);
    let divisor = u128::from(total);
    let rounded = numerator / divisor + u128::from(2 * (numerator % divisor) >= divisor);
    assert_eq!(first.gross.minor, -(rounded as i64));
});
