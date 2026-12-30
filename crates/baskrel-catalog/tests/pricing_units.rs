use baskrel_catalog::CatalogError;
use baskrel_catalog::pricing::OfferPrice;
use baskrel_catalog::units::{OrderBounds, StaffOverride};
use baskrel_pricing::SellingUnit;
use baskrel_values::{Money, Quantity};

#[test]
fn offer_price_enforces_strict_sale_below_regular_and_currency_match() {
    let regular = Money::from_minor(1_200, "CAD");

    assert_eq!(
        OfferPrice::new(regular, Some(regular)),
        Err(CatalogError::InvalidPrice)
    );
    assert_eq!(
        OfferPrice::new(regular, Some(Money::from_minor(1_201, "CAD"))),
        Err(CatalogError::InvalidPrice)
    );
    assert_eq!(
        OfferPrice::new(regular, Some(Money::from_minor(-1, "CAD"))),
        Err(CatalogError::InvalidPrice)
    );
    assert_eq!(
        OfferPrice::new(Money::from_minor(-1, "CAD"), None),
        Err(CatalogError::InvalidPrice)
    );
    assert_eq!(
        OfferPrice::new(regular, Some(Money::from_minor(900, "USD"))),
        Err(CatalogError::CurrencyMismatch)
    );

    let full_price = OfferPrice::new(regular, None).unwrap();
    assert!(!full_price.is_on_sale());
    assert_eq!(full_price.regular(), regular);
    assert_eq!(full_price.sale(), None);
    assert_eq!(full_price.effective_price(), regular);

    let free_item = OfferPrice::new(Money::from_minor(0, "CAD"), None).unwrap();
    assert!(!free_item.is_on_sale());
    assert_eq!(free_item.effective_price(), Money::from_minor(0, "CAD"));

    let discounted = OfferPrice::new(regular, Some(Money::from_minor(999, "CAD"))).unwrap();
    assert!(discounted.is_on_sale());
    assert_eq!(discounted.regular(), regular);
    assert_eq!(discounted.sale(), Some(Money::from_minor(999, "CAD")));
    assert_eq!(discounted.effective_price(), Money::from_minor(999, "CAD"));
}

#[test]
fn selling_unit_getters_expose_configured_format() {
    let unit = SellingUnit::new("case", 500, 12).unwrap();
    assert_eq!(unit.unit(), &"case");
    assert_eq!(unit.step_thousandths(), 500);
    assert_eq!(unit.pieces_per_unit(), 12);
    assert!(unit.allows(500));
    assert!(unit.allows(1_500));
    assert!(!unit.allows(0));
    assert!(!unit.allows(-500));
    assert!(!unit.allows(750));
}

#[test]
fn order_bounds_validate_limits_and_enforce_min_max_step() {
    let unit = SellingUnit::new("kg", 250, 1_000).unwrap();

    for (min, max) in [
        (0, None),
        (-250, None),
        (300, None),
        (500, Some(250)),
        (500, Some(600)),
        (500, Some(0)),
    ] {
        assert_eq!(
            OrderBounds::new(unit, min, max),
            Err(CatalogError::InvalidBounds)
        );
    }

    let bounds = OrderBounds::new(unit, 500, Some(2_000)).unwrap();
    assert_eq!(bounds.min_thousandths(), 500);
    assert_eq!(bounds.max_thousandths(), Some(2_000));
    assert_eq!(bounds.selling_unit().unit(), &"kg");

    for ok_qty in [500, 1_000, 2_000] {
        let checked = bounds
            .check_quantity(Quantity::from_thousandths(ok_qty, "kg"), None)
            .unwrap();
        assert_eq!(checked.quantity, Quantity::from_thousandths(ok_qty, "kg"));
        assert_eq!(
            checked.pieces,
            Quantity::from_thousandths(ok_qty * 1_000, ())
        );
        assert!(!checked.overridden);
    }

    for bad_qty in [0, -250, 250, 600, 2_250] {
        assert_eq!(
            bounds.check_quantity(Quantity::from_thousandths(bad_qty, "kg"), None),
            Err(CatalogError::InvalidQuantity)
        );
    }
    assert_eq!(
        bounds.check_quantity(Quantity::from_thousandths(1_000, "box"), None),
        Err(CatalogError::InvalidQuantity)
    );
}

#[test]
fn staff_override_validation_and_bypass_rules() {
    let unit = SellingUnit::new("case", 1_000, 24).unwrap();
    let bounds = OrderBounds::new(unit, 2_000, Some(5_000)).unwrap();

    let invalid_overrides = [
        StaffOverride {
            actor: 0,
            reason: "Approved sample".to_string(),
            at_ms: 1_700_000_000_000,
        },
        StaffOverride {
            actor: 7,
            reason: String::new(),
            at_ms: 1_700_000_000_000,
        },
        StaffOverride {
            actor: 7,
            reason: "   ".to_string(),
            at_ms: 1_700_000_000_000,
        },
        StaffOverride {
            actor: 7,
            reason: "bad\nreason".to_string(),
            at_ms: 1_700_000_000_000,
        },
    ];

    for bad in &invalid_overrides {
        assert_eq!(
            bounds.check_quantity(Quantity::from_thousandths(1_000, "case"), Some(bad)),
            Err(CatalogError::InvalidOverride)
        );
        // Invalid overrides are also rejected even when the quantity is within bounds.
        assert_eq!(
            bounds.check_quantity(Quantity::from_thousandths(2_000, "case"), Some(bad)),
            Err(CatalogError::InvalidOverride)
        );
    }

    let valid = StaffOverride {
        actor: 42,
        reason: "Wholesale phone order".to_string(),
        at_ms: 1_700_000_000_000,
    };

    // Bypasses min, max, and step.
    for qty in [500, 1_000, 6_500] {
        let checked = bounds
            .check_quantity(Quantity::from_thousandths(qty, "case"), Some(&valid))
            .unwrap();
        assert_eq!(checked.quantity, Quantity::from_thousandths(qty, "case"));
        assert_eq!(checked.pieces, Quantity::from_thousandths(qty * 24, ()));
        assert!(checked.overridden);
    }

    // Valid override on an in-bounds quantity does not mark overridden.
    let in_bounds = bounds
        .check_quantity(Quantity::from_thousandths(3_000, "case"), Some(&valid))
        .unwrap();
    assert!(!in_bounds.overridden);

    // Still rejects wrong unit, zero/negative quantity, and piece overflow.
    assert_eq!(
        bounds.check_quantity(Quantity::from_thousandths(1_000, "bag"), Some(&valid)),
        Err(CatalogError::InvalidQuantity)
    );
    for non_positive in [0, -1_000] {
        assert_eq!(
            bounds.check_quantity(
                Quantity::from_thousandths(non_positive, "case"),
                Some(&valid)
            ),
            Err(CatalogError::InvalidQuantity)
        );
    }
    assert_eq!(
        bounds.check_quantity(Quantity::from_thousandths(i64::MAX, "case"), Some(&valid)),
        Err(CatalogError::Arithmetic)
    );
}
