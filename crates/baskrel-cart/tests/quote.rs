use baskrel_cart::{Applied, Kind, Line, Promotion, SpendBasis, Totals, quote};
use baskrel_pricing::Tier;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};

type Cash = Money<u8>;
type Entry = Line<'static, u8, u64>;
fn cash(n: i64) -> Cash {
    Money::from_minor(n, 1)
}
const RATES: [Rate; 1] = [Rate {
    revision_id: 7,
    code: None,
    ppm: 50_000,
    compound: false,
}];
fn product(id: u64, price: i64, qty: i64, eligible: bool) -> Entry {
    Line {
        id,
        kind: Kind::Product {
            unit_price: cash(price).per(99),
            quantity: Quantity::from_thousandths(qty, 99),
            eligible,
        },
        treatment: Treatment::Taxable(&RATES),
    }
}
fn charge(id: u64, kind: Kind<u8, u64>) -> Entry {
    Line {
        id,
        kind,
        treatment: Treatment::Taxable(&RATES),
    }
}
const TIERS: [Tier; 2] = [Tier::new(0, 1500), Tier::new(100, 2000)];
fn offer(basis: SpendBasis) -> Promotion<'static, u8> {
    Promotion::Tiered {
        tiers: &TIERS,
        basis,
    }
}

#[test]
fn quote_keeps_measured_products_exclusions_fees_and_delivery_explainable() {
    let basket = [
        product(1, 117, 100, true),
        product(2, 100, 1000, false),
        charge(3, Kind::Shipping(cash(10))),
        charge(4, Kind::Fee(cash(5))),
    ];
    let result = quote(&basket, offer(SpendBasis::Eligible), RoundAt::Line).unwrap();
    // 11.7 minus 15% leaves 9.945 cents. Rounding before tax would add a cent.
    assert_eq!(
        result.totals,
        Totals {
            merchandise: cash(112),
            discount: cash(2),
            shipping: cash(10),
            fees: cash(5),
            net: cash(125),
            tax: cash(6),
            gross: cash(131)
        }
    );
    let first = &result.lines[0];
    assert_eq!(first.id, 1);
    assert_eq!(first.kind, basket[0].kind);
    assert_eq!(first.base.scaled(), 117_000_000_000);
    assert_eq!(first.reduction.scaled(), 17_550_000_000);
    assert_eq!(first.discount, cash(2));
    assert_eq!(first.assessment.components[0].rate, RATES[0]);
    assert_eq!(first.assessment.tax, cash(0));
    assert_eq!(
        result.promotion,
        Applied::Tiered {
            tier: TIERS[0],
            basis: SpendBasis::Eligible,
            spend: first.base
        }
    );
    assert_eq!(
        result.lines.iter().map(|l| l.id).collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    assert!(result.lines[1..].iter().all(|l| l.discount == cash(0)));
    let all = quote(&basket, offer(SpendBasis::Merchandise), RoundAt::Line).unwrap();
    assert_eq!(all.totals.discount, cash(3));
    assert_eq!(all.totals.gross, cash(130));
}

#[test]
fn repricing_does_not_carry_private_terms_and_shipping_never_qualifies() {
    let mut basket = [
        product(1, 999, 100, true),
        charge(2, Kind::Shipping(cash(500))),
    ];
    let before = quote(&basket, offer(SpendBasis::Merchandise), RoundAt::Line).unwrap();
    assert_eq!(before.totals.discount, cash(15));
    basket[0] = product(1, 1000, 100, true);
    let after = quote(&basket, offer(SpendBasis::Merchandise), RoundAt::Line).unwrap();
    assert_eq!(after.totals.discount, cash(20));
    let guest = quote(&basket, Promotion::None, RoundAt::Line).unwrap();
    assert_eq!(guest.promotion, Applied::None);
    assert_eq!(guest.totals.discount, cash(0));
    assert_eq!(guest.totals.gross, cash(630));
}

#[test]
fn fixed_coupon_uses_exact_eligible_weights_and_credits_reverse_settled_components() {
    let basket = [
        product(1, 99, 100, true),
        product(2, 99, 100, true),
        product(3, 200, 1000, false),
        charge(4, Kind::Shipping(cash(10))),
    ];
    let bill = quote(&basket, Promotion::Fixed(cash(1)), RoundAt::Line).unwrap();
    assert_eq!(bill.promotion, Applied::Fixed(cash(1)));
    assert_eq!(
        bill.lines
            .iter()
            .map(|l| l.discount.minor)
            .collect::<Vec<_>>(),
        [1, 0, 0, 0]
    );
    assert_eq!(bill.lines[0].reduction.scaled(), 5_000_000_000);
    assert_eq!(bill.totals.net, cash(229));
    assert_eq!(bill.totals.gross, cash(240));
    let mut balance = bill.totals.gross;
    for line in bill.lines {
        for (from, to) in [(0, 1), (1, 3)] {
            balance = balance
                .checked_add(line.assessment.credit(from, to, 3).unwrap().gross)
                .unwrap();
        }
    }
    assert_eq!(balance, cash(0));
    assert!(quote(&basket, Promotion::Fixed(cash(20)), RoundAt::Line).is_err());
}

#[test]
fn reject_ambiguous_lines_and_unusable_inputs_before_quoting() {
    let product_line = product(1, 100, 1000, true);
    let empty: [Entry; 0] = [];
    let check = |lines: &[Entry]| assert!(quote(lines, Promotion::None, RoundAt::Line).is_err());
    check(&empty);
    check(&[charge(2, Kind::Shipping(cash(1)))]);
    check(&[product_line, product_line]);
    check(&[product_line, charge(1, Kind::Fee(cash(1)))]);
    check(&[product(1, 1, 0, true)]);
    check(&[product(1, -1, -1000, true)]);
    check(&[product(1, 1, -1, true)]);
    check(&[product(1, 0, -1, true)]);
    check(&[
        product_line,
        charge(2, Kind::Shipping(Money::from_minor(0, 2))),
    ]);
    check(&[Line {
        treatment: Treatment::Taxable(&[]),
        ..product_line
    }]);
    check(&[product_line, product(2, i64::MAX, 1000, false)]);
    check(&[Line {
        kind: Kind::Product {
            unit_price: cash(100).per(1),
            quantity: Quantity::from_thousandths(1000, 2),
            eligible: true,
        },
        ..product_line
    }]);
    assert!(
        quote(
            &[product_line],
            Promotion::Fixed(Money::from_minor(1, 2)),
            RoundAt::Line
        )
        .is_err()
    );
}

#[test]
fn all_small_measured_splits_conserve_the_coupon_and_the_charge() {
    // Tenths of a cent exercise ties, no-charge products and allocations
    // where the rounded merchandise cannot fund the confirmed discount.
    for a in 1..=30 {
        for b in 1..=30 {
            let lines = [
                product(1, a, 100, true),
                product(2, b, 100, true),
                product(3, 11, 1000, false),
            ];
            let subtotal = (a + 5) / 10 + (b + 5) / 10;
            for coupon in 0..=(a + b) / 10 {
                let result = quote(&lines, Promotion::Fixed(cash(coupon)), RoundAt::Line);
                if coupon > subtotal || (coupon * 10 == a + b && subtotal != coupon) {
                    assert!(result.is_err());
                    continue;
                }
                let bill = result.unwrap();
                assert_eq!(bill.totals.net, cash(subtotal + 11 - coupon));
                assert_eq!(bill.totals.discount, cash(coupon));
                assert_eq!(bill.lines[2].discount, cash(0));
                assert_eq!(
                    bill.lines
                        .iter()
                        .map(|l| l.assessment.gross.minor)
                        .sum::<i64>(),
                    bill.totals.gross.minor
                );
                assert_eq!(
                    bill.totals.gross.minor,
                    bill.totals.net.minor + bill.totals.tax.minor
                );
            }
        }
    }
}

#[test]
fn tax_is_based_on_exact_delivery_before_settlement_even_with_coupon() {
    use baskrel_cart::quote_with_shipping;
    use baskrel_values::ExactAmount;

    let basket = [
        product(1, 100, 1000, true),
        charge(2, Kind::Shipping(cash(10))),
        charge(3, Kind::Fee(cash(10))),
    ];
    let freight = ExactAmount::from_parts(cash(9), 600_000).unwrap();
    let promo = Promotion::Fixed(cash(4));
    let settled = quote(&basket, promo, RoundAt::Line).unwrap();
    let exact = quote_with_shipping(&basket, promo, RoundAt::Line, 2, freight).unwrap();
    assert_eq!(exact.lines[1].base, freight);
    assert_eq!(exact.lines[1].assessment.tax, cash(0));
    assert_eq!(settled.lines[1].assessment.tax, cash(1));
    assert_eq!(exact.totals.shipping, cash(10));
    assert_eq!(exact.totals.gross, cash(122));
    assert_eq!(exact.lines[0].discount, cash(4));
    for (id, value) in [
        (1, cash(100).into()),
        (3, freight),
        (4, freight),
        (2, cash(11).into()),
        (2, Money::from_minor(10, 2).into()),
    ] {
        assert!(quote_with_shipping(&basket, promo, RoundAt::Line, id, value).is_err());
    }
}
