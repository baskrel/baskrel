use baskrel_tax::{Line, Mode, Rate, RoundAt, Treatment, calculate};
use baskrel_values::Money;

type Amount = Money<&'static str>;
fn cash(cents: i64) -> Amount {
    Money::from_minor(cents, "USD")
}
fn rate(id: i64, ppm: u32, compound: bool) -> Rate {
    Rate {
        revision_id: id,
        code: None,
        ppm,
        compound,
    }
}
fn product(amount: i64, rates: &[Rate]) -> Line<'_, &'static str> {
    Line {
        amount: cash(amount),
        discount: cash(0),
        mode: Mode::Exclusive,
        treatment: Treatment::Taxable(rates),
    }
}

#[test]
fn tax_is_on_the_discounted_line_and_keeps_each_revision() {
    let rates = [rate(1, 50_000, false), rate(2, 99_750, false)];
    let line = Line {
        discount: cash(200),
        ..product(2200, &rates)
    };
    let bill = calculate(&[line], RoundAt::Line).unwrap();
    assert_eq!(
        (bill.net, bill.tax, bill.gross),
        (cash(2000), cash(300), cash(2300))
    );
    let parts = &bill.lines[0].components;
    assert_eq!(
        parts
            .iter()
            .map(|c| (&c.rate, c.amount))
            .collect::<Vec<_>>(),
        [(&rates[0], cash(100)), (&rates[1], cash(200))]
    );
}

fn parts(cents: i64, mode: Mode, rates: &[Rate]) -> Vec<i64> {
    let bill = calculate(
        &[Line {
            mode,
            ..product(cents, rates)
        }],
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(bill.net.minor + bill.tax.minor, bill.gross.minor);
    assert_eq!(
        if mode == Mode::Inclusive {
            bill.gross
        } else {
            bill.net
        },
        cash(cents)
    );
    bill.lines[0]
        .components
        .iter()
        .map(|c| c.amount.minor)
        .collect()
}

#[test]
fn compound_tax_uses_unrounded_prior_taxes_and_unwinds_in_reverse() {
    let rates = [
        rate(1, 100_000, true),
        rate(2, 50_000, false),
        rate(3, 75_000, true),
    ];
    assert_eq!(parts(14, Mode::Exclusive, &rates), [1, 1, 1]);
    assert_eq!(parts(4000, Mode::Exclusive, &rates), [420, 200, 347]);
    assert_eq!(parts(4967, Mode::Inclusive, &rates), [420, 200, 347]);
    let many: Vec<_> = (1..=10).map(|id| rate(id, 100_000, true)).collect();
    assert_eq!(
        parts(10_000_000_000, Mode::Exclusive, &many).last(),
        Some(&2_357_947_691)
    );
}

#[test]
fn shipping_has_distinct_intermediate_precision_and_inclusive_ties_round_down() {
    let rate_a = [rate(1, 55_555, false)];
    assert_eq!(parts(9, Mode::Exclusive, &rate_a), [0]);
    assert_eq!(parts(9, Mode::Shipping, &rate_a), [1]);
    assert_eq!(parts(3, Mode::Inclusive, &[rate(1, 200_000, false)]), [0]);
}

#[test]
fn two_rates_match_independent_closed_forms_for_every_cent() {
    let rates = [rate(1, 50_000, false), rate(2, 99_750, false)];
    for n in 0..=10_000 {
        assert_eq!(
            parts(n, Mode::Exclusive, &rates),
            [(n + 10) / 20, (399 * n + 2000) / 4000]
        );
        assert_eq!(
            parts(n, Mode::Inclusive, &rates),
            [(200 * n + 2299) / 4599, (399 * n + 2299) / 4599]
        );
    }
}

use baskrel_tax::{Error, Status};

#[test]
fn explicit_zero_and_exempt_reasons_remain_distinct_from_missing_rates() {
    let empty = product(100, &[]);
    assert_eq!(calculate(&[empty], RoundAt::Line), Err(Error::MissingRate));
    for (treatment, status) in [
        (Treatment::ZeroRated, Status::ZeroRated),
        (Treatment::Exempt, Status::Exempt),
        (Treatment::CustomerExempt, Status::CustomerExempt),
    ] {
        let bill = calculate(&[Line { treatment, ..empty }], RoundAt::Line).unwrap();
        assert_eq!(bill.gross, cash(100));
        assert_eq!(bill.tax, cash(0));
        assert_eq!(bill.lines[0].status, status);
        assert!(bill.lines[0].components.is_empty());
    }
}

#[test]
fn invalid_inputs_and_inconsistent_revisions_fail_the_entire_invoice() {
    let rates = [rate(1, 10_000, false)];
    let good = product(50, &rates);
    let usd = Money::from_minor(1, "EUR");
    let check = |line, err| assert_eq!(calculate(&[good, line], RoundAt::Line), Err(err));
    check(
        Line {
            amount: usd,
            ..good
        },
        Error::Currency,
    );
    check(
        Line {
            discount: usd,
            ..good
        },
        Error::Currency,
    );
    for amount in [-1, i64::MIN, 51] {
        check(
            Line {
                discount: cash(amount),
                ..good
            },
            Error::Amount,
        );
    }
    check(product(-1, &rates), Error::Amount);
    for invalid in [
        Rate {
            code: Some("FED".into()),
            ..rate(1, 10_000, false)
        },
        Rate {
            code: Some("  ".into()),
            ..rate(2, 1, false)
        },
        Rate {
            code: Some("FED\nLOCAL".into()),
            ..rate(2, 1, false)
        },
        Rate {
            code: Some("x".repeat(65)),
            ..rate(2, 1, false)
        },
        rate(0, 1, false),
        rate(2, 0, false),
        rate(2, 1_000_001, false),
        rate(1, 10_001, false),
        rate(1, 10_000, true),
    ] {
        let invalid = [invalid];
        assert_eq!(
            calculate(&[good, product(0, &invalid)], RoundAt::Line),
            Err(Error::Rate)
        );
    }
    let duplicate = [rates[0].clone(), rates[0].clone()];
    assert_eq!(
        calculate(&[product(1, &duplicate)], RoundAt::Line),
        Err(Error::Rate)
    );
    assert_eq!(calculate::<u8>(&[], RoundAt::Line), Err(Error::Empty));
}

#[test]
fn settlement_is_checked_even_at_minor_unit_limits() {
    let rates = [rate(1, 1_000_000, false)];
    let max = product(i64::MAX, &rates);
    assert_eq!(calculate(&[max], RoundAt::Line), Err(Error::Overflow));
    assert_eq!(parts(i64::MAX, Mode::Inclusive, &rates), [i64::MAX / 2]);
    let zero = Line {
        treatment: Treatment::ZeroRated,
        ..max
    };
    assert_eq!(
        calculate(&[zero, zero], RoundAt::Line),
        Err(Error::Overflow)
    );
    let huge: Vec<_> = (1..=100).map(|id| rate(id, 1_000_000, true)).collect();
    assert_eq!(
        calculate(&[product(i64::MAX, &huge)], RoundAt::Line),
        Err(Error::Overflow)
    );
    let three = [
        rate(1, 1_000_000, false),
        rate(2, 1_000_000, false),
        rate(3, 1_000_000, false),
    ];
    assert_eq!(
        calculate(
            &[Line {
                mode: Mode::Inclusive,
                ..product(3, &three)
            }],
            RoundAt::Line
        )
        .unwrap()
        .net,
        cash(0)
    );
}

#[test]
fn subtotal_rounds_once_and_assigns_the_residual_deterministically() {
    let rates = [rate(1, 50_000, false), rate(2, 99_750, false)];
    let line = product(11, &rates);
    assert_eq!(
        calculate(&[line, line], RoundAt::Line).unwrap().tax,
        cash(4)
    );
    let bill = calculate(&[line, line], RoundAt::Subtotal).unwrap();
    assert_eq!(bill.tax, cash(3));
    assert_eq!(bill.gross, cash(25));
    assert_eq!(bill.lines[0].tax, cash(2));
    assert_eq!(bill.lines[1].tax, cash(1));
    assert_eq!(bill.lines[1].components[1].amount, cash(1));
    let line = product(4, &rates);
    assert_eq!(calculate(&[line], RoundAt::Subtotal).unwrap().tax, cash(1));
}

#[test]
fn subtotal_tax_survives_every_split_around_half_cent_boundaries() {
    for ppm in [4_999, 5_000, 5_001, 99_750, 994_999, 995_000, 995_001] {
        let rates = [rate(1, ppm, false)];
        let expected = cash((100 * i64::from(ppm) + 500_000) / 1_000_000);
        for split in 0..=100 {
            let lines = [product(split, &rates), product(100 - split, &rates)];
            let bill = calculate(&lines, RoundAt::Subtotal).unwrap();
            assert_eq!(bill.tax, expected, "{ppm} ppm, split at {split}");
            if ppm <= 5_001 {
                // The only possible cent goes to the larger line, first on ties.
                let first = if split >= 50 { expected } else { cash(0) };
                assert_eq!(bill.lines[0].tax, first, "{ppm} ppm, split at {split}");
            }
        }
    }
}

#[test]
fn a_negative_inclusive_net_is_never_silently_issued() {
    let rates: Vec<_> = (1..=4).map(|id| rate(id, 1_000_000, false)).collect();
    let line = Line {
        mode: Mode::Inclusive,
        ..product(3, &rates)
    };
    assert_eq!(
        calculate(&[line], RoundAt::Line),
        Err(Error::InconsistentRounding)
    );
    assert_eq!(calculate(&[line], RoundAt::Subtotal).unwrap().net, cash(1));
}

#[test]
fn partial_credits_reverse_each_original_component_exactly_once() {
    let rates = [rate(1, 50_000, false), rate(2, 99_750, false)];
    for amount in 0..=150 {
        let bill = calculate(&[product(amount, &rates)], RoundAt::Line).unwrap();
        let line = &bill.lines[0];
        for units in 2..=20 {
            for split in 1..units {
                let a = line.credit(0, split, units).unwrap();
                let b = line.credit(split, units, units).unwrap();
                assert_eq!(line.net.minor + a.net.minor + b.net.minor, 0);
                assert_eq!(line.gross.minor + a.gross.minor + b.gross.minor, 0);
                for credit in [&a, &b] {
                    assert_eq!(credit.gross.minor, credit.net.minor + credit.tax.minor);
                    assert!(credit.tax.minor <= 0 && credit.net.minor <= 0);
                    assert_eq!(credit.components.len(), 2);
                }
                for (i, rate) in rates.iter().enumerate() {
                    assert_eq!(a.components[i].rate, *rate);
                    assert_eq!(b.components[i].rate, *rate);
                    assert_eq!(
                        line.components[i].amount.minor
                            + a.components[i].amount.minor
                            + b.components[i].amount.minor,
                        0
                    );
                }
            }
        }
    }
}

#[test]
fn credits_reject_empty_reversed_and_excess_ranges() {
    let bill = calculate(&[product(20, &[rate(1, 50_000, false)])], RoundAt::Line).unwrap();
    let line = &bill.lines[0];
    for (from, to, total) in [(0, 0, 0), (1, 1, 2), (2, 1, 2), (1, 3, 2)] {
        assert_eq!(line.credit(from, to, total), Err(Error::CreditRange));
    }
    assert_eq!(line.credit(0, 1, 2).unwrap().tax, cash(-1));
    assert_eq!(line.credit(1, 2, 2).unwrap().tax, cash(0));
    assert_eq!(line.credit(0, u64::MAX, u64::MAX).unwrap().gross, cash(-21));
}

#[test]
fn settle_components_before_rounding_the_line_base() {
    let rates = [rate(1, 50_000, false), rate(2, 99_750, false)];
    let line = product(9, &rates);
    let sale = line.assess_with_fraction(900_000).unwrap();
    assert_eq!(
        (sale.net, sale.tax, sale.gross),
        (cash(10), cash(1), cash(11))
    );
    assert_eq!(sale.components[0].amount, cash(0));
    assert_eq!(sale.components[1].amount, cash(1));
    assert_eq!(
        product(10, &rates).assess_with_fraction(0).unwrap().tax,
        cash(2)
    );
    let sale = Line {
        discount: cash(15),
        ..product(24, &rates)
    }
    .assess_with_fraction(900_000)
    .unwrap();
    assert_eq!(sale.gross, cash(11));
    let shipping = Line {
        mode: Mode::Shipping,
        ..line
    };
    assert_eq!(shipping.assess_with_fraction(999_000).unwrap().tax, cash(2));
    assert_eq!(line.assess_with_fraction(999_000).unwrap().tax, cash(1));
    let vat = [rate(1, 200_000, false)];
    let inclusive = Line {
        mode: Mode::Inclusive,
        ..product(3, &vat)
    };
    assert_eq!(inclusive.assess_with_fraction(10_000).unwrap().net, cash(2));
}

#[test]
fn fractional_limits_and_equivalence_to_the_existing_whole_cent_path() {
    let rates = [rate(1, 50_000, false), rate(2, 99_750, true)];
    for mode in [Mode::Exclusive, Mode::Shipping, Mode::Inclusive] {
        let line = Line {
            mode,
            ..product(399, &rates)
        };
        assert_eq!(
            line.assess_with_fraction(0).unwrap(),
            calculate(&[line], RoundAt::Line).unwrap().lines[0]
        );
        assert_eq!(line.assess_with_fraction(1_000_000), Err(Error::Amount));
        assert_eq!(
            Line {
                amount: cash(i64::MAX),
                ..line
            }
            .assess_with_fraction(500_000),
            Err(Error::Overflow)
        );
    }
    assert_eq!(
        product(0, &[]).assess_with_fraction(1),
        Err(Error::MissingRate)
    );
    assert_eq!(
        product(-1, &rates).assess_with_fraction(999_999),
        Err(Error::Amount)
    );
}
