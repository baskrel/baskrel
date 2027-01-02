//! A two-slot price oracle shared by ordinary tests and cargo-fuzz.
use baskrel_cart::{
    grouped::{Discount, DiscountScope, FixedAllocation, LeafWeight},
    grouped_basket::*,
};
use baskrel_catalog::bundle::*;
use baskrel_tax::{Rate, RoundAt};
use baskrel_values::Money;

pub fn check(data: [u8; 8]) {
    check_with(data, |_| ());
}

pub fn check_with(data: [u8; 8], inspect: impl FnOnce(&Receipt)) {
    let mode = data[0] % 3;
    let fixed = mode == 0;
    let shared = fixed && data[1] & 1 == 1;
    let units = 1 + u32::from(data[2] % 3);
    let currency = *b"CAD";
    let parent = 1 + i64::from(data[3]);
    let a = 1 + i64::from(data[4]);
    let b = 1 + i64::from(data[5]);
    let pricing = match mode {
        0 => GroupedPricing::Fixed {
            minor: parent,
            currency,
        },
        1 => GroupedPricing::Dynamic,
        _ => GroupedPricing::BasePlus {
            minor: parent,
            currency,
        },
    };
    let definition = GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 2,
        max_slots: 2,
        pricing,
        return_policy: GroupedReturnPolicy::Component,
        groups: vec![SelectionGroup {
            id: 1,
            min_slots: 2,
            max_slots: 2,
            choices: (2..=4)
                .map(|variant_id| GroupedChoice {
                    variant_id,
                    max_count: 1,
                    target: ChoiceTarget::Physical {
                        location_id: 1,
                        stock_variant_id: 9,
                        quantity_thousandths: 500,
                    },
                })
                .collect(),
        }],
    };
    let catalog = PreparedGrouped::new(vec![definition]).unwrap();
    let mut basket = Basket::new();
    let mut current = vec![];
    let taxable = OwnedTreatment::Taxable(vec![Rate {
        revision_id: 1,
        code: None,
        ppm: 100000,
        compound: false,
    }]);
    let mut charges = vec![];
    let mut discounts = vec![];
    let mut allocations = vec![];
    let charge = |path, minor, treatment| ChargeInput {
        path,
        price: Money::from_minor(minor, currency),
        quantity_thousandths: 1000,
        treatment,
        offer_revision: Some((10, 2)),
    };
    if mode != 1 {
        charges.push(charge(vec![], parent, taxable.clone()));
    }
    if fixed {
        allocations.push(FixedAllocation {
            path: vec![],
            weights: vec![
                LeafWeight {
                    path: vec![0],
                    weight: 1,
                },
                LeafWeight {
                    path: vec![1],
                    weight: 1 + u64::from(data[6] % 8),
                },
            ],
        });
    } else {
        charges.push(charge(vec![0], a, taxable));
        charges.push(charge(vec![1], b, OwnedTreatment::ZeroRated));
        discounts.push(Discount {
            id: 1,
            scope: DiscountScope::Component(vec![0]),
            basis_points: 5000,
            allow_stack: data[7] & 1 == 0,
        });
    }
    discounts.push(Discount {
        id: 2,
        scope: DiscountScope::Parent(vec![]),
        basis_points: 5000,
        allow_stack: true,
    });
    let terms = AcceptedTerms {
        revisions: vec![(1, 2)],
        charges,
        offer_revisions: discounts.iter().map(|d| (d.id, 3)).collect(),
        discounts,
        allocations,
        rounding: RoundAt::Line,
        confirmed_discount: None,
    };
    for id in 1..=if shared { 2 } else { 1 } {
        let selection = GroupedSelection {
            parent_variant_id: 1,
            picks: [2, 2 + id as i64]
                .into_iter()
                .map(|variant_id| GroupPick {
                    group_id: 1,
                    variant_id,
                    count: 1,
                    nested: None,
                })
                .collect(),
        };
        let item = GroupedItem {
            id,
            selection: selection.clone(),
            units,
            terms: terms.clone(),
        };
        let auth = Authorization {
            selection,
            units,
            terms: terms.clone(),
        };
        let result = basket.put_authorized(&catalog, item, Some(&auth), false);
        if !fixed && data[7] & 1 == 1 {
            assert!(result.is_err());
            return;
        }
        result.unwrap();
        current.push((id, terms.clone()));
    }
    let available = Availability {
        eligible: &[1, 2, 3, 4].into(),
        remaining: &[((1, 9), 6000)].into(),
    };
    let groups: &[&[u64]] = if shared { &[&[1, 2]] } else { &[] };
    let receipt = basket
        .receipt_with_sharing(&catalog, &current, &available, &[], RoundAt::Line, groups)
        .unwrap();
    // Half-off parent and exempt second part, quarter-price first part.
    // Ten percent tax rounds on the exact discounted basis, not the settled net.
    let n = i64::from(units);
    let (net, tax, base) = match mode {
        0 if shared => (n * parent, (n * parent + 5) / 10, 2 * n * parent),
        0 => (n * ((parent + 1) / 2), n * ((parent + 10) / 20), n * parent),
        _ => {
            let p = if mode == 2 { parent } else { 0 };
            (
                n * ((a + 2) / 4 + (b + 1) / 2 + (p + 1) / 2),
                n * ((a + 20) / 40 + (p + 10) / 20),
                n * (a + b + p),
            )
        }
    };
    assert_eq!(
        (receipt.net.minor, receipt.tax.minor, receipt.gross.minor),
        (net, tax, net + tax)
    );
    let mut allocated = [0; 3];
    let mut discount = 0;
    for (_, q) in &receipt.grouped {
        assert_eq!(q.charges.len(), (1 + mode as usize) * units as usize);
        discount += q.totals.discount.minor;
        for part in &q.allocations {
            let x = &part.original;
            allocated[0] += x.net.minor;
            allocated[1] += x.tax.minor;
            allocated[2] += x.gross.minor;
        }
    }
    for line in &receipt.shared {
        assert_eq!(line.units.len(), units as usize * 2);
        for u in &line.units {
            discount += u.charge.quoted.discount.minor;
            assert_eq!(u.allocations.len(), 2);
            assert_eq!(
                u.allocations
                    .iter()
                    .map(|p| p.original.gross.minor)
                    .sum::<i64>(),
                u.assessment.gross.minor
            );
            for part in &u.allocations {
                let x = &part.original;
                allocated[0] += x.net.minor;
                allocated[1] += x.tax.minor;
                allocated[2] += x.gross.minor;
            }
        }
    }
    assert_eq!(allocated, [net, tax, net + tax]);
    assert_eq!(discount, base - net);
    inspect(&receipt);
}
