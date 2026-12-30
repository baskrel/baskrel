use baskrel_pricing::{Schedule, Tier};
use baskrel_tax::{ExactLine, Mode, Rate, RoundAt, Treatment, calculate_exact};
use baskrel_values::{ExactAmount, Money, Quantity};

type Cash = Money<&'static str>;
type Amount = ExactAmount<&'static str>;
fn cash(n: i64) -> Cash {
    Money::from_minor(n, "USD")
}
fn measured(price: i64, grams: i64) -> Amount {
    cash(price)
        .per("kg")
        .exact_total(Quantity::from_thousandths(grams, "kg"))
        .unwrap()
}
const RATES: [Rate; 1] = [Rate {
    revision_id: 1,
    code: None,
    ppm: 50_000,
    compound: false,
}];
fn line(amount: Amount, discount: Amount) -> ExactLine<'static, &'static str> {
    ExactLine {
        amount,
        discount,
        mode: Mode::Exclusive,
        treatment: Treatment::Taxable(&RATES),
    }
}

#[test]
fn measured_and_whole_lines_cross_the_half_cent_at_different_points() {
    let tiers = [Tier::new(0, 0)];
    let schedule = Schedule::new("USD", &tiers).unwrap();
    let base = measured(99, 100);
    let total = base.checked_add(cash(10).into()).unwrap();
    let quote = schedule.quote_exact(base, total).unwrap();
    let bill = calculate_exact(
        &[
            line(quote.base, quote.discount),
            line(cash(10).into(), cash(0).into()),
        ],
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(
        (bill.net, bill.tax, bill.gross),
        (cash(20), cash(1), cash(21))
    );
    assert_eq!(bill.lines[0].components[0].amount, cash(0));
    assert_eq!(bill.lines[1].components[0].amount, cash(1));
}

#[test]
fn a_confirmed_percentage_reaches_tax_before_both_price_and_discount_settle() {
    // 11.7 reduced by 15% is 9.945, just below the 5% tax boundary.
    let tiers = [Tier::new(0, 0), Tier::new(1000, 1500)];
    let schedule = Schedule::new("USD", &tiers).unwrap();
    let quote = schedule
        .quote_exact(measured(117, 100), cash(1000).into())
        .unwrap();
    assert_eq!(quote.net, Amount::from_parts(cash(9), 945_000).unwrap());
    let inputs = [
        line(quote.base, quote.discount),
        line(quote.base, quote.discount),
    ];
    let bill = calculate_exact(&inputs, RoundAt::Line).unwrap();
    assert_eq!(
        (bill.net, bill.tax, bill.gross),
        (cash(20), cash(0), cash(20))
    );
    let subtotal = calculate_exact(&inputs, RoundAt::Subtotal).unwrap();
    assert_eq!(subtotal.tax, cash(1));
    assert_eq!(subtotal.lines[0].tax, cash(1));
}

#[test]
fn allocated_coupon_reconciles_settled_lines_and_successive_credits() {
    use baskrel_tax::calculate_allocated;
    for (price, expected) in [(99, 19), (104, 19), (6, 1)] {
        let amount = measured(price, 100);
        let share = measured(5, 100);
        let items = [line(amount, share), line(amount, share)];
        let bill = calculate_allocated(&items, cash(1), RoundAt::Line).unwrap();
        assert_eq!(
            (bill.net, bill.tax, bill.gross),
            (cash(expected), cash(0), cash(expected))
        );
        assert_eq!(bill.lines[0].net.minor + 1, bill.lines[1].net.minor);
        assert!(calculate_allocated(&items, cash(2), RoundAt::Line).is_err());
    }
    let shares = baskrel_tax::allocate_discount(cash(5), &[cash(100), cash(200)]).unwrap();
    let inputs = [
        line(measured(999, 100), shares[0].into()),
        line(measured(1999, 100), shares[1].into()),
    ];
    let bill = calculate_allocated(&inputs, cash(5), RoundAt::Line).unwrap();
    assert_eq!(
        (bill.net, bill.tax, bill.gross),
        (cash(295), cash(15), cash(310))
    );
    for split in 1..=99 {
        let mut balance = bill.gross;
        for sale in &bill.lines {
            let a = sale.credit(0, split, 100).unwrap();
            let b = sale.credit(split, 100, 100).unwrap();
            assert_eq!(
                sale.components[0].amount.minor
                    + a.components[0].amount.minor
                    + b.components[0].amount.minor,
                0
            );
            balance = balance
                .checked_add(a.gross)
                .unwrap()
                .checked_add(b.gross)
                .unwrap();
        }
        assert_eq!(balance, cash(0));
    }
}

#[test]
fn refuse_currency_mismatch_overflow_and_negative_post_discount_bases() {
    use baskrel_tax::Error;
    let zero = cash(0).into();
    let small = measured(9, 100);
    let wrong = Money::from_minor(1, "EUR").into();
    for (item, error) in [
        (line(wrong, zero), Error::Currency),
        (line(small, wrong), Error::Currency),
        (line(small, cash(1).into()), Error::Amount),
        (line(cash(i64::MAX).into(), zero), Error::Overflow),
    ] {
        assert_eq!(
            calculate_exact(&[line(small, zero), item], RoundAt::Line),
            Err(error)
        );
    }
}

#[test]
fn residual_cents_cannot_leave_a_charge_on_a_fully_discounted_line() {
    use baskrel_tax::{Error, calculate_allocated};
    let half = measured(5, 100);
    let free = line(half, half);
    let paid = line(cash(10).into(), half);
    for (lines, index) in [([paid.clone(), free.clone()], 1), ([free, paid], 0)] {
        let bill = calculate_allocated(&lines, cash(1), RoundAt::Line).unwrap();
        assert_eq!(bill.lines[index].gross, cash(0));
        assert_eq!(bill.gross, cash(10));
    }
    let full = measured(95, 100);
    let item = line(full, full);
    assert_eq!(
        calculate_allocated(&[item.clone(), item], cash(19), RoundAt::Line),
        Err(Error::InconsistentRounding)
    );
    let small = measured(4, 100);
    let tiny = line(small, small);
    assert_eq!(
        calculate_allocated(
            &[tiny.clone(), tiny, line(measured(2, 100), measured(2, 100))],
            cash(1),
            RoundAt::Line
        ),
        Err(Error::InconsistentRounding)
    );
}

#[test]
fn every_thousandth_of_a_unit_matches_an_independent_discount_and_tax_fraction() {
    let tiers = [Tier::new(0, 1500)];
    let schedule = Schedule::new("USD", &tiers).unwrap();
    for grams in 0..=1000 {
        let base = measured(399, grams);
        let quote = schedule.quote_exact(base, cash(500).into()).unwrap();
        let result = calculate_exact(&[line(base, quote.discount)], RoundAt::Line).unwrap();
        // 399 * grams/1000 * 17/20, with 1/20 tax. Each possible tax
        // fraction is a multiple of 1/400000, safely away from a double round.
        let numerator = 399 * grams * 17;
        assert_eq!(result.net, cash((numerator + 10000) / 20000));
        assert_eq!(result.tax, cash((numerator + 200000) / 400000));
    }
}

#[test]
fn successive_measured_returns_reconcile_each_settled_compound_tax() {
    for case in 1..=512_u32 {
        let mut seed = case;
        let mut draw = |limit| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % limit
        };
        let grams = 101 + i64::from(draw(899));
        let rates = [
            RATES[0].clone(),
            Rate {
                revision_id: 2,
                code: None,
                ppm: 1 + draw(150_000),
                compound: true,
            },
        ];
        let item = ExactLine {
            treatment: Treatment::Taxable(&rates),
            ..line(measured(1 + i64::from(draw(5000)), grams), cash(0).into())
        };
        let bill = calculate_exact(&[item.clone(), item], RoundAt::Subtotal).unwrap();
        for sale in &bill.lines {
            let mut through = 0;
            let mut refunded = [0; 3];
            while through < grams {
                let previous = through;
                through = grams.min(previous + 1 + i64::from(draw(50)));
                let credit = sale
                    .credit(previous as u64, through as u64, grams as u64)
                    .unwrap();
                let parts = [&credit.components[0], &credit.components[1]];
                assert_eq!(parts.map(|p| &p.rate), rates.each_ref(), "case {case}");
                assert_eq!(
                    credit.tax.minor,
                    parts[0].amount.minor + parts[1].amount.minor
                );
                assert_eq!(credit.gross.minor, credit.net.minor + credit.tax.minor);
                for (i, (original, adjustment)) in [
                    (sale.net, credit.net),
                    (sale.components[0].amount, parts[0].amount),
                    (sale.components[1].amount, parts[1].amount),
                ]
                .into_iter()
                .enumerate()
                {
                    refunded[i] -= adjustment.minor;
                    // Each cumulative refund is within half a cent, with ties rounded up.
                    let error = 2 * (refunded[i] * grams - original.minor * through);
                    assert!(
                        -grams < error && error <= grams,
                        "case {case}, {through}g, part {i}"
                    );
                }
            }
        }
    }
}
