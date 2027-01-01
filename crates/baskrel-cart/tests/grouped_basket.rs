use baskrel_cart::grouped_basket::{
    AcceptedTerms, Basket, ChargeInput, GroupedItem, OwnedTreatment,
};
use baskrel_catalog::bundle::*;
use baskrel_tax::RoundAt;
use baskrel_values::Money;

trait TestPut {
    fn put(
        &mut self,
        catalog: &PreparedGrouped,
        item: GroupedItem,
    ) -> Result<u64, baskrel_cart::grouped_basket::Error>;
}

impl TestPut for Basket {
    fn put(
        &mut self,
        catalog: &PreparedGrouped,
        item: GroupedItem,
    ) -> Result<u64, baskrel_cart::grouped_basket::Error> {
        use baskrel_cart::grouped_basket::Authorization;
        let canonical = catalog
            .expand(&item.selection, i64::from(item.units) * 1000)
            .unwrap()
            .selection;
        let existing = self.lines().iter().find(|line| {
            line.id != item.id && line.selection == canonical && line.terms == item.terms
        });
        let units = item.units + existing.map_or(0, |line| line.units);
        let authority = Authorization {
            selection: canonical,
            units,
            terms: item.terms.clone(),
        };
        self.put_authorized(catalog, item, Some(&authority), false)
    }
}

fn terms(price: i64) -> AcceptedTerms {
    AcceptedTerms {
        revisions: vec![(1, 1)],
        charges: vec![ChargeInput {
            path: vec![],
            price: Money::from_minor(price, *b"CAD"),
            quantity_thousandths: 1000,
            treatment: OwnedTreatment::ZeroRated,
            offer_revision: Some((10, 1)),
        }],
        discounts: vec![],
        offer_revisions: vec![],
        allocations: vec![],
        rounding: RoundAt::Line,
        confirmed_discount: None,
    }
}

#[test]
fn editing_one_of_two_compositions_with_equal_demand_preserves_the_other() {
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Fixed {
            minor: 100,
            currency: *b"CAD",
        },
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 1,
            max_slots: 1,
            choices: [2, 3]
                .into_iter()
                .map(|variant_id| GroupedChoice {
                    variant_id,
                    max_count: 1,
                    target: ChoiceTarget::Physical {
                        location_id: 1,
                        stock_variant_id: 4,
                        quantity_thousandths: 1000,
                    },
                })
                .collect(),
        }],
    }])
    .unwrap();
    let selection = |variant_id| GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id,
            count: 1,
            nested: None,
        }],
    };
    let mut basket = Basket::new();
    basket
        .put(
            &catalog,
            GroupedItem {
                id: 1,
                selection: selection(2),
                units: 1,
                terms: terms(100),
            },
        )
        .unwrap();
    basket
        .put(
            &catalog,
            GroupedItem {
                id: 2,
                selection: selection(3),
                units: 1,
                terms: terms(100),
            },
        )
        .unwrap();
    basket
        .put(
            &catalog,
            GroupedItem {
                id: 1,
                selection: selection(2),
                units: 2,
                terms: terms(100),
            },
        )
        .unwrap();
    assert_eq!(basket.lines().len(), 2);
    assert_eq!(basket.lines()[0].units, 2);
    assert_eq!(basket.lines()[1].selection, selection(3));
    assert_eq!(basket.lines()[1].units, 1);
}

#[test]
fn same_revision_with_different_tax_terms_does_not_merge() {
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Fixed {
            minor: 100,
            currency: *b"CAD",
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
    let mut basket = Basket::new();
    let first = terms(100);
    let mut other = first.clone();
    other.charges[0].treatment = OwnedTreatment::Exempt;
    basket
        .put(
            &catalog,
            GroupedItem {
                id: 1,
                selection: selection.clone(),
                units: 1,
                terms: first,
            },
        )
        .unwrap();
    basket
        .put(
            &catalog,
            GroupedItem {
                id: 2,
                selection,
                units: 1,
                terms: other,
            },
        )
        .unwrap();
    assert_eq!(basket.lines().len(), 2);
}

#[test]
fn review_rejects_changed_offers_even_at_the_same_revision() {
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Fixed {
            minor: 100,
            currency: *b"CAD",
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
    let mut basket = Basket::new();
    basket
        .put(
            &catalog,
            GroupedItem {
                id: 1,
                selection,
                units: 2,
                terms: terms(100),
            },
        )
        .unwrap();
    let mut current = terms(100);
    current.charges[0].treatment = OwnedTreatment::Exempt;
    assert!(matches!(
        basket.review(&catalog, &[(1, current)]),
        Err(baskrel_cart::grouped_basket::Error::Stale(1))
    ));
    let reviewed = basket.review(&catalog, &[(1, terms(100))]).unwrap();
    assert_eq!(reviewed[0].1.totals.gross.minor, 200);
    let mut repriced_offer = terms(100);
    repriced_offer.charges[0].offer_revision = Some((10, 2));
    assert!(matches!(
        basket.review(&catalog, &[(1, repriced_offer)]),
        Err(baskrel_cart::grouped_basket::Error::Stale(1))
    ));
    let mut changed = terms(100);
    changed.revisions[0].1 = 2;
    let mut replacement = basket.lines()[0].clone();
    replacement.units = 3;
    replacement.terms = changed;
    assert!(matches!(
        basket.put(&catalog, replacement),
        Err(baskrel_cart::grouped_basket::Error::Stale(1))
    ));
    assert_eq!(basket.lines()[0].units, 2);
}

#[test]
fn loose_and_grouped_goods_compete_and_all_choices_must_be_eligible() {
    use baskrel_cart::grouped_basket::{Error, LooseDemand, LooseItem};
    use std::collections::{BTreeMap, BTreeSet};
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Fixed {
            minor: 100,
            currency: *b"CAD",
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
    let mut basket = Basket::new();
    basket
        .put(
            &catalog,
            GroupedItem {
                id: 1,
                selection,
                units: 2,
                terms: terms(100),
            },
        )
        .unwrap();
    let loose = [LooseDemand {
        variant_id: 2,
        location_id: 1,
        stock_variant_id: 2,
        quantity_thousandths: 1000,
    }];
    let stock = BTreeMap::from([((1, 2), 3000)]);
    let eligible = BTreeSet::from([1, 2]);
    let demand = basket
        .check_stock(&catalog, &eligible, &stock, &loose)
        .unwrap();
    assert_eq!(demand[&(1, 2)], 3000);
    assert!(matches!(
        basket.check_stock(
            &catalog,
            &eligible,
            &BTreeMap::from([((1, 2), 2999)]),
            &loose
        ),
        Err(Error::Unavailable)
    ));
    assert!(matches!(
        basket.check_stock(&catalog, &BTreeSet::from([1]), &stock, &loose),
        Err(Error::Unavailable)
    ));
    let receipt = basket
        .receipt(
            &catalog,
            &[(1, terms(100))],
            &eligible,
            &stock,
            &[LooseItem {
                id: 7,
                demand: loose[0].clone(),
                unit_price: Money::from_minor(30, *b"CAD"),
                treatment: OwnedTreatment::ZeroRated,
            }],
            RoundAt::Line,
        )
        .unwrap();
    assert_eq!(receipt.net.minor, 230);
    assert_eq!(receipt.tax.minor, 0);
    assert_eq!(receipt.gross.minor, 230);
    assert_eq!(receipt.demand[&(1, 2)], 3000);
    assert_eq!(receipt.loose_items[0].demand.stock_variant_id, 2);
    assert_eq!(receipt.grouped[0].1.selection, basket.lines()[0].selection);
    assert_eq!(receipt.loose.unwrap().lines[0].assessment.gross.minor, 30);
}

#[test]
fn explicit_fixed_financial_line_rounds_tax_once_and_preserves_recipes() {
    use baskrel_tax::Rate;
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Fixed {
            minor: 5,
            currency: *b"CAD",
        },
        return_policy: GroupedReturnPolicy::WholeUnit,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 1,
            max_slots: 1,
            choices: [2, 3]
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
    let selection = |variant_id| GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id,
            count: 1,
            nested: None,
        }],
    };
    let mut accepted = terms(5);
    accepted.charges[0].treatment = OwnedTreatment::Taxable(vec![Rate {
        revision_id: 1,
        code: None,
        ppm: 100_000,
        compound: false,
    }]);
    let mut basket = Basket::new();
    for id in 1..=2 {
        basket
            .put(
                &catalog,
                GroupedItem {
                    id,
                    selection: selection(id as i64 + 1),
                    units: 1,
                    terms: accepted.clone(),
                },
            )
            .unwrap();
    }
    let current = [(1, accepted.clone()), (2, accepted)];
    let separated = basket.review(&catalog, &current).unwrap();
    assert_eq!(
        separated
            .iter()
            .map(|(_, q)| q.totals.tax.minor)
            .sum::<i64>(),
        2
    );
    let shared = basket.aggregate_fixed(&catalog, &current, &[1, 2]).unwrap();
    assert_eq!(shared.assessment.net.minor, 10);
    assert_eq!(shared.assessment.tax.minor, 1);
    assert_eq!(shared.assessment.gross.minor, 11);
    assert_eq!(shared.units.len(), 2);
    assert_eq!(shared.units[0].selection, selection(2));
    assert_eq!(shared.units[1].selection, selection(3));
    assert_eq!(
        shared.units[0].charge.quoted.assessment,
        shared.units[0].assessment
    );
    assert_eq!(
        shared.units[1].charge.quoted.assessment,
        shared.units[1].assessment
    );
    assert_eq!(
        shared
            .units
            .iter()
            .map(|u| u.assessment.tax.minor)
            .sum::<i64>(),
        1
    );
    assert_eq!(
        shared
            .units
            .iter()
            .map(|u| u.assessment.gross.minor)
            .sum::<i64>(),
        11
    );
    let eligible = std::collections::BTreeSet::from([1, 2, 3, 4]);
    let stock = std::collections::BTreeMap::from([((1, 2), 1000), ((1, 3), 1000), ((1, 4), 1000)]);
    let loose = [baskrel_cart::grouped_basket::LooseItem {
        id: 9,
        demand: baskrel_cart::grouped_basket::LooseDemand {
            variant_id: 4,
            location_id: 1,
            stock_variant_id: 4,
            quantity_thousandths: 1000,
        },
        unit_price: Money::from_minor(30, *b"CAD"),
        treatment: OwnedTreatment::ZeroRated,
    }];
    let receipt = basket
        .receipt_with_sharing(
            &catalog,
            &current,
            &baskrel_cart::grouped_basket::Availability {
                eligible: &eligible,
                remaining: &stock,
            },
            &loose,
            RoundAt::Line,
            &[&[1, 2]],
        )
        .unwrap();
    assert!(receipt.grouped.is_empty());
    assert_eq!(receipt.shared.len(), 1);
    assert_eq!(receipt.net.minor, 40);
    assert_eq!(receipt.tax.minor, 1);
    assert_eq!(receipt.gross.minor, 41);
    assert_eq!(receipt.shared[0].units.len(), 2);
}

#[test]
fn equivalent_picks_merge_and_the_result_can_be_removed() {
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 2,
        max_slots: 2,
        pricing: GroupedPricing::Fixed {
            minor: 100,
            currency: *b"CAD",
        },
        return_policy: GroupedReturnPolicy::WholeLine,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 2,
            max_slots: 2,
            choices: [2, 3]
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
    let pick = |variant_id| GroupPick {
        group_id: 10,
        variant_id,
        count: 1,
        nested: None,
    };
    let mut basket = Basket::new();
    let selection = |picks| GroupedSelection {
        parent_variant_id: 1,
        picks,
    };
    let add = |id, picks| GroupedItem {
        id,
        selection: selection(picks),
        units: 1,
        terms: terms(100),
    };
    assert_eq!(
        basket
            .put(&catalog, add(1, vec![pick(2), pick(3)]))
            .unwrap(),
        1
    );
    assert_eq!(
        basket
            .put(&catalog, add(2, vec![pick(3), pick(2)]))
            .unwrap(),
        1
    );
    assert_eq!(basket.lines().len(), 1);
    assert_eq!(basket.lines()[0].units, 2);
    assert_eq!(basket.remove(1).unwrap().units, 2);
    assert!(basket.lines().is_empty());
}

#[test]
fn merge_requires_current_authority_for_the_final_quantity_and_is_atomic() {
    use baskrel_cart::grouped_basket::{Authorization, Error};
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Fixed {
            minor: 100,
            currency: *b"CAD",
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
    let mut basket = Basket::new();
    let first = GroupedItem {
        id: 1,
        selection: selection.clone(),
        units: 1,
        terms: terms(100),
    };
    basket.put(&catalog, first.clone()).unwrap();
    let second = GroupedItem {
        id: 2,
        ..first.clone()
    };
    let mut authorized = Authorization {
        selection,
        units: 1,
        terms: terms(100),
    };
    assert!(matches!(
        basket.put_authorized(&catalog, second.clone(), None, false),
        Err(Error::Stale(_))
    ));
    assert_eq!(basket.lines(), std::slice::from_ref(&first));
    assert!(matches!(
        basket.put_authorized(&catalog, second.clone(), Some(&authorized), false),
        Err(Error::Stale(_))
    ));
    assert_eq!(basket.lines(), &[first]);
    authorized.units = 2;
    assert_eq!(
        basket
            .put_authorized(&catalog, second, Some(&authorized), false)
            .unwrap(),
        1
    );
    assert_eq!(basket.lines()[0].units, 2);
    let mut changed = basket.lines()[0].clone();
    changed.units = 3;
    changed.terms.revisions[0].1 = 2;
    let current = Authorization {
        selection: changed.selection.clone(),
        units: 3,
        terms: changed.terms.clone(),
    };
    assert!(matches!(
        basket.put_authorized(&catalog, changed.clone(), Some(&current), false),
        Err(Error::Stale(1))
    ));
    assert_eq!(basket.lines()[0].units, 2);
    assert_eq!(
        basket
            .put_authorized(&catalog, changed, Some(&current), true)
            .unwrap(),
        1
    );
    assert_eq!(basket.lines()[0].units, 3);
    assert_eq!(basket.lines()[0].terms.revisions[0].1, 2);
    let mut confirmed = basket.lines()[0].clone();
    confirmed.terms.confirmed_discount = Some(Money::from_minor(0, *b"CAD"));
    let mut current = Authorization {
        selection: confirmed.selection.clone(),
        units: confirmed.units,
        terms: confirmed.terms.clone(),
    };
    basket
        .put_authorized(&catalog, confirmed.clone(), Some(&current), true)
        .unwrap();
    confirmed.units = 4;
    current.units = 4;
    assert!(matches!(
        basket.put_authorized(&catalog, confirmed.clone(), Some(&current), false),
        Err(Error::Stale(1))
    ));
    assert_eq!(basket.lines()[0].units, 3);
    basket
        .put_authorized(&catalog, confirmed, Some(&current), true)
        .unwrap();
}

#[test]
fn confirmed_discount_is_reaccepted_for_the_merged_quantity() {
    use baskrel_cart::grouped::{Discount, DiscountScope};
    use baskrel_cart::grouped_basket::{Authorization, Error};
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Fixed {
            minor: 100,
            currency: *b"CAD",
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
    let mut accepted = terms(100);
    accepted.discounts = vec![Discount {
        id: 9,
        scope: DiscountScope::Parent(vec![]),
        basis_points: 5000,
        allow_stack: false,
    }];
    accepted.offer_revisions = vec![(9, 5)];
    accepted.confirmed_discount = Some(Money::from_minor(50, *b"CAD"));
    let first = GroupedItem {
        id: 1,
        selection: selection.clone(),
        units: 1,
        terms: accepted.clone(),
    };
    let mut basket = Basket::new();
    let authority = Authorization {
        selection: selection.clone(),
        units: 1,
        terms: accepted.clone(),
    };
    basket
        .put_authorized(&catalog, first, Some(&authority), false)
        .unwrap();
    accepted.confirmed_discount = Some(Money::from_minor(100, *b"CAD"));
    let next = GroupedItem {
        id: 2,
        selection: selection.clone(),
        units: 1,
        terms: accepted.clone(),
    };
    let current = Authorization {
        selection,
        units: 2,
        terms: accepted,
    };
    assert!(matches!(
        basket.put_authorized(&catalog, next.clone(), Some(&current), false),
        Err(Error::Stale(_))
    ));
    assert_eq!(basket.lines()[0].units, 1);
    assert_eq!(
        basket
            .put_authorized(&catalog, next, Some(&current), true)
            .unwrap(),
        1
    );
    assert_eq!(basket.lines()[0].units, 2);
    assert_eq!(
        basket.lines()[0].terms.confirmed_discount.unwrap().minor,
        100
    );
    assert_eq!(
        basket.review(&catalog, &[(1, current.terms)]).unwrap()[0]
            .1
            .totals
            .gross
            .minor,
        100
    );
}

#[test]
fn shared_fixed_charge_keeps_each_recipe_component_allocation() {
    use baskrel_cart::grouped::{FixedAllocation, LeafWeight};
    let catalog = PreparedGrouped::new(vec![GroupedDefinition {
        parent_variant_id: 1,
        min_slots: 1,
        max_slots: 1,
        pricing: GroupedPricing::Fixed {
            minor: 100,
            currency: *b"CAD",
        },
        return_policy: GroupedReturnPolicy::Component,
        groups: vec![SelectionGroup {
            id: 10,
            min_slots: 1,
            max_slots: 1,
            choices: [2, 3]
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
    let mut basket = Basket::new();
    let mut current = Vec::new();
    for id in 1..=2 {
        let selection = GroupedSelection {
            parent_variant_id: 1,
            picks: vec![GroupPick {
                group_id: 10,
                variant_id: id as i64 + 1,
                count: 1,
                nested: None,
            }],
        };
        let mut accepted = terms(100);
        accepted.allocations = vec![FixedAllocation {
            path: vec![],
            weights: vec![LeafWeight {
                path: vec![0],
                weight: id,
            }],
        }];
        let item = GroupedItem {
            id,
            selection,
            units: 1,
            terms: accepted.clone(),
        };
        basket.put(&catalog, item).unwrap();
        current.push((id, accepted));
    }
    let shared = basket.aggregate_fixed(&catalog, &current, &[1, 2]).unwrap();
    assert_eq!(shared.assessment.gross.minor, 200);
    assert_eq!(shared.units[0].allocations[0].original.gross.minor, 100);
    assert_eq!(shared.units[1].allocations[0].original.gross.minor, 100);
    assert_eq!(shared.units[0].selection.picks[0].variant_id, 2);
    assert_eq!(shared.units[1].selection.picks[0].variant_id, 3);
    let mut discounted = Basket::new();
    let mut reviewed = Vec::new();
    for unit in &shared.units {
        let mut accepted = unit.terms.clone();
        accepted.discounts = vec![baskrel_cart::grouped::Discount {
            id: 9,
            scope: baskrel_cart::grouped::DiscountScope::Parent(vec![]),
            basis_points: 5000,
            allow_stack: false,
        }];
        accepted.offer_revisions = vec![(9, 1)];
        accepted.confirmed_discount = Some(Money::from_minor(50, *b"CAD"));
        let item = GroupedItem {
            id: unit.line_id,
            selection: unit.selection.clone(),
            units: 1,
            terms: accepted.clone(),
        };
        discounted.put(&catalog, item).unwrap();
        reviewed.push((unit.line_id, accepted));
    }
    let discounted_shared = discounted
        .aggregate_fixed(&catalog, &reviewed, &[1, 2])
        .unwrap();
    assert_eq!(discounted_shared.assessment.net.minor, 100);
    assert_eq!(
        discounted_shared
            .units
            .iter()
            .map(|unit| unit.allocations[0].original.net.minor)
            .sum::<i64>(),
        100
    );
}
