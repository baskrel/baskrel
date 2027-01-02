use super::*;
use baskrel_catalog_postgres as cat;
use baskrel_reports_postgres::classification::*;

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn december_classification_follows_the_quote_not_the_catalogue() {
    let mut db = db().await;
    cat::migrate(&mut db).await.unwrap();
    let store = 81731;
    let mut tx = db.begin().await.unwrap();
    let product = cat::ProductInput {
        product_id: 1,
        slug: "tea".into(),
        title: "Tea".into(),
        description: String::new(),
        short_description: String::new(),
        purchase_note: String::new(),
        status: cat::ProductStatus::Published,
        tax_class: "standard".into(),
    };
    cat::upsert_product(&mut tx, store, &product, None, 1, 1)
        .await
        .unwrap();
    let mut variant = cat::VariantInput {
        variant_id: 2,
        product_id: 1,
        sku: "OLD".into(),
        description: String::new(),
        currency: *b"CAD",
        regular_price_minor: 1000,
        sale_price_minor: None,
        shipping_class: "parcel".into(),
        selling_unit: "box".into(),
        step_thousandths: 1,
        pieces_per_unit: 1,
        min_thousandths: 1,
        max_thousandths: None,
        status: cat::VariantStatus::Active,
    };
    cat::upsert_variant(&mut tx, store, &variant, None, 1, 1)
        .await
        .unwrap();
    for (term_id, label) in [(3, "Christmas"), (4, "Gifts"), (5, "Clearance")] {
        cat::upsert_taxonomy_term(
            &mut tx,
            store,
            &cat::TaxonomyTermInput {
                term_id,
                taxonomy: "category".into(),
                slug: label.to_lowercase(),
                label: label.into(),
            },
            None,
            1,
            1,
        )
        .await
        .unwrap();
        if term_id != 5 {
            cat::assign_product_term(&mut tx, store, 1, term_id)
                .await
                .unwrap();
        }
    }
    let order = 81731;
    accept(
        &mut tx,
        order,
        &baskrel_orders_postgres::OrderMeta::for_store(store),
        &basket(1000),
    )
    .await
    .unwrap();
    let key = LineKey {
        store,
        order,
        revision: 0,
        line: 10,
    };
    let link = Link {
        store,
        product: 1,
        variant: 2,
        primary: Some(3),
    };
    assert!(
        record(&mut tx, key, Link { store: 2, ..link })
            .await
            .is_err()
    );
    assert!(
        record(
            &mut tx,
            key,
            Link {
                primary: Some(5),
                ..link
            }
        )
        .await
        .is_err()
    );
    record(&mut tx, key, link).await.unwrap();
    for (revision, line, replace) in [
        (1, 20, None),
        (2, 21, Some((10, Quantity::from_thousandths(375, 3)))),
    ] {
        let extra = quote(&[shirt_line(line)], Promotion::None, RoundAt::Line).unwrap();
        let add = Action::Add {
            quote: Box::new(extra),
            replace,
            reason: Reason::CustomerRequest,
        };
        let receipt = apply(
            &mut tx,
            order,
            Cash::A,
            command(revision, revision as usize - 1, add),
        )
        .await
        .unwrap();
        record(
            &mut tx,
            LineKey {
                revision: receipt.revision,
                line,
                ..key
            },
            link,
        )
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    variant.sku = "NEW".into();
    cat::upsert_variant(&mut tx, store, &variant, Some(1), 1, 2)
        .await
        .unwrap();
    cat::remove_product_term(&mut tx, store, 1, 3)
        .await
        .unwrap();
    cat::assign_product_term(&mut tx, store, 1, 5)
        .await
        .unwrap();
    record(&mut tx, key, link).await.unwrap();
    assert!(
        record(
            &mut tx,
            key,
            Link {
                primary: Some(4),
                ..link
            }
        )
        .await
        .is_err()
    );
    assert!(
        record(
            &mut tx,
            LineKey { line: 11, ..key },
            Link {
                primary: Some(5),
                ..link
            }
        )
        .await
        .is_err()
    );
    let allow = |_: LineKey, _: Field| true;
    assert!(
        read(
            &mut tx,
            LineKey { store: 2, ..key },
            Grouping::Historical,
            allow
        )
        .await
        .is_err()
    );
    assert!(
        read(&mut tx, key, Grouping::Historical, |_, f| f != Field::Sku)
            .await
            .is_err()
    );
    assert!(
        read(
            &mut tx,
            LineKey { line: 11, ..key },
            Grouping::Historical,
            allow
        )
        .await
        .unwrap()
        .is_none()
    );
    let old = read(&mut tx, key, Grouping::Historical, allow)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            old.product,
            old.variant,
            old.name.as_str(),
            old.sku.as_str()
        ),
        (1, 2, "Tea", "OLD")
    );
    assert_eq!(old.primary, Some(3));
    assert_eq!(
        old.categories,
        [(3, "Christmas".into()), (4, "Gifts".into())]
    );
    let now = read(&mut tx, key, Grouping::Current { primary: Some(5) }, allow)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(now.sku, "NEW");
    assert_eq!(
        now.categories,
        [(4, "Gifts".into()), (5, "Clearance".into())]
    );

    for (revision, line) in [(1, 20), (2, 21)] {
        let added = LineKey {
            revision,
            line,
            ..key
        };
        assert_eq!(
            read(&mut tx, added, Grouping::Historical, allow)
                .await
                .unwrap()
                .as_ref(),
            Some(&old)
        );
        assert_eq!(
            read(
                &mut tx,
                added,
                Grouping::Current { primary: Some(5) },
                allow
            )
            .await
            .unwrap()
            .as_ref(),
            Some(&now)
        );
    }
    assert!(
        read(&mut tx, key, Grouping::Current { primary: None }, |_, f| f
            != Field::CurrentCatalogue)
        .await
        .is_err()
    );
    // A stored quote alone is not an accepted order revision.
    baskrel_orders_postgres::quote::save(&mut tx, order, 3, basket(1000).original())
        .await
        .unwrap();
    assert!(
        record(
            &mut tx,
            LineKey { revision: 3, ..key },
            Link {
                primary: Some(5),
                ..link
            }
        )
        .await
        .is_err()
    );
}
