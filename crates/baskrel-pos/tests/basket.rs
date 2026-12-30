use baskrel_cart::Applied;
use baskrel_coupons::{Benefit, Context, Rule};
use baskrel_pos::Error;
use baskrel_pos::basket::{
    BarcodeLookup, BasketLine, BasketLineKind, BasketStatus, CatalogLookupItem, CounterBasket,
    DiscountTarget, ManualDiscountOverride, quote_basket,
};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{ExactAmount, Money};

const CAD: [u8; 3] = *b"CAD";
const GST: [Rate; 1] = [Rate {
    revision_id: 1,
    code: None,
    ppm: 50_000,
    compound: false,
}];

struct MemoryLookup;

impl BarcodeLookup for MemoryLookup {
    fn lookup(&self, store: u64, code: &str) -> Result<Option<CatalogLookupItem>, Error> {
        if store == 1 && code == "012345678905" {
            return Ok(Some(CatalogLookupItem {
                store: 1,
                product_id: 101,
                variant_id: 201,
                sku: "CANDY-BOX".to_owned(),
                label: "Candy Box".to_owned(),
                description: "Assorted chocolates".to_owned(),
                unit_price_minor: 1_000,
                tax_class: "standard".to_owned(),
                categories: vec![10],
                on_sale: false,
                eligible: true,
                unit_id: 1,
            }));
        }
        Ok(None)
    }
}

fn treatment(class: &str) -> Result<Treatment<'static>, Error> {
    match class {
        "standard" => Ok(Treatment::Taxable(&GST)),
        "exempt" => Ok(Treatment::Exempt),
        _ => Err(Error::Invalid),
    }
}

fn catalog_line(line_id: u64, item: CatalogLookupItem, quantity_units: u32) -> BasketLine {
    BasketLine {
        line_id,
        description: item.description,
        quantity_units,
        kind: BasketLineKind::Catalog {
            product_id: item.product_id,
            variant_id: item.variant_id,
            sku: item.sku,
            label: item.label,
            unit_price_minor: item.unit_price_minor,
            tax_class: item.tax_class,
            categories: item.categories,
            on_sale: item.on_sale,
            eligible: item.eligible,
            unit_id: item.unit_id,
        },
    }
}

fn custom_line(line_id: u64, discountable: bool, returnable: bool) -> BasketLine {
    BasketLine {
        line_id,
        description: "Gift wrapping service".to_owned(),
        quantity_units: 1,
        kind: BasketLineKind::Custom {
            sku: "WRAP".to_owned(),
            label: "Gift Wrap".to_owned(),
            unit_price_minor: 500,
            tax_class: "standard".to_owned(),
            discountable,
            returnable,
            unit_id: 1,
        },
    }
}

#[test]
fn basket_quotes_catalog_custom_and_coupon_via_baskrel_cart_per_line() {
    let item = MemoryLookup.lookup(1, "012345678905").unwrap().unwrap();
    let mut basket = CounterBasket::new(1, 1, 10).unwrap();

    // Whole-unit quantity == 0 is rejected.
    let zero_qty = catalog_line(99, item.clone(), 0);
    assert_eq!(basket.add_line(zero_qty), Err(Error::Invalid));

    basket.add_line(catalog_line(1, item, 2)).unwrap();
    basket.add_line(custom_line(2, false, false)).unwrap();

    let rule = Rule::new(42, CAD, Benefit::Percent(1_000)); // 10%
    let ctx = Context {
        now: 1_000,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(2_000, CAD)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    basket.set_coupon(rule.id).unwrap();

    let quote =
        quote_basket::<[u8; 3], i64>(&basket, CAD, RoundAt::Line, treatment, Some((&rule, &ctx)))
            .unwrap();

    assert_eq!(quote.applied_coupon_id, Some(42));
    assert_eq!(quote.applied_override, None);
    assert!(matches!(
        quote.cart_quote.promotion,
        Applied::PerLine { .. }
    ));

    // Catalog line (2 * 1000 = 2000) receives 10% = 200; custom non-discountable line gets 0.
    assert_eq!(quote.cart_quote.lines[0].discount.minor, 200);
    assert_eq!(quote.cart_quote.lines[1].discount.minor, 0);
    assert_eq!(quote.cart_quote.totals.merchandise.minor, 2_500);
    assert_eq!(quote.cart_quote.totals.discount.minor, 200);
    assert_eq!(quote.cart_quote.totals.net.minor, 2_300);
    assert_eq!(quote.cart_quote.totals.tax.minor, 115);
    assert_eq!(quote.cart_quote.totals.gross.minor, 2_415);

    // Line text metadata preserved accurately.
    assert_eq!(quote.line_metadata.len(), 2);
    assert_eq!(quote.line_metadata[0].line_id, 1);
    assert_eq!(quote.line_metadata[0].sku, "CANDY-BOX");
    assert_eq!(quote.line_metadata[0].label, "Candy Box");
    assert_eq!(quote.line_metadata[0].description, "Assorted chocolates");
    assert_eq!(quote.line_metadata[1].line_id, 2);
    assert_eq!(quote.line_metadata[1].sku, "WRAP");
    assert_eq!(quote.line_metadata[1].label, "Gift Wrap");
    assert_eq!(quote.line_metadata[1].description, "Gift wrapping service");

    // Coupon + manual override simultaneously returns DiscountConflict.
    let override_spec = ManualDiscountOverride {
        target: DiscountTarget::Cart,
        amount_minor: 100,
        reason: "Manager goodwill".to_owned(),
        authorized_by: 99,
        at_ms: 2_000,
    };
    assert_eq!(
        basket.set_manual_override(override_spec),
        Err(Error::DiscountConflict)
    );

    // Clear coupon, set override, then verify calling quote_basket with coupon also conflicts.
    basket.clear_promotion().unwrap();
    basket
        .set_manual_override(ManualDiscountOverride {
            target: DiscountTarget::Cart,
            amount_minor: 100,
            reason: "Manager goodwill".to_owned(),
            authorized_by: 99,
            at_ms: 2_000,
        })
        .unwrap();
    assert_eq!(
        quote_basket::<[u8; 3], i64>(&basket, CAD, RoundAt::Line, treatment, Some((&rule, &ctx))),
        Err(Error::DiscountConflict)
    );
}

#[test]
fn manual_line_and_cart_discount_overrides_require_audit_and_park_cycle() {
    let item = MemoryLookup.lookup(1, "012345678905").unwrap().unwrap();
    let mut basket = CounterBasket::new(2, 1, 10).unwrap();
    basket.add_line(catalog_line(1, item, 1)).unwrap(); // base = 1000
    basket.add_line(custom_line(2, false, false)).unwrap(); // non-discountable base = 500

    // Blank reason rejected.
    assert_eq!(
        basket.set_manual_override(ManualDiscountOverride {
            target: DiscountTarget::Line { line_id: 1 },
            amount_minor: 100,
            reason: "   ".to_owned(),
            authorized_by: 99,
            at_ms: 1_000,
        }),
        Err(Error::Invalid)
    );

    // authorized_by == 0 rejected.
    assert_eq!(
        basket.set_manual_override(ManualDiscountOverride {
            target: DiscountTarget::Line { line_id: 1 },
            amount_minor: 100,
            reason: "Damaged box".to_owned(),
            authorized_by: 0,
            at_ms: 1_000,
        }),
        Err(Error::Unauthorized)
    );

    // Non-discountable target rejected.
    assert_eq!(
        basket.set_manual_override(ManualDiscountOverride {
            target: DiscountTarget::Line { line_id: 2 },
            amount_minor: 100,
            reason: "Try override".to_owned(),
            authorized_by: 99,
            at_ms: 1_000,
        }),
        Err(Error::NotDiscountable)
    );

    // Line override above line base rejected.
    assert_eq!(
        basket.set_manual_override(ManualDiscountOverride {
            target: DiscountTarget::Line { line_id: 1 },
            amount_minor: 1_001,
            reason: "Too large".to_owned(),
            authorized_by: 99,
            at_ms: 1_000,
        }),
        Err(Error::Invalid)
    );

    // Valid line override uses Promotion::PerLine.
    basket
        .set_manual_override(ManualDiscountOverride {
            target: DiscountTarget::Line { line_id: 1 },
            amount_minor: 1_000,
            reason: "Damaged box comp".to_owned(),
            authorized_by: 99,
            at_ms: 1_000,
        })
        .unwrap();
    let line_quote =
        quote_basket::<[u8; 3], i64>(&basket, CAD, RoundAt::Line, treatment, None).unwrap();
    assert!(matches!(
        line_quote.cart_quote.promotion,
        Applied::PerLine { .. }
    ));
    assert_eq!(line_quote.cart_quote.lines[0].discount.minor, 1_000);
    assert_eq!(line_quote.cart_quote.lines[1].discount.minor, 0);

    // Valid cart override uses Promotion::Fixed and ignores non-discountable custom line.
    basket.clear_promotion().unwrap();
    basket
        .set_manual_override(ManualDiscountOverride {
            target: DiscountTarget::Cart,
            amount_minor: 250,
            reason: "Goodwill".to_owned(),
            authorized_by: 99,
            at_ms: 1_500,
        })
        .unwrap();
    let cart_quote =
        quote_basket::<[u8; 3], i64>(&basket, CAD, RoundAt::Line, treatment, None).unwrap();
    assert!(matches!(
        cart_quote.cart_quote.promotion,
        Applied::Fixed(m) if m.minor == 250
    ));
    assert_eq!(cart_quote.cart_quote.lines[0].discount.minor, 250);
    assert_eq!(cart_quote.cart_quote.lines[1].discount.minor, 0);

    // Park -> Resume preserves lines without mutating them.
    basket.park().unwrap();
    assert_eq!(basket.status(), BasketStatus::Parked);
    assert_eq!(
        quote_basket::<[u8; 3], i64>(&basket, CAD, RoundAt::Line, treatment, None),
        Err(Error::InvalidState)
    );
    basket.resume().unwrap();
    assert_eq!(basket.status(), BasketStatus::Active);
    assert_eq!(basket.lines().len(), 2);

    // Discard transitions cleanly and rejects resuming.
    basket.discard().unwrap();
    assert_eq!(basket.status(), BasketStatus::Discarded);
    assert_eq!(basket.resume(), Err(Error::InvalidState));
}

#[test]
fn remove_line_clears_over_budget_cart_override_and_preserves_fitting_one() {
    let item1 = MemoryLookup.lookup(1, "012345678905").unwrap().unwrap();
    let item2 = item1.clone();
    let mut basket = CounterBasket::new(3, 1, 10).unwrap();
    basket.add_line(catalog_line(1, item1, 1)).unwrap(); // discountable base = 1000
    basket.add_line(catalog_line(2, item2, 1)).unwrap(); // discountable base = 1000
    basket.add_line(custom_line(3, false, false)).unwrap(); // non-discountable base = 500

    let cart_override = ManualDiscountOverride {
        target: DiscountTarget::Cart,
        amount_minor: 600,
        reason: "Bundle adjustment".to_owned(),
        authorized_by: 99,
        at_ms: 2_000,
    };
    basket.set_manual_override(cart_override.clone()).unwrap();

    // Removing the non-discountable line leaves discountable base = 2000 >= 600.
    basket.remove_line(3).unwrap();
    assert_eq!(basket.manual_override(), Some(&cart_override));

    // Removing line 2 leaves discountable base = 1000 >= 600 -> override preserved.
    basket.remove_line(2).unwrap();
    assert_eq!(basket.manual_override(), Some(&cart_override));

    // Removing line 1 drops discountable base to 0 < 600 -> override cleared.
    basket.remove_line(1).unwrap();
    assert_eq!(basket.manual_override(), None);

    // Also test partial drop: base = 1000 + 500 = 1500, override = 1200; removing 500 clears it.
    let item3 = MemoryLookup.lookup(1, "012345678905").unwrap().unwrap();
    basket.add_line(catalog_line(10, item3, 1)).unwrap(); // 1000
    basket.add_line(custom_line(11, true, false)).unwrap(); // discountable 500
    basket
        .set_manual_override(ManualDiscountOverride {
            target: DiscountTarget::Cart,
            amount_minor: 1_200,
            reason: "Large adjustment".to_owned(),
            authorized_by: 99,
            at_ms: 2_500,
        })
        .unwrap();
    basket.remove_line(11).unwrap();
    assert_eq!(basket.manual_override(), None);
}

#[test]
fn basket_increments_revision_on_mutations_and_binds_customer() {
    let item = MemoryLookup.lookup(1, "012345678905").unwrap().unwrap();
    let mut basket = CounterBasket::new(4, 1, 10).unwrap();
    assert_eq!(basket.revision(), 0);
    assert_eq!(basket.customer_id(), None);
    assert_eq!(basket.customer_roles(), None);

    basket.add_line(catalog_line(1, item, 1)).unwrap();
    assert_eq!(basket.revision(), 1);

    assert_eq!(basket.set_customer(Some(0), None), Err(Error::Invalid));
    assert_eq!(
        basket.set_customer(Some(55), Some(vec!["  ".into()])),
        Err(Error::Invalid)
    );
    assert_eq!(basket.revision(), 1);

    basket
        .set_customer(Some(55), Some(vec!["member".into()]))
        .unwrap();
    assert_eq!(basket.revision(), 2);
    assert_eq!(basket.customer_id(), Some(55));
    assert_eq!(basket.customer_roles(), Some(&["member".to_owned()][..]));

    basket.set_coupon(42).unwrap();
    assert_eq!(basket.revision(), 3);
    basket.park().unwrap();
    assert_eq!(basket.revision(), 4);
    basket.resume().unwrap();
    assert_eq!(basket.revision(), 5);

    let rehydrated = CounterBasket::rehydrate(
        basket.basket_id(),
        basket.store(),
        basket.register_id(),
        basket.status(),
        basket.revision(),
        basket.lines().to_vec(),
        basket.coupon_id(),
        basket.manual_override().cloned(),
        basket.customer_id(),
        basket.customer_roles().map(<[String]>::to_vec),
    )
    .unwrap();
    assert_eq!(rehydrated, basket);
}

#[test]
fn whole_minor_capped_coupon_preserves_cap_via_allocated_settlement() {
    let mut basket = CounterBasket::new(5, 1, 10).unwrap();
    for line_id in 1..=4_u64 {
        basket
            .add_line(BasketLine {
                line_id,
                description: format!("Tax-exempt item {line_id}"),
                quantity_units: 1,
                kind: BasketLineKind::Catalog {
                    product_id: 500 + line_id,
                    variant_id: 600 + line_id,
                    sku: format!("EXEMPT-{line_id}"),
                    label: format!("Item {line_id}"),
                    unit_price_minor: 125,
                    tax_class: "exempt".to_owned(),
                    categories: vec![10],
                    on_sale: false,
                    eligible: true,
                    unit_id: 1,
                },
            })
            .unwrap();
    }
    let mut rule = Rule::new(77, CAD, Benefit::FixedProduct(Money::from_minor(200, CAD)));
    rule.minimum = Some(Money::from_minor(500, CAD));
    rule.cap = Some(Money::from_minor(499, CAD));
    let ctx = Context {
        now: 1_000,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(500, CAD)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    basket.set_coupon(rule.id).unwrap();

    let quoted =
        quote_basket::<[u8; 3], i64>(&basket, CAD, RoundAt::Line, treatment, Some((&rule, &ctx)))
            .unwrap();
    assert_eq!(
        quoted.cart_quote.promotion,
        Applied::PerLine {
            total: ExactAmount::from(Money::from_minor(499, CAD)),
            settled: Some(Money::from_minor(499, CAD)),
        }
    );
    assert_eq!(quoted.cart_quote.totals.discount.minor, 499);
    assert_eq!(quoted.cart_quote.totals.gross.minor, 1);
}

#[test]
fn parked_sizes_are_distinct() {
    use baskrel_cart::selections::Selection;
    let shirt = CatalogLookupItem {
        product_id: 41,
        variant_id: 4101,
        sku: "SHIRT".into(),
        ..MemoryLookup.lookup(1, "012345678905").unwrap().unwrap()
    };
    let size = |value: &str| Selection {
        product: 41,
        revision: 1,
        values: [
            ("size".into(), value.into()),
            ("colour".into(), "red".into()),
        ]
        .into(),
    };
    let mut basket = CounterBasket::new(1, 1, 10).unwrap();
    for (id, value) in [(7, "S"), (8, "M")] {
        basket
            .add_selected(catalog_line(id, shirt.clone(), 1), size(value))
            .unwrap();
    }
    basket.park().unwrap();
    assert_eq!(
        basket.add_selected(catalog_line(9, shirt, 1), size("M")),
        Err(Error::InvalidState)
    );
    basket.resume().unwrap();
    assert_eq!(basket.revision(), 4);
    assert_eq!(basket.selection(7).unwrap().values["size"], "S");
    assert_eq!(basket.selection(8).unwrap().values["size"], "M");
    let small = basket.remove_line(7).unwrap();
    basket.add_line(custom_line(7, false, true)).unwrap();
    assert!(basket.selection(7).is_none());
    assert_eq!(basket.selection(8), Some(&size("M")));
    basket.remove_line(8).unwrap();
    let before = basket.clone();
    for id in [7, 99] {
        assert_eq!(
            basket.restore_selections([(id, size("M"))].into()),
            Err(Error::Invalid)
        );
    }
    for invalid in [
        Selection {
            product: 42,
            ..size("S")
        },
        Selection {
            revision: 0,
            ..size("S")
        },
    ] {
        assert_eq!(
            basket.add_selected(
                BasketLine {
                    line_id: 9,
                    ..small.clone()
                },
                invalid
            ),
            Err(Error::Invalid)
        );
    }
    assert_eq!(basket, before);
}
