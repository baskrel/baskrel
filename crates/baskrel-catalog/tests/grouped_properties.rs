//! Deterministic small exhaustive oracles for grouped catalogue decisions.
use baskrel_catalog::bundle::*;
use std::collections::{BTreeMap, BTreeSet};

const SEED: u64 = 0x1650_2027;

fn physical(variant_id: i64, stock_variant_id: i64, amount: i64) -> GroupedChoice {
    GroupedChoice {
        variant_id,
        max_count: 1,
        target: ChoiceTarget::Physical {
            location_id: 1,
            stock_variant_id,
            quantity_thousandths: amount,
        },
    }
}

pub(crate) fn fixture() -> Vec<GroupedDefinition> {
    vec![
        GroupedDefinition {
            parent_variant_id: 10,
            min_slots: 2,
            max_slots: 2,
            pricing: GroupedPricing::Dynamic,
            return_policy: GroupedReturnPolicy::WholeLine,
            groups: vec![
                SelectionGroup {
                    id: 1,
                    min_slots: 1,
                    max_slots: 1,
                    choices: vec![GroupedChoice {
                        variant_id: 20,
                        max_count: 1,
                        target: ChoiceTarget::Grouped,
                    }],
                },
                SelectionGroup {
                    id: 2,
                    min_slots: 1,
                    max_slots: 1,
                    choices: vec![physical(30, 101, 500)],
                },
            ],
        },
        GroupedDefinition {
            parent_variant_id: 20,
            min_slots: 1,
            max_slots: 1,
            pricing: GroupedPricing::Dynamic,
            return_policy: GroupedReturnPolicy::WholeLine,
            groups: vec![SelectionGroup {
                id: 3,
                min_slots: 1,
                max_slots: 1,
                choices: vec![physical(11, 101, 250), physical(12, 102, 500)],
            }],
        },
    ]
}

pub(crate) fn selection(leaf: i64) -> GroupedSelection {
    GroupedSelection {
        parent_variant_id: 10,
        picks: vec![
            GroupPick {
                group_id: 1,
                variant_id: 20,
                count: 1,
                nested: Some(Box::new(GroupedSelection {
                    parent_variant_id: 20,
                    picks: vec![GroupPick {
                        group_id: 3,
                        variant_id: leaf,
                        count: 1,
                        nested: None,
                    }],
                })),
            },
            GroupPick {
                group_id: 2,
                variant_id: 30,
                count: 1,
                nested: None,
            },
        ],
    }
}

#[test]
fn generated_capacity_matches_small_exhaustive_reference() {
    let prepared = PreparedGrouped::new(fixture()).unwrap();
    let mut state = SEED;
    for case in 0..512 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let x = state;
        let stock_a = ((x & 7) as i64) * 250;
        let stock_b = (((x >> 3) & 7) as i64) * 250;
        let holds_a = (((x >> 6) & 3) as i64) * 250;
        let holds_b = (((x >> 8) & 3) as i64) * 250;
        let loose_a = (((x >> 10) & 3) as i64) * 250;
        let loose_b = (((x >> 12) & 3) as i64) * 250;
        let mask = (x >> 14) & 31;
        let ids = [10, 20, 30, 11, 12];
        let eligible: BTreeSet<_> = ids
            .into_iter()
            .enumerate()
            .filter_map(|(i, id)| ((mask >> i) & 1 == 1).then_some(id))
            .collect();
        let remaining = BTreeMap::from([
            ((1, 101), (stock_a - holds_a).max(0)),
            ((1, 102), (stock_b - holds_b).max(0)),
        ]);
        let other = BTreeMap::from([((1, 101), loose_a), ((1, 102), loose_b)]);
        let facts = GroupedStockFacts {
            eligible: &eligible,
            remaining: &remaining,
            other_demand: &other,
        };
        let available_a = (stock_a - holds_a - loose_a).max(0);
        let available_b = (stock_b - holds_b - loose_b).max(0);
        // Enumerate both recipes and every possible positive copy count.
        // Even four mandatory 500-unit picks exceed the largest bin (1750).
        let mut maxima = [0_u64; 2];
        for (index, leaf) in [11, 12].into_iter().enumerate() {
            if ![10, 20, 30, leaf].iter().all(|id| eligible.contains(id)) {
                continue;
            }
            for copies in 1..=3 {
                let (a, b) = if leaf == 11 {
                    (500 + 250, 0)
                } else {
                    (500, 500)
                };
                if copies * a <= available_a && copies * b <= available_b {
                    maxima[index] = copies as u64;
                }
            }
        }
        let [max_a, max_b] = maxima;
        let partial = GroupedSelection {
            parent_variant_id: 10,
            picks: vec![],
        };
        let context = format!("seed={SEED:#x} case={case} bits={x:#x}");
        assert_eq!(
            prepared.can_complete(&partial, &facts).unwrap(),
            max_a > 0 || max_b > 0,
            "{context}"
        );
        assert_eq!(
            prepared.maximum_identical(&selection(11), &facts).unwrap(),
            GroupedMaximum::Finite(max_a),
            "{context}"
        );
        assert_eq!(
            prepared.maximum_identical(&selection(12), &facts).unwrap(),
            GroupedMaximum::Finite(max_b),
            "{context}"
        );
    }
}

#[test]
fn generated_nested_identity_and_invalid_graphs() {
    let prepared = PreparedGrouped::new(fixture()).unwrap();
    let eligible = BTreeSet::from([10, 20, 30, 11, 12]);
    let invalid_stock = BTreeMap::from([((1, 101), -1)]);
    let other = BTreeMap::new();
    let invalid_facts = GroupedStockFacts {
        eligible: &eligible,
        remaining: &invalid_stock,
        other_demand: &other,
    };
    assert_eq!(
        prepared.can_complete(
            &GroupedSelection {
                parent_variant_id: 10,
                picks: vec![],
            },
            &invalid_facts,
        ),
        Err(GroupedCapacityError::InvalidFacts)
    );
    for leaf in [11, 12] {
        let original = selection(leaf);
        let mut reordered = original.clone();
        reordered.picks.reverse();
        assert_eq!(
            prepared.expand(&original, 1000).unwrap(),
            prepared.expand(&reordered, 1000).unwrap(),
            "seed={SEED:#x} leaf={leaf}"
        );
        let mut invalid = original.clone();
        invalid.picks[0].count = 0;
        assert!(
            prepared.expand(&invalid, 1000).is_err(),
            "seed={SEED:#x} leaf={leaf}"
        );
    }
    let mut shared = fixture();
    shared[1].groups[0].choices[1] = physical(12, 101, 250);
    let prepared = PreparedGrouped::new(shared).unwrap();
    let a = prepared.expand(&selection(11), 1000).unwrap();
    let b = prepared.expand(&selection(12), 1000).unwrap();
    assert_ne!(a.selection, b.selection);
    assert_eq!(
        a.leaves
            .iter()
            .map(|l| (l.location_id, l.stock_variant_id, l.quantity_thousandths))
            .collect::<Vec<_>>(),
        b.leaves
            .iter()
            .map(|l| (l.location_id, l.stock_variant_id, l.quantity_thousandths))
            .collect::<Vec<_>>()
    );
    let mut cycle = fixture();
    cycle[1].groups[0].choices = vec![GroupedChoice {
        variant_id: 10,
        max_count: 1,
        target: ChoiceTarget::Grouped,
    }];
    assert!(PreparedGrouped::new(cycle).is_err());
    for depth in 1..=34 {
        check_chain(depth);
    }
}

pub(crate) fn check_chain(depth: i64) {
    let mut chain = Vec::new();
    for id in 1..=depth {
        let target = if id == depth {
            physical(100, 100, 250)
        } else {
            GroupedChoice {
                variant_id: id + 1,
                max_count: 1,
                target: ChoiceTarget::Grouped,
            }
        };
        chain.push(GroupedDefinition {
            parent_variant_id: id,
            min_slots: 1,
            max_slots: 1,
            pricing: GroupedPricing::Dynamic,
            return_policy: GroupedReturnPolicy::WholeLine,
            groups: vec![SelectionGroup {
                id: 1,
                min_slots: 1,
                max_slots: 1,
                choices: vec![target],
            }],
        });
    }
    assert_eq!(
        PreparedGrouped::new(chain).is_ok(),
        depth <= 32,
        "depth={depth}"
    );
}
