use baskrel_catalog::CatalogError;
use baskrel_catalog::bundle::{
    AllowedChild, BundleDefinition, BundlePick, BundleSelection, BundleStockComponent,
    expand_bundle, validate_whole_bundle_return,
};
use baskrel_values::Money;

fn sample_bundle() -> BundleDefinition<&'static str> {
    BundleDefinition {
        parent_variant_id: 100,
        min_slots: 3,
        max_slots: 5,
        fixed_price: Money::from_minor(2_500, "CAD"),
        tax_class: "confectionery".to_string(),
        allowed_children: vec![
            AllowedChild {
                variant_id: 202,
                location_id: 2,
                unit_quantity_thousandths: 1_000,
                max_per_bundle: 2,
            },
            AllowedChild {
                variant_id: 201,
                location_id: 1,
                unit_quantity_thousandths: 500,
                max_per_bundle: 3,
            },
            AllowedChild {
                variant_id: 203,
                location_id: 1,
                unit_quantity_thousandths: 1_000,
                max_per_bundle: 2,
            },
        ],
    }
}

#[test]
fn valid_pick_n_bundle_expands_sorted_scaled_components() {
    let def = sample_bundle();
    let selection = BundleSelection {
        bundle_quantity_thousandths: 2_000,
        picks: vec![
            BundlePick {
                variant_id: 202,
                slots: 1,
            },
            BundlePick {
                variant_id: 203,
                slots: 1,
            },
            BundlePick {
                variant_id: 201,
                slots: 2,
            },
        ],
    };

    let expanded = expand_bundle(&def, &selection).unwrap();
    assert_eq!(expanded.parent_variant_id, 100);
    assert_eq!(expanded.fixed_price, Money::from_minor(2_500, "CAD"));
    assert_eq!(expanded.tax_class, "confectionery");
    assert_eq!(expanded.bundle_quantity_thousandths, 2_000);
    assert_eq!(
        expanded.components,
        vec![
            BundleStockComponent {
                location_id: 1,
                variant_id: 201,
                quantity_thousandths: 2_000,
            },
            BundleStockComponent {
                location_id: 1,
                variant_id: 203,
                quantity_thousandths: 2_000,
            },
            BundleStockComponent {
                location_id: 2,
                variant_id: 202,
                quantity_thousandths: 2_000,
            },
        ]
    );
}

#[test]
fn bundle_rejects_slot_count_child_duplicate_and_limit_violations() {
    let def = sample_bundle();

    let below_min = BundleSelection {
        bundle_quantity_thousandths: 1_000,
        picks: vec![BundlePick {
            variant_id: 201,
            slots: 2,
        }],
    };
    assert_eq!(
        expand_bundle(&def, &below_min),
        Err(CatalogError::BundleSlotCount)
    );

    let above_max = BundleSelection {
        bundle_quantity_thousandths: 1_000,
        picks: vec![
            BundlePick {
                variant_id: 201,
                slots: 3,
            },
            BundlePick {
                variant_id: 202,
                slots: 2,
            },
            BundlePick {
                variant_id: 203,
                slots: 1,
            },
        ],
    };
    assert_eq!(
        expand_bundle(&def, &above_max),
        Err(CatalogError::BundleSlotCount)
    );

    let disallowed = BundleSelection {
        bundle_quantity_thousandths: 1_000,
        picks: vec![
            BundlePick {
                variant_id: 999,
                slots: 1,
            },
            BundlePick {
                variant_id: 201,
                slots: 2,
            },
        ],
    };
    assert_eq!(
        expand_bundle(&def, &disallowed),
        Err(CatalogError::DisallowedChild)
    );

    let duplicate = BundleSelection {
        bundle_quantity_thousandths: 1_000,
        picks: vec![
            BundlePick {
                variant_id: 201,
                slots: 1,
            },
            BundlePick {
                variant_id: 201,
                slots: 2,
            },
        ],
    };
    assert_eq!(
        expand_bundle(&def, &duplicate),
        Err(CatalogError::InvalidBundle)
    );

    let over_limit = BundleSelection {
        bundle_quantity_thousandths: 1_000,
        picks: vec![
            BundlePick {
                variant_id: 202,
                slots: 3,
            },
            BundlePick {
                variant_id: 201,
                slots: 1,
            },
        ],
    };
    assert_eq!(
        expand_bundle(&def, &over_limit),
        Err(CatalogError::ChildLimitExceeded)
    );

    for bad_qty in [0, -1_000, 1_500] {
        let sel = BundleSelection {
            bundle_quantity_thousandths: bad_qty,
            picks: vec![BundlePick {
                variant_id: 201,
                slots: 3,
            }],
        };
        assert_eq!(
            expand_bundle(&def, &sel),
            Err(CatalogError::InvalidQuantity)
        );
    }

    let overflow_sel = BundleSelection {
        bundle_quantity_thousandths: i64::MAX / 1_000 * 1_000,
        picks: vec![
            BundlePick {
                variant_id: 203,
                slots: 2,
            },
            BundlePick {
                variant_id: 202,
                slots: 1,
            },
        ],
    };
    assert_eq!(
        expand_bundle(&def, &overflow_sel),
        Err(CatalogError::Arithmetic)
    );
}

#[test]
fn bundle_rejects_self_referential_and_invalid_definitions() {
    let valid_pick = BundleSelection {
        bundle_quantity_thousandths: 1_000,
        picks: vec![BundlePick {
            variant_id: 201,
            slots: 3,
        }],
    };

    let mut self_ref = sample_bundle();
    self_ref.allowed_children.push(AllowedChild {
        variant_id: 100,
        location_id: 1,
        unit_quantity_thousandths: 1_000,
        max_per_bundle: 1,
    });
    assert_eq!(
        expand_bundle(&self_ref, &valid_pick),
        Err(CatalogError::InvalidBundle)
    );

    let mut dup_child = sample_bundle();
    dup_child
        .allowed_children
        .push(dup_child.allowed_children[0]);
    assert_eq!(
        expand_bundle(&dup_child, &valid_pick),
        Err(CatalogError::InvalidBundle)
    );

    let mut unsatisfiable = sample_bundle();
    unsatisfiable.min_slots = 10;
    unsatisfiable.max_slots = 12;
    assert_eq!(
        expand_bundle(&unsatisfiable, &valid_pick),
        Err(CatalogError::InvalidBundle)
    );

    let mut neg_price = sample_bundle();
    neg_price.fixed_price = Money::from_minor(-1, "CAD");
    assert_eq!(
        expand_bundle(&neg_price, &valid_pick),
        Err(CatalogError::InvalidPrice)
    );
}

#[test]
fn whole_bundle_return_rejects_partial_or_already_reduced_quantities() {
    assert_eq!(validate_whole_bundle_return(2_000, 2_000, 2_000), Ok(()));
    assert_eq!(
        validate_whole_bundle_return(2_000, 2_000, 1_000),
        Err(CatalogError::PartialBundleReturn)
    );
    assert_eq!(
        validate_whole_bundle_return(2_000, 1_000, 1_000),
        Err(CatalogError::PartialBundleReturn)
    );
    assert_eq!(
        validate_whole_bundle_return(2_000, 1_000, 2_000),
        Err(CatalogError::PartialBundleReturn)
    );
    assert_eq!(
        validate_whole_bundle_return(2_000, 0, 2_000),
        Err(CatalogError::PartialBundleReturn)
    );
    for (orig, rem, req) in [
        (0, 0, 0),
        (-1_000, 0, 1_000),
        (2_000, -1_000, 2_000),
        (2_000, 2_000, 0),
        (2_000, 2_000, 3_000),
        (2_000, 3_000, 2_000),
    ] {
        assert_eq!(
            validate_whole_bundle_return(orig, rem, req),
            Err(CatalogError::InvalidQuantity)
        );
    }
}

#[test]
fn deny_all_bundles_fails_closed_with_unavailable() {
    use baskrel_catalog::bundle::{BundleCatalog, DenyAllBundles};
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    let mut tx = ();
    let fut = DenyAllBundles.load_bundle_definition(&mut tx, 1, 10, *b"CAD");
    let mut cx = Context::from_waker(Waker::noop());
    let Poll::Ready(result) = pin!(fut).poll(&mut cx) else {
        panic!("expected ready future");
    };
    assert_eq!(result, Err(CatalogError::Unavailable));
    let batch_fut = DenyAllBundles.load_bundle_definitions(&mut tx, 1, &[10, 11], *b"CAD");
    let Poll::Ready(batch_result) = pin!(batch_fut).poll(&mut cx) else {
        panic!("expected ready future");
    };
    assert_eq!(batch_result, Err(CatalogError::Unavailable));
}
