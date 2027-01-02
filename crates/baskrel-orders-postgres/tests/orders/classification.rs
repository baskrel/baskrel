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

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
#[cfg(feature = "payments")]
async fn manual_costs() {
    let mut db = db().await;
    cat::migrate(&mut db).await.unwrap();
    use baskrel_reports_postgres::costs::*;
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    baskrel_reports_postgres::migrate(&mut db).await.unwrap();
    let store = 81732;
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
    let variant = cat::VariantInput {
        variant_id: 2,
        product_id: 1,
        sku: "OLD".into(),
        description: String::new(),
        currency: *b"AAA",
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
    let v = Variant { store, id: 2 };
    let allow = |_: Target, _: Grant| true;
    let edit = Edit {
        expected: 0,
        actor: 9,
        request: 1,
        amount: 300,
        currency: "AAA",
        unit: "box",
        reason: "supplier",
    };
    assert_eq!(standard(&mut tx, v, allow).await.unwrap(), None);
    let unknown = LineKey {
        store,
        order: 81733,
        revision: 0,
        line: 10,
    };
    let link = Link {
        store,
        product: 1,
        variant: 2,
        primary: None,
    };
    accept(
        &mut tx,
        unknown.order,
        &baskrel_orders_postgres::OrderMeta::for_store(store),
        &basket(1000),
    )
    .await
    .unwrap();
    record(&mut tx, unknown, link).await.unwrap();
    snapshot(&mut tx, unknown, |_| Some("box")).await.unwrap();
    assert!(
        set(
            &mut tx,
            v,
            Edit {
                currency: "CAD",
                ..edit
            },
            allow
        )
        .await
        .is_err()
    );
    assert!(
        set(&mut tx, v, edit, |_, g| g != Grant::Write)
            .await
            .is_err()
    );
    for _ in 0..2 {
        set(&mut tx, v, edit, |_, g| g == Grant::Write)
            .await
            .unwrap();
    }
    assert!(
        standard(&mut tx, v, |_, g| g == Grant::Write)
            .await
            .is_err()
    );
    assert_eq!(
        standard(&mut tx, v, allow).await.unwrap().unwrap().amount,
        300
    );
    assert!(
        set(&mut tx, v, Edit { request: 2, ..edit }, allow)
            .await
            .is_err()
    );
    let key = LineKey {
        store,
        order: 81732,
        revision: 0,
        line: 10,
    };
    let mut pair = shirt_line(10);
    if let Kind::Product { quantity, .. } = &mut pair.kind {
        quantity.thousandths = 2000;
    }
    let sale = Order::new(
        quote(&[pair], Promotion::None, RoundAt::Line).unwrap(),
        stamp(10),
    )
    .unwrap();
    accept(
        &mut tx,
        key.order,
        &baskrel_orders_postgres::OrderMeta::for_store(store),
        &sale,
    )
    .await
    .unwrap();
    record(&mut tx, key, link).await.unwrap();
    snapshot(&mut tx, key, |id| (id == 3).then_some("box"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    set(
        &mut tx,
        v,
        Edit {
            request: 2,
            expected: 1,
            amount: 400,
            ..edit
        },
        allow,
    )
    .await
    .unwrap();
    snapshot(&mut tx, key, |_| None).await.unwrap();
    let added = LineKey {
        revision: 1,
        line: 20,
        ..key
    };
    let add = Action::Add {
        quote: Box::new(quote(&[shirt_line(20)], Promotion::None, RoundAt::Line).unwrap()),
        replace: None,
        reason: Reason::CustomerRequest,
    };
    apply(&mut tx, key.order, Cash::A, command(1, 0, add))
        .await
        .unwrap();
    record(&mut tx, added, link).await.unwrap();
    assert!(snapshot(&mut tx, added, |_| Some("kg")).await.is_err());
    snapshot(&mut tx, added, |_| Some("box")).await.unwrap();
    apply(
        &mut tx,
        key.order,
        Cash::A,
        command(
            2,
            1,
            Action::Payment(baskrel_orders::payments::Payment {
                id: 81732,
                kind: baskrel_orders::payments::Kind::Capture,
                amount: Money::from_minor(3000, Cash::A),
            }),
        ),
    )
    .await
    .unwrap();
    apply(&mut tx, key.order, Cash::A, command(3, 2, Action::Complete))
        .await
        .unwrap();
    apply(
        &mut tx,
        key.order,
        Cash::A,
        command(
            4,
            3,
            Action::Return {
                line_id: 10,
                quantity: Quantity::from_thousandths(1000, 3),
            },
        ),
    )
    .await
    .unwrap();
    assert!(
        compare(&mut tx, key, Cash::A, View::Original, |_, g| g
            != Grant::Profit)
        .await
        .is_err()
    );
    assert!(
        compare(
            &mut tx,
            LineKey { store: 1, ..key },
            Cash::A,
            View::Original,
            allow
        )
        .await
        .is_err()
    );
    let fix = Edit {
        amount: 0,
        reason: "donated",
        ..edit
    };
    assert!(
        correct(&mut tx, key, fix, |_, g| g != Grant::Correct)
            .await
            .is_err()
    );
    for _ in 0..2 {
        correct(&mut tx, key, fix, allow).await.unwrap();
    }
    assert!(
        correct(&mut tx, key, Edit { amount: 1, ..fix }, allow)
            .await
            .is_err()
    );
    for (k, view, cost, profit) in [
        (key, View::Original, 300, 700),
        (added, View::Original, 400, 600),
        (key, View::Corrected, 0, 1000),
    ] {
        let r = compare(&mut tx, k, Cash::A, view, allow).await.unwrap();
        assert_eq!((r.net, r.cost, r.profit), (1000, Some(cost), Some(profit)));
    }
    let audit = corrections(&mut tx, key, allow).await.unwrap();
    assert_eq!(audit.len(), 1);
    assert_eq!(
        (audit[0].prior, audit[0].actor, audit[0].reason.as_str()),
        (Some(300), 9, "donated")
    );
    assert_eq!(
        compare(&mut tx, unknown, Cash::A, View::Original, allow)
            .await
            .unwrap()
            .profit,
        None
    );
    assert!(
        corrections(&mut tx, key, |_, g| g != Grant::Audit)
            .await
            .is_err()
    );
    assert!(
        correct(&mut tx, key, Edit { request: 2, ..fix }, allow)
            .await
            .is_err()
    );
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(
        standard(&mut tx, v, allow).await.unwrap().unwrap().amount,
        400
    );
}
