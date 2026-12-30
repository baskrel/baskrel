use baskrel_catalog::CatalogError;
use baskrel_catalog::bundle::{
    AllowedChild, BundleCatalog, BundleDefinition, BundlePick, BundleSelection,
};
use baskrel_catalog::options::{
    OptionChoice, OptionGroup, OptionScope, ProductFeeOverride, SelectionMode,
};
use baskrel_catalog_postgres::{
    AttachmentRecord, BoundOptionSelection, CATEGORY_TAXONOMY, Error, PgBundleCatalog,
    ProductInput, ProductStatus, TaxonomyTermInput, VariantInput, VariantStatus,
    assign_product_term, expand_bundle_from_db, load_bundle, load_option_group,
    load_order_line_attachments, migrate, resolve_and_bind_options, upsert_bundle,
    upsert_option_group, upsert_product, upsert_product_fee_override, upsert_taxonomy_term,
    upsert_variant,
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
    // First confirm PgBundleCatalog filters active + matching currency.
    let catalog = PgBundleCatalog;
    let active_def = transaction(&mut db, async |tx| {
        catalog
            .load_bundle_definition(tx, store, 10, CAD)
            .await
            .map_err(Error::Catalog)
    })
    .await
    .unwrap();
    assert!(active_def.is_some());
    assert_eq!(active_def.unwrap().parent_variant_id, 10);
    let wrong_currency = transaction(&mut db, async |tx| {
        catalog
            .load_bundle_definition(tx, store, 10, *b"USD")
            .await
            .map_err(Error::Catalog)
    })
    .await
    .unwrap();
    assert_eq!(wrong_currency, None);
    let missing_bundle = transaction(&mut db, async |tx| {
        catalog
            .load_bundle_definition(tx, store, 999, CAD)
            .await
            .map_err(Error::Catalog)
    })
    .await
    .unwrap();
    assert_eq!(missing_bundle, None);
    let bad_currency = transaction(&mut db, async |tx| {
        catalog
            .load_bundle_definition(tx, store, 10, *b"cad")
            .await
            .map_err(Error::Catalog)
    })
    .await;
    assert!(matches!(
        bad_currency,
        Err(Error::Catalog(CatalogError::CurrencyMismatch))
    ));

    let deactivated = transaction(&mut db, async |tx| {
        upsert_bundle(tx, store, &def, false, Some(1), 5, 2_000).await
    })
    .await
    .unwrap();
    assert_eq!(deactivated.revision, 2);
    assert!(!deactivated.active);
    let inactive_def = transaction(&mut db, async |tx| {
        catalog
            .load_bundle_definition(tx, store, 10, CAD)
            .await
            .map_err(Error::Catalog)
    })
    .await
    .unwrap();
    assert_eq!(inactive_def, None);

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

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn load_bundle_never_observes_split_snapshot_during_upsert() {
    let mut writer_db = connect().await;
    let mut reader_db = connect().await;
    let store = 20_020;
    seed_product_and_variants(&mut writer_db, store).await;

    let def_a = BundleDefinition {
        parent_variant_id: 10,
        min_slots: 1,
        max_slots: 1,
        fixed_price: Money::from_minor(2_000, CAD),
        tax_class: "standard".into(),
        allowed_children: vec![AllowedChild {
            variant_id: 11,
            location_id: 1,
            unit_quantity_thousandths: 1_000,
            max_per_bundle: 1,
        }],
    };
    let def_b = BundleDefinition {
        parent_variant_id: 10,
        min_slots: 1,
        max_slots: 1,
        fixed_price: Money::from_minor(3_500, CAD),
        tax_class: "standard".into(),
        allowed_children: vec![AllowedChild {
            variant_id: 12,
            location_id: 1,
            unit_quantity_thousandths: 2_000,
            max_per_bundle: 1,
        }],
    };
    let mut rev = transaction(&mut writer_db, async |tx| {
        upsert_bundle(tx, store, &def_a, true, None, 1, 1_000).await
    })
    .await
    .unwrap()
    .revision;

    let writer = async {
        for step in 0..40 {
            let def = if step % 2 == 0 { &def_b } else { &def_a };
            rev = transaction(&mut writer_db, async |tx| {
                upsert_bundle(tx, store, def, true, Some(rev), 1, 2_000 + step).await
            })
            .await
            .unwrap()
            .revision;
        }
    };
    let reader = async {
        for _ in 0..80 {
            let loaded = transaction(&mut reader_db, async |tx| load_bundle(tx, store, 10).await)
                .await
                .unwrap()
                .expect("bundle must remain visible");
            let price = loaded.definition.fixed_price.minor;
            let child = loaded.definition.allowed_children[0].variant_id;
            let qty = loaded.definition.allowed_children[0].unit_quantity_thousandths;
            assert!(
                (price == 2_000 && child == 11 && qty == 1_000)
                    || (price == 3_500 && child == 12 && qty == 2_000),
                "split snapshot observed: price={price}, child={child}, qty={qty}"
            );
        }
    };
    tokio::join!(writer, reader);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn option_bindings_exact_set_replay_concurrency_and_u64_line_id() {
    let mut db = connect().await;
    let mut db2 = connect().await;
    let store = 20_030;
    let high_line_id = 1_u64 << 63;

    transaction(&mut db, async |tx| {
        upsert_product(
            tx,
            store,
            &ProductInput {
                product_id: 1,
                slug: "custom-box".into(),
                title: "Custom Box".into(),
                status: ProductStatus::Published,
                tax_class: "standard".into(),
            },
            None,
            1,
            1_000,
        )
        .await?;
        for gid in [601_i64, 602_i64] {
            upsert_option_group(
                tx,
                store,
                &OptionGroup {
                    id: gid,
                    scope: OptionScope::Product(1),
                    name: format!("Attachment {gid}"),
                    required: false,
                    mode: SelectionMode::Single,
                    choices: vec![OptionChoice {
                        id: 1,
                        label: "Upload".into(),
                        default_fee_minor: 0,
                        requires_attachment: true,
                        allowed_media_types: vec!["image/png".into()],
                    }],
                },
                true,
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

    let sel_a = BoundOptionSelection {
        group_id: 601,
        choice_ids: vec![1],
        attachment: Some(AttachmentRecord {
            digest: MediaDigest::from_bytes(b"opt-a"),
            media_type: "image/png".into(),
            byte_len: 100,
        }),
    };
    let sel_b = BoundOptionSelection {
        group_id: 602,
        choice_ids: vec![1],
        attachment: Some(AttachmentRecord {
            digest: MediaDigest::from_bytes(b"opt-b"),
            media_type: "image/png".into(),
            byte_len: 200,
        }),
    };

    // empty -> empty ok; empty -> A rejected with Conflict.
    transaction(&mut db, async |tx| {
        resolve_and_bind_options(tx, store, 801, high_line_id, 1, CAD, &[], 1_000).await?;
        resolve_and_bind_options(tx, store, 801, high_line_id, 1, CAD, &[], 2_000).await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let empty_to_a = transaction(&mut db, async |tx| {
        resolve_and_bind_options(
            tx,
            store,
            801,
            high_line_id,
            1,
            CAD,
            std::slice::from_ref(&sel_a),
            3_000,
        )
        .await
    })
    .await;
    assert!(matches!(empty_to_a, Err(Error::Conflict)));

    // A -> A ok (high-bit u64 line_id preserved); A -> A+B rejected with Conflict.
    transaction(&mut db, async |tx| {
        resolve_and_bind_options(
            tx,
            store,
            802,
            high_line_id,
            1,
            CAD,
            std::slice::from_ref(&sel_a),
            1_000,
        )
        .await?;
        resolve_and_bind_options(
            tx,
            store,
            802,
            high_line_id,
            1,
            CAD,
            std::slice::from_ref(&sel_a),
            2_000,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let loaded_high = transaction(&mut db, async |tx| {
        load_order_line_attachments(tx, store, 802, high_line_id).await
    })
    .await
    .unwrap();
    assert_eq!(loaded_high.len(), 1);
    assert_eq!(loaded_high[0].line_id, high_line_id);
    let a_to_ab = transaction(&mut db, async |tx| {
        resolve_and_bind_options(
            tx,
            store,
            802,
            high_line_id,
            1,
            CAD,
            &[sel_a.clone(), sel_b.clone()],
            3_000,
        )
        .await
    })
    .await;
    assert!(matches!(a_to_ab, Err(Error::Conflict)));

    // A+B -> A and A+B -> empty rejected with Conflict.
    transaction(&mut db, async |tx| {
        resolve_and_bind_options(
            tx,
            store,
            803,
            1,
            1,
            CAD,
            &[sel_a.clone(), sel_b.clone()],
            1_000,
        )
        .await
    })
    .await
    .unwrap();
    for subset in [vec![sel_a.clone()], vec![]] {
        let err = transaction(&mut db, async |tx| {
            resolve_and_bind_options(tx, store, 803, 1, 1, CAD, &subset, 2_000).await
        })
        .await;
        assert!(matches!(err, Err(Error::Conflict)));
    }

    // Concurrent first writes A-only vs B-only yield strictly 1 Ok and 1 Conflict.
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let b1 = barrier.clone();
    let b2 = barrier;
    let t1 = async {
        b1.wait().await;
        transaction(&mut db, async |tx| {
            resolve_and_bind_options(
                tx,
                store,
                804,
                high_line_id,
                1,
                CAD,
                std::slice::from_ref(&sel_a),
                1_000,
            )
            .await
        })
        .await
    };
    let t2 = async {
        b2.wait().await;
        transaction(&mut db2, async |tx| {
            resolve_and_bind_options(
                tx,
                store,
                804,
                high_line_id,
                1,
                CAD,
                std::slice::from_ref(&sel_b),
                1_000,
            )
            .await
        })
        .await
    };
    let (r1, r2) = tokio::join!(t1, t2);
    let ok_count = usize::from(r1.is_ok()) + usize::from(r2.is_ok());
    let conflict_count = usize::from(matches!(r1, Err(Error::Conflict)))
        + usize::from(matches!(r2, Err(Error::Conflict)));
    assert_eq!((ok_count, conflict_count), (1, 1), "r1={r1:?}, r2={r2:?}");
    let winning = transaction(&mut db, async |tx| {
        load_order_line_attachments(tx, store, 804, high_line_id).await
    })
    .await
    .unwrap();
    assert_eq!(winning.len(), 1);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn resolve_and_bind_options_never_observes_torn_group_and_override_snapshot() {
    let mut setup = connect().await;
    let mut writer_db = connect().await;
    let mut reader_db = connect().await;
    let store = 20_040;

    transaction(&mut setup, async |tx| {
        upsert_product(
            tx,
            store,
            &ProductInput {
                product_id: 1,
                slug: "torn-check".into(),
                title: "Torn Check".into(),
                status: ProductStatus::Published,
                tax_class: "standard".into(),
            },
            None,
            1,
            1_000,
        )
        .await?;
        upsert_option_group(
            tx,
            store,
            &OptionGroup {
                id: 701,
                scope: OptionScope::Product(1),
                name: "Wrap".into(),
                required: false,
                mode: SelectionMode::Single,
                choices: vec![OptionChoice {
                    id: 1,
                    label: "Standard".into(),
                    default_fee_minor: 500,
                    requires_attachment: false,
                    allowed_media_types: vec![],
                }],
            },
            true,
            None,
            1,
            1_000,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Uncommitted writer inserts required group 702 and zeroes override on group 701.
    let mut writer_tx = writer_db.begin().await.unwrap();
    let req_group = OptionGroup {
        id: 702,
        scope: OptionScope::Product(1),
        name: "Required Note".into(),
        required: true,
        mode: SelectionMode::Single,
        choices: vec![OptionChoice {
            id: 1,
            label: "Card".into(),
            default_fee_minor: 0,
            requires_attachment: false,
            allowed_media_types: vec![],
        }],
    };
    upsert_option_group(&mut writer_tx, store, &req_group, true, None, 1, 1_100)
        .await
        .unwrap();
    upsert_product_fee_override(
        &mut writer_tx,
        store,
        ProductFeeOverride {
            product_id: 1,
            group_id: 701,
            choice_id: 1,
            fee_minor: 0,
        },
        None,
        1,
        1_100,
    )
    .await
    .unwrap();

    let sel_a = BoundOptionSelection {
        group_id: 701,
        choice_ids: vec![1],
        attachment: None,
    };

    // Before commit, reader must see old state: group 701 fee = 500 and no required group 702.
    let before = transaction(&mut reader_db, async |tx| {
        resolve_and_bind_options(
            tx,
            store,
            900,
            1,
            1,
            CAD,
            std::slice::from_ref(&sel_a),
            1_200,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(before.fee_addons.len(), 1);
    assert_eq!(before.fee_addons[0].fee, Money::from_minor(500, CAD));
    writer_tx.commit().await.unwrap();

    // Concurrent toggling between (B inactive, A override = 500) and (B active, A override = 0)
    // must never expose A's zeroed override without B being required.
    let mut b_rev = 1_u64;
    let mut o_rev = 1_u64;
    let writer = async {
        for step in 0..40 {
            let new_state = step % 2 == 1;
            transaction(&mut writer_db, async |tx| {
                let b = upsert_option_group(
                    tx,
                    store,
                    &req_group,
                    new_state,
                    Some(b_rev),
                    1,
                    2_000 + step,
                )
                .await?;
                let o = upsert_product_fee_override(
                    tx,
                    store,
                    ProductFeeOverride {
                        product_id: 1,
                        group_id: 701,
                        choice_id: 1,
                        fee_minor: if new_state { 0 } else { 500 },
                    },
                    Some(o_rev),
                    1,
                    2_000 + step,
                )
                .await?;
                b_rev = b.revision;
                o_rev = o.revision;
                Ok::<_, Error>(())
            })
            .await
            .unwrap();
        }
    };
    let reader = async {
        for idx in 0..80_i64 {
            let res = transaction(&mut reader_db, async |tx| {
                resolve_and_bind_options(
                    tx,
                    store,
                    901 + idx,
                    1,
                    1,
                    CAD,
                    std::slice::from_ref(&sel_a),
                    3_000 + idx,
                )
                .await
            })
            .await;
            match res {
                Ok(resolved) => assert_eq!(
                    resolved
                        .fee_addons
                        .iter()
                        .map(|a| a.fee.minor)
                        .collect::<Vec<_>>(),
                    vec![500],
                    "torn snapshot observed: saw zeroed override on A without required group B"
                ),
                Err(Error::Catalog(CatalogError::MissingRequiredOption)) => {}
                other => panic!("unexpected outcome: {other:?}"),
            }
        }
    };
    tokio::join!(writer, reader);
}
