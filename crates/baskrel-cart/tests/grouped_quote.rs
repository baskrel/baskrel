use baskrel_cart::grouped::{ChargeTerms, quote};
use baskrel_catalog::bundle::*;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::Money;

const CAD: [u8; 3] = *b"CAD";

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
