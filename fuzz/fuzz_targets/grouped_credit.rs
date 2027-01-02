#![no_main]
#[allow(dead_code)]
#[path = "../../crates/baskrel-cart/tests/pricing/mod.rs"]
mod pricing;
use baskrel_cart::grouped::AllocationKind;
use baskrel_cart::grouped_basket::ReturnTarget::*;
libfuzzer_sys::fuzz_target!(|input: &[u8]| {
    let Ok(mut data): Result<[u8; 8], _> = input.try_into() else {
        return;
    };
    data[7] &= !1;
    pricing::check_with(data, |sale| {
        let mut prior = vec![];
        let mut sums = [0i64; 4];
        let mut received = 0;
        let units = 1 + u32::from(data[2] % 3);
        let lines = if sale.shared.is_empty() { 1 } else { 2 };
        assert!(
            sale.credit(
                &prior,
                &Unit {
                    line: 1,
                    unit: units
                }
            )
            .is_err()
        );
        for line in 1..=lines {
            for index in 0..units {
                let unit = (index + u32::from(data[7])) % units;
                let first = usize::from((data[unit as usize] >> 2) & 1);
                let part = |i| Part {
                    line,
                    unit,
                    path: vec![i],
                    occurrence: vec![0],
                };
                let finish = match data[unit as usize + 4] % 3 {
                    0 => part(1 - first),
                    1 => Unit { line, unit },
                    _ if index + 1 == units => Line(line),
                    _ => part(1 - first),
                };
                for (step, target) in [part(first), finish].into_iter().enumerate() {
                    let plan = sale.credit(&prior, &target).unwrap();
                    assert_eq!(plan.goods[&(1, 9)], 500);
                    received += 500;
                    for share in plan.shares {
                        let a = share.allocation;
                        assert!(step != 0 || a.kind != AllocationKind::Base);
                        let x = &a.original;
                        for (sum, v) in sums.iter_mut().zip([
                            x.net.minor,
                            x.tax.minor,
                            x.gross.minor,
                            a.discount.minor,
                        ]) {
                            assert!(v >= 0);
                            *sum += v;
                        }
                    }
                    assert!(sums[2] <= sale.gross.minor);
                    prior.push(target.clone());
                    assert!(sale.credit(&prior, &target).is_err());
                }
            }
            assert!(sale.credit(&prior, &Line(line)).is_err());
        }
        let discount = sale
            .grouped
            .iter()
            .map(|(_, q)| q.totals.discount.minor)
            .chain(
                sale.shared
                    .iter()
                    .flat_map(|s| s.units.iter().map(|u| u.charge.quoted.discount.minor)),
            )
            .sum::<i64>();
        assert_eq!(
            sums,
            [sale.net.minor, sale.tax.minor, sale.gross.minor, discount]
        );
        assert_eq!(received, sale.demand[&(1, 9)]);
    });
});
