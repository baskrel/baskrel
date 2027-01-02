//! Shared counter/web parity case. Either choice costs CAD 100 cents plus 50 loose,
//! zero tax. Each takes 1,000 thousandths from the same stock variant (4).
use baskrel_cart::grouped_basket::{AcceptedTerms, ChargeInput, GroupedItem, OwnedTreatment};
use baskrel_catalog::bundle::*;

use baskrel_orders_postgres::{Currency, grouped::Sale};
use baskrel_tax::RoundAt;
use baskrel_values::Money;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cad;
impl Currency for Cad {
    fn code(self) -> &'static str {
        "CAD"
    }
}
pub fn sale(location: i64, pick: i64) -> Sale {
    let definitions = vec![GroupedDefinition {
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
                        location_id: location,
                        stock_variant_id: 4,
                        quantity_thousandths: 1000,
                    },
                })
                .collect(),
        }],
    }];
    let selection = |variant_id| GroupedSelection {
        parent_variant_id: 1,
        picks: vec![GroupPick {
            group_id: 10,
            variant_id,
            count: 1,
            nested: None,
        }],
    };
    Sale {
        definitions,
        items: vec![GroupedItem {
            id: 1,
            selection: selection(pick),
            units: 1,
            terms: terms(100),
        }],
        loose: vec![LooseItem {
            id: 9,
            demand: LooseDemand {
                variant_id: 2,
                location_id: location,
                stock_variant_id: 4,
                quantity_thousandths: 1000,
            },
            unit_price: Money::from_minor(50, *b"CAD"),
            treatment: OwnedTreatment::ZeroRated,
        }],
        sharing: vec![],
        eligible: [1, 2, 3].into(),
        remaining: vec![((location, 4), 2000)],
    }
}
use baskrel_cart::grouped_basket::{LooseDemand, LooseItem};
