use baskrel_catalog::bundle::*;

#[test]
fn nested_selection_expands_exact_measured_leaves() {
    let definitions = vec![
        GroupedDefinition {
            parent_variant_id: 10,
            min_slots: 1,
            max_slots: 1,
            pricing: GroupedPricing::Dynamic,
            return_policy: GroupedReturnPolicy::WholeLine,
            groups: vec![SelectionGroup {
                id: 1,
                min_slots: 1,
                max_slots: 1,
                choices: vec![GroupedChoice {
                    variant_id: 20,
                    max_count: 1,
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
                choices: vec![GroupedChoice {
                    variant_id: 30,
                    max_count: 1,
                    target: ChoiceTarget::Physical {
                        location_id: 4,
                        stock_variant_id: 31,
                        quantity_thousandths: 250,
                    },
                }],
            }],
        },
    ];
    let selection = GroupedSelection {
        parent_variant_id: 10,
        picks: vec![GroupPick {
            group_id: 1,
            variant_id: 20,
            count: 1,
            nested: Some(Box::new(GroupedSelection {
                parent_variant_id: 20,
                picks: vec![GroupPick {
                    group_id: 2,
                    variant_id: 30,
                    count: 1,
                    nested: None,
                }],
            })),
        }],
    };
    let prepared = PreparedGrouped::new(definitions).unwrap();
    let expanded = prepared.expand(&selection, 2_000).unwrap();
    assert_eq!(expanded.leaves.len(), 1);
    assert_eq!(expanded.leaves[0].path, vec![(1, 20), (2, 30)]);
    assert_eq!(expanded.leaves[0].location_id, 4);
    assert_eq!(expanded.leaves[0].stock_variant_id, 31);
    assert_eq!(expanded.leaves[0].quantity_thousandths, 500);
}

#[test]
fn equivalent_duplicate_rows_are_ambiguous_even_when_counts_differ() {
    let definition = GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 3,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 1,
            min_slots: 1,
            max_slots: 3,
            choices: vec![GroupedChoice {
                variant_id: 2,
                max_count: 3,
                target: ChoiceTarget::Physical {
                    location_id: 1,
                    stock_variant_id: 2,
                    quantity_thousandths: 1000,
                },
            }],
        }],
    };
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![
            GroupPick {
                group_id: 1,
                variant_id: 2,
                count: 1,
                nested: None,
            },
            GroupPick {
                group_id: 1,
                variant_id: 2,
                count: 2,
                nested: None,
            },
        ],
    };
    assert_eq!(
        PreparedGrouped::new(vec![definition])
            .unwrap()
            .expand(&selection, 1000),
        Err(baskrel_catalog::CatalogError::InvalidBundle)
    );
}

#[test]
fn fixed_terms_require_a_currency_code() {
    let definition = GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 0,
        max_slots: 1,
        pricing: GroupedPricing::Fixed {
            minor: 10,
            currency: [0; 3],
        },
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 1,
            min_slots: 0,
            max_slots: 1,
            choices: vec![GroupedChoice {
                variant_id: 2,
                max_count: 1,
                target: ChoiceTarget::Physical {
                    location_id: 1,
                    stock_variant_id: 2,
                    quantity_thousandths: 1000,
                },
            }],
        }],
    };
    assert!(matches!(
        PreparedGrouped::new(vec![definition]),
        Err(baskrel_catalog::CatalogError::InvalidPrice)
    ));
}

#[test]
fn shared_acyclic_definitions_have_bounded_validation_work() {
    let mut definitions = Vec::new();
    for level in 0..25 {
        for side in 0..2 {
            let id = 1 + level * 2 + side;
            let choices = if level == 24 {
                vec![GroupedChoice {
                    variant_id: 1000,
                    max_count: 1,
                    target: ChoiceTarget::Physical {
                        location_id: 1,
                        stock_variant_id: 1000,
                        quantity_thousandths: 1000,
                    },
                }]
            } else {
                (0..2)
                    .map(|next| GroupedChoice {
                        variant_id: id - side + 2 + next,
                        max_count: 1,
                        target: ChoiceTarget::Grouped,
                    })
                    .collect()
            };
            definitions.push(GroupedDefinition {
                parent_variant_id: id,
                min_slots: 1,
                max_slots: 1,
                pricing: GroupedPricing::Dynamic,
                return_policy: GroupedReturnPolicy::WholeLine,
                groups: vec![SelectionGroup {
                    id: 1,
                    min_slots: 1,
                    max_slots: 1,
                    choices,
                }],
            });
        }
    }
    assert!(PreparedGrouped::new(definitions).is_ok());
}

#[test]
fn legacy_pick_n_expands_through_grouped_adapter() {
    let legacy = BundleDefinition {
        parent_variant_id: 1,
        min_slots: 2,
        max_slots: 2,
        fixed_price: baskrel_values::Money::from_minor(900, *b"TST"),
        tax_class: "standard".into(),
        allowed_children: vec![AllowedChild {
            variant_id: 2,
            location_id: 3,
            unit_quantity_thousandths: 250,
            max_per_bundle: 2,
        }],
    };
    let picks = BundleSelection {
        bundle_quantity_thousandths: 2_000,
        picks: vec![BundlePick {
            variant_id: 2,
            slots: 2,
        }],
    };
    let old = expand_bundle(&legacy, &picks).unwrap();
    let prepared = PreparedGrouped::from_pick_n(&legacy).unwrap();
    let selection = GroupedSelection::from_pick_n(legacy.parent_variant_id, &picks);
    let new = prepared
        .expand(&selection, picks.bundle_quantity_thousandths)
        .unwrap();
    assert_eq!(
        new.leaves[0].quantity_thousandths,
        old.components[0].quantity_thousandths
    );
    assert_eq!(new.leaves[0].stock_variant_id, old.components[0].variant_id);
}

#[test]
fn leaves_distinguish_nested_configurations_of_the_same_child() {
    let physical = |variant_id| GroupedChoice {
        variant_id,
        max_count: 1,
        target: ChoiceTarget::Physical {
            location_id: 1,
            stock_variant_id: 99,
            quantity_thousandths: 1000,
        },
    };
    let definitions = vec![
        GroupedDefinition {
            parent_variant_id: 1,
            min_slots: 2,
            max_slots: 2,
            pricing: GroupedPricing::Dynamic,
            return_policy: GroupedReturnPolicy::WholeLine,
            groups: vec![SelectionGroup {
                id: 1,
                min_slots: 2,
                max_slots: 2,
                choices: vec![GroupedChoice {
                    variant_id: 2,
                    max_count: 2,
                    target: ChoiceTarget::Grouped,
                }],
            }],
        },
        GroupedDefinition {
            parent_variant_id: 2,
            min_slots: 1,
            max_slots: 1,
            pricing: GroupedPricing::Dynamic,
            return_policy: GroupedReturnPolicy::WholeLine,
            groups: vec![SelectionGroup {
                id: 2,
                min_slots: 1,
                max_slots: 1,
                choices: vec![physical(3), physical(4)],
            }],
        },
    ];
    let child = |variant_id| GroupPick {
        group_id: 1,
        variant_id: 2,
        count: 1,
        nested: Some(Box::new(GroupedSelection {
            parent_variant_id: 2,
            picks: vec![GroupPick {
                group_id: 2,
                variant_id,
                count: 1,
                nested: None,
            }],
        })),
    };
    let prepared = PreparedGrouped::new(definitions).unwrap();
    let first = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![child(3), child(4)],
    };
    let second = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![child(4), child(3)],
    };
    let a = prepared.expand(&first, 1000).unwrap();
    let b = prepared.expand(&second, 2000).unwrap();
    assert_eq!(a.selection, b.selection);
    assert_ne!(a.leaves[0].selection_path[0], a.leaves[1].selection_path[0]);
    assert_eq!(
        a.leaves[0].quantity_thousandths * 2,
        b.leaves[0].quantity_thousandths
    );
    let only_three = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            count: 2,
            ..child(3)
        }],
    };
    let only_four = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            count: 2,
            ..child(4)
        }],
    };
    let three = prepared.expand(&only_three, 1000).unwrap();
    let four = prepared.expand(&only_four, 1000).unwrap();
    assert_ne!(three.selection, four.selection);
    assert_eq!(
        three.leaves[0].stock_variant_id,
        four.leaves[0].stock_variant_id
    );
    assert_eq!(
        three.leaves[0].quantity_thousandths,
        four.leaves[0].quantity_thousandths
    );
}

#[test]
fn shared_stock_key_overflow_is_rejected_before_returning_leaves() {
    let definition = GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 2,
        max_slots: 2,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 1,
            min_slots: 2,
            max_slots: 2,
            choices: vec![2, 3]
                .into_iter()
                .map(|variant_id| GroupedChoice {
                    variant_id,
                    max_count: 1,
                    target: ChoiceTarget::Physical {
                        location_id: 1,
                        stock_variant_id: 4,
                        quantity_thousandths: i64::MAX,
                    },
                })
                .collect(),
        }],
    };
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![2, 3]
            .into_iter()
            .map(|variant_id| GroupPick {
                group_id: 1,
                variant_id,
                count: 1,
                nested: None,
            })
            .collect(),
    };
    assert_eq!(
        PreparedGrouped::new(vec![definition])
            .unwrap()
            .expand(&selection, 1000),
        Err(baskrel_catalog::CatalogError::Arithmetic)
    );
}

#[test]
fn validated_definitions_are_readable_for_later_consumers() {
    let definition = GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 0,
        max_slots: 1,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::Component,
        groups: vec![SelectionGroup {
            id: 1,
            min_slots: 0,
            max_slots: 1,
            choices: vec![GroupedChoice {
                variant_id: 2,
                max_count: 1,
                target: ChoiceTarget::Physical {
                    location_id: 1,
                    stock_variant_id: 2,
                    quantity_thousandths: 1000,
                },
            }],
        }],
    };
    let prepared = PreparedGrouped::new(vec![definition.clone()]).unwrap();
    assert_eq!(prepared.definition(1), Some(&definition));
    assert_eq!(prepared.definition(7), None);
}

#[test]
fn required_optional_repeat_and_overall_bounds_are_enforced() {
    let physical = |variant_id| GroupedChoice {
        variant_id,
        max_count: 2,
        target: ChoiceTarget::Physical {
            location_id: 1,
            stock_variant_id: variant_id,
            quantity_thousandths: 500,
        },
    };
    let definition = GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 2,
        max_slots: 3,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeUnit,
        groups: vec![
            SelectionGroup {
                id: 1,
                min_slots: 1,
                max_slots: 2,
                choices: vec![physical(2)],
            },
            SelectionGroup {
                id: 2,
                min_slots: 0,
                max_slots: 2,
                choices: vec![physical(3)],
            },
        ],
    };
    let prepared = PreparedGrouped::new(vec![definition]).unwrap();
    let pick = |group_id, variant_id, count| GroupPick {
        group_id,
        variant_id,
        count,
        nested: None,
    };
    let select = |picks| GroupedSelection {
        parent_variant_id: 1,
        picks,
    };
    assert!(prepared.expand(&select(vec![pick(1, 2, 2)]), 1000).is_ok());
    assert_eq!(
        prepared.expand(&select(vec![pick(1, 2, 1)]), 1000),
        Err(baskrel_catalog::CatalogError::BundleSlotCount)
    );
    assert_eq!(
        prepared.expand(&select(vec![pick(2, 3, 2)]), 1000),
        Err(baskrel_catalog::CatalogError::BundleSlotCount)
    );
    assert_eq!(
        prepared.expand(&select(vec![pick(1, 2, 2), pick(2, 3, 2)]), 1000),
        Err(baskrel_catalog::CatalogError::BundleSlotCount)
    );
    assert_eq!(
        prepared.expand(&select(vec![pick(1, 2, 3)]), 1000),
        Err(baskrel_catalog::CatalogError::ChildLimitExceeded)
    );
    assert_eq!(
        prepared.expand(&select(vec![pick(1, 2, 2)]), 1500),
        Err(baskrel_catalog::CatalogError::InvalidQuantity)
    );
}

#[test]
fn definition_cycles_and_missing_references_fail_closed() {
    let definition = |id, child| GroupedDefinition {
        parent_variant_id: id,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 1,
            min_slots: 1,
            max_slots: 1,
            choices: vec![GroupedChoice {
                variant_id: child,
                max_count: 1,
                target: ChoiceTarget::Grouped,
            }],
        }],
    };
    assert!(matches!(
        PreparedGrouped::new(vec![definition(1, 2)]),
        Err(baskrel_catalog::CatalogError::InvalidBundle)
    ));
    assert!(matches!(
        PreparedGrouped::new(vec![definition(1, 2), definition(2, 1)]),
        Err(baskrel_catalog::CatalogError::InvalidBundle)
    ));
}

#[test]
fn excessive_selection_and_measured_multiplication_are_rejected() {
    let definition = GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 5000,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 1,
            min_slots: 1,
            max_slots: 5000,
            choices: vec![GroupedChoice {
                variant_id: 2,
                max_count: 5000,
                target: ChoiceTarget::Physical {
                    location_id: 1,
                    stock_variant_id: 2,
                    quantity_thousandths: i64::MAX,
                },
            }],
        }],
    };
    let prepared = PreparedGrouped::new(vec![definition]).unwrap();
    let pick = GroupPick {
        group_id: 1,
        variant_id: 2,
        count: 1,
        nested: None,
    };
    assert_eq!(
        prepared.expand(
            &GroupedSelection {
                parent_variant_id: 1,
                picks: vec![pick.clone()],
            },
            2000,
        ),
        Err(baskrel_catalog::CatalogError::Arithmetic)
    );
    assert_eq!(
        prepared.expand(
            &GroupedSelection {
                parent_variant_id: 1,
                picks: vec![pick; 4096],
            },
            1000,
        ),
        Err(baskrel_catalog::CatalogError::InvalidBundle)
    );
}
