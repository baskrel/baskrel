use baskrel_catalog::CatalogError;
use baskrel_catalog::bundle::{AllowedChild, BundleDefinition, BundlePick, BundleSelection};
use baskrel_catalog::options::{
    OptionChoice, OptionGroup, OptionScope, ProductFeeOverride, SelectionMode,
};
use baskrel_catalog_postgres::{
    AttachmentRecord, BoundOptionSelection, CATEGORY_TAXONOMY, Error, ProductInput, ProductStatus,
    TaxonomyTermInput, VariantInput, VariantStatus, assign_product_term, expand_bundle_from_db,
    load_bundle, load_option_group, load_order_line_attachments, migrate, resolve_and_bind_options,
    upsert_bundle, upsert_option_group, upsert_product, upsert_product_fee_override,
    upsert_taxonomy_term, upsert_variant,
};
use baskrel_media_store::MediaDigest;
use baskrel_postgres::transaction;
use baskrel_values::Money;
use sqlx::{Connection, PgConnection};

const CAD: [u8; 3] = *b"CAD";

async fn connect() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

async fn seed_product_and_variants(db: &mut PgConnection, store: u64) {
    transaction(db, async |tx| {
        upsert_product(
            tx,
            store,
            &ProductInput {
                product_id: 1,
                slug: "gift-bundle".into(),
                title: "Gift Bundle".into(),
                status: ProductStatus::Published,
                tax_class: "standard".into(),
            },
            None,
            1,
            1_000,
        )
        .await?;
        for (vid, sku, price) in [
            (10, "BUNDLE-3", 2_500),
            (11, "CHOC-A", 900),
            (12, "CHOC-B", 900),
        ] {
            upsert_variant(
                tx,
                store,
                &VariantInput {
                    variant_id: vid,
                    product_id: 1,
                    sku: sku.into(),
                    currency: CAD,
                    regular_price_minor: price,
                    sale_price_minor: None,
                    shipping_class: "parcel".into(),
                    selling_unit: "unit".into(),
                    step_thousandths: 1_000,
                    pieces_per_unit: 1,
                    min_thousandths: 1_000,
                    max_thousandths: None,
                    status: VariantStatus::Active,
                },
                None,
                1,
                1_000,
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn pick_n_bundle_upsert_load_expand_and_isolation() {
    let mut db = connect().await;
    let store = 20_001;
    let other_store = 20_002;
    seed_product_and_variants(&mut db, store).await;
    seed_product_and_variants(&mut db, other_store).await;

    let def = BundleDefinition {
        parent_variant_id: 10,
        min_slots: 3,
        max_slots: 3,
        fixed_price: Money::from_minor(2_500, CAD),
        tax_class: "confectionery".into(),
        allowed_children: vec![
            AllowedChild {
                variant_id: 12,
                location_id: 1,
                unit_quantity_thousandths: 1_000,
                max_per_bundle: 2,
            },
            AllowedChild {
                variant_id: 11,
                location_id: 2,
                unit_quantity_thousandths: 1_000,
                max_per_bundle: 2,
            },
        ],
    };

    let stored = transaction(&mut db, async |tx| {
        upsert_bundle(tx, store, &def, true, None, 5, 1_000).await
    })
    .await
    .unwrap();
    assert_eq!(stored.revision, 1);
    assert!(stored.active);

    // Cross-store isolation: other_store sees no bundle.
    assert!(
        transaction(&mut db, async |tx| load_bundle(tx, other_store, 10).await)
            .await
            .unwrap()
            .is_none()
    );

    // Expand valid Pick-N selection for 2 bundles; verify canonical sort by (location_id, variant_id).
    let expanded = transaction(&mut db, async |tx| {
        expand_bundle_from_db(
            tx,
            store,
            10,
            &BundleSelection {
                bundle_quantity_thousandths: 2_000,
                picks: vec![
                    BundlePick {
                        variant_id: 11,
                        slots: 1,
                    },
                    BundlePick {
                        variant_id: 12,
                        slots: 2,
                    },
                ],
            },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(expanded.parent_variant_id, 10);
    assert_eq!(expanded.fixed_price, Money::from_minor(2_500, CAD));
    assert_eq!(expanded.tax_class, "confectionery");
    assert_eq!(expanded.components.len(), 2);
    assert_eq!(
        (
            expanded.components[0].location_id,
            expanded.components[0].variant_id,
            expanded.components[0].quantity_thousandths
        ),
        (1, 12, 4_000)
    );
    assert_eq!(
        (
            expanded.components[1].location_id,
            expanded.components[1].variant_id,
            expanded.components[1].quantity_thousandths
        ),
        (2, 11, 2_000)
    );

    // Invalid slot count and child limit exceeded are rejected.
    let bad_slots = transaction(&mut db, async |tx| {
        expand_bundle_from_db(
            tx,
            store,
            10,
            &BundleSelection {
                bundle_quantity_thousandths: 1_000,
                picks: vec![BundlePick {
                    variant_id: 11,
                    slots: 2,
                }],
            },
        )
        .await
    })
    .await;
    assert!(matches!(
        bad_slots,
        Err(Error::Catalog(CatalogError::BundleSlotCount))
    ));

    let over_child = transaction(&mut db, async |tx| {
        expand_bundle_from_db(
            tx,
            store,
            10,
            &BundleSelection {
                bundle_quantity_thousandths: 1_000,
                picks: vec![BundlePick {
                    variant_id: 11,
                    slots: 3,
                }],
            },
        )
        .await
    })
    .await;
    assert!(matches!(
        over_child,
        Err(Error::Catalog(CatalogError::ChildLimitExceeded))
    ));

    // Deactivate at rev 1 -> rev 2; expansion now rejects inactive bundle.
    let deactivated = transaction(&mut db, async |tx| {
        upsert_bundle(tx, store, &def, false, Some(1), 5, 2_000).await
    })
    .await
    .unwrap();
    assert_eq!(deactivated.revision, 2);
    assert!(!deactivated.active);

    let inactive_err = transaction(&mut db, async |tx| {
        expand_bundle_from_db(
            tx,
            store,
            10,
            &BundleSelection {
                bundle_quantity_thousandths: 1_000,
                picks: vec![
                    BundlePick {
                        variant_id: 11,
                        slots: 1,
                    },
                    BundlePick {
                        variant_id: 12,
                        slots: 2,
                    },
                ],
            },
        )
        .await
    })
    .await;
    assert!(matches!(inactive_err, Err(Error::Inactive)));

    // REPEATABLE READ rejected on upsert_bundle.
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .unwrap();
    let rr = upsert_bundle(&mut tx, store, &def, true, Some(2), 5, 3_000).await;
    assert!(matches!(rr, Err(Error::Isolation)));
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn options_fee_overrides_and_conditional_attachment_idempotency() {
    let mut db = connect().await;
    let store = 20_010;
    let other_store = 20_011;

    transaction(&mut db, async |tx| {
        for (pid, slug) in [(1, "cake-a"), (2, "cake-b")] {
            upsert_product(
                tx,
                store,
                &ProductInput {
                    product_id: pid,
                    slug: slug.into(),
                    title: slug.into(),
                    status: ProductStatus::Published,
                    tax_class: "standard".into(),
                },
                None,
                1,
                1_000,
            )
            .await?;
        }
        upsert_product(
            tx,
            other_store,
            &ProductInput {
                product_id: 1,
                slug: "cake-a".into(),
                title: "Other Cake".into(),
                status: ProductStatus::Published,
                tax_class: "standard".into(),
            },
            None,
            1,
            1_000,
        )
        .await?;
        upsert_taxonomy_term(
            tx,
            store,
            &TaxonomyTermInput {
                term_id: 100,
                taxonomy: CATEGORY_TAXONOMY.into(),
                slug: "custom-cakes".into(),
                label: "Custom Cakes".into(),
            },
            None,
            1,
            1_000,
        )
        .await?;
        assign_product_term(tx, store, 1, 100).await?;
        assign_product_term(tx, store, 2, 100).await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Category option group with one choice requiring attachment and one standard choice.
    let group = OptionGroup {
        id: 500,
        scope: OptionScope::Category(100),
        name: "Cake Topper".into(),
        required: true,
        mode: SelectionMode::Single,
        choices: vec![
            OptionChoice {
                id: 1,
                label: "Plain Ribbon".into(),
                default_fee_minor: 300,
                requires_attachment: false,
                allowed_media_types: vec![],
            },
            OptionChoice {
                id: 2,
                label: "Printed Photo".into(),
                default_fee_minor: 700,
                requires_attachment: true,
                allowed_media_types: vec!["image/png".into(), "image/jpeg".into()],
            },
        ],
    };
    transaction(&mut db, async |tx| {
        upsert_option_group(tx, store, &group, true, None, 1, 1_000).await
    })
    .await
    .unwrap();

    // Zero override on product 1 choice 2; positive override on product 2 choice 1 (must not affect product 1).
    transaction(&mut db, async |tx| {
        upsert_product_fee_override(
            tx,
            store,
            ProductFeeOverride {
                product_id: 1,
                group_id: 500,
                choice_id: 2,
                fee_minor: 0,
            },
            None,
            1,
            1_000,
        )
        .await?;
        upsert_product_fee_override(
            tx,
            store,
            ProductFeeOverride {
                product_id: 2,
                group_id: 500,
                choice_id: 1,
                fee_minor: 550,
            },
            None,
            1,
            1_000,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Removing a choice referenced by an override is rejected with Conflict.
    let mut shrunk_group = group.clone();
    shrunk_group.choices.pop();
    let shrink_err = transaction(&mut db, async |tx| {
        upsert_option_group(tx, store, &shrunk_group, true, Some(1), 1, 2_000).await
    })
    .await;
    assert!(matches!(shrink_err, Err(Error::Conflict)));

    // Scope changes incompatible with existing overrides are rejected with Conflict.
    let mut to_product_1 = group.clone();
    to_product_1.scope = OptionScope::Product(1);
    assert!(matches!(
        transaction(&mut db, async |tx| {
            upsert_option_group(tx, store, &to_product_1, true, Some(1), 1, 2_050).await
        })
        .await,
        Err(Error::Conflict)
    ));
    transaction(&mut db, async |tx| {
        upsert_taxonomy_term(
            tx,
            store,
            &TaxonomyTermInput {
                term_id: 101,
                taxonomy: CATEGORY_TAXONOMY.into(),
                slug: "seasonal-cakes".into(),
                label: "Seasonal Cakes".into(),
            },
            None,
            1,
            1_000,
        )
        .await
    })
    .await
    .unwrap();
    let mut to_cat_101 = group.clone();
    to_cat_101.scope = OptionScope::Category(101);
    assert!(matches!(
        transaction(&mut db, async |tx| {
            upsert_option_group(tx, store, &to_cat_101, true, Some(1), 1, 2_060).await
        })
        .await,
        Err(Error::Conflict)
    ));

    // Once both overridden products belong to category 101, scope move succeeds (and moving back works).
    transaction(&mut db, async |tx| {
        assign_product_term(tx, store, 1, 101).await?;
        assign_product_term(tx, store, 2, 101).await?;
        upsert_option_group(tx, store, &to_cat_101, true, Some(1), 1, 2_070).await?;
        upsert_option_group(tx, store, &group, true, Some(2), 1, 2_080).await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Product-scoped option group rejects fee override for a different product.
    let product_only_group = OptionGroup {
        id: 501,
        scope: OptionScope::Product(1),
        name: "Box Sleeve".into(),
        required: false,
        mode: SelectionMode::Single,
        choices: vec![OptionChoice {
            id: 1,
            label: "Gold".into(),
            default_fee_minor: 200,
            requires_attachment: false,
            allowed_media_types: vec![],
        }],
    };
    let wrong_product_override = transaction(&mut db, async |tx| {
        upsert_option_group(tx, store, &product_only_group, true, None, 1, 2_085).await?;
        upsert_product_fee_override(
            tx,
            store,
            ProductFeeOverride {
                product_id: 2,
                group_id: 501,
                choice_id: 1,
                fee_minor: 100,
            },
            None,
            1,
            2_090,
        )
        .await
    })
    .await;
    assert!(matches!(
        wrong_product_override,
        Err(Error::Catalog(CatalogError::InvalidOptionGroup))
    ));

    // Reordering kept choices preserves overrides and satisfies position CHECK (>= 1).
    let mut reordered_group = group.clone();
    reordered_group.choices.reverse();
    let updated_group = transaction(&mut db, async |tx| {
        upsert_option_group(tx, store, &reordered_group, true, Some(3), 1, 2_100).await
    })
    .await
    .unwrap();
    assert_eq!(updated_group.revision, 4);
    let reloaded_group = transaction(&mut db, async |tx| load_option_group(tx, store, 500).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        reloaded_group
            .group
            .choices
            .iter()
            .map(|c| c.id)
            .collect::<Vec<_>>(),
        vec![2, 1]
    );

    let digest_a = MediaDigest::from_bytes(b"png-payload-a");
    let digest_b = MediaDigest::from_bytes(b"png-payload-b");
    let zero_digest = MediaDigest::from_hex(&"0".repeat(64)).unwrap();

    // Missing attachment rejected.
    let missing_att = transaction(&mut db, async |tx| {
        resolve_and_bind_options(
            tx,
            store,
            700,
            1,
            1,
            CAD,
            &[BoundOptionSelection {
                group_id: 500,
                choice_ids: vec![2],
                attachment: None,
            }],
            2_000,
        )
        .await
    })
    .await;
    assert!(matches!(
        missing_att,
        Err(Error::Catalog(CatalogError::MissingAttachment))
    ));

    // Zero digest rejected.
    let zero_att = transaction(&mut db, async |tx| {
        resolve_and_bind_options(
            tx,
            store,
            700,
            1,
            1,
            CAD,
            &[BoundOptionSelection {
                group_id: 500,
                choice_ids: vec![2],
                attachment: Some(AttachmentRecord {
                    digest: zero_digest,
                    media_type: "image/png".into(),
                    byte_len: 128,
                }),
            }],
            2_000,
        )
        .await
    })
    .await;
    assert!(matches!(
        zero_att,
        Err(Error::Catalog(CatalogError::MissingAttachment))
    ));

    // Zero byte_len rejected.
    let zero_len = transaction(&mut db, async |tx| {
        resolve_and_bind_options(
            tx,
            store,
            700,
            1,
            1,
            CAD,
            &[BoundOptionSelection {
                group_id: 500,
                choice_ids: vec![2],
                attachment: Some(AttachmentRecord {
                    digest: digest_a,
                    media_type: "image/png".into(),
                    byte_len: 0,
                }),
            }],
            2_000,
        )
        .await
    })
    .await;
    assert!(matches!(zero_len, Err(Error::Invalid)));

    // First valid resolve with zero fee override emits NO fee add-on and binds attachment.
    let resolved_1 = transaction(&mut db, async |tx| {
        resolve_and_bind_options(
            tx,
            store,
            700,
            1,
            1,
            CAD,
            &[BoundOptionSelection {
                group_id: 500,
                choice_ids: vec![2],
                attachment: Some(AttachmentRecord {
                    digest: digest_a,
                    media_type: "IMAGE/PNG".into(),
                    byte_len: 420,
                }),
            }],
            2_000,
        )
        .await
    })
    .await
    .unwrap();
    assert!(resolved_1.fee_addons.is_empty());
    assert_eq!(resolved_1.attachments.len(), 1);
    assert_eq!(resolved_1.attachments[0].2.digest, *digest_a.as_bytes());

    // Exact retry is idempotent and preserves original bound_at_ms.
    let resolved_retry = transaction(&mut db, async |tx| {
        resolve_and_bind_options(
            tx,
            store,
            700,
            1,
            1,
            CAD,
            &[BoundOptionSelection {
                group_id: 500,
                choice_ids: vec![2],
                attachment: Some(AttachmentRecord {
                    digest: digest_a,
                    media_type: "image/png".into(),
                    byte_len: 420,
                }),
            }],
            9_999,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(resolved_retry, resolved_1);
    let stored_atts = transaction(&mut db, async |tx| {
        load_order_line_attachments(tx, store, 700, 1).await
    })
    .await
    .unwrap();
    assert_eq!(stored_atts.len(), 1);
    assert_eq!(stored_atts[0].bound_at_ms, 2_000);
    assert_eq!(stored_atts[0].media_type, "image/png");
    assert_eq!(stored_atts[0].byte_len, 420);

    // Altered digest, media_type, byte_len, or switching to a choice without attachment -> Conflict.
    let conflicts = vec![
        BoundOptionSelection {
            group_id: 500,
            choice_ids: vec![2],
            attachment: Some(AttachmentRecord {
                digest: digest_b,
                media_type: "image/png".into(),
                byte_len: 420,
            }),
        },
        BoundOptionSelection {
            group_id: 500,
            choice_ids: vec![2],
            attachment: Some(AttachmentRecord {
                digest: digest_a,
                media_type: "image/jpeg".into(),
                byte_len: 420,
            }),
        },
        BoundOptionSelection {
            group_id: 500,
            choice_ids: vec![2],
            attachment: Some(AttachmentRecord {
                digest: digest_a,
                media_type: "image/png".into(),
                byte_len: 421,
            }),
        },
        BoundOptionSelection {
            group_id: 500,
            choice_ids: vec![1],
            attachment: None,
        },
    ];
    for sel in conflicts {
        let err = transaction(&mut db, async |tx| {
            resolve_and_bind_options(tx, store, 700, 1, 1, CAD, &[sel], 10_000).await
        })
        .await;
        assert!(matches!(err, Err(Error::Conflict)));
    }

    // Product 2 resolves with its own positive override (550 minor) and does not leak to other store.
    let p2_res = transaction(&mut db, async |tx| {
        resolve_and_bind_options(
            tx,
            store,
            701,
            1,
            2,
            CAD,
            &[BoundOptionSelection {
                group_id: 500,
                choice_ids: vec![1],
                attachment: None,
            }],
            3_000,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(p2_res.fee_addons.len(), 1);
    assert_eq!(p2_res.fee_addons[0].fee, Money::from_minor(550, CAD));

    // Cross-store attachment visibility is empty.
    assert!(
        transaction(&mut db, async |tx| {
            load_order_line_attachments(tx, other_store, 700, 1).await
        })
        .await
        .unwrap()
        .is_empty()
    );

    // DB check constraints reject zero digest and byte_len <= 0 directly.
    let raw_zero = sqlx::query(
        "INSERT INTO baskrel_catalog.order_line_attachments
         (store, order_id, line_id, group_id, choice_id, digest, media_type, byte_len, bound_at_ms)
         VALUES ($1, 888, 1, 500, 2, $2, 'image/png', 10, 1000)",
    )
    .bind(store as i64)
    .bind(&[0u8; 32][..])
    .execute(&mut db)
    .await
    .unwrap_err();
    assert!(matches!(&raw_zero, sqlx::Error::Database(e) if e.code().as_deref() == Some("23514")));

    let raw_len = sqlx::query(
        "INSERT INTO baskrel_catalog.order_line_attachments
         (store, order_id, line_id, group_id, choice_id, digest, media_type, byte_len, bound_at_ms)
         VALUES ($1, 889, 1, 500, 2, $2, 'image/png', 0, 1000)",
    )
    .bind(store as i64)
    .bind(&digest_a.as_bytes()[..])
    .execute(&mut db)
    .await
    .unwrap_err();
    assert!(matches!(&raw_len, sqlx::Error::Database(e) if e.code().as_deref() == Some("23514")));

    // REPEATABLE READ rejected on resolve_and_bind_options.
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .unwrap();
    let rr = resolve_and_bind_options(&mut tx, store, 999, 1, 1, CAD, &[], 1_000).await;
    assert!(matches!(rr, Err(Error::Isolation)));
    tx.rollback().await.unwrap();
}
