#![cfg(feature = "mcp")]

use baskrel_access::{
    Access, Actor, Challenge, Change, Operation, Outcome, Permission, Profile, Protection, Request,
    Session, Verifier,
};
use baskrel_catalog::gallery::Photo;
use baskrel_catalog_postgres::mcp::{
    CatalogAction, CatalogCommand, CatalogPermission, CatalogSnapshot, StoredGallery, tools,
};
use baskrel_catalog_postgres::{
    VariantChoices, create_gallery, load_bundle, load_option_group, load_product, load_variant,
    migrate, upsert_bundle, upsert_option_group, upsert_product, upsert_product_fee_override,
    upsert_variant, upsert_variant_choices,
};
use baskrel_mcp::{Error as McpError, Field, Registry, Staff};
use baskrel_postgres::transaction;
use serde_json::json;
use sqlx::{Connection, PgConnection};

struct Device;
impl Verifier for Device {
    type Proof = Challenge;
    fn verify(&self, challenge: Challenge, proof: &Challenge) -> bool {
        challenge == *proof
    }
}

type Directory = Access<CatalogCommand, Device>;

fn actor(store: u64, person: u64, profile: Profile) -> Actor {
    Actor {
        store,
        person,
        client: 11,
        profile,
    }
}

fn staff(access: &mut Directory, session: Session) -> Staff<'_, CatalogCommand, Device> {
    Staff {
        access: Some(access),
        session,
        now_ms: 100,
        expires_ms: 500,
    }
}

async fn connect() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn grouped_read_enforces_scope_before_disclosing_definition() {
    use baskrel_catalog::bundle::{
        ChoiceTarget, GroupedChoice, GroupedDefinition, GroupedPricing, GroupedReturnPolicy,
        SelectionGroup,
    };
    use baskrel_catalog_postgres::mcp::get_grouped;
    use baskrel_catalog_postgres::{
        ProductInput, ProductStatus, VariantInput, VariantStatus, upsert_grouped,
    };
    let mut db = connect().await;
    let store = 842_102;
    transaction(&mut db, async |tx| {
        upsert_product(
            tx,
            store,
            &ProductInput {
                product_id: 1,
                slug: "kit".into(),
                title: "Kit".into(),
                description: String::new(),
                short_description: String::new(),
                purchase_note: String::new(),
                status: ProductStatus::Published,
                tax_class: "standard".into(),
            },
            None,
            1,
            1000,
        )
        .await?;
        for id in [10, 11] {
            upsert_variant(
                tx,
                store,
                &VariantInput {
                    variant_id: id,
                    product_id: 1,
                    sku: format!("KIT-{id}"),
                    description: String::new(),
                    currency: *b"CAD",
                    regular_price_minor: 500,
                    sale_price_minor: None,
                    shipping_class: "parcel".into(),
                    selling_unit: "unit".into(),
                    step_thousandths: 1000,
                    pieces_per_unit: 1,
                    min_thousandths: 1000,
                    max_thousandths: None,
                    status: VariantStatus::Active,
                },
                None,
                1,
                1000,
            )
            .await?;
        }
        let definition = GroupedDefinition {
            parent_variant_id: 10,
            min_slots: 1,
            max_slots: 1,
            pricing: GroupedPricing::Dynamic,
            return_policy: GroupedReturnPolicy::WholeLine,
            groups: vec![SelectionGroup {
                id: 1,
                min_slots: 1,
                max_slots: 1,
                choices: vec![GroupedChoice {
                    variant_id: 11,
                    max_count: 1,
                    target: ChoiceTarget::Physical {
                        location_id: 1,
                        stock_variant_id: 11,
                        quantity_thousandths: 1000,
                    },
                }],
            }],
        };
        upsert_grouped(tx, store, &definition, true, None, 1, 1000).await?;
        Ok::<_, baskrel_catalog_postgres::Error>(())
    })
    .await
    .unwrap();
    let registry = Registry::new(tools()).unwrap();
    let (mut access, admin, viewer, _, _) = setup_access(store);
    let snapshot = CatalogSnapshot {
        store,
        ..CatalogSnapshot::default()
    };
    let mut tx = db.begin().await.unwrap();
    let denied = registry
        .begin(
            staff(&mut access, viewer),
            "catalog.get_grouped",
            r#"{"parent_variant_id":10}"#,
        )
        .unwrap()
        .complete_async(100, &snapshot, async |permit| {
            get_grouped(&mut tx, permit, |_, _| false).await
        })
        .await;
    assert!(matches!(denied, Err(McpError::Unavailable)));
    let reply = registry
        .begin(
            staff(&mut access, viewer),
            "catalog.get_grouped",
            r#"{"parent_variant_id":10}"#,
        )
        .unwrap()
        .complete_async(100, &snapshot, async |permit| {
            get_grouped(&mut tx, permit, |_, _| true).await
        })
        .await
        .unwrap();
    assert_eq!(reply.result()["structuredContent"]["revision"], 1);
    assert_eq!(reply.result()["structuredContent"]["active"], true);
    tx.rollback().await.unwrap();

    let stored = transaction(&mut db, async |tx| {
        baskrel_catalog_postgres::load_grouped(tx, store, 10).await
    })
    .await
    .unwrap()
    .unwrap();
    let args = json!({"definition_json": serde_json::to_string(&stored.definition).unwrap(), "expected_revision": "1"}).to_string();
    let snapshot = CatalogSnapshot {
        store,
        grouped: Some(stored.clone()),
        ..CatalogSnapshot::default()
    };
    let pending = registry
        .begin(staff(&mut access, admin), "catalog.replace_grouped", &args)
        .unwrap()
        .complete(100, &snapshot, |_| panic!("confirmation required"))
        .unwrap();
    let challenge = pending.challenge().unwrap();
    let request = Request::Perform(CatalogCommand {
        store,
        action: CatalogAction::ReplaceGrouped {
            definition: stored.definition.clone(),
            expected_revision: Some(1),
        },
    });
    let Outcome::Permit(permit) = access
        .confirm(admin, 100, challenge, &challenge, request)
        .unwrap()
    else {
        panic!("no permit")
    };
    let mut tx = db.begin().await.unwrap();
    let denied = baskrel_catalog_postgres::mcp::replace_grouped_authorized(
        &mut tx,
        permit,
        1_001,
        |_, _, _| false,
    )
    .await;
    assert!(matches!(denied, Err(McpError::Unavailable)));
    tx.rollback().await.unwrap();
    let pending = registry
        .begin(staff(&mut access, admin), "catalog.replace_grouped", &args)
        .unwrap()
        .complete(100, &snapshot, |_| panic!("confirmation required"))
        .unwrap();
    let challenge = pending.challenge().unwrap();
    let request = Request::Perform(CatalogCommand {
        store,
        action: CatalogAction::ReplaceGrouped {
            definition: stored.definition,
            expected_revision: Some(1),
        },
    });
    let Outcome::Permit(permit) = access
        .confirm(admin, 100, challenge, &challenge, request)
        .unwrap()
    else {
        panic!("no permit")
    };
    let mut tx = db.begin().await.unwrap();
    let changed = baskrel_catalog_postgres::mcp::replace_grouped_authorized(
        &mut tx,
        permit,
        1_001,
        |_, _, _| true,
    )
    .await
    .unwrap();
    assert_eq!(changed.revision, 2);
    tx.commit().await.unwrap();
    let snapshot = CatalogSnapshot {
        store,
        grouped: Some(changed),
        ..CatalogSnapshot::default()
    };
    let pending = registry
        .begin(
            staff(&mut access, admin),
            "catalog.pause_grouped",
            r#"{"parent_variant_id":10,"expected_revision":"2"}"#,
        )
        .unwrap()
        .complete(100, &snapshot, |_| panic!("confirmation required"))
        .unwrap();
    let challenge = pending.challenge().unwrap();
    let request = Request::Perform(CatalogCommand {
        store,
        action: CatalogAction::PauseGrouped {
            parent_variant_id: 10,
            expected_revision: 2,
        },
    });
    let Outcome::Permit(permit) = access
        .confirm(admin, 100, challenge, &challenge, request)
        .unwrap()
    else {
        panic!("no permit")
    };
    let mut tx = db.begin().await.unwrap();
    let paused =
        baskrel_catalog_postgres::mcp::pause_grouped_authorized(&mut tx, permit, 1_002, |_, _| {
            true
        })
        .await
        .unwrap();
    assert!(!paused.active);
    assert_eq!(paused.revision, 3);
    tx.commit().await.unwrap();
}

fn setup_access(store: u64) -> (Directory, Session, Session, Session, Session) {
    let all_perms = [
        CatalogPermission::Read,
        CatalogPermission::ReplaceVariantChoices,
        CatalogPermission::ReplaceGrouped,
        CatalogPermission::Browse,
        CatalogPermission::UpsertProduct,
        CatalogPermission::ArchiveProduct,
        CatalogPermission::UpsertVariant,
        CatalogPermission::ArchiveVariant,
        CatalogPermission::EditGallery,
        CatalogPermission::UpsertBundle,
        CatalogPermission::DeactivateBundle,
        CatalogPermission::UpsertOptionGroup,
        CatalogPermission::DeactivateOptionGroup,
        CatalogPermission::UpsertFeeOverride,
    ];
    let mut access = Access::bootstrap(store, 1, all_perms, 842, Device);
    let admin = access
        .sign_in(actor(store, 1, Profile::Admin), 100, 1_000)
        .unwrap();

    let mut sign_in = |id, grants| {
        for change in [
            Change::Create(id, grants),
            Change::Assign(id, Profile::Staff(id)),
        ] {
            let request = Request::Manage(change);
            let c = access.propose(admin, 100, 500, request.clone()).unwrap();
            access.confirm(admin, 100, c, &c, request).unwrap();
        }
        access
            .sign_in(actor(store, id, Profile::Staff(id)), 100, 1000)
            .unwrap()
    };
    let viewer = sign_in(2, [CatalogPermission::Read].into());
    let none = sign_in(3, [].into());
    let editor = sign_in(4, [CatalogPermission::UpsertVariant].into());
    (access, admin, viewer, none, editor)
}

#[test]
fn grouped_read_is_discoverable_only_with_read_grant() {
    let store = 842_101;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, _, viewer, none, _) = setup_access(store);
    let list = registry.list(staff(&mut access, viewer)).unwrap();
    assert!(
        list["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "catalog.get_grouped")
    );
    assert!(matches!(
        registry.begin(
            staff(&mut access, none),
            "catalog.get_grouped",
            r#"{"parent_variant_id":10}"#
        ),
        Err(McpError::UnknownTool)
    ));
    let snapshot = CatalogSnapshot {
        store,
        ..CatalogSnapshot::default()
    };
    let reply = registry
        .begin(
            staff(&mut access, viewer),
            "catalog.get_grouped",
            r#"{"parent_variant_id":10}"#,
        )
        .unwrap()
        .complete(100, &snapshot, |permit| {
            let (_, command) = permit.into_parts();
            assert!(matches!(
                command.action,
                CatalogAction::GetGrouped {
                    parent_variant_id: 10
                }
            ));
            Ok([("parent_variant_id", Field::Integer(10))].into())
        })
        .unwrap();
    assert_eq!(reply.result()["structuredContent"]["parent_variant_id"], 10);
}

#[test]
fn grouped_replacement_requires_confirmation() {
    let store = 842_103;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, admin, viewer, _, _) = setup_access(store);
    let args = json!({
        "definition_json": r#"{"parent_variant_id":10,"min_slots":1,"max_slots":1,"pricing":"Dynamic","return_policy":"WholeLine","groups":[{"id":1,"min_slots":1,"max_slots":1,"choices":[{"variant_id":11,"max_count":1,"target":{"Physical":{"location_id":1,"stock_variant_id":11,"quantity_thousandths":1000}}}]}]}"#,
        "expected_revision": ""
    }).to_string();
    assert!(matches!(
        registry.begin(staff(&mut access, viewer), "catalog.replace_grouped", &args),
        Err(McpError::UnknownTool)
    ));
    let snapshot = CatalogSnapshot {
        store,
        ..CatalogSnapshot::default()
    };
    let reply = registry
        .begin(staff(&mut access, admin), "catalog.replace_grouped", &args)
        .unwrap()
        .complete(100, &snapshot, |_| {
            panic!("must not execute without confirmation")
        })
        .unwrap();
    assert!(reply.challenge().is_some());
}

#[test]
fn grouped_replacement_rejects_unrecognized_terms() {
    let store = 842_105;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, admin, _, _, _) = setup_access(store);
    let args = json!({
        "definition_json": r#"{"parent_variant_id":10,"min_slots":1,"max_slots":1,"pricing":"Dynamic","return_policy":"WholeLine","groups":[{"id":1,"min_slots":1,"max_slots":1,"choices":[{"variant_id":11,"max_count":1,"unexpected":"must not be ignored","target":{"Physical":{"location_id":1,"stock_variant_id":11,"quantity_thousandths":1000}}}]}]}"#,
        "expected_revision": ""
    }).to_string();
    let snapshot = CatalogSnapshot {
        store,
        ..CatalogSnapshot::default()
    };
    assert!(matches!(
        registry
            .begin(staff(&mut access, admin), "catalog.replace_grouped", &args)
            .unwrap()
            .complete(100, &snapshot, |_| panic!(
                "must not accept unrecognized terms"
            )),
        Err(McpError::InvalidArguments)
    ));
}

#[test]
fn grouped_pause_requires_read_scope_as_well_as_mutation_grant() {
    let command = CatalogCommand {
        store: 842_104,
        action: CatalogAction::PauseGrouped {
            parent_variant_id: 10,
            expected_revision: 1,
        },
    };
    let person = actor(842_104, 1, Profile::Admin);
    assert!(!command.in_scope(person, &[CatalogPermission::DeactivateBundle].into()));
    assert!(command.in_scope(
        person,
        &[CatalogPermission::DeactivateBundle, CatalogPermission::Read].into()
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn mcp_discovery_crud_confirm_guards_and_denials() {
    let mut db = connect().await;
    let store = 842_100;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, admin, viewer, none, _) = setup_access(store);

    // Grant-scoped discovery.
    let admin_tools = registry.list(staff(&mut access, admin)).unwrap();
    for name in [
        "catalog.list_products",
        "catalog.list_variants",
        "catalog.get_variant",
        "catalog.list_categories",
    ] {
        assert!(
            admin_tools["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == name),
            "missing {name}"
        );
        assert!(matches!(
            registry.begin(staff(&mut access, viewer), name, "{}"),
            Err(McpError::UnknownTool)
        ));
    }
    let viewer_tools = registry.list(staff(&mut access, viewer)).unwrap();
    let viewer_names: Vec<&str> = viewer_tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        viewer_names,
        vec![
            "catalog.get_grouped",
            "catalog.get_product",
            "catalog.get_variant_choices"
        ]
    );
    assert!(
        registry.list(staff(&mut access, none)).unwrap()["tools"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Unauthorized profile is denied.
    assert!(matches!(
        registry.begin(
            staff(&mut access, none),
            "catalog.get_product",
            r#"{"product_id":1}"#,
        ),
        Err(McpError::UnknownTool)
    ));

    let empty = CatalogSnapshot {
        store,
        ..CatalogSnapshot::default()
    };

    // Upsert product via MCP.
    let mut product_args = json!({
        "product_id": 1,
        "slug": "truffle-box",
        "description": "Dark chocolate with a soft centre.",
        "short_description": "Dark truffles",
        "purchase_note": "Keep cool.",
        "title": "Truffle Box",
        "status": "published",
        "tax_class": "standard",
        "expected_revision": ""
    });
    assert!(matches!(
        registry.begin(
            staff(&mut access, viewer),
            "catalog.upsert_product",
            &product_args.to_string()
        ),
        Err(McpError::UnknownTool)
    ));

    let mut product_snapshot = empty.clone();
    for revision in [1, 2] {
        if revision == 2 {
            product_args["expected_revision"] = json!("1");
            product_args["description"] = json!("Filled with hazelnut praline.");
            product_args["short_description"] = json!("Hazelnut truffles");
            product_args["purchase_note"] = json!("");
        }
        let mut stored_product = None;
        let reply = registry
            .begin(
                staff(&mut access, admin),
                "catalog.upsert_product",
                &product_args.to_string(),
            )
            .unwrap()
            .complete_async(100, &product_snapshot, async |permit| {
                let (who, cmd) = permit.into_parts();
                let CatalogAction::UpsertProduct {
                    input,
                    expected_revision,
                } = cmd.action
                else {
                    panic!("unexpected action");
                };
                let stored = transaction(&mut db, async |tx| {
                    upsert_product(tx, cmd.store, &input, expected_revision, who.person, 1_000)
                        .await
                })
                .await
                .unwrap();
                stored_product = Some(stored.clone());
                Ok([("revision", Field::Integer(stored.revision as i64))].into())
            })
            .await
            .unwrap();
        assert_eq!(reply.result()["structuredContent"]["revision"], revision);

        let loaded = transaction(&mut db, async |tx| load_product(tx, store, 1).await)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored_product.as_ref(), Some(&loaded));
        assert_eq!(loaded.description, product_args["description"]);
        assert_eq!(loaded.short_description, product_args["short_description"]);
        assert_eq!(loaded.purchase_note, product_args["purchase_note"]);
        product_snapshot.product = stored_product;
    }

    // The previous edit is stale. An archive at the current revision is also denied.
    assert!(matches!(
        registry
            .begin(
                staff(&mut access, admin),
                "catalog.upsert_product",
                &product_args.to_string()
            )
            .unwrap()
            .complete(100, &product_snapshot, |_| panic!("must not run")),
        Err(McpError::InvalidArguments)
    ));

    product_args["expected_revision"] = json!("2");
    for (field, value) in [
        ("description", "line\nbreak".to_owned()),
        ("short_description", "é".repeat(257)),
        ("purchase_note", "invalid\u{85}note".to_owned()),
    ] {
        let mut invalid = product_args.clone();
        invalid[field] = json!(value);
        assert!(matches!(
            registry
                .begin(
                    staff(&mut access, admin),
                    "catalog.upsert_product",
                    &invalid.to_string()
                )
                .unwrap()
                .complete(100, &product_snapshot, |_| panic!(
                    "must reject invalid text"
                )),
            Err(McpError::InvalidArguments)
        ));
    }
    product_args["status"] = json!("archived");
    assert!(matches!(
        registry
            .begin(
                staff(&mut access, admin),
                "catalog.upsert_product",
                &product_args.to_string()
            )
            .unwrap()
            .complete(100, &product_snapshot, |_| panic!(
                "must not archive via Routine"
            )),
        Err(McpError::InvalidArguments)
    ));

    // Upsert parent & child variants via MCP.
    let mut stored_parent_var = None;
    for (vid, sku, price) in [(10, "BOX-3", 2_500), (11, "PIECE-A", 800)] {
        let var_args = json!({
            "variant_json": json!({
                "variant_id": vid,
                "product_id": 1,
                "sku": sku,
                "description": "Three pieces",
                "currency": [67, 65, 68],
                "regular_price_minor": price,
                "sale_price_minor": null,
                "shipping_class": "parcel",
                "selling_unit": "unit",
                "step_thousandths": 1000,
                "pieces_per_unit": 1,
                "min_thousandths": 1000,
                "max_thousandths": null,
                "status": "active"
            }).to_string(),
            "expected_revision": ""
        })
        .to_string();
        registry
            .begin(
                staff(&mut access, admin),
                "catalog.upsert_variant",
                &var_args,
            )
            .unwrap()
            .complete_async(100, &empty, async |permit| {
                let (who, cmd) = permit.into_parts();
                let CatalogAction::UpsertVariant {
                    input,
                    expected_revision,
                } = cmd.action
                else {
                    panic!("unexpected action");
                };
                let stored = transaction(&mut db, async |tx| {
                    upsert_variant(tx, cmd.store, &input, expected_revision, who.person, 1_000)
                        .await
                })
                .await
                .unwrap();
                if vid == 10 {
                    stored_parent_var = Some(stored.clone());
                }
                Ok([("revision", Field::Integer(stored.revision as i64))].into())
            })
            .await
            .unwrap();
    }
    let var_snapshot = CatalogSnapshot {
        store,
        variant: stored_parent_var,
        ..CatalogSnapshot::default()
    };

    check_browse(&mut db, &registry, &mut access, admin, &empty).await;

    // Routine upsert_variant rejects archiving directly and zero regular/sale prices.
    let archive_var_bypass = json!({
        "variant_json": json!({
            "variant_id": 10,
            "product_id": 1,
            "sku": "BOX-3",
            "description": "",
            "currency": [67, 65, 68],
            "regular_price_minor": 2500,
            "sale_price_minor": null,
            "shipping_class": "parcel",
            "selling_unit": "unit",
            "step_thousandths": 1000,
            "pieces_per_unit": 1,
            "min_thousandths": 1000,
            "max_thousandths": null,
            "status": "archived"
        }).to_string(),
        "expected_revision": "1"
    })
    .to_string();
    assert!(matches!(
        registry
            .begin(
                staff(&mut access, admin),
                "catalog.upsert_variant",
                &archive_var_bypass
            )
            .unwrap()
            .complete(100, &var_snapshot, |_| panic!(
                "must not archive variant via Routine"
            )),
        Err(McpError::InvalidArguments)
    ));
    for (reg, sale) in [(0, json!(null)), (2500, json!(0))] {
        let zero_price_var = json!({
            "variant_json": json!({
                "variant_id": 12,
                "product_id": 1,
                "sku": "FREE-VAR",
                "description": "",
                "currency": [67, 65, 68],
                "regular_price_minor": reg,
                "sale_price_minor": sale,
                "shipping_class": "parcel",
                "selling_unit": "unit",
                "step_thousandths": 1000,
                "pieces_per_unit": 1,
                "min_thousandths": 1000,
                "max_thousandths": null,
                "status": "active"
            }).to_string(),
            "expected_revision": ""
        })
        .to_string();
        assert!(matches!(
            registry
                .begin(
                    staff(&mut access, admin),
                    "catalog.upsert_variant",
                    &zero_price_var
                )
                .unwrap()
                .complete(100, &empty, |_| panic!(
                    "must reject zero-price variant via Routine"
                )),
            Err(McpError::InvalidArguments)
        ));
    }

    // Gallery edit via MCP.
    let gallery = transaction(&mut db, async |tx| {
        create_gallery(
            tx,
            store,
            1,
            vec![Photo {
                id: 101,
                alt: "Front".into(),
                variant: Some(10),
            }],
            &[101],
            1,
            1_000,
        )
        .await
    })
    .await
    .unwrap();
    let gal_snapshot = CatalogSnapshot {
        store,
        gallery: Some(StoredGallery {
            store,
            gallery: gallery.clone(),
        }),
        ..CatalogSnapshot::default()
    };
    let wrong_store_gal_snapshot = CatalogSnapshot {
        store,
        gallery: Some(StoredGallery {
            store: store + 1,
            gallery,
        }),
        ..CatalogSnapshot::default()
    };
    let gal_args = json!({
        "product_id": 1,
        "expected_revision": "1",
        "edit_json": json!({ "Alt": { "photo": 101, "alt": "Front Box" } }).to_string()
    })
    .to_string();
    let gal_args_with_allowed = json!({
        "product_id": 1,
        "expected_revision": "1",
        "edit_json": json!({ "Alt": { "photo": 101, "alt": "Front Box" } }).to_string(),
        "allowed_photos_json": "[101]"
    })
    .to_string();
    assert!(matches!(
        registry.begin(
            staff(&mut access, admin),
            "catalog.edit_gallery",
            &gal_args_with_allowed
        ),
        Err(McpError::InvalidArguments)
    ));
    assert!(matches!(
        registry
            .begin(staff(&mut access, admin), "catalog.edit_gallery", &gal_args)
            .unwrap()
            .complete(100, &wrong_store_gal_snapshot, |_| panic!(
                "must reject wrong-store StoredGallery"
            )),
        Err(McpError::InvalidArguments)
    ));
    let gal_reply = registry
        .begin(staff(&mut access, admin), "catalog.edit_gallery", &gal_args)
        .unwrap()
        .complete(100, &gal_snapshot, |permit| {
            let (_, cmd) = permit.into_parts();
            assert!(matches!(cmd.action, CatalogAction::EditGallery { .. }));
            Ok([("ok", Field::Flag(true))].into())
        })
        .unwrap();
    assert_eq!(gal_reply.result()["structuredContent"]["ok"], true);

    // Bundle upsert via MCP, rejecting free bundle (0 minor) and Routine deactivation.
    let bundle_def = json!({
        "parent_variant_id": 10,
        "min_slots": 2,
        "max_slots": 2,
        "currency": [67, 65, 68],
        "fixed_price_minor": 2500,
        "tax_class": "standard",
        "allowed_children": [{
            "variant_id": 11,
            "location_id": 1,
            "unit_quantity_thousandths": 1000,
            "max_per_bundle": 2
        }]
    });
    let mut free_bundle = bundle_def.clone();
    free_bundle["fixed_price_minor"] = json!(0);
    assert!(matches!(
        registry
            .begin(
                staff(&mut access, admin),
                "catalog.upsert_bundle",
                &json!({
                    "bundle_json": free_bundle.to_string(),
                    "active": true,
                    "expected_revision": ""
                })
                .to_string()
            )
            .unwrap()
            .complete(100, &empty, |_| panic!(
                "must reject free bundle under Routine"
            )),
        Err(McpError::InvalidArguments)
    ));

    let mut stored_bundle = None;
    registry
        .begin(
            staff(&mut access, admin),
            "catalog.upsert_bundle",
            &json!({
                "bundle_json": bundle_def.to_string(),
                "active": true,
                "expected_revision": ""
            })
            .to_string(),
        )
        .unwrap()
        .complete_async(100, &empty, async |permit| {
            let (who, cmd) = permit.into_parts();
            let CatalogAction::UpsertBundle {
                definition,
                active,
                expected_revision,
            } = cmd.action
            else {
                panic!("unexpected action");
            };
            let stored = transaction(&mut db, async |tx| {
                upsert_bundle(
                    tx,
                    cmd.store,
                    &definition,
                    active,
                    expected_revision,
                    who.person,
                    1_000,
                )
                .await
            })
            .await
            .unwrap();
            stored_bundle = Some(stored);
            Ok([("revision", Field::Integer(1))].into())
        })
        .await
        .unwrap();
    let bundle_snapshot = CatalogSnapshot {
        store,
        bundle: stored_bundle,
        ..CatalogSnapshot::default()
    };

    // Routine upsert_bundle cannot deactivate an active bundle or reactivate an inactive bundle.
    assert!(matches!(
        registry
            .begin(
                staff(&mut access, admin),
                "catalog.upsert_bundle",
                &json!({
                    "bundle_json": bundle_def.to_string(),
                    "active": false,
                    "expected_revision": "1"
                })
                .to_string()
            )
            .unwrap()
            .complete(100, &bundle_snapshot, |_| panic!(
                "must not deactivate bundle via Routine"
            )),
        Err(McpError::InvalidArguments)
    ));
    let mut inactive_bundle_snapshot = bundle_snapshot.clone();
    inactive_bundle_snapshot.bundle.as_mut().unwrap().active = false;
    assert!(matches!(
        registry
            .begin(
                staff(&mut access, admin),
                "catalog.upsert_bundle",
                &json!({
                    "bundle_json": bundle_def.to_string(),
                    "active": true,
                    "expected_revision": "1"
                })
                .to_string()
            )
            .unwrap()
            .complete(100, &inactive_bundle_snapshot, |_| panic!(
                "must not reactivate bundle via Routine"
            )),
        Err(McpError::InvalidArguments)
    ));

    // Option group upsert + zero fee override via MCP.
    let group_json = json!({
        "id": 50,
        "scope": { "Product": 1 },
        "name": "Gift Note",
        "required": false,
        "mode": "Single",
        "choices": [{
            "id": 1,
            "label": "Card",
            "default_fee_minor": 200,
            "requires_attachment": false,
            "allowed_media_types": []
        }]
    })
    .to_string();
    let mut stored_group = None;
    registry
        .begin(
            staff(&mut access, admin),
            "catalog.upsert_option_group",
            &json!({
                "group_json": group_json,
                "active": true,
                "expected_revision": ""
            })
            .to_string(),
        )
        .unwrap()
        .complete_async(100, &empty, async |permit| {
            let (who, cmd) = permit.into_parts();
            let CatalogAction::UpsertOptionGroup {
                group,
                active,
                expected_revision,
            } = cmd.action
            else {
                panic!("unexpected action");
            };
            let stored = transaction(&mut db, async |tx| {
                upsert_option_group(
                    tx,
                    cmd.store,
                    &group,
                    active,
                    expected_revision,
                    who.person,
                    1_000,
                )
                .await
            })
            .await
            .unwrap();
            stored_group = Some(stored);
            Ok([("revision", Field::Integer(1))].into())
        })
        .await
        .unwrap();
    let group_snapshot = CatalogSnapshot {
        store,
        option_group: stored_group,
        ..CatalogSnapshot::default()
    };

    // Routine upsert_option_group cannot deactivate an active option group, reactivate an
    // inactive option group, change its scope, relax required true -> false, or remove choices.
    assert!(matches!(
        registry
            .begin(
                staff(&mut access, admin),
                "catalog.upsert_option_group",
                &json!({
                    "group_json": group_json,
                    "active": false,
                    "expected_revision": "1"
                })
                .to_string()
            )
            .unwrap()
            .complete(100, &group_snapshot, |_| panic!(
                "must not deactivate group via Routine"
            )),
        Err(McpError::InvalidArguments)
    ));
    let mut inactive_group_snapshot = group_snapshot.clone();
    inactive_group_snapshot
        .option_group
        .as_mut()
        .unwrap()
        .active = false;
    assert!(matches!(
        registry
            .begin(
                staff(&mut access, admin),
                "catalog.upsert_option_group",
                &json!({
                    "group_json": group_json,
                    "active": true,
                    "expected_revision": "1"
                })
                .to_string()
            )
            .unwrap()
            .complete(100, &inactive_group_snapshot, |_| panic!(
                "must not reactivate group via Routine"
            )),
        Err(McpError::InvalidArguments)
    ));
    let mut widened_scope: serde_json::Value = serde_json::from_str(&group_json).unwrap();
    widened_scope["scope"] = json!({ "Category": 99 });
    let mut removed_choice: serde_json::Value = serde_json::from_str(&group_json).unwrap();
    removed_choice["choices"] = json!([{
        "id": 2,
        "label": "Ribbon",
        "default_fee_minor": 100,
        "requires_attachment": false,
        "allowed_media_types": []
    }]);
    for candidate in [widened_scope, removed_choice] {
        assert!(matches!(
            registry
                .begin(
                    staff(&mut access, admin),
                    "catalog.upsert_option_group",
                    &json!({
                        "group_json": candidate.to_string(),
                        "active": true,
                        "expected_revision": "1"
                    })
                    .to_string()
                )
                .unwrap()
                .complete(100, &group_snapshot, |_| panic!(
                    "must reject scope change or choice removal via Routine"
                )),
            Err(McpError::InvalidArguments)
        ));
    }
    let mut required_group_snapshot = group_snapshot.clone();
    required_group_snapshot
        .option_group
        .as_mut()
        .unwrap()
        .group
        .required = true;
    assert!(matches!(
        registry
            .begin(
                staff(&mut access, admin),
                "catalog.upsert_option_group",
                &json!({
                    "group_json": group_json,
                    "active": true,
                    "expected_revision": "1"
                })
                .to_string()
            )
            .unwrap()
            .complete(100, &required_group_snapshot, |_| panic!(
                "must reject relaxing required true -> false via Routine"
            )),
        Err(McpError::InvalidArguments)
    ));

    // Zero fee override IS allowed under Routine upsert_fee_override.
    let fee_reply = registry
        .begin(
            staff(&mut access, admin),
            "catalog.upsert_fee_override",
            &json!({
                "product_id": 1,
                "group_id": 50,
                "choice_id": 1,
                "fee_minor": "0",
                "expected_revision": ""
            })
            .to_string(),
        )
        .unwrap()
        .complete_async(100, &empty, async |permit| {
            let (who, cmd) = permit.into_parts();
            let CatalogAction::UpsertFeeOverride {
                override_rule,
                expected_revision,
            } = cmd.action
            else {
                panic!("unexpected action");
            };
            let stored = transaction(&mut db, async |tx| {
                upsert_product_fee_override(
                    tx,
                    cmd.store,
                    override_rule,
                    expected_revision,
                    who.person,
                    1_000,
                )
                .await
            })
            .await
            .unwrap();
            Ok([("revision", Field::Integer(stored.revision as i64))].into())
        })
        .await
        .unwrap();
    assert_eq!(fee_reply.result()["structuredContent"]["revision"], 1);

    // Confirmed deactivate_bundle, deactivate_option_group, archive_variant, archive_product.
    for (tool_name, args, snapshot, expected_action) in [
        (
            "catalog.deactivate_bundle",
            r#"{"parent_variant_id":10,"expected_revision":"1"}"#,
            &bundle_snapshot,
            CatalogAction::DeactivateBundle {
                parent_variant_id: 10,
                expected_revision: 1,
            },
        ),
        (
            "catalog.deactivate_option_group",
            r#"{"group_id":50,"expected_revision":"1"}"#,
            &group_snapshot,
            CatalogAction::DeactivateOptionGroup {
                group_id: 50,
                expected_revision: 1,
            },
        ),
        (
            "catalog.archive_variant",
            r#"{"variant_id":10,"expected_revision":"1"}"#,
            &var_snapshot,
            CatalogAction::ArchiveVariant {
                variant_id: 10,
                expected_revision: 1,
            },
        ),
        (
            "catalog.archive_product",
            r#"{"product_id":1,"expected_revision":"2"}"#,
            &product_snapshot,
            CatalogAction::ArchiveProduct {
                product_id: 1,
                expected_revision: 2,
            },
        ),
    ] {
        let pending = registry
            .begin(staff(&mut access, admin), tool_name, args)
            .unwrap()
            .complete(100, snapshot, |_| panic!("Confirm must not run directly"))
            .unwrap();
        let challenge = pending.challenge().expect("confirm challenge");
        let req = Request::Perform(CatalogCommand {
            store,
            action: expected_action.clone(),
        });
        let Outcome::Permit(permit) = access
            .confirm(admin, 100, challenge, &challenge, req)
            .unwrap()
        else {
            panic!("expected permit for {tool_name}");
        };
        let (_, cmd) = permit.into_parts();
        assert_eq!(cmd.action, expected_action);
    }

    // Confirm helpers exist in DB cleanly when queried.
    let variant = transaction(&mut db, async |tx| load_variant(tx, store, 10).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(variant.description, "Three pieces");
    assert!(
        transaction(&mut db, async |tx| load_bundle(tx, store, 10).await)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        transaction(&mut db, async |tx| load_option_group(tx, store, 50).await)
            .await
            .unwrap()
            .is_some()
    );
}

async fn check_browse(
    db: &mut PgConnection,
    registry: &Registry<CatalogCommand, CatalogSnapshot>,
    access: &mut Directory,
    session: Session,
    snapshot: &CatalogSnapshot,
) {
    use baskrel_catalog_postgres::{
        CATEGORY_TAXONOMY, TaxonomyTermInput, list_products_page, list_taxonomy_terms,
        list_variants_for_product, upsert_taxonomy_term,
    };

    transaction(db, async |tx| {
        upsert_taxonomy_term(
            tx,
            snapshot.store,
            &TaxonomyTermInput {
                term_id: 9,
                taxonomy: CATEGORY_TAXONOMY.into(),
                slug: "boxes".into(),
                label: "Boxes".into(),
            },
            None,
            1,
            1000,
        )
        .await
    })
    .await
    .unwrap();

    for (name, args, expected) in [
        (
            "catalog.list_products",
            r#"{"after_product_id":"","limit":1}"#,
            "Truffle Box",
        ),
        (
            "catalog.list_products",
            r#"{"after_product_id":"1","limit":1}"#,
            "",
        ),
        (
            "catalog.list_variants",
            r#"{"product_id":1}"#,
            "BOX-3,PIECE-A",
        ),
        ("catalog.get_variant", r#"{"variant_id":11}"#, "PIECE-A"),
        ("catalog.list_categories", "{}", "Boxes"),
    ] {
        let reply = registry
            .begin(staff(access, session), name, args)
            .unwrap()
            .complete_async(100, snapshot, async |permit| {
                let (_, cmd) = permit.into_parts();
                let text = transaction(db, async |tx| {
                    let store = cmd.store;
                    Ok::<_, baskrel_catalog_postgres::Error>(match cmd.action {
                        CatalogAction::ListProducts {
                            after_product_id,
                            limit,
                        } => list_products_page(tx, store, false, false, after_product_id, limit)
                            .await?
                            .into_iter()
                            .map(|p| p.title)
                            .collect::<Vec<_>>()
                            .join(","),
                        CatalogAction::ListVariants { product_id } => {
                            list_variants_for_product(tx, store, product_id, false, false)
                                .await?
                                .into_iter()
                                .map(|v| v.sku)
                                .collect::<Vec<_>>()
                                .join(",")
                        }
                        CatalogAction::GetVariant { variant_id } => {
                            load_variant(tx, store, variant_id).await?.unwrap().sku
                        }
                        CatalogAction::ListCategories => list_taxonomy_terms(tx, store)
                            .await?
                            .into_iter()
                            .filter(|t| t.taxonomy == CATEGORY_TAXONOMY)
                            .map(|t| t.label)
                            .collect::<Vec<_>>()
                            .join(","),
                        _ => panic!("unexpected action"),
                    })
                })
                .await
                .unwrap();
                Ok([(
                    "items",
                    Field::Untrusted {
                        source: "catalog",
                        text,
                    },
                )]
                .into())
            })
            .await
            .unwrap();
        assert_eq!(
            reply.result()["structuredContent"]["items"]["text"],
            expected
        );
    }
    for args in [
        r#"{"after_product_id":"","limit":501}"#,
        r#"{"after_product_id":"0","limit":1}"#,
        r#"{"after_product_id":"9223372036854775808","limit":1}"#,
    ] {
        assert!(matches!(
            registry.call(
                staff(access, session),
                "catalog.list_products",
                args,
                snapshot,
                |_| panic!("invalid page")
            ),
            Err(McpError::InvalidArguments)
        ));
    }
    let other = CatalogSnapshot {
        store: snapshot.store + 1,
        ..Default::default()
    };
    assert!(matches!(
        registry.call(
            staff(access, session),
            "catalog.get_variant",
            r#"{"variant_id":11}"#,
            &other,
            |_| panic!("wrong store")
        ),
        Err(McpError::Denied(_))
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn choice_replacement_is_bound_to_review() {
    use baskrel_catalog_postgres::mcp::get_variant_choices;
    let store = 842_101;
    let mut db = connect().await;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, admin, viewer, none, editor) = setup_access(store);
    let definition = json!({
        "attributes": [
            {"key":"size","values":["S","M","XL"],"default":"S","global":false},
            {"key":"colour","values":["red","blue"],"default":null,"global":false}
        ],
        "variants": [
            {"variant_id":4101,"values":{}},
            {"variant_id":4102,"values":{"colour":"red","size":"XL"}}
        ]
    });
    let choices = VariantChoices {
        product_id: 41,
        attributes: serde_json::from_value(definition["attributes"].clone()).unwrap(),
        variants: serde_json::from_value(definition["variants"].clone()).unwrap(),
    };
    let stored = seed_choices(&mut db, store, &choices).await;
    let snapshot = CatalogSnapshot {
        store,
        variant_choices: Some(stored),
        ..Default::default()
    };
    let get = "catalog.get_variant_choices";
    let id = r#"{"product_id":41}"#;
    assert!(matches!(
        registry.begin(staff(&mut access, none), get, id),
        Err(McpError::UnknownTool)
    ));
    let mut tx = db.begin().await.unwrap();
    let denied = registry
        .begin(staff(&mut access, viewer), get, id)
        .unwrap()
        .complete_async(100, &snapshot, async |permit| {
            get_variant_choices(&mut tx, permit, |_, _| false).await
        })
        .await;
    assert!(matches!(denied, Err(McpError::Unavailable)));
    tx.rollback().await.unwrap();

    let mut tx = db.begin().await.unwrap();
    let call = registry.begin(staff(&mut access, viewer), get, id).unwrap();
    let tool = tools().into_iter().find(|t| t.name == get).unwrap();
    let read = (tool.prepare)(&snapshot, call.arguments()).unwrap();
    assert_eq!(read.target(), 41);
    assert_eq!(read.permission(), CatalogPermission::Read);
    let reply = call
        .complete_async(100, &snapshot, async |permit| {
            get_variant_choices(&mut tx, permit, |actor, definition| {
                actor.person == 2 && definition == &choices
            })
            .await
        })
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let projected = &reply.result()["structuredContent"];
    assert_eq!(projected["product_id"], 41);
    assert_eq!(projected["revision"], 1);
    let decode = |key: &str| {
        assert_eq!(projected[key]["untrusted"], true);
        serde_json::from_str::<serde_json::Value>(projected[key]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(decode("choices_json"), definition);
    let groups = decode("groups_json");
    assert_eq!(groups["4102"], json!([{"colour":["red"],"size":["XL"]}]));
    let shared = |colour: &str, size: &str| {
        groups["4101"].as_array().unwrap().iter().any(|g| {
            g["colour"].as_array().unwrap().contains(&json!(colour))
                && g["size"].as_array().unwrap().contains(&json!(size))
        })
    };
    assert!(shared("red", "S"));
    assert!(shared("red", "M"));
    assert!(shared("blue", "XL"));
    assert!(!shared("red", "XL"));
    assert!(projected.get("stock").is_none());
    assert!(projected.get("updated_by").is_none());

    let replace_tool = "catalog.replace_variant_choices";
    let mut replacement = definition.clone();
    replacement["attributes"][0]["default"] = json!("M");
    let args =
        json!({"product_id":41,"expected_revision":"1","choices_json":replacement.to_string()})
            .to_string();
    for session in [viewer, editor] {
        assert!(matches!(
            registry.begin(staff(&mut access, session), replace_tool, &args),
            Err(McpError::UnknownTool)
        ));
    }
    let raw = replacement.to_string();
    for malformed in [
        raw.replace(
            r#""colour":"red""#,
            r#""colour":"blue","colo\u0075r":"red""#,
        ),
        raw.replace(r#""key":"size""#, r#""key":"size","stock":2"#),
        raw.replace(r#""variant_id":4101"#, r#""variant_id":4101,"sku":"NEW""#),
        raw.replace(r#""variant_id":4101"#, r#""variant_id":4102"#),
    ] {
        let invalid = json!({"product_id":41,"expected_revision":"1","choices_json":malformed});
        assert!(
            matches!(
                registry.call(
                    staff(&mut access, admin),
                    replace_tool,
                    &invalid.to_string(),
                    &snapshot,
                    |_| panic!("invalid input")
                ),
                Err(McpError::InvalidArguments)
            ),
            "{invalid}"
        );
    }
    let pending = registry
        .call(
            staff(&mut access, admin),
            replace_tool,
            &args,
            &snapshot,
            |_| panic!("must confirm"),
        )
        .unwrap();
    let challenge = pending.challenge().unwrap();
    let mut proposed = choices.clone();
    proposed.attributes[0].default = Some("M".into());
    let replace = CatalogCommand {
        store,
        action: CatalogAction::ReplaceVariantChoices {
            choices: proposed,
            expected_revision: Some(1),
        },
    };
    assert_eq!(replace.target(), 41);
    assert_eq!(replace.permission().protection(), Protection::Confirm);
    assert!(access.authorize(admin, 100, replace.clone()).is_err());
    let request = Request::Perform(replace.clone());
    assert!(
        access
            .review_for_approval(editor, 100, challenge, &request)
            .is_err()
    );
    let proof = access
        .review_for_approval(admin, 100, challenge, &request)
        .unwrap()
        .into_challenge();
    let mut changed = replace.clone();
    let CatalogAction::ReplaceVariantChoices { choices, .. } = &mut changed.action else {
        unreachable!()
    };
    choices.variants[1]
        .values
        .insert("colour".into(), "blue".into());
    assert!(
        access
            .confirm(admin, 100, challenge, &proof, Request::Perform(changed))
            .is_err()
    );
    let other_store = CatalogCommand {
        store: store + 1,
        ..replace
    };
    assert!(
        access
            .confirm(admin, 100, challenge, &proof, Request::Perform(other_store))
            .is_err()
    );
    let Outcome::Permit(permit) = access
        .confirm(admin, 100, challenge, &proof, request)
        .unwrap()
    else {
        panic!("missing permit")
    };
    let (who, cmd) = permit.into_parts();
    let CatalogAction::ReplaceVariantChoices {
        choices,
        expected_revision,
    } = cmd.action
    else {
        panic!("wrong action")
    };
    let saved = transaction(&mut db, async |tx| {
        upsert_variant_choices(tx, cmd.store, &choices, expected_revision, who.person, 2000).await
    })
    .await
    .unwrap();
    assert_eq!(saved.revision, 2);
    assert_eq!(saved.choices.attributes[0].default.as_deref(), Some("M"));
    let current = CatalogSnapshot {
        variant_choices: Some(saved),
        ..snapshot
    };
    assert!(matches!(
        registry.call(
            staff(&mut access, admin),
            replace_tool,
            &args,
            &current,
            |_| panic!("stale revision")
        ),
        Err(McpError::InvalidArguments)
    ));

    // A direct adapter write can exceed the staff tool's output budget.
    let mut large = current.variant_choices.as_ref().unwrap().choices.clone();
    for axis in 0..3 {
        large.attributes.push(baskrel_catalog_postgres::Attribute {
            key: format!("extra{axis}"),
            values: (0..128).map(|n| format!("{n:0100}")).collect(),
            default: None,
            global: false,
        });
    }
    let mut tx = db.begin().await.unwrap();
    upsert_variant_choices(&mut tx, store, &large, Some(2), 1, 3000)
        .await
        .unwrap();
    let oversized = registry
        .begin(staff(&mut access, viewer), get, id)
        .unwrap()
        .complete_async(100, &current, async |permit| {
            get_variant_choices(&mut tx, permit, |_, _| true).await
        })
        .await;
    assert!(matches!(oversized, Err(McpError::Unavailable)));
    tx.rollback().await.unwrap();
}

async fn seed_choices(
    db: &mut PgConnection,
    store: u64,
    choices: &VariantChoices,
) -> baskrel_catalog_postgres::StoredVariantChoices {
    use baskrel_catalog_postgres::{ProductInput, ProductStatus, VariantInput, VariantStatus};
    let mut tx = db.begin().await.unwrap();
    let product = ProductInput {
        product_id: 41,
        slug: "shirt".into(),
        title: "Shirt".into(),
        description: String::new(),
        short_description: String::new(),
        purchase_note: String::new(),
        status: ProductStatus::Published,
        tax_class: "standard".into(),
    };
    upsert_product(&mut tx, store, &product, None, 1, 1000)
        .await
        .unwrap();
    for (variant_id, sku) in [(4101, "SHIRT"), (4102, "SHIRT-RED-XL")] {
        let variant = VariantInput {
            variant_id,
            product_id: 41,
            sku: sku.into(),
            description: String::new(),
            currency: *b"CAD",
            regular_price_minor: 1200,
            sale_price_minor: None,
            shipping_class: "parcel".into(),
            selling_unit: "shirt".into(),
            step_thousandths: 1000,
            pieces_per_unit: 1,
            min_thousandths: 1000,
            max_thousandths: None,
            status: VariantStatus::Active,
        };
        upsert_variant(&mut tx, store, &variant, None, 1, 1000)
            .await
            .unwrap();
    }
    let stored = upsert_variant_choices(&mut tx, store, choices, None, 1, 1000)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    stored
}
