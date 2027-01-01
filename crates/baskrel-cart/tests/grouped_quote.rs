use baskrel_cart::grouped::{ChargeTerms, quote};
use baskrel_catalog::bundle::*;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::Money;

const CAD: [u8; 3] = *b"CAD";

#[test]
fn fixed_whole_unit_needs_no_component_allocation() {
    use baskrel_cart::grouped::{AllocationKind, quote_units};
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Fixed {
            minor: 101,
            currency: CAD,
        },
        return_policy: GroupedReturnPolicy::WholeUnit,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 1,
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
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id: 2,
            count: 1,
            nested: None,
        }],
    };
    let terms = [ChargeTerms {
        path: vec![],
        price: Money::from_minor(101, CAD),
        quantity_thousandths: 1000,
        treatment: Treatment::ZeroRated,
    }];
    let quote = quote_units(&catalog, &selection, 2, &terms, RoundAt::Line).unwrap();
    assert_eq!(quote.totals.gross.minor, 202);
    assert_eq!(quote.allocations.len(), 2);
    assert!(
        quote
            .allocations
            .iter()
            .all(|a| a.kind == AllocationKind::WholeFixed && a.original.gross.minor == 101)
    );
}

#[test]
fn base_and_parts_are_charged_once_with_their_own_taxes() {
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 2,
        max_slots: 2,
        pricing: GroupedPricing::BasePlus {
            minor: 100,
            currency: CAD,
        },
        return_policy: GroupedReturnPolicy::Component,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 2,
            max_slots: 2,
            choices: vec![2, 3]
                .into_iter()
                .map(|variant_id| GroupedChoice {
                    variant_id,
                    max_count: 1,
                    target: ChoiceTarget::Physical {
                        location_id: 1,
                        stock_variant_id: variant_id,
                        quantity_thousandths: 1000,
                    },
                })
                .collect(),
        }],
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![
            GroupPick {
                group_id: 10,
                variant_id: 2,
                count: 1,
                nested: None,
            },
            GroupPick {
                group_id: 10,
                variant_id: 3,
                count: 1,
                nested: None,
            },
        ],
    };
    let rates = [Rate {
        revision_id: 1,
        code: None,
        ppm: 100_000,
        compound: false,
    }];
    let terms = [
        ChargeTerms {
            path: vec![],
            price: Money::from_minor(100, CAD),
            quantity_thousandths: 1000,
            treatment: Treatment::Taxable(&rates),
        },
        ChargeTerms {
            path: vec![0],
            price: Money::from_minor(200, CAD),
            quantity_thousandths: 1000,
            treatment: Treatment::Taxable(&rates),
        },
        ChargeTerms {
            path: vec![1],
            price: Money::from_minor(300, CAD),
            quantity_thousandths: 1000,
            treatment: Treatment::ZeroRated,
        },
    ];
    let result = quote(&catalog, &selection, &terms, RoundAt::Line).unwrap();
    assert_eq!(result.charges.len(), 3);
    assert_eq!(result.totals.net.minor, 600);
    assert_eq!(result.totals.tax.minor, 30);
    assert_eq!(result.totals.gross.minor, 630);
    let mut wrong_currency = terms.clone();
    wrong_currency[1].price.currency = *b"USD";
    assert!(quote(&catalog, &selection, &wrong_currency, RoundAt::Line).is_err());
    let mut overflow = terms.clone();
    overflow[1].price.minor = i64::MAX;
    overflow[1].quantity_thousandths = 2000;
    assert!(quote(&catalog, &selection, &overflow, RoundAt::Line).is_err());
}

#[test]
fn dynamic_product_charges_selected_parts_without_parent_charge() {
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::Component,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 1,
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
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id: 2,
            count: 1,
            nested: None,
        }],
    };
    let terms = [ChargeTerms {
        path: vec![0],
        price: Money::from_minor(205, CAD),
        quantity_thousandths: 1000,
        treatment: Treatment::ZeroRated,
    }];
    let result = quote(&catalog, &selection, &terms, RoundAt::Line).unwrap();
    assert_eq!(result.charges.len(), 1);
    assert_eq!(result.totals.gross.minor, 205);
}

#[test]
fn nested_repetitions_charge_commercial_units_not_physical_thousandths() {
    let leaf = GroupedChoice {
        variant_id: 3,
        max_count: 2,
        target: ChoiceTarget::Physical {
            location_id: 1,
            stock_variant_id: 3,
            quantity_thousandths: 250,
        },
    };
    let nested = GroupedDefinition {
        parent_variant_id: 2,
        min_slots: 2,
        max_slots: 2,
        pricing: GroupedPricing::BasePlus {
            minor: 10,
            currency: CAD,
        },
        return_policy: GroupedReturnPolicy::Component,
        groups: vec![SelectionGroup {
            id: 20,
            min_slots: 2,
            max_slots: 2,
            choices: vec![leaf],
        }],
    };
    let root = GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 2,
        max_slots: 2,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::Component,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 2,
            max_slots: 2,
            choices: vec![GroupedChoice {
                variant_id: 2,
                max_count: 2,
                target: ChoiceTarget::Grouped,
            }],
        }],
    };
    let catalog = PreparedGrouped::new(vec![root, nested]).unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id: 2,
            count: 2,
            nested: Some(Box::new(GroupedSelection {
                parent_variant_id: 2,
                picks: vec![GroupPick {
                    group_id: 20,
                    variant_id: 3,
                    count: 2,
                    nested: None,
                }],
            })),
        }],
    };
    let terms = [
        ChargeTerms {
            path: vec![0],
            price: Money::from_minor(10, CAD),
            quantity_thousandths: 1000,
            treatment: Treatment::ZeroRated,
        },
        ChargeTerms {
            path: vec![0, 0],
            price: Money::from_minor(7, CAD),
            quantity_thousandths: 1000,
            treatment: Treatment::ZeroRated,
        },
    ];
    let result = quote(&catalog, &selection, &terms, RoundAt::Line).unwrap();
    assert_eq!(result.totals.gross.minor, 48);
    assert_eq!(result.charges.len(), 6);
    assert_eq!(
        result
            .charges
            .iter()
            .map(|c| c.path.clone())
            .collect::<Vec<_>>(),
        [
            vec![0],
            vec![0, 0],
            vec![0, 0],
            vec![0],
            vec![0, 0],
            vec![0, 0]
        ]
    );
    assert_eq!(
        result
            .charges
            .iter()
            .map(|c| c.quoted.id)
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6]
    );
}

#[test]
fn fixed_whole_line_replaces_all_descendant_charges() {
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Fixed {
            minor: 101,
            currency: CAD,
        },
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 1,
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
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id: 2,
            count: 1,
            nested: None,
        }],
    };
    let terms = [ChargeTerms {
        path: vec![],
        price: Money::from_minor(101, CAD),
        quantity_thousandths: 1000,
        treatment: Treatment::ZeroRated,
    }];
    let result = quote(&catalog, &selection, &terms, RoundAt::Line).unwrap();
    assert_eq!(result.charges.len(), 1);
    assert_eq!(result.charges[0].path, Vec::<usize>::new());
    assert_eq!(result.totals.gross.minor, 101);
}

#[test]
fn whole_sale_units_keep_distinct_charge_occurrences() {
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeUnit,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 1,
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
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id: 2,
            count: 1,
            nested: None,
        }],
    };
    let terms = [ChargeTerms {
        path: vec![0],
        price: Money::from_minor(25, CAD),
        quantity_thousandths: 1000,
        treatment: Treatment::ZeroRated,
    }];
    let result =
        baskrel_cart::grouped::quote_units(&catalog, &selection, 3, &terms, RoundAt::Line).unwrap();
    assert_eq!(result.totals.gross.minor, 75);
    assert_eq!(
        result.charges.iter().map(|c| c.unit).collect::<Vec<_>>(),
        [0, 1, 2]
    );
}

#[test]
fn quote_exposes_accepted_definition_and_physical_demand_basis() {
    let definition = GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::Component,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 1,
            max_slots: 1,
            choices: vec![GroupedChoice {
                variant_id: 2,
                max_count: 1,
                target: ChoiceTarget::Physical {
                    location_id: 1,
                    stock_variant_id: 7,
                    quantity_thousandths: 250,
                },
            }],
        }],
    };
    let catalog = PreparedGrouped::new(vec![definition.clone()]).unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id: 2,
            count: 1,
            nested: None,
        }],
    };
    let terms = [ChargeTerms {
        path: vec![0],
        price: Money::from_minor(25, CAD),
        quantity_thousandths: 1000,
        treatment: Treatment::ZeroRated,
    }];
    let result =
        baskrel_cart::grouped::quote_units(&catalog, &selection, 2, &terms, RoundAt::Line).unwrap();
    assert_eq!(result.definitions, [definition]);
    assert_eq!(result.demand[0].quantity_thousandths, 500);
    assert_eq!(result.demand[0].stock_variant_id, 7);
}

#[test]
fn dynamic_currency_must_be_an_uppercase_currency_code() {
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 1,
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
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id: 2,
            count: 1,
            nested: None,
        }],
    };
    let terms = [ChargeTerms {
        path: vec![0],
        price: Money::from_minor(25, *b"cad"),
        quantity_thousandths: 1000,
        treatment: Treatment::ZeroRated,
    }];
    assert!(quote(&catalog, &selection, &terms, RoundAt::Line).is_err());
}

#[test]
fn measured_commercial_amount_keeps_fraction_until_tax() {
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 1,
            max_slots: 1,
            choices: vec![GroupedChoice {
                variant_id: 2,
                max_count: 1,
                target: ChoiceTarget::Physical {
                    location_id: 1,
                    stock_variant_id: 2,
                    quantity_thousandths: 125,
                },
            }],
        }],
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id: 2,
            count: 1,
            nested: None,
        }],
    };
    let rates = [Rate {
        revision_id: 8,
        code: None,
        ppm: 50_000,
        compound: false,
    }];
    let terms = [ChargeTerms {
        path: vec![0],
        price: Money::from_minor(99, CAD),
        quantity_thousandths: 250,
        treatment: Treatment::Taxable(&rates),
    }];
    let result = quote(&catalog, &selection, &terms, RoundAt::Line).unwrap();
    assert_eq!(result.charges[0].quoted.base.scaled(), 247_500_000_000);
    assert_eq!(result.demand[0].quantity_thousandths, 125);
    assert_eq!(
        (
            result.totals.net.minor,
            result.totals.tax.minor,
            result.totals.gross.minor
        ),
        (25, 1, 26)
    );
}

#[test]
fn component_and_parent_discounts_stack_only_when_both_allow_it() {
    use baskrel_cart::grouped::{Discount, DiscountScope, quote_discounted};
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::BasePlus {
            minor: 100,
            currency: CAD,
        },
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 1,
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
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id: 2,
            count: 1,
            nested: None,
        }],
    };
    let terms = [
        ChargeTerms {
            path: vec![],
            price: Money::from_minor(100, CAD),
            quantity_thousandths: 1000,
            treatment: Treatment::ZeroRated,
        },
        ChargeTerms {
            path: vec![0],
            price: Money::from_minor(200, CAD),
            quantity_thousandths: 1000,
            treatment: Treatment::ZeroRated,
        },
    ];
    let mut discounts = [
        Discount {
            id: 1,
            scope: DiscountScope::Component(vec![0]),
            basis_points: 1000,
            allow_stack: true,
        },
        Discount {
            id: 2,
            scope: DiscountScope::Parent(vec![]),
            basis_points: 1000,
            allow_stack: true,
        },
    ];
    let result =
        quote_discounted(&catalog, &selection, 1, &terms, &discounts, RoundAt::Line).unwrap();
    assert_eq!(
        (
            result.totals.merchandise.minor,
            result.totals.discount.minor,
            result.totals.net.minor
        ),
        (300, 48, 252)
    );
    assert_eq!(result.charges[0].quoted.discount.minor, 10);
    assert_eq!(result.charges[1].quoted.discount.minor, 38);
    assert_eq!(
        result.charges[1]
            .discounts
            .iter()
            .map(|d| (d.id, d.basis.scaled(), d.reduction.scaled()))
            .collect::<Vec<_>>(),
        [
            (1, 2_000_000_000_000, 200_000_000_000),
            (2, 1_800_000_000_000, 180_000_000_000),
        ]
    );
    discounts[0].allow_stack = false;
    assert!(quote_discounted(&catalog, &selection, 1, &terms, &discounts, RoundAt::Line).is_err());
}

#[test]
fn group_discount_only_applies_to_that_group_and_precedes_parent() {
    use baskrel_cart::grouped::{Discount, DiscountScope, quote_discounted};
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 2,
        max_slots: 2,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![(10, 2), (20, 3)]
            .into_iter()
            .map(|(id, variant_id)| SelectionGroup {
                id,
                min_slots: 1,
                max_slots: 1,
                choices: vec![GroupedChoice {
                    variant_id,
                    max_count: 1,
                    target: ChoiceTarget::Physical {
                        location_id: 1,
                        stock_variant_id: variant_id,
                        quantity_thousandths: 1000,
                    },
                }],
            })
            .collect(),
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![
            GroupPick {
                group_id: 10,
                variant_id: 2,
                count: 1,
                nested: None,
            },
            GroupPick {
                group_id: 20,
                variant_id: 3,
                count: 1,
                nested: None,
            },
        ],
    };
    let terms = [
        ChargeTerms {
            path: vec![0],
            price: Money::from_minor(100, CAD),
            quantity_thousandths: 1000,
            treatment: Treatment::ZeroRated,
        },
        ChargeTerms {
            path: vec![1],
            price: Money::from_minor(200, CAD),
            quantity_thousandths: 1000,
            treatment: Treatment::ZeroRated,
        },
    ];
    let mut discounts = [
        Discount {
            id: 1,
            scope: DiscountScope::Group {
                parent: vec![],
                group_id: 10,
            },
            basis_points: 1000,
            allow_stack: true,
        },
        Discount {
            id: 2,
            scope: DiscountScope::Parent(vec![]),
            basis_points: 1000,
            allow_stack: true,
        },
    ];
    let result =
        quote_discounted(&catalog, &selection, 1, &terms, &discounts, RoundAt::Line).unwrap();
    assert_eq!(result.totals.net.minor, 261);
    assert_eq!(
        result
            .charges
            .iter()
            .map(|c| c.quoted.discount.minor)
            .collect::<Vec<_>>(),
        [19, 20]
    );
    discounts.swap(0, 1);
    assert!(quote_discounted(&catalog, &selection, 1, &terms, &discounts, RoundAt::Line).is_err());
}

#[test]
fn percentage_discount_conserves_odd_minor_unit_across_units() {
    use baskrel_cart::grouped::{Discount, DiscountScope, quote_discounted_with_total};
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeUnit,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 1,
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
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id: 2,
            count: 1,
            nested: None,
        }],
    };
    let terms = [ChargeTerms {
        path: vec![0],
        price: Money::from_minor(1, CAD),
        quantity_thousandths: 1000,
        treatment: Treatment::ZeroRated,
    }];
    let discounts = [Discount {
        id: 1,
        scope: DiscountScope::Parent(vec![]),
        basis_points: 5000,
        allow_stack: false,
    }];
    let result = quote_discounted_with_total(
        &catalog,
        &selection,
        2,
        &terms,
        &discounts,
        Money::from_minor(1, CAD),
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(
        (result.totals.discount.minor, result.totals.net.minor),
        (1, 1)
    );
    assert_eq!(
        result
            .charges
            .iter()
            .map(|charge| charge.quoted.discount.minor)
            .collect::<Vec<_>>(),
        [1, 0]
    );
    let credits: i64 = result
        .charges
        .iter()
        .map(|c| c.quoted.assessment.credit(0, 1, 1).unwrap().gross.minor)
        .sum();
    assert_eq!(credits, -result.totals.gross.minor);
    assert!(
        quote_discounted_with_total(
            &catalog,
            &selection,
            2,
            &terms,
            &discounts,
            Money::from_minor(2, CAD),
            RoundAt::Line
        )
        .is_err()
    );
}

#[test]
fn fractional_total_discount_settles_without_rounding_tax_basis() {
    use baskrel_cart::grouped::{Discount, DiscountScope, quote_discounted};
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 1,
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
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id: 2,
            count: 1,
            nested: None,
        }],
    };
    let rates = [Rate {
        revision_id: 12,
        code: None,
        ppm: 250_000,
        compound: false,
    }];
    let terms = [ChargeTerms {
        path: vec![0],
        price: Money::from_minor(3, CAD),
        quantity_thousandths: 1000,
        treatment: Treatment::Taxable(&rates),
    }];
    let discounts = [Discount {
        id: 1,
        scope: DiscountScope::Parent(vec![]),
        basis_points: 5000,
        allow_stack: false,
    }];
    let result =
        quote_discounted(&catalog, &selection, 1, &terms, &discounts, RoundAt::Line).unwrap();
    assert_eq!(
        (result.totals.discount.minor, result.totals.net.minor),
        (1, 2)
    );
    assert_eq!(result.charges[0].quoted.reduction.scaled(), 15_000_000_000);
    assert_eq!(result.totals.tax.minor, 0);
}

#[test]
fn fixed_component_returns_use_explicit_original_weighted_allocations() {
    use baskrel_cart::grouped::{FixedAllocation, LeafWeight, quote_allocated};
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 2,
        max_slots: 2,
        pricing: GroupedPricing::Fixed {
            minor: 101,
            currency: CAD,
        },
        return_policy: GroupedReturnPolicy::Component,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 2,
            max_slots: 2,
            choices: vec![2, 3]
                .into_iter()
                .map(|variant_id| GroupedChoice {
                    variant_id,
                    max_count: 1,
                    target: ChoiceTarget::Physical {
                        location_id: 1,
                        stock_variant_id: variant_id,
                        quantity_thousandths: 1000,
                    },
                })
                .collect(),
        }],
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![
            GroupPick {
                group_id: 10,
                variant_id: 2,
                count: 1,
                nested: None,
            },
            GroupPick {
                group_id: 10,
                variant_id: 3,
                count: 1,
                nested: None,
            },
        ],
    };
    let rates = [Rate {
        revision_id: 14,
        code: None,
        ppm: 100_000,
        compound: false,
    }];
    let terms = [ChargeTerms {
        path: vec![],
        price: Money::from_minor(101, CAD),
        quantity_thousandths: 1000,
        treatment: Treatment::Taxable(&rates),
    }];
    let policy = [FixedAllocation {
        path: vec![],
        weights: vec![
            LeafWeight {
                path: vec![0],
                weight: 1,
            },
            LeafWeight {
                path: vec![1],
                weight: 1,
            },
        ],
    }];
    let result =
        quote_allocated(&catalog, &selection, 1, &terms, &[], &policy, RoundAt::Line).unwrap();
    assert_eq!(result.charges.len(), 1);
    assert_eq!(
        result
            .allocations
            .iter()
            .map(|a| a.original.net.minor)
            .collect::<Vec<_>>(),
        [51, 50]
    );
    assert_eq!(
        result
            .allocations
            .iter()
            .map(|a| a.original.gross.minor)
            .collect::<Vec<_>>(),
        [56, 55]
    );
    assert_eq!(
        result
            .allocations
            .iter()
            .map(|a| a.path.clone())
            .collect::<Vec<_>>(),
        [vec![0], vec![1]]
    );
    assert!(quote_allocated(&catalog, &selection, 1, &terms, &[], &[], RoundAt::Line).is_err());
    let mut bad = policy.clone();
    bad[0].weights[1].path = vec![0];
    assert!(quote_allocated(&catalog, &selection, 1, &terms, &[], &bad, RoundAt::Line).is_err());
    bad = policy.clone();
    bad[0].weights[1].weight = 0;
    assert!(quote_allocated(&catalog, &selection, 1, &terms, &[], &bad, RoundAt::Line).is_err());
    bad = policy.clone();
    bad[0].weights[0].weight = u64::MAX;
    assert!(quote_allocated(&catalog, &selection, 1, &terms, &[], &bad, RoundAt::Line).is_err());
    let mut revised = catalog.definition(1).unwrap().clone();
    revised.pricing = GroupedPricing::Fixed {
        minor: 999,
        currency: CAD,
    };
    let revised_catalog = PreparedGrouped::new(vec![revised]).unwrap();
    let mut revised_terms = terms.clone();
    revised_terms[0].price.minor = 999;
    let later = quote_allocated(
        &revised_catalog,
        &selection,
        1,
        &revised_terms,
        &[],
        &policy,
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(later.allocations[0].original.net.minor, 500);
    assert_eq!(result.allocations[0].original.net.minor, 51);
}

#[test]
fn fixed_allocations_and_confirmed_discount_share_settled_charge() {
    use baskrel_cart::grouped::{
        Discount, DiscountScope, FixedAllocation, LeafWeight, QuoteOptions, quote_configured,
    };
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 2,
        max_slots: 2,
        pricing: GroupedPricing::Fixed {
            minor: 102,
            currency: CAD,
        },
        return_policy: GroupedReturnPolicy::Component,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 2,
            max_slots: 2,
            choices: vec![2, 3]
                .into_iter()
                .map(|variant_id| GroupedChoice {
                    variant_id,
                    max_count: 1,
                    target: ChoiceTarget::Physical {
                        location_id: 1,
                        stock_variant_id: variant_id,
                        quantity_thousandths: 1000,
                    },
                })
                .collect(),
        }],
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![
            GroupPick {
                group_id: 10,
                variant_id: 2,
                count: 1,
                nested: None,
            },
            GroupPick {
                group_id: 10,
                variant_id: 3,
                count: 1,
                nested: None,
            },
        ],
    };
    let terms = [ChargeTerms {
        path: vec![],
        price: Money::from_minor(102, CAD),
        quantity_thousandths: 1000,
        treatment: Treatment::ZeroRated,
    }];
    let discounts = [Discount {
        id: 7,
        scope: DiscountScope::Parent(vec![]),
        basis_points: 5000,
        allow_stack: false,
    }];
    let policies = [FixedAllocation {
        path: vec![],
        weights: vec![
            LeafWeight {
                path: vec![0],
                weight: 1,
            },
            LeafWeight {
                path: vec![1],
                weight: 2,
            },
        ],
    }];
    let result = quote_configured(
        &catalog,
        &selection,
        1,
        &terms,
        QuoteOptions {
            discounts: &discounts,
            policies: &policies,
            settled: Some(Money::from_minor(51, CAD)),
            rounding: RoundAt::Line,
        },
    )
    .unwrap();
    assert_eq!(result.confirmed_discount, Some(Money::from_minor(51, CAD)));
    assert_eq!(
        result
            .allocations
            .iter()
            .map(|a| a.original.net.minor)
            .collect::<Vec<_>>(),
        [17, 34]
    );
    assert_eq!(result.totals.gross.minor, 51);
}

#[test]
fn oversized_discount_work_is_rejected() {
    use baskrel_cart::grouped::{Discount, DiscountScope, quote_discounted};
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Dynamic,
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 1,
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
    }])
    .unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id: 2,
            count: 1,
            nested: None,
        }],
    };
    let terms = [ChargeTerms {
        path: vec![0],
        price: Money::from_minor(1, CAD),
        quantity_thousandths: 1000,
        treatment: Treatment::ZeroRated,
    }];
    let discounts: Vec<_> = (1..=4097)
        .map(|id| Discount {
            id,
            scope: DiscountScope::Parent(vec![]),
            basis_points: 0,
            allow_stack: true,
        })
        .collect();
    assert!(quote_discounted(&catalog, &selection, 1, &terms, &discounts, RoundAt::Line).is_err());
}

#[test]
fn nested_fixed_repetitions_keep_units_parts_and_base_credits_distinct() {
    use baskrel_cart::grouped::{AllocationKind, FixedAllocation, LeafWeight, quote_allocated};
    let nested = GroupedDefinition {
        parent_variant_id: 2,
        min_slots: 2,
        max_slots: 2,
        pricing: GroupedPricing::Fixed {
            minor: 101,
            currency: CAD,
        },
        return_policy: GroupedReturnPolicy::Component,
        groups: vec![SelectionGroup {
            id: 20,
            min_slots: 2,
            max_slots: 2,
            choices: vec![3, 4]
                .into_iter()
                .map(|variant_id| GroupedChoice {
                    variant_id,
                    max_count: 1,
                    target: ChoiceTarget::Physical {
                        location_id: 1,
                        stock_variant_id: variant_id,
                        quantity_thousandths: 1000,
                    },
                })
                .collect(),
        }],
    };
    let root = GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 2,
        max_slots: 2,
        pricing: GroupedPricing::BasePlus {
            minor: 10,
            currency: CAD,
        },
        return_policy: GroupedReturnPolicy::Component,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 2,
            max_slots: 2,
            choices: vec![GroupedChoice {
                variant_id: 2,
                max_count: 2,
                target: ChoiceTarget::Grouped,
            }],
        }],
    };
    let catalog = PreparedGrouped::new(vec![root, nested]).unwrap();
    let selection = GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id: 2,
            count: 2,
            nested: Some(Box::new(GroupedSelection {
                parent_variant_id: 2,
                picks: vec![
                    GroupPick {
                        group_id: 20,
                        variant_id: 3,
                        count: 1,
                        nested: None,
                    },
                    GroupPick {
                        group_id: 20,
                        variant_id: 4,
                        count: 1,
                        nested: None,
                    },
                ],
            })),
        }],
    };
    let terms = [
        ChargeTerms {
            path: vec![],
            price: Money::from_minor(10, CAD),
            quantity_thousandths: 1000,
            treatment: Treatment::ZeroRated,
        },
        ChargeTerms {
            path: vec![0],
            price: Money::from_minor(101, CAD),
            quantity_thousandths: 1000,
            treatment: Treatment::ZeroRated,
        },
    ];
    let policies = [FixedAllocation {
        path: vec![0],
        weights: vec![
            LeafWeight {
                path: vec![0, 0],
                weight: 1,
            },
            LeafWeight {
                path: vec![0, 1],
                weight: 2,
            },
        ],
    }];
    let result = quote_allocated(
        &catalog,
        &selection,
        2,
        &terms,
        &[],
        &policies,
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(result.units, 2);
    assert_eq!(result.totals.gross.minor, 424);
    assert_eq!(result.allocations.len(), 10);
    let parts: Vec<_> = result
        .allocations
        .iter()
        .filter(|a| a.kind == AllocationKind::Component)
        .collect();
    assert_eq!(parts.len(), 8);
    assert_eq!(
        (
            parts[0].unit,
            parts[0].path.clone(),
            parts[0].occurrence.clone(),
            parts[0].original.net.minor
        ),
        (0, vec![0, 0], vec![0, 0], 34)
    );
    assert_eq!(
        (
            parts[2].unit,
            parts[2].path.clone(),
            parts[2].occurrence.clone(),
            parts[2].original.net.minor
        ),
        (0, vec![0, 0], vec![1, 0], 34)
    );
    let parts_credit: i64 = parts
        .iter()
        .map(|a| a.original.credit(0, 1, 1).unwrap().gross.minor)
        .sum();
    let base_credit: i64 = result
        .allocations
        .iter()
        .filter(|a| a.kind == AllocationKind::Base)
        .map(|a| a.original.credit(0, 1, 1).unwrap().gross.minor)
        .sum();
    assert_eq!((parts_credit, base_credit), (-404, -20));
    assert_eq!(parts_credit + base_credit, -result.totals.gross.minor);
}
