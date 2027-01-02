use baskrel_catalog::bundle::*;
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn partial_selection_cannot_complete_when_remaining_group_is_out_of_stock() {
    let physical = |variant_id| GroupedChoice {
        variant_id,
        max_count: 1,
        target: ChoiceTarget::Physical {
            location_id: 1,
            stock_variant_id: variant_id,
            quantity_thousandths: 1000,
        },
    };
    let prepared = PreparedGrouped::new(vec![GroupedDefinition {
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
                choices: vec![physical(20)],
            },
            SelectionGroup {
                id: 2,
                min_slots: 1,
                max_slots: 1,
                choices: vec![physical(30)],
            },
        ],
    }])
    .unwrap();
    let partial = GroupedSelection {
        parent_variant_id: 10,
        picks: vec![GroupPick {
            group_id: 1,
            variant_id: 20,
            count: 1,
            nested: None,
        }],
    };
    // Abundant stock for the first group cannot fill the second group's slot.
    let stock = BTreeMap::from([((1, 20), 100_000), ((1, 30), 0)]);
    let eligible = BTreeSet::from([10, 20, 30]);
    let other = BTreeMap::new();
    let facts = GroupedStockFacts {
        eligible: &eligible,
        remaining: &stock,
        other_demand: &other,
    };
    assert!(!prepared.can_complete(&partial, &facts).unwrap());
}

#[test]
fn crossing_groups_find_alternative_to_greedy_choice() {
    let physical = |variant_id| GroupedChoice {
        variant_id,
        max_count: 1,
        target: ChoiceTarget::Physical {
            location_id: 1,
            stock_variant_id: variant_id,
            quantity_thousandths: 1000,
        },
    };
    let prepared = PreparedGrouped::new(vec![GroupedDefinition {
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
                choices: vec![physical(20), physical(30)],
            },
            SelectionGroup {
                id: 2,
                min_slots: 1,
                max_slots: 1,
                choices: vec![physical(20)],
            },
        ],
    }])
    .unwrap();
    let partial = GroupedSelection {
        parent_variant_id: 10,
        picks: vec![],
    };
    let stock = BTreeMap::from([((1, 20), 1000), ((1, 30), 1000)]);
    let eligible = BTreeSet::from([10, 20, 30]);
    let other = BTreeMap::new();
    let facts = GroupedStockFacts {
        eligible: &eligible,
        remaining: &stock,
        other_demand: &other,
    };
    assert!(prepared.can_complete(&partial, &facts).unwrap());
}

#[test]
fn maximum_combines_measured_shared_stock_and_other_demand() {
    let choice = |variant_id, quantity_thousandths| GroupedChoice {
        variant_id,
        max_count: 1,
        target: ChoiceTarget::Physical {
            location_id: 1,
            stock_variant_id: 40,
            quantity_thousandths,
        },
    };
    let prepared = PreparedGrouped::new(vec![GroupedDefinition {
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
                choices: vec![choice(20, 250)],
            },
            SelectionGroup {
                id: 2,
                min_slots: 1,
                max_slots: 1,
                choices: vec![choice(30, 500)],
            },
        ],
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 10,
        picks: vec![
            GroupPick {
                group_id: 1,
                variant_id: 20,
                count: 1,
                nested: None,
            },
            GroupPick {
                group_id: 2,
                variant_id: 30,
                count: 1,
                nested: None,
            },
        ],
    };
    let stock = BTreeMap::from([((1, 40), 2500)]);
    let other = BTreeMap::from([((1, 40), 250)]);
    let eligible = BTreeSet::from([10, 20, 30]);
    let facts = GroupedStockFacts {
        eligible: &eligible,
        remaining: &stock,
        other_demand: &other,
    };
    assert_eq!(
        prepared.maximum_identical(&selection, &facts).unwrap(),
        GroupedMaximum::Finite(3)
    );
    let excessive = BTreeMap::from([((1, 40), 4000)]);
    let overdrawn = GroupedStockFacts {
        eligible: &eligible,
        remaining: &stock,
        other_demand: &excessive,
    };
    assert_eq!(
        prepared.maximum_identical(&selection, &overdrawn).unwrap(),
        GroupedMaximum::Finite(0)
    );
    let ineligible = BTreeSet::from([10, 20]);
    let facts = GroupedStockFacts {
        eligible: &ineligible,
        ..facts
    };
    assert_eq!(
        prepared.maximum_identical(&selection, &facts).unwrap(),
        GroupedMaximum::Finite(0)
    );
}

#[test]
fn large_slot_requirement_is_indeterminate_not_impossible() {
    let prepared = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 10,
        min_slots: 1_000_000,
        max_slots: 1_000_000,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 1,
            min_slots: 1_000_000,
            max_slots: 1_000_000,
            choices: vec![GroupedChoice {
                variant_id: 20,
                max_count: 1_000_000,
                target: ChoiceTarget::Physical {
                    location_id: 1,
                    stock_variant_id: 20,
                    quantity_thousandths: 1,
                },
            }],
        }],
    }])
    .unwrap();
    let partial = GroupedSelection {
        parent_variant_id: 10,
        picks: vec![],
    };
    let stock = BTreeMap::from([((1, 20), 1_000_000)]);
    let eligible = BTreeSet::from([10, 20]);
    let other = BTreeMap::new();
    let facts = GroupedStockFacts {
        eligible: &eligible,
        remaining: &stock,
        other_demand: &other,
    };
    assert_eq!(
        prepared.can_complete(&partial, &facts),
        Err(GroupedCapacityError::LimitExceeded)
    );
}

#[test]
fn repeated_nested_choice_can_use_distinct_child_recipes() {
    let child = |id| GroupedChoice {
        variant_id: id,
        max_count: 1,
        target: ChoiceTarget::Physical {
            location_id: 1,
            stock_variant_id: id,
            quantity_thousandths: 1000,
        },
    };
    let prepared = PreparedGrouped::new(vec![
        GroupedDefinition {
            parent_variant_id: 10,
            min_slots: 2,
            max_slots: 2,
            pricing: GroupedPricing::Dynamic,
            return_policy: GroupedReturnPolicy::WholeLine,
            groups: vec![SelectionGroup {
                id: 1,
                min_slots: 2,
                max_slots: 2,
                choices: vec![GroupedChoice {
                    variant_id: 20,
                    max_count: 2,
                    target: ChoiceTarget::Grouped,
                }],
            }],
        },
        GroupedDefinition {
            parent_variant_id: 20,
            min_slots: 1,
            max_slots: 1,
            pricing: GroupedPricing::Dynamic,
            return_policy: GroupedReturnPolicy::WholeLine,
            groups: vec![SelectionGroup {
                id: 2,
                min_slots: 1,
                max_slots: 1,
                choices: vec![child(30), child(40)],
            }],
        },
    ])
    .unwrap();
    let partial = GroupedSelection {
        parent_variant_id: 10,
        picks: vec![GroupPick {
            group_id: 1,
            variant_id: 20,
            count: 1,
            nested: Some(Box::new(GroupedSelection {
                parent_variant_id: 20,
                picks: vec![],
            })),
        }],
    };
    let stock = BTreeMap::from([((1, 30), 1000), ((1, 40), 1000)]);
    let eligible = BTreeSet::from([10, 20, 30, 40]);
    let other = BTreeMap::new();
    let facts = GroupedStockFacts {
        eligible: &eligible,
        remaining: &stock,
        other_demand: &other,
    };
    assert!(prepared.can_complete(&partial, &facts).unwrap());
}

#[test]
fn small_crossing_fixture_matches_exhaustive_oracle() {
    let physical = |variant_id| GroupedChoice {
        variant_id,
        max_count: 1,
        target: ChoiceTarget::Physical {
            location_id: 1,
            stock_variant_id: variant_id,
            quantity_thousandths: 1000,
        },
    };
    let prepared = PreparedGrouped::new(vec![GroupedDefinition {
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
                choices: vec![physical(20), physical(30)],
            },
            SelectionGroup {
                id: 2,
                min_slots: 1,
                max_slots: 1,
                choices: vec![physical(20), physical(30)],
            },
        ],
    }])
    .unwrap();
    let partial = GroupedSelection {
        parent_variant_id: 10,
        picks: vec![],
    };
    for a in 0..=2 {
        for b in 0..=2 {
            for mask in 0..4 {
                let stock = BTreeMap::from([((1, 20), a * 1000), ((1, 30), b * 1000)]);
                let mut eligible = BTreeSet::from([10]);
                if mask & 1 != 0 {
                    eligible.insert(20);
                }
                if mask & 2 != 0 {
                    eligible.insert(30);
                }
                let other = BTreeMap::new();
                let facts = GroupedStockFacts {
                    eligible: &eligible,
                    remaining: &stock,
                    other_demand: &other,
                };
                let expected = [20, 30].into_iter().any(|x| {
                    [20, 30].into_iter().any(|y| {
                        eligible.contains(&x)
                            && eligible.contains(&y)
                            && i64::from(x == 20) + i64::from(y == 20) <= a
                            && i64::from(x == 30) + i64::from(y == 30) <= b
                    })
                });
                assert_eq!(
                    prepared.can_complete(&partial, &facts).unwrap(),
                    expected,
                    "{a} {b} {mask}"
                );
            }
        }
    }
}

#[test]
fn empty_optional_configuration_has_no_stock_limit() {
    let prepared = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 10,
        min_slots: 0,
        max_slots: 1,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 1,
            min_slots: 0,
            max_slots: 1,
            choices: vec![GroupedChoice {
                variant_id: 20,
                max_count: 1,
                target: ChoiceTarget::Physical {
                    location_id: 1,
                    stock_variant_id: 20,
                    quantity_thousandths: 1000,
                },
            }],
        }],
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 10,
        picks: vec![],
    };
    let eligible = BTreeSet::from([10]);
    let stock = BTreeMap::new();
    let facts = GroupedStockFacts {
        eligible: &eligible,
        remaining: &stock,
        other_demand: &stock,
    };
    assert!(prepared.can_complete(&selection, &facts).unwrap());
    assert_eq!(
        prepared.maximum_identical(&selection, &facts).unwrap(),
        GroupedMaximum::Unbounded
    );
}

#[test]
fn duplicate_input_picks_are_not_silently_merged() {
    let prepared = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 10,
        min_slots: 2,
        max_slots: 2,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 1,
            min_slots: 2,
            max_slots: 2,
            choices: vec![GroupedChoice {
                variant_id: 20,
                max_count: 2,
                target: ChoiceTarget::Physical {
                    location_id: 1,
                    stock_variant_id: 20,
                    quantity_thousandths: 1000,
                },
            }],
        }],
    }])
    .unwrap();
    let pick = GroupPick {
        group_id: 1,
        variant_id: 20,
        count: 1,
        nested: None,
    };
    let partial = GroupedSelection {
        parent_variant_id: 10,
        picks: vec![pick.clone(), pick],
    };
    let stock = BTreeMap::from([((1, 20), 2000)]);
    let eligible = BTreeSet::from([10, 20]);
    let other = BTreeMap::new();
    let facts = GroupedStockFacts {
        eligible: &eligible,
        remaining: &stock,
        other_demand: &other,
    };
    assert_eq!(
        prepared.can_complete(&partial, &facts),
        Err(GroupedCapacityError::InvalidSelection)
    );
}

#[test]
fn competing_basket_demand_can_exhaust_a_partial_mix() {
    let prepared = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 10,
        min_slots: 2,
        max_slots: 2,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 1,
            min_slots: 2,
            max_slots: 2,
            choices: vec![GroupedChoice {
                variant_id: 20,
                max_count: 2,
                target: ChoiceTarget::Physical {
                    location_id: 1,
                    stock_variant_id: 21,
                    quantity_thousandths: 250,
                },
            }],
        }],
    }])
    .unwrap();
    let partial = GroupedSelection {
        parent_variant_id: 10,
        picks: vec![GroupPick {
            group_id: 1,
            variant_id: 20,
            count: 1,
            nested: None,
        }],
    };
    let stock = BTreeMap::from([((1, 21), 750)]);
    let other = BTreeMap::from([((1, 21), 500)]);
    let eligible = BTreeSet::from([10, 20]);
    let facts = GroupedStockFacts {
        eligible: &eligible,
        remaining: &stock,
        other_demand: &other,
    };
    assert!(!prepared.can_complete(&partial, &facts).unwrap());
}

#[test]
fn parent_minimum_can_be_filled_from_optional_groups() {
    let choice = |id| GroupedChoice {
        variant_id: id,
        max_count: 1,
        target: ChoiceTarget::Physical {
            location_id: 1,
            stock_variant_id: id,
            quantity_thousandths: 1000,
        },
    };
    let prepared = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 10,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![
            SelectionGroup {
                id: 1,
                min_slots: 0,
                max_slots: 1,
                choices: vec![choice(20)],
            },
            SelectionGroup {
                id: 2,
                min_slots: 0,
                max_slots: 1,
                choices: vec![choice(30)],
            },
        ],
    }])
    .unwrap();
    let partial = GroupedSelection {
        parent_variant_id: 10,
        picks: vec![],
    };
    let stock = BTreeMap::from([((1, 20), 0), ((1, 30), 1000)]);
    let other = BTreeMap::new();
    let eligible = BTreeSet::from([10, 20, 30]);
    let facts = GroupedStockFacts {
        eligible: &eligible,
        remaining: &stock,
        other_demand: &other,
    };
    assert!(prepared.can_complete(&partial, &facts).unwrap());
}
