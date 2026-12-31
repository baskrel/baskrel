use baskrel_catalog::gallery::{Edit, Error as GalleryError, Photo};
use baskrel_catalog::recommendations::{Links, upsells};
use baskrel_catalog::units::StaffOverride;
use baskrel_catalog_postgres::{
    Attribute, BarcodeTarget, Error, ProductInput, ProductStatus, TaxonomyTermInput, VariantChoice,
    VariantChoices, VariantInput, VariantStatus, apply_gallery_edit, assign_barcode,
    assign_product_term, check_and_audit_variant_quantity, create_gallery, list_product_terms,
    list_products, list_unit_override_audits, list_variants_for_product, load_barcode,
    load_gallery, load_product, load_upsell_links, load_variant, load_variant_choices,
    lookup_barcode, migrate, remove_barcode, remove_product_term, replace_upsells,
    select_visible_upsells, upsert_product, upsert_taxonomy_term, upsert_variant,
    upsert_variant_choices,
};
use baskrel_postgres::transaction;
use baskrel_values::Quantity;
use sqlx::{Connection, PgConnection};
use std::collections::{BTreeMap, BTreeSet};

const CAD: [u8; 3] = *b"CAD";

async fn connect() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn product_input(id: i64, slug: &str, title: &str, status: ProductStatus) -> ProductInput {
    ProductInput {
        product_id: id,
        slug: slug.into(),
        title: title.into(),
        description: String::new(),
        short_description: String::new(),
        purchase_note: String::new(),
        status,
        tax_class: "standard".into(),
    }
}

fn variant_input(
    variant_id: i64,
    product_id: i64,
    sku: &str,
    regular_price_minor: i64,
    sale_price_minor: Option<i64>,
    status: VariantStatus,
) -> VariantInput {
    VariantInput {
        variant_id,
        product_id,
        sku: sku.into(),
        description: String::new(),
        currency: CAD,
        regular_price_minor,
        sale_price_minor,
        shipping_class: "parcel".into(),
        selling_unit: "box".into(),
        step_thousandths: 1_000,
        pieces_per_unit: 12,
        min_thousandths: 2_000,
        max_thousandths: Some(6_000),
        status,
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn product_variant_crud_pricing_checks_and_filtering() {
    let mut db = connect().await;
    let store = 10_001;
    let other_store = 10_002;

    // Create products across stores and statuses.
    let p1 = transaction(&mut db, async |tx| {
        upsert_product(
            tx,
            store,
            &product_input(
                1,
                "dark-truffles",
                "Dark Truffles",
                ProductStatus::Published,
            ),
            None,
            9,
            1_000,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(p1.revision, 1);

    transaction(&mut db, async |tx| {
        upsert_product(
            tx,
            store,
            &product_input(2, "hidden-box", "Hidden Box", ProductStatus::Hidden),
            None,
            9,
            1_000,
        )
        .await?;
        upsert_product(
            tx,
            store,
            &product_input(3, "old-box", "Old Box", ProductStatus::Archived),
            None,
            9,
            1_000,
        )
        .await?;
        // Same product_id and slug allowed in another store.
        upsert_product(
            tx,
            other_store,
            &product_input(1, "dark-truffles", "Other Store", ProductStatus::Published),
            None,
            9,
            1_000,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Cross-store isolation on load.
    let loaded_other = transaction(&mut db, async |tx| load_product(tx, other_store, 1).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded_other.title, "Other Store");
    assert!(
        transaction(&mut db, async |tx| load_product(tx, other_store, 2).await)
            .await
            .unwrap()
            .is_none()
    );

    // Optimistic revision update and stale conflict.
    let p1_v2 = transaction(&mut db, async |tx| {
        upsert_product(
            tx,
            store,
            &product_input(
                1,
                "dark-truffles",
                "Dark Truffles Reserve",
                ProductStatus::Published,
            ),
            Some(1),
            10,
            2_000,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(p1_v2.revision, 2);
    assert_eq!(p1_v2.title, "Dark Truffles Reserve");

    let stale = transaction(&mut db, async |tx| {
        upsert_product(
            tx,
            store,
            &product_input(1, "dark-truffles", "Stale", ProductStatus::Published),
            Some(1),
            10,
            3_000,
        )
        .await
    })
    .await;
    assert!(matches!(stale, Err(Error::Conflict)));

    let missing_update = transaction(&mut db, async |tx| {
        upsert_product(
            tx,
            store,
            &product_input(999, "missing", "Missing", ProductStatus::Published),
            Some(1),
            10,
            3_000,
        )
        .await
    })
    .await;
    assert!(matches!(missing_update, Err(Error::Missing)));

    // Duplicate slug within same store is a conflict.
    let dup_slug = transaction(&mut db, async |tx| {
        upsert_product(
            tx,
            store,
            &product_input(4, "dark-truffles", "Dup", ProductStatus::Published),
            None,
            10,
            3_000,
        )
        .await
    })
    .await;
    assert!(matches!(dup_slug, Err(Error::Conflict)));

    // Visibility filtering on products.
    let visible = transaction(&mut db, async |tx| {
        list_products(tx, store, false, false).await
    })
    .await
    .unwrap();
    assert_eq!(
        visible.iter().map(|p| p.product_id).collect::<Vec<_>>(),
        vec![1]
    );
    let with_hidden = transaction(&mut db, async |tx| {
        list_products(tx, store, true, false).await
    })
    .await
    .unwrap();
    assert_eq!(
        with_hidden.iter().map(|p| p.product_id).collect::<Vec<_>>(),
        vec![1, 2]
    );
    let all = transaction(&mut db, async |tx| {
        list_products(tx, store, true, true).await
    })
    .await
    .unwrap();
    assert_eq!(
        all.iter().map(|p| p.product_id).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );

    transaction(&mut db, async |tx| {
        use baskrel_catalog_postgres::list_products_page;
        let page = list_products_page(tx, store, true, true, None, 1).await?;
        assert_eq!(page, all[..1]);
        let next = list_products_page(tx, store, false, true, Some(page[0].product_id), 1).await?;
        assert_eq!(next, all[2..]);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Variant CRUD and strictly-less sale pricing.
    let v_sale = transaction(&mut db, async |tx| {
        upsert_variant(
            tx,
            store,
            &variant_input(101, 1, "TRUF-12", 2_000, Some(1_500), VariantStatus::Active),
            None,
            9,
            1_000,
        )
        .await
    })
    .await
    .unwrap();
    assert!(v_sale.on_sale().unwrap());
    assert_eq!(v_sale.effective_price().unwrap().minor, 1_500);

    let v_regular = transaction(&mut db, async |tx| {
        upsert_variant(
            tx,
            store,
            &variant_input(102, 1, "TRUF-24", 3_500, None, VariantStatus::Hidden),
            None,
            9,
            1_000,
        )
        .await
    })
    .await
    .unwrap();
    assert!(!v_regular.on_sale().unwrap());
    assert_eq!(v_regular.effective_price().unwrap().minor, 3_500);

    transaction(&mut db, async |tx| {
        upsert_variant(
            tx,
            store,
            &variant_input(103, 1, "TRUF-OLD", 4_000, None, VariantStatus::Archived),
            None,
            9,
            1_000,
        )
        .await
    })
    .await
    .unwrap();

    // API rejects sale_price >= regular_price.
    for bad_sale in [Some(2_000), Some(2_500), Some(-1)] {
        let res = transaction(&mut db, async |tx| {
            upsert_variant(
                tx,
                store,
                &variant_input(104, 1, "TRUF-BAD", 2_000, bad_sale, VariantStatus::Active),
                None,
                9,
                1_000,
            )
            .await
        })
        .await;
        assert!(res.is_err(), "expected API rejection for sale={bad_sale:?}");
    }

    // DB CHECK constraint also rejects sale_price >= regular_price and negative sale_price.
    for bad_sale in [2_000_i64, 2_500_i64, -5_i64] {
        let err = sqlx::query(
            "INSERT INTO baskrel_catalog.variants
             (store, variant_id, product_id, sku, currency, regular_price_minor, sale_price_minor,
              shipping_class, selling_unit, step_thousandths, pieces_per_unit, min_thousandths,
              max_thousandths, status, revision, updated_by, updated_at_ms)
             VALUES ($1, 199, 1, 'RAW-BAD', $2, 2000, $3, 'parcel', 'box', 1000, 12, 1000,
                     NULL, 'active', 1, 9, 1000)",
        )
        .bind(store as i64)
        .bind(&CAD[..])
        .bind(bad_sale)
        .execute(&mut db)
        .await
        .unwrap_err();
        assert!(
            matches!(&err, sqlx::Error::Database(db_err) if db_err.code().as_deref() == Some("23514")),
            "expected check_violation for sale={bad_sale}, got {err}"
        );
    }

    // Variant reparenting is rejected; stale variant revision conflicts.
    let reparent = transaction(&mut db, async |tx| {
        upsert_variant(
            tx,
            store,
            &variant_input(101, 2, "TRUF-12", 2_000, Some(1_500), VariantStatus::Active),
            Some(1),
            9,
            2_000,
        )
        .await
    })
    .await;
    assert!(matches!(reparent, Err(Error::Conflict | Error::Invalid)));

    let stale_var = transaction(&mut db, async |tx| {
        upsert_variant(
            tx,
            store,
            &variant_input(101, 1, "TRUF-12", 1_900, None, VariantStatus::Active),
            Some(99),
            9,
            2_000,
        )
        .await
    })
    .await;
    assert!(matches!(stale_var, Err(Error::Conflict)));

    let mut edited = variant_input(101, 1, "TRUF-12", 2_000, Some(1_500), VariantStatus::Active);
    edited.description = "é".repeat(2049);
    assert!(matches!(
        transaction(&mut db, async |tx| upsert_variant(
            tx,
            store,
            &edited,
            Some(1),
            9,
            2_000
        )
        .await)
        .await,
        Err(Error::Invalid)
    ));
    edited.description = "Box of twelve".into();
    let updated = transaction(&mut db, async |tx| {
        upsert_variant(tx, store, &edited, Some(1), 9, 2_000).await
    })
    .await
    .unwrap();
    assert_eq!(updated.description, edited.description);

    // Variant visibility filtering.
    let active_vars = transaction(&mut db, async |tx| {
        list_variants_for_product(tx, store, 1, false, false).await
    })
    .await
    .unwrap();
    assert_eq!(
        active_vars.iter().map(|v| v.variant_id).collect::<Vec<_>>(),
        vec![101]
    );
    let loaded_var = transaction(&mut db, async |tx| load_variant(tx, store, 101).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded_var.sku, "TRUF-12");
    assert_eq!(loaded_var, updated);
    assert_eq!(active_vars[0], updated);
    assert!(
        transaction(&mut db, async |tx| load_variant(tx, other_store, 101).await)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn taxonomy_terms_upsells_and_gallery_edits() {
    let mut db = connect().await;
    let store = 10_010;
    let other_store = 10_011;

    transaction(&mut db, async |tx| {
        for (id, slug, status) in [
            (1, "p1", ProductStatus::Published),
            (2, "p2", ProductStatus::Published),
            (3, "p3", ProductStatus::Hidden),
            (4, "p4", ProductStatus::Published),
            (5, "p5", ProductStatus::Archived),
        ] {
            upsert_product(
                tx,
                store,
                &product_input(id, slug, slug, status),
                None,
                1,
                1_000,
            )
            .await?;
        }
        upsert_product(
            tx,
            other_store,
            &product_input(1, "p1", "other", ProductStatus::Published),
            None,
            1,
            1_000,
        )
        .await?;
        upsert_variant(
            tx,
            store,
            &variant_input(201, 1, "P1-A", 1_000, None, VariantStatus::Active),
            None,
            1,
            1_000,
        )
        .await?;
        upsert_variant(
            tx,
            store,
            &variant_input(202, 1, "P1-B", 1_200, None, VariantStatus::Active),
            None,
            1,
            1_000,
        )
        .await?;
        upsert_variant(
            tx,
            store,
            &variant_input(299, 2, "P2-A", 1_500, None, VariantStatus::Active),
            None,
            1,
            1_000,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Taxonomy attributes CRUD and idempotent product assignment.
    let t1 = transaction(&mut db, async |tx| {
        upsert_taxonomy_term(
            tx,
            store,
            &TaxonomyTermInput {
                term_id: 50,
                taxonomy: "flavor".into(),
                slug: "dark-chocolate".into(),
                label: "Dark Chocolate".into(),
            },
            None,
            1,
            1_000,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(t1.revision, 1);

    let t1_v2 = transaction(&mut db, async |tx| {
        upsert_taxonomy_term(
            tx,
            store,
            &TaxonomyTermInput {
                term_id: 50,
                taxonomy: "flavor".into(),
                slug: "dark-chocolate".into(),
                label: "Extra Dark".into(),
            },
            Some(1),
            1,
            2_000,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(t1_v2.revision, 2);

    transaction(&mut db, async |tx| {
        assign_product_term(tx, store, 1, 50).await?;
        assign_product_term(tx, store, 1, 50).await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let terms = transaction(&mut db, async |tx| list_product_terms(tx, store, 1).await)
        .await
        .unwrap();
    assert_eq!(terms.len(), 1);
    assert_eq!(terms[0].label, "Extra Dark");

    let removed = transaction(&mut db, async |tx| {
        remove_product_term(tx, store, 1, 50).await
    })
    .await
    .unwrap();
    assert!(removed);
    assert!(
        transaction(&mut db, async |tx| list_product_terms(tx, store, 1).await)
            .await
            .unwrap()
            .is_empty()
    );

    // Ordered upsells: rejects self-link and duplicates; feeds recommendations::upsells.
    let self_link = transaction(&mut db, async |tx| {
        replace_upsells(tx, store, 1, &[1, 2]).await
    })
    .await;
    assert!(matches!(self_link, Err(Error::Invalid)));
    let dup_link = transaction(&mut db, async |tx| {
        replace_upsells(tx, store, 1, &[2, 2]).await
    })
    .await;
    assert!(matches!(dup_link, Err(Error::Invalid)));

    transaction(&mut db, async |tx| {
        replace_upsells(tx, store, 1, &[4, 3, 5, 2]).await
    })
    .await
    .unwrap();
    let raw_links = transaction(&mut db, async |tx| load_upsell_links(tx, store, 1).await)
        .await
        .unwrap();
    assert_eq!(raw_links, vec![4, 3, 5, 2]);
    let fed = upsells(
        Links {
            id: 1,
            upsells: &raw_links,
            cross_sells: &[],
        },
        2,
        |id| (id == 4 || id == 2).then_some(id),
    );
    assert_eq!(fed, vec![4, 2]);
    let selected = transaction(&mut db, async |tx| {
        select_visible_upsells(tx, store, 1, 3).await
    })
    .await
    .unwrap();
    assert_eq!(selected, vec![4, 2]);

    // Gallery creation, optimistic revision, variant photo transfer, and cross-product rejection.
    let initial = transaction(&mut db, async |tx| {
        create_gallery(
            tx,
            store,
            1,
            vec![
                Photo {
                    id: 1001,
                    alt: "Cover".into(),
                    variant: Some(201),
                },
                Photo {
                    id: 1002,
                    alt: "Detail".into(),
                    variant: None,
                },
            ],
            &[1001, 1002, 1003],
            1,
            1_000,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(initial.revision, 1);

    // Transfer variant 201 from photo 1001 to photo 1002.
    let transferred = transaction(&mut db, async |tx| {
        apply_gallery_edit(
            tx,
            store,
            1,
            1,
            Edit::Assign {
                photo: 1002,
                variant: Some(201),
            },
            &[1001, 1002, 1003],
            2,
            2_000,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(transferred.revision, 2);
    assert_eq!(transferred.photos[0].variant, None);
    assert_eq!(transferred.photos[1].variant, Some(201));

    // Stale revision rejected.
    let stale_gal = transaction(&mut db, async |tx| {
        apply_gallery_edit(
            tx,
            store,
            1,
            1,
            Edit::Alt {
                photo: 1001,
                alt: "Updated".into(),
            },
            &[1001, 1002, 1003],
            2,
            3_000,
        )
        .await
    })
    .await;
    assert!(matches!(
        stale_gal,
        Err(Error::Gallery(GalleryError::Conflict))
    ));

    // Cross-product variant rejected by Gallery::apply via allowed_variants loaded from DB.
    let cross_var = transaction(&mut db, async |tx| {
        apply_gallery_edit(
            tx,
            store,
            1,
            2,
            Edit::Assign {
                photo: 1001,
                variant: Some(299),
            },
            &[1001, 1002, 1003],
            2,
            3_000,
        )
        .await
    })
    .await;
    assert!(matches!(
        cross_var,
        Err(Error::Gallery(GalleryError::IneligibleVariant))
    ));

    // Move photo 1002 to cover position 1 and verify load_gallery matches.
    let moved = transaction(&mut db, async |tx| {
        apply_gallery_edit(
            tx,
            store,
            1,
            2,
            Edit::Move {
                photo: 1002,
                position: 1,
            },
            &[1001, 1002, 1003],
            2,
            4_000,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(moved.revision, 3);
    assert_eq!(moved.photos[0].id, 1002);
    let loaded = transaction(&mut db, async |tx| load_gallery(tx, store, 1).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded, moved);
    assert!(
        transaction(&mut db, async |tx| load_gallery(tx, other_store, 1).await)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn selling_unit_override_audit_and_isolation_checks() {
    let mut db = connect().await;
    let store = 10_020;

    transaction(&mut db, async |tx| {
        upsert_product(
            tx,
            store,
            &product_input(1, "bulk-bars", "Bulk Bars", ProductStatus::Published),
            None,
            1,
            1_000,
        )
        .await?;
        // min=2_000, max=6_000, step=1_000, 12 pieces/box.
        upsert_variant(
            tx,
            store,
            &variant_input(301, 1, "BULK-12", 5_000, None, VariantStatus::Active),
            None,
            1,
            1_000,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let override_info = StaffOverride {
        actor: 77,
        reason: "VIP sample box".into(),
        at_ms: 5_000,
    };

    // Within bounds with override present: overridden == false, NO audit row written.
    let ok_in_bounds = transaction(&mut db, async |tx| {
        check_and_audit_variant_quantity(
            tx,
            store,
            900,
            1,
            301,
            Quantity::from_thousandths(3_000, "box".into()),
            Some(&override_info),
        )
        .await
    })
    .await
    .unwrap();
    assert!(!ok_in_bounds.overridden);
    assert_eq!(ok_in_bounds.pieces.thousandths, 36_000);
    assert!(
        transaction(&mut db, async |tx| list_unit_override_audits(
            tx, store, 900, 1
        )
        .await)
        .await
        .unwrap()
        .is_empty()
    );

    // Out of bounds without override fails.
    let denied = transaction(&mut db, async |tx| {
        check_and_audit_variant_quantity(
            tx,
            store,
            900,
            2,
            301,
            Quantity::from_thousandths(1_000, "box".into()),
            None,
        )
        .await
    })
    .await;
    assert!(matches!(denied, Err(Error::Catalog(_))));

    // Out of bounds with valid override succeeds and appends audit row.
    let overridden = transaction(&mut db, async |tx| {
        check_and_audit_variant_quantity(
            tx,
            store,
            900,
            2,
            301,
            Quantity::from_thousandths(1_000, "box".into()),
            Some(&override_info),
        )
        .await
    })
    .await
    .unwrap();
    assert!(overridden.overridden);
    assert_eq!(overridden.pieces.thousandths, 12_000);

    let audits = transaction(&mut db, async |tx| {
        list_unit_override_audits(tx, store, 900, 2).await
    })
    .await
    .unwrap();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].actor, 77);
    assert_eq!(audits[0].reason, "VIP sample box");
    assert_eq!(audits[0].ordered_thousandths, 1_000);
    assert_eq!(audits[0].pieces_thousandths, 12_000);
    assert_eq!(audits[0].min_thousandths, 2_000);
    assert_eq!(audits[0].max_thousandths, Some(6_000));
    assert_eq!(audits[0].step_thousandths, 1_000);
    assert_eq!(audits[0].at_ms, 5_000);

    // REPEATABLE READ rejected on mutating operations.
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .unwrap();
    let iso_err = upsert_product(
        &mut tx,
        store,
        &product_input(99, "rr-test", "RR", ProductStatus::Published),
        None,
        1,
        1_000,
    )
    .await;
    assert!(matches!(iso_err, Err(Error::Isolation)));
    tx.rollback().await.unwrap();

    // High-bit u64 line_id (1u64 << 63) round-trips through unit_override_audit.
    let high_line_id = 1_u64 << 63;
    let high_override = transaction(&mut db, async |tx| {
        check_and_audit_variant_quantity(
            tx,
            store,
            901,
            high_line_id,
            301,
            Quantity::from_thousandths(1_000, "box".into()),
            Some(&override_info),
        )
        .await
    })
    .await
    .unwrap();
    assert!(high_override.overridden);
    let high_audits = transaction(&mut db, async |tx| {
        list_unit_override_audits(tx, store, 901, high_line_id).await
    })
    .await
    .unwrap();
    assert_eq!(high_audits.len(), 1);
    assert_eq!(high_audits[0].line_id, high_line_id);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_reciprocal_upsells_do_not_deadlock() {
    let mut db1 = connect().await;
    let mut db2 = connect().await;
    let store = 10_030;

    transaction(&mut db1, async |tx| {
        upsert_product(
            tx,
            store,
            &product_input(1, "p1", "P1", ProductStatus::Published),
            None,
            1,
            1_000,
        )
        .await?;
        upsert_product(
            tx,
            store,
            &product_input(2, "p2", "P2", ProductStatus::Published),
            None,
            1,
            1_000,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Deterministic lock compatibility check: tx1 holds product 1 -> [2] uncommitted while
    // tx2 completes product 2 -> [1] without blocking or deadlocking.
    let mut tx1 = db1.begin().await.unwrap();
    replace_upsells(&mut tx1, store, 1, &[2]).await.unwrap();
    transaction(&mut db2, async |tx2| {
        replace_upsells(tx2, store, 2, &[1]).await
    })
    .await
    .unwrap();
    tx1.commit().await.unwrap();

    // Multi-round concurrent reciprocal race.
    for _ in 0..25 {
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let b1 = barrier.clone();
        let b2 = barrier;
        let (r1, r2) = tokio::join!(
            async {
                b1.wait().await;
                transaction(&mut db1, async |tx| {
                    replace_upsells(tx, store, 1, &[2]).await
                })
                .await
            },
            async {
                b2.wait().await;
                transaction(&mut db2, async |tx| {
                    replace_upsells(tx, store, 2, &[1]).await
                })
                .await
            }
        );
        r1.unwrap();
        r2.unwrap();
    }
    assert_eq!(
        transaction(&mut db1, async |tx| load_upsell_links(tx, store, 1).await)
            .await
            .unwrap(),
        vec![2]
    );
    assert_eq!(
        transaction(&mut db1, async |tx| load_upsell_links(tx, store, 2).await)
            .await
            .unwrap(),
        vec![1]
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn barcodes_are_unique_across_products_and_variants_in_one_store() {
    let mut db = connect().await;
    let store = 10_040;
    let other = 10_041;
    let ean = "0012345678905";
    let product = BarcodeTarget::Product(1);
    let variant = BarcodeTarget::Variant(1);
    transaction(&mut db, async |tx| {
        let input = product_input(1, "box", "Box", ProductStatus::Published);
        upsert_product(tx, store, &input, None, 9, 1_000).await?;
        upsert_product(tx, other, &input, None, 9, 1_000).await?;
        let item = variant_input(1, 1, "BOX-1", 900, None, VariantStatus::Active);
        upsert_variant(tx, store, &item, None, 9, 1_000).await?;
        assign_barcode(tx, store, variant, ean).await?;
        assert_eq!(lookup_barcode(tx, other, ean).await?, None);
        assign_barcode(tx, other, product, ean).await
    })
    .await
    .unwrap();

    for (target, code) in [(product, ean), (variant, "BOX-B")] {
        let duplicate = transaction(&mut db, async |tx| {
            assign_barcode(tx, store, target, code).await
        })
        .await;
        assert!(matches!(duplicate, Err(Error::Conflict)));
    }
    let foreign = transaction(&mut db, async |tx| {
        assign_barcode(tx, other, variant, "BOX-B").await
    })
    .await;
    assert!(matches!(foreign, Err(Error::Missing)));

    transaction(&mut db, async |tx| {
        assert_eq!(lookup_barcode(tx, store, ean).await?, Some(variant));
        assert_eq!(lookup_barcode(tx, other, ean).await?, Some(product));
        assert_eq!(
            load_barcode(tx, store, variant).await?.as_deref(),
            Some(ean)
        );
        assert_eq!(load_barcode(tx, store, product).await?, None);
        assert!(matches!(
            lookup_barcode(tx, store, "BOX-B\n").await,
            Err(Error::Invalid)
        ));
        assert!(!remove_barcode(tx, store, product, ean).await?);
        assert!(!remove_barcode(tx, store, variant, "BOX-B").await?);
        assert!(remove_barcode(tx, store, variant, ean).await?);
        assert_eq!(lookup_barcode(tx, store, ean).await?, None);
        assign_barcode(tx, store, product, ean).await
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn variant_choices_resolve_sizes_and_reject_duplicate_combinations() {
    let mut db = connect().await;
    let store = 10_120;
    let mut choices = VariantChoices {
        product_id: 41,
        attributes: vec![Attribute {
            key: "size".into(),
            values: vec!["S".into(), "M".into()],
            default: Some("S".into()),
            global: false,
        }],
        variants: vec![
            VariantChoice {
                variant_id: 4101,
                values: BTreeMap::from([("size".into(), "S".into())]),
            },
            VariantChoice {
                variant_id: 4102,
                values: BTreeMap::from([("size".into(), "M".into())]),
            },
        ],
    };
    transaction(&mut db, async |tx| {
        upsert_product(
            tx,
            store,
            &product_input(41, "tee", "Tee", ProductStatus::Published),
            None,
            9,
            1000,
        )
        .await?;
        for (id, sku) in [(4101, "TEE-S"), (4102, "TEE-M")] {
            upsert_variant(
                tx,
                store,
                &variant_input(id, 41, sku, 1200, None, VariantStatus::Active),
                None,
                9,
                1000,
            )
            .await?;
        }
        upsert_variant_choices(tx, store, &choices, None, 9, 1000).await
    })
    .await
    .unwrap();

    choices.variants[1].values = choices.variants[0].values.clone();
    let duplicate = transaction(&mut db, async |tx| {
        upsert_variant_choices(tx, store, &choices, Some(1), 9, 2000).await
    })
    .await;
    assert!(matches!(duplicate, Err(Error::Conflict)));
    let stored = transaction(&mut db, async |tx| {
        assert!(load_variant_choices(tx, store + 1, 41).await?.is_none());
        load_variant_choices(tx, store, 41).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(stored.revision, 1);
    let medium = BTreeMap::from([("size".into(), "M".into())]);
    assert_eq!(stored.choices.resolve(&medium).unwrap(), Some(4102));
    assert_eq!(
        stored.choices.resolve(&BTreeMap::new()).unwrap(),
        Some(4101)
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn variant_choices_check_shared_terms_parent_and_edit_order() {
    let mut db = connect().await;
    let store = 10_130;
    let red = BTreeMap::from([("colour".into(), "red".into())]);
    let mut choices = VariantChoices {
        product_id: 41,
        attributes: vec![Attribute {
            key: "colour".into(),
            values: vec!["red".into(), "blue".into()],
            default: None,
            global: true,
        }],
        variants: vec![
            VariantChoice {
                variant_id: 1,
                values: red.clone(),
            },
            VariantChoice {
                variant_id: 2,
                values: BTreeMap::new(),
            },
        ],
    };
    let term = |term_id, slug: &str| TaxonomyTermInput {
        term_id,
        taxonomy: "colour".into(),
        slug: slug.into(),
        label: slug.into(),
    };
    transaction(&mut db, async |tx| {
        for id in [41, 42] {
            upsert_product(
                tx,
                store,
                &product_input(id, &format!("tee-{id}"), "Tee", ProductStatus::Published),
                None,
                9,
                1000,
            )
            .await?;
        }
        for (id, product, sku) in [(1, 41, "RED"), (2, 41, "ANY"), (3, 42, "OTHER")] {
            upsert_variant(
                tx,
                store,
                &variant_input(id, product, sku, 1200, None, VariantStatus::Active),
                None,
                9,
                1000,
            )
            .await?;
        }
        upsert_taxonomy_term(tx, store, &term(1, "red"), None, 9, 1000).await?;
        upsert_taxonomy_term(tx, store + 1, &term(2, "blue"), None, 9, 1000).await
    })
    .await
    .unwrap();
    let save = async |db: &mut PgConnection, choices: &VariantChoices, revision| {
        transaction(db, async |tx| {
            upsert_variant_choices(tx, store, choices, revision, 9, 2000).await
        })
        .await
    };
    assert!(matches!(
        save(&mut db, &choices, None).await,
        Err(Error::Missing)
    ));
    transaction(&mut db, async |tx| {
        upsert_taxonomy_term(tx, store, &term(2, "blue"), None, 9, 1000).await
    })
    .await
    .unwrap();
    choices.variants[1].variant_id = 3;
    assert!(matches!(
        save(&mut db, &choices, None).await,
        Err(Error::Missing)
    ));
    choices.variants[1].variant_id = 2;
    save(&mut db, &choices, None).await.unwrap();
    assert_eq!(choices.resolve(&red).unwrap(), Some(1));
    assert_eq!(
        choices
            .resolve(&BTreeMap::from([("colour".into(), "blue".into())]))
            .unwrap(),
        Some(2)
    );
    assert!(matches!(
        choices.resolve(&BTreeMap::from([("colour".into(), "green".into())])),
        Err(Error::Invalid)
    ));
    choices.variants.reverse();
    save(&mut db, &choices, Some(1)).await.unwrap();
    assert!(matches!(
        save(&mut db, &choices, Some(1)).await,
        Err(Error::Conflict)
    ));
    let stored = transaction(&mut db, async |tx| {
        load_variant_choices(tx, store, 41).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(stored.revision, 2);
    assert_eq!(stored.choices.resolve(&red).unwrap(), Some(1));
}

#[test]
fn variant_choices_expand_only_wildcards_and_validate_each_dimension() {
    let mut choices = VariantChoices {
        product_id: 41,
        attributes: vec![
            Attribute {
                key: "size".into(),
                values: vec!["S".into(), "M".into()],
                default: Some("S".into()),
                global: false,
            },
            Attribute {
                key: "colour".into(),
                values: vec!["red".into(), "blue".into()],
                default: None,
                global: false,
            },
        ],
        variants: vec![VariantChoice {
            variant_id: 1,
            values: BTreeMap::from([("size".into(), "S".into())]),
        }],
    };
    let mut selection = BTreeMap::from([("colour".into(), "red".into())]);
    assert_eq!(choices.resolve(&selection).unwrap(), Some(1));
    assert!(matches!(
        choices.resolve(&BTreeMap::new()),
        Err(Error::Invalid)
    ));
    selection.insert("size".into(), "M".into());
    assert_eq!(choices.resolve(&selection).unwrap(), None);
    selection.insert("fabric".into(), "cotton".into());
    assert!(matches!(choices.resolve(&selection), Err(Error::Invalid)));
    assert_eq!(
        choices.attributes_for(1).unwrap(),
        BTreeMap::from([
            ("size".into(), BTreeSet::from(["S".into()])),
            (
                "colour".into(),
                BTreeSet::from(["red".into(), "blue".into()])
            ),
        ])
    );
    assert!(matches!(choices.attributes_for(2), Err(Error::Missing)));
    choices.attributes[0].values.remove(0);
    assert!(matches!(choices.attributes_for(1), Err(Error::Invalid)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn measurements_keep_product_and_variant_separate_and_reach_the_packing_slip() {
    use baskrel_catalog_postgres::{CatalogTarget, Measurements, set_measurements};
    use baskrel_invoices::packing_slip::{
        PackingSlipColumn, PackingSlipLine, PackingSlipPolicy, PackingSlipSnapshot, render,
    };

    let mut db = connect().await;
    let store = 10_140;
    let product = product_input(1, "truffles", "Truffles", ProductStatus::Published);
    let variant = variant_input(1, 1, "BOX", 1800, None, VariantStatus::Active);
    let size = Measurements {
        length_mm: Some(180),
        width_mm: Some(120),
        height_mm: Some(35),
        ..Default::default()
    };
    let packed = Measurements {
        weight_g: Some(250),
        ..size
    };
    transaction(&mut db, async |tx| {
        let p = upsert_product(tx, store, &product, None, 9, 1000).await?;
        let v = upsert_variant(tx, store, &variant, None, 9, 1000).await?;
        assert_eq!(v.measurements, Measurements::default());
        set_measurements(
            tx,
            store,
            CatalogTarget::Product(1),
            size,
            p.revision,
            9,
            1001,
        )
        .await?;
        let revision = set_measurements(
            tx,
            store,
            CatalogTarget::Variant(1),
            packed,
            v.revision,
            10,
            1002,
        )
        .await?;
        assert_eq!(revision, 2);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let loaded = transaction(&mut db, async |tx| {
        let products = list_products(tx, store, false, false).await?;
        assert_eq!(products[0].measurements, size);
        let v = load_variant(tx, store, 1).await?.unwrap();
        assert_eq!(v.measurements, packed);
        assert_eq!((v.revision, v.updated_by, v.updated_at_ms), (2, 10, 1002));
        Ok::<_, Error>(v)
    })
    .await
    .unwrap();
    let slip = PackingSlipSnapshot {
        number: "PS-1".into(),
        issued: "2026-04-21".into(),
        ordered: "2026-04-19".into(),
        order_reference: "O-1".into(),
        seller: "Truffle shop".into(),
        ship_to: "Test kitchen".into(),
        shipping_phone: String::new(),
        shipping_method: "Parcel".into(),
        packing_note: String::new(),
        lines: vec![PackingSlipLine {
            description: product.title,
            sku: loaded.sku,
            parent_sku: String::new(),
            weight: format!("{} g", loaded.measurements.weight_g.unwrap()),
            quantity: "2".into(),
            metadata: String::new(),
        }],
    };
    let policy = PackingSlipPolicy {
        required_columns: vec![PackingSlipColumn::Weight],
        ..Default::default()
    };
    let pdf = render(&slip, &Default::default(), &policy).unwrap();
    assert!(String::from_utf8_lossy(&pdf).contains("250 g"));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn measurements_reject_negative_and_stale_edits_without_losing_zero() {
    use baskrel_catalog_postgres::{CatalogTarget::Variant, Measurements, set_measurements};

    let mut db = connect().await;
    let store = 10_141;
    let product = product_input(1, "sample", "Sample", ProductStatus::Hidden);
    let variant = variant_input(2, 1, "SAMPLE", 100, None, VariantStatus::Hidden);
    let zero = Measurements {
        weight_g: Some(0),
        ..Default::default()
    };
    transaction(&mut db, async |tx| {
        upsert_product(tx, store, &product, None, 1, 1000).await?;
        upsert_variant(tx, store, &variant, None, 1, 1000).await?;
        set_measurements(tx, store, Variant(2), zero, 1, 1, 1001).await
    })
    .await
    .unwrap();
    for bad in [
        Measurements {
            weight_g: Some(-1),
            ..zero
        },
        Measurements {
            length_mm: Some(-1),
            ..zero
        },
        Measurements {
            width_mm: Some(-1),
            ..zero
        },
        Measurements {
            height_mm: Some(-1),
            ..zero
        },
    ] {
        let result = transaction(&mut db, async |tx| {
            set_measurements(tx, store, Variant(2), bad, 2, 1, 1002).await
        })
        .await;
        assert!(matches!(result, Err(Error::Invalid)), "{result:?}");
    }
    let clear = Measurements::default();
    let stale = transaction(&mut db, async |tx| {
        set_measurements(tx, store, Variant(2), clear, 1, 1, 1003).await
    })
    .await;
    assert!(matches!(stale, Err(Error::Conflict)));
    let missing = transaction(&mut db, async |tx| {
        set_measurements(tx, store + 1, Variant(2), clear, 2, 1, 1003).await
    })
    .await;
    assert!(matches!(missing, Err(Error::Missing)));
    transaction(&mut db, async |tx| {
        let saved = upsert_variant(tx, store, &variant, Some(2), 1, 1004).await?;
        assert_eq!(saved.measurements, zero);
        set_measurements(tx, store, Variant(2), clear, saved.revision, 1, 1005).await?;
        let variants = list_variants_for_product(tx, store, 1, true, false).await?;
        assert_eq!(variants[0].measurements, clear);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn browse_category_tree_without_duplicate_or_unpublished_products() {
    use baskrel_catalog_postgres::{
        TermDetails, list_taxonomy_terms, list_term_products, set_term_details,
    };
    let mut db = connect().await;
    let store = 10_150;
    let details = TermDetails {
        parent_id: Some(7),
        position: 1,
        description: "Small batches".into(),
        thumbnail_id: Some(81),
    };
    transaction(&mut db, async |tx| {
        for (term_id, name) in [(7, "chocolate"), (8, "dark"), (9, "bitter"), (10, "white")] {
            let input = TaxonomyTermInput {
                term_id,
                taxonomy: "category".into(),
                slug: name.into(),
                label: name.into(),
            };
            upsert_taxonomy_term(tx, store, &input, None, 1, 100).await?;
        }
        for (id, parent, position) in [(8, 7, 1), (9, 8, 0), (10, 7, 0)] {
            let edit = TermDetails {
                parent_id: Some(parent),
                position,
                ..details.clone()
            };
            set_term_details(tx, store, id, &edit, 1, 2, 101).await?;
        }
        for (id, name, status) in [
            (41, "bar", ProductStatus::Published),
            (42, "box", ProductStatus::Published),
            (43, "sample", ProductStatus::Hidden),
            (44, "old", ProductStatus::Archived),
        ] {
            upsert_product(
                tx,
                store,
                &product_input(id, name, name, status),
                None,
                1,
                100,
            )
            .await?;
            assign_product_term(tx, store, id, 9).await?;
        }
        assign_product_term(tx, store, 41, 7).await?;
        let terms = list_taxonomy_terms(tx, store).await?;
        assert_eq!(
            terms.iter().map(|t| t.term_id).collect::<Vec<_>>(),
            [7, 10, 8, 9]
        );
        assert_eq!(terms[2].details, details);
        assert_eq!(terms[2].revision, 2);
        assert_eq!(list_product_terms(tx, store, 42).await?[0], terms[3]);
        let direct = list_term_products(tx, store, 7, false).await?;
        assert_eq!(
            direct.iter().map(|p| p.product_id).collect::<Vec<_>>(),
            [41]
        );
        let all = list_term_products(tx, store, 7, true).await?;
        assert_eq!(
            all.iter().map(|p| p.product_id).collect::<Vec<_>>(),
            [41, 42]
        );
        assert!(list_term_products(tx, store + 1, 7, true).await?.is_empty());
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let moved = TaxonomyTermInput {
        term_id: 7,
        taxonomy: "brand".into(),
        slug: "chocolate".into(),
        label: "Chocolate".into(),
    };
    let result = transaction(&mut db, async |tx| {
        upsert_taxonomy_term(tx, store, &moved, Some(1), 2, 102).await
    })
    .await;
    assert!(matches!(result, Err(Error::Conflict)), "{result:?}");
    for parent_id in [7, 9] {
        let cycle = TermDetails {
            parent_id: Some(parent_id),
            ..Default::default()
        };
        let result = transaction(&mut db, async |tx| {
            set_term_details(tx, store, 7, &cycle, 1, 2, 102).await
        })
        .await;
        assert!(matches!(result, Err(Error::Invalid)), "{result:?}");
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn term_edits_respect_taxonomy_revision_and_store() {
    use baskrel_catalog_postgres::{TermDetails, set_term_details};
    let mut db = connect().await;
    let store = 10_160;
    let brand = TaxonomyTermInput {
        term_id: 1,
        taxonomy: "brand".into(),
        slug: "mill".into(),
        label: "Mill".into(),
    };
    transaction(&mut db, async |tx| {
        upsert_taxonomy_term(tx, store, &brand, None, 1, 100).await?;
        let category = TaxonomyTermInput {
            term_id: 2,
            taxonomy: "category".into(),
            ..brand.clone()
        };
        upsert_taxonomy_term(tx, store, &category, None, 1, 100).await?;
        upsert_taxonomy_term(tx, store + 1, &brand, None, 1, 100).await
    })
    .await
    .unwrap();
    let wrong_parent = TermDetails {
        parent_id: Some(2),
        ..Default::default()
    };
    for target in [store, store + 1] {
        let result = transaction(&mut db, async |tx| {
            set_term_details(tx, target, 1, &wrong_parent, 1, 2, 101).await
        })
        .await;
        assert!(matches!(result, Err(Error::Missing)));
    }
    let logo = TermDetails {
        thumbnail_id: Some(71),
        ..Default::default()
    };
    let edited = transaction(&mut db, async |tx| {
        let saved = set_term_details(tx, store, 1, &logo, 1, 2, 101).await?;
        upsert_taxonomy_term(tx, store, &brand, Some(saved.revision), 2, 102).await
    })
    .await
    .unwrap();
    assert_eq!(edited.details, logo);
    for (id, rev) in [(1, 1), (3, 1)] {
        let result = transaction(&mut db, async |tx| {
            set_term_details(tx, store, id, &logo, rev, 2, 103).await
        })
        .await;
        assert!(
            matches!(
                (id, &result),
                (1, Err(Error::Conflict)) | (3, Err(Error::Missing))
            ),
            "{result:?}"
        );
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn delete_only_unassigned_leaves_at_the_reviewed_revision() {
    use baskrel_catalog_postgres::{
        TermDetails, delete_taxonomy_term, list_taxonomy_terms, set_term_details,
    };
    let mut db = connect().await;
    let store = 10_170;
    transaction(&mut db, async |tx| {
        for (term_id, slug) in [(1, "tea"), (2, "green")] {
            let term = TaxonomyTermInput {
                term_id,
                taxonomy: "category".into(),
                slug: slug.into(),
                label: slug.into(),
            };
            upsert_taxonomy_term(tx, store, &term, None, 1, 100).await?;
        }
        let child = TermDetails {
            parent_id: Some(1),
            ..Default::default()
        };
        set_term_details(tx, store, 2, &child, 1, 2, 101).await?;
        let tea = product_input(41, "tea", "Tea", ProductStatus::Hidden);
        upsert_product(tx, store, &tea, None, 1, 100).await?;
        assign_product_term(tx, store, 41, 2).await
    })
    .await
    .unwrap();
    for (id, rev) in [(1, 1), (2, 2)] {
        let result = transaction(&mut db, async |tx| {
            delete_taxonomy_term(tx, store, id, rev).await
        })
        .await;
        assert!(matches!(result, Err(Error::Conflict)), "{result:?}");
    }
    transaction(&mut db, async |tx| {
        remove_product_term(tx, store, 41, 2).await
    })
    .await
    .unwrap();
    let stale = transaction(&mut db, async |tx| {
        delete_taxonomy_term(tx, store, 2, 1).await
    })
    .await;
    assert!(matches!(stale, Err(Error::Conflict)));
    transaction(&mut db, async |tx| {
        delete_taxonomy_term(tx, store, 2, 2).await?;
        let left = list_taxonomy_terms(tx, store).await?;
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].term_id, 1);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

fn shirts() -> VariantChoices {
    VariantChoices {
        product_id: 41,
        attributes: vec![
            Attribute {
                key: "size".into(),
                values: vec!["S".into(), "M".into(), "XL".into()],
                default: Some("S".into()),
                global: false,
            },
            Attribute {
                key: "colour".into(),
                values: vec!["red".into(), "blue".into()],
                default: None,
                global: false,
            },
        ],
        variants: vec![
            VariantChoice {
                variant_id: 4101,
                values: BTreeMap::new(),
            },
            VariantChoice {
                variant_id: 4102,
                values: BTreeMap::from([
                    ("size".into(), "XL".into()),
                    ("colour".into(), "red".into()),
                ]),
            },
        ],
    }
}

async fn seed_shirts(db: &mut PgConnection, store: u64, legacy: Option<&VariantChoices>) {
    let mut tx = db.begin().await.unwrap();
    let shirt = product_input(41, "shirt", "Shirt", ProductStatus::Published);
    upsert_product(&mut tx, store, &shirt, None, 9, 1000)
        .await
        .unwrap();
    for (id, sku) in [(4101, "SHIRT"), (4102, "SHIRT-RED-XL")] {
        let variant = variant_input(id, 41, sku, 1200, None, VariantStatus::Active);
        upsert_variant(&mut tx, store, &variant, None, 9, 1000)
            .await
            .unwrap();
    }
    if let Some(choices) = legacy {
        sqlx::query(
            "INSERT INTO baskrel_catalog.variant_choices
             (store, product_id, attributes, variants, revision, updated_by, updated_at_ms)
             VALUES ($1, 41, $2::text::jsonb, $3::text::jsonb, 1, 9, 1000)",
        )
        .bind(store as i64)
        .bind(serde_json::to_string(&choices.attributes).unwrap())
        .bind(serde_json::to_string(&choices.variants).unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn review_cannot_approve_a_later_revision() {
    use baskrel_catalog_postgres::{inspect_choices, verify_choices};
    let (mut db, mut editor) = (connect().await, connect().await);
    let store = 10_180;
    let mut safe = shirts();
    safe.variants.reverse();
    seed_shirts(&mut db, store, Some(&safe)).await;
    let mut tx = db.begin().await.unwrap();
    let public_load = load_variant_choices(&mut tx, store, 41).await;
    assert!(matches!(public_load, Err(Error::ReviewRequired)));
    assert!(matches!(
        inspect_choices(&mut tx, 10_179, 41).await,
        Err(Error::Missing)
    ));
    let review = inspect_choices(&mut tx, store, 41).await.unwrap();
    assert!(review.issues.is_empty());
    assert_eq!(review.stored.choices, safe);
    let replacement = transaction(&mut editor, async |tx| {
        upsert_variant_choices(tx, store, &shirts(), Some(1), 9, 2000).await
    })
    .await
    .unwrap();
    let stale_verify = verify_choices(&mut tx, store, 41, review.stored.revision).await;
    assert!(matches!(stale_verify, Err(Error::Conflict)));
    assert_eq!(
        load_variant_choices(&mut tx, store, 41).await.unwrap(),
        Some(replacement)
    );
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn review_holds_earlier_wildcards_and_ties_until_replaced() {
    use baskrel_catalog::choices::ChoiceError;
    use baskrel_catalog_postgres::{inspect_choices, verify_choices};
    let mut db = connect().await;
    let broad = shirts();
    let witness = broad.variants[1].values.clone();
    let mut tied = broad.clone();
    tied.variants[0]
        .values
        .insert("colour".into(), "red".into());
    tied.variants[1].values.remove("colour");
    for (store, choices, issue) in [
        (
            10_181,
            broad,
            ChoiceError::EarlierOverlap {
                first: 4101,
                second: 4102,
                witness: witness.clone(),
            },
        ),
        (
            10_182,
            tied,
            ChoiceError::Ambiguous {
                first: 4101,
                second: 4102,
                witness,
            },
        ),
    ] {
        seed_shirts(&mut db, store, Some(&choices)).await;
        let mut tx = db.begin().await.unwrap();
        let report = inspect_choices(&mut tx, store, 41).await.unwrap();
        assert_eq!(report.issues, [issue]);
        assert_eq!(report.stored.choices, choices);
        assert!(matches!(
            verify_choices(&mut tx, store, 41, 1).await,
            Err(Error::ReviewRequired)
        ));
        assert!(matches!(
            load_variant_choices(&mut tx, store, 41).await,
            Err(Error::ReviewRequired)
        ));
        let saved = upsert_variant_choices(&mut tx, store, &shirts(), Some(1), 9, 2000)
            .await
            .unwrap();
        assert!(
            inspect_choices(&mut tx, store, 41)
                .await
                .unwrap()
                .issues
                .is_empty()
        );
        assert_eq!(
            load_variant_choices(&mut tx, store, 41).await.unwrap(),
            Some(saved)
        );
        tx.rollback().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn review_identifies_missing_references_and_rechecks_before_marking_safe() {
    use baskrel_catalog::choices::ChoiceError;
    use baskrel_catalog_postgres::{inspect_choices, verify_choices};
    let mut db = connect().await;
    let store = 10_183;
    let mut choices = shirts();
    choices.attributes[1].global = true;
    choices.variants.reverse();
    choices.variants[0].variant_id = 4201;
    seed_shirts(&mut db, store, Some(&choices)).await;
    let term = |term_id, slug: &str| TaxonomyTermInput {
        term_id,
        taxonomy: "colour".into(),
        slug: slug.into(),
        label: slug.into(),
    };
    let mut tx = db.begin().await.unwrap();
    upsert_taxonomy_term(&mut tx, store, &term(1, "red"), None, 9, 1000)
        .await
        .unwrap();
    let report = inspect_choices(&mut tx, store, 41).await.unwrap();
    assert_eq!(
        report.issues,
        [
            ChoiceError::MissingVariant(4201),
            ChoiceError::MissingTerm {
                key: "colour".into(),
                value: "blue".into()
            },
        ]
    );
    assert!(matches!(
        verify_choices(&mut tx, store, 41, 1).await,
        Err(Error::ReviewRequired)
    ));
    tx.rollback().await.unwrap();

    let store = 10_184;
    choices.variants[0].variant_id = 4102;
    seed_shirts(&mut db, store, Some(&choices)).await;
    let mut tx = db.begin().await.unwrap();
    upsert_taxonomy_term(&mut tx, store, &term(1, "red"), None, 9, 1000)
        .await
        .unwrap();
    upsert_taxonomy_term(&mut tx, store, &term(2, "blue"), None, 9, 1000)
        .await
        .unwrap();
    let clean = inspect_choices(&mut tx, store, 41).await.unwrap();
    assert!(clean.issues.is_empty());
    upsert_taxonomy_term(&mut tx, store, &term(2, "navy"), Some(1), 9, 2000)
        .await
        .unwrap();
    assert!(matches!(
        verify_choices(&mut tx, store, 41, 1).await,
        Err(Error::ReviewRequired)
    ));
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn review_and_save_report_complexity_without_advancing_revision() {
    use baskrel_catalog::choices::ChoiceError;
    use baskrel_catalog_postgres::inspect_choices;
    let mut db = connect().await;
    let store = 10_185;
    let mut choices = shirts();
    choices.variants = vec![choices.variants[0].clone(); 4097];
    seed_shirts(&mut db, store, Some(&choices)).await;
    let mut tx = db.begin().await.unwrap();
    let report = inspect_choices(&mut tx, store, 41).await.unwrap();
    assert_eq!(report.issues, [ChoiceError::TooComplex]);
    assert!(matches!(
        upsert_variant_choices(&mut tx, store, &choices, Some(1), 9, 2000).await,
        Err(Error::TooComplex)
    ));
    assert_eq!(inspect_choices(&mut tx, store, 41).await.unwrap(), report);
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn sale_requires_verified_choices_and_all_requested_variants() {
    use baskrel_catalog_postgres::{load_for_sale, verify_choices};
    let mut db = connect().await;
    let store = 10_186;
    let mut safe = shirts();
    safe.variants.reverse();
    seed_shirts(&mut db, store, Some(&safe)).await;
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        load_for_sale(&mut tx, store, &[4101]).await,
        Err(Error::ReviewRequired)
    ));
    verify_choices(&mut tx, store, 41, 1).await.unwrap();
    let safe_sale = load_for_sale(&mut tx, store, &[4101]).await.unwrap();
    assert_eq!(safe_sale.len(), 1);
    assert_eq!(safe_sale[0].variants.len(), 1);
    let (revision, prepared) = safe_sale[0].choices.as_ref().unwrap();
    assert_eq!(*revision, 1);
    assert_eq!(
        prepared.resolve(&safe.variants[0].values, false).unwrap().0,
        4102
    );
    assert!(matches!(
        load_for_sale(&mut tx, store, &[4101, 4201]).await,
        Err(Error::Missing)
    ));
    assert!(matches!(
        load_for_sale(&mut tx, 10_187, &[4101]).await,
        Err(Error::Missing)
    ));

    let plain = product_input(42, "belt", "Belt", ProductStatus::Published);
    let belt = variant_input(4201, 42, "BELT", 500, None, VariantStatus::Active);
    upsert_product(&mut tx, store, &plain, None, 9, 1000)
        .await
        .unwrap();
    upsert_variant(&mut tx, store, &belt, None, 9, 1000)
        .await
        .unwrap();
    let batch = load_for_sale(&mut tx, store, &[4201, 4102, 4101, 4101])
        .await
        .unwrap();
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[0].product.product_id, 41);
    assert_eq!(
        batch[0]
            .variants
            .iter()
            .map(|v| v.variant_id)
            .collect::<Vec<_>>(),
        [4101, 4102]
    );
    assert_eq!(batch[1].product.product_id, 42);
    assert_eq!(batch[1].variants[0].sku, "BELT");
    assert!(batch[1].choices.is_none());
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn first_definition_races_sale() {
    use baskrel_catalog_postgres::{CatalogTarget, Measurements, load_for_sale, set_measurements};
    let (mut db, mut other) = (connect().await, connect().await);
    let store = 10_188;
    seed_shirts(&mut db, store, None).await;
    let mut sale = db.begin().await.unwrap();
    let plain = load_for_sale(&mut sale, store, &[4101]).await.unwrap();
    assert!(plain[0].choices.is_none());
    for edit in 0..3 {
        let mut writer = other.begin().await.unwrap();
        sqlx::query("SET LOCAL lock_timeout = '50ms'")
            .execute(&mut *writer)
            .await
            .unwrap();
        assert_eq!(
            load_for_sale(&mut writer, store, &[4101]).await.unwrap(),
            plain
        );
        let result = match edit {
            0 => upsert_variant_choices(&mut writer, store, &shirts(), None, 9, 2000)
                .await
                .map(|_| ()),
            1 => {
                let hidden = variant_input(4101, 41, "SHIRT", 1200, None, VariantStatus::Hidden);
                upsert_variant(&mut writer, store, &hidden, Some(1), 9, 2000)
                    .await
                    .map(|_| ())
            }
            _ => set_measurements(
                &mut writer,
                store,
                CatalogTarget::Variant(4101),
                Measurements::default(),
                1,
                9,
                2000,
            )
            .await
            .map(|_| ()),
        };
        let Err(Error::Storage(sqlx::Error::Database(error))) = result else {
            panic!("edit {edit} did not wait for the sale: {result:?}");
        };
        assert_eq!(error.code().as_deref(), Some("55P03"));
        writer.rollback().await.unwrap();
    }
    sale.commit().await.unwrap();
    transaction(&mut other, async |tx| {
        upsert_variant_choices(tx, store, &shirts(), None, 9, 2000).await
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn sale_rechecks_membership_after_waiting_for_a_writer() {
    use baskrel_catalog_postgres::load_for_sale;
    let (mut db, mut other) = (connect().await, connect().await);
    let store = 10_189;
    seed_shirts(&mut db, store, None).await;
    let mut writer = db.begin().await.unwrap();
    let product = product_input(42, "belt", "Belt", ProductStatus::Published);
    upsert_product(&mut writer, store, &product, None, 9, 1000)
        .await
        .unwrap();
    let belt = variant_input(4201, 42, "BELT", 500, None, VariantStatus::Active);
    upsert_variant(&mut writer, store, &belt, None, 9, 1000)
        .await
        .unwrap();
    writer.commit().await.unwrap();

    let mut writer = db.begin().await.unwrap();
    let mut sale = other.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *sale)
        .await
        .unwrap();
    upsert_variant_choices(&mut writer, store, &shirts(), None, 9, 2000)
        .await
        .unwrap();
    // Simulate a legacy writer. Both parents are in the batch, so checking the set alone fails.
    sqlx::query("UPDATE baskrel_catalog.variants SET product_id = 42 WHERE store = $1 AND variant_id = 4101")
        .bind(store as i64).execute(&mut *writer).await.unwrap();
    let (result, ()) = tokio::join!(load_for_sale(&mut sale, store, &[4101, 4201]), async {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !sqlx::query_scalar::<_, bool>("SELECT pg_backend_pid() = ANY(pg_blocking_pids($1))")
            .bind(pid)
            .fetch_one(&mut *writer)
            .await
            .unwrap()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "sale did not wait on its parent"
            );
        }
        writer.commit().await.unwrap();
    });
    assert!(matches!(result, Err(Error::Conflict)));
    sale.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn default_edits_never_reselect_cart_lines() {
    use baskrel_cart::selections::{Item, Selection};
    use baskrel_catalog_postgres::{load_for_sale, review_items};

    let mut db = connect().await;
    let store = 10_190;
    seed_shirts(&mut db, store, None).await;
    let mut tx = db.begin().await.unwrap();
    let mut choices = shirts();
    upsert_variant_choices(&mut tx, store, &choices, None, 9, 1000)
        .await
        .unwrap();
    let sale = load_for_sale(&mut tx, store, &[4101]).await.unwrap();
    let (revision, prepared) = sale[0].choices.as_ref().unwrap();
    let (variant, values) = prepared
        .resolve(&BTreeMap::from([("colour".into(), "red".into())]), true)
        .unwrap();
    let small = Item {
        id: u64::MAX,
        variant,
        thousandths: 2000,
        selection: Some(Selection {
            product: 41,
            revision: *revision,
            values,
        }),
    };
    let saved = std::slice::from_ref(&small);
    assert_eq!(
        review_items(&mut tx, store, saved).await.unwrap()[0].keys,
        ["size", "colour"]
    );

    choices.attributes[0].default = Some("M".into());
    choices.attributes.reverse();
    upsert_variant_choices(&mut tx, store, &choices, Some(1), 9, 2000)
        .await
        .unwrap();
    let after_default = review_items(&mut tx, store, saved).await.unwrap();
    let line = &after_default[0];
    assert_eq!(line.item.id, small.id);
    assert_eq!(line.item.selection.as_ref().unwrap().values["size"], "S");
    assert_eq!(line.item.selection.as_ref().unwrap().revision, 2);
    assert_eq!(line.keys, ["colour", "size"]);
    assert_eq!(line.variant.sku, "SHIRT");

    choices.variants[1].values.insert("size".into(), "S".into());
    upsert_variant_choices(&mut tx, store, &choices, Some(2), 9, 3000)
        .await
        .unwrap();
    let remapped = review_items(&mut tx, store, saved).await;
    assert!(matches!(remapped, Err(Error::ReviewRequired)));
}

fn red_shirt(id: u64, variant: i64, size: &str) -> baskrel_cart::selections::Item {
    baskrel_cart::selections::Item {
        id,
        variant,
        thousandths: 2000,
        selection: Some(baskrel_cart::selections::Selection {
            product: 41,
            revision: 1,
            values: BTreeMap::from([
                ("size".into(), size.into()),
                ("colour".into(), "red".into()),
            ]),
        }),
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn review_rejects_an_inactive_exact_winner_and_a_withdrawn_product() {
    use baskrel_catalog_postgres::review_items;

    let mut db = connect().await;
    let store = 10_191;
    seed_shirts(&mut db, store, None).await;
    let mut tx = db.begin().await.unwrap();
    upsert_variant_choices(&mut tx, store, &shirts(), None, 9, 1000)
        .await
        .unwrap();
    let xl = [red_shirt(1, 4102, "XL")];
    let hidden = variant_input(4102, 41, "SHIRT-RED-XL", 1200, None, VariantStatus::Hidden);
    upsert_variant(&mut tx, store, &hidden, Some(1), 9, 2000)
        .await
        .unwrap();
    let inactive = review_items(&mut tx, store, &xl).await;
    assert!(matches!(inactive, Err(Error::Unavailable)));
    assert!(matches!(
        review_items(&mut tx, store, &[red_shirt(1, 4101, "XL")]).await,
        Err(Error::ReviewRequired)
    ));

    let archived = product_input(41, "shirt", "Shirt", ProductStatus::Archived);
    upsert_product(&mut tx, store, &archived, Some(1), 9, 3000)
        .await
        .unwrap();
    assert!(matches!(
        review_items(&mut tx, store, &[red_shirt(1, 4101, "S")]).await,
        Err(Error::Unavailable)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn review_checks_line_steps_and_combined_bounds_before_a_merge() {
    use baskrel_catalog::CatalogError::{Arithmetic, InvalidQuantity};
    use baskrel_catalog_postgres::review_items;

    let mut db = connect().await;
    let store = 10_192;
    seed_shirts(&mut db, store, None).await;
    let mut tx = db.begin().await.unwrap();
    upsert_variant_choices(&mut tx, store, &shirts(), None, 9, 1000)
        .await
        .unwrap();
    let mut split = [red_shirt(2, 4101, "S"), red_shirt(1, 4101, "M")];
    for item in &mut split {
        item.thousandths = 1000;
    }
    let reviewed = review_items(&mut tx, store, &split).await.unwrap();
    assert_eq!(
        reviewed.into_iter().map(|r| r.item).collect::<Vec<_>>(),
        split
    );
    assert!(matches!(
        review_items(&mut tx, store, &split[..1]).await,
        Err(Error::Catalog(InvalidQuantity))
    ));

    let mut halves = split.clone();
    halves[0].thousandths = 500;
    halves[1].thousandths = 1500;
    let bad_step = review_items(&mut tx, store, &halves).await;
    assert!(matches!(bad_step, Err(Error::Catalog(InvalidQuantity))));

    let mut huge = split.clone();
    huge[0].thousandths = i64::MAX / 1000 * 1000;
    assert!(matches!(
        review_items(&mut tx, store, &huge).await,
        Err(Error::Catalog(Arithmetic))
    ));

    let mut limited = variant_input(4101, 41, "SHIRT", 1200, None, VariantStatus::Active);
    limited.min_thousandths = 1000;
    limited.max_thousandths = Some(1000);
    upsert_variant(&mut tx, store, &limited, Some(1), 9, 2000)
        .await
        .unwrap();
    let split_over_max = review_items(&mut tx, store, &split).await;
    assert!(matches!(
        split_over_max,
        Err(Error::Catalog(InvalidQuantity))
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn review_requires_complete_values_on_both_sides_of_a_merge() {
    use baskrel_catalog_postgres::review_items;

    let mut db = connect().await;
    let store = 10_193;
    seed_shirts(&mut db, store, None).await;
    let mut tx = db.begin().await.unwrap();
    let small = red_shirt(1, 4101, "S");
    let mut plain = small.clone();
    plain.selection = None;
    let saved = std::slice::from_ref(&plain);
    assert!(
        review_items(&mut tx, store, saved).await.unwrap()[0]
            .keys
            .is_empty()
    );
    let mut choices = shirts();
    upsert_variant_choices(&mut tx, store, &choices, None, 9, 1000)
        .await
        .unwrap();
    assert!(matches!(
        review_items(&mut tx, store, saved).await,
        Err(Error::ReviewRequired)
    ));

    let incoming = red_shirt(2, 4101, "S");
    let both = [small.clone(), incoming.clone()];
    assert_eq!(review_items(&mut tx, store, &both).await.unwrap().len(), 2);
    let mut wrong_parent = incoming.clone();
    wrong_parent.selection.as_mut().unwrap().product = 42;
    assert!(matches!(
        review_items(&mut tx, store, &[small.clone(), wrong_parent]).await,
        Err(Error::ReviewRequired)
    ));

    let mut stale = small.clone();
    stale.selection.as_mut().unwrap().values.remove("size");
    assert!(matches!(
        review_items(&mut tx, store, &[stale, incoming]).await,
        Err(Error::ReviewRequired)
    ));

    choices.attributes.push(Attribute {
        key: "cut".into(),
        values: vec!["regular".into()],
        default: Some("regular".into()),
        global: false,
    });
    upsert_variant_choices(&mut tx, store, &choices, Some(1), 9, 2000)
        .await
        .unwrap();
    assert!(matches!(
        review_items(&mut tx, store, &both).await,
        Err(Error::ReviewRequired)
    ));
    choices.attributes.pop();
    choices.attributes[0].default = None;
    choices.attributes[0].values.remove(0);
    upsert_variant_choices(&mut tx, store, &choices, Some(2), 9, 3000)
        .await
        .unwrap();
    assert!(matches!(
        review_items(&mut tx, store, &both).await,
        Err(Error::ReviewRequired)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn review_rejects_duplicate_ids_and_impossible_selection_revisions() {
    use baskrel_catalog_postgres::review_items;

    let mut db = connect().await;
    let store = 10_194;
    seed_shirts(&mut db, store, None).await;
    let mut tx = db.begin().await.unwrap();
    upsert_variant_choices(&mut tx, store, &shirts(), None, 9, 1000)
        .await
        .unwrap();
    let duplicate = [red_shirt(1, 4101, "S"), red_shirt(1, 4101, "M")];
    assert!(matches!(
        review_items(&mut tx, store, &duplicate).await,
        Err(Error::Invalid)
    ));
    for revision in [0, 2] {
        let mut incoming = red_shirt(2, 4101, "S");
        incoming.selection.as_mut().unwrap().revision = revision;
        assert!(matches!(
            review_items(&mut tx, store, &[incoming]).await,
            Err(Error::ReviewRequired)
        ));
    }
}
