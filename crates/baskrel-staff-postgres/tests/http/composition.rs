use super::{
    ask::{question, rejected, state},
    *,
};
use baskrel_access::{Policy, Tier};
use baskrel_catalog_postgres::{self as catalog, mcp::CatalogPermission::*};
use baskrel_coupons_postgres::mcp::CouponPermission::*;
use baskrel_inventory_postgres::mcp::InventoryPermission::ReadStock;
use std::cell::Cell;

use staff::{Grant, Scope, StaffCommand, Store};

async fn shop(
    store: u64,
    policy: Policy,
) -> (Db, String, SoftPasskey, baskrel_staff_postgres::Current) {
    let (mut db, mut device) = setup(store).await;
    let gateway = gateway(store);
    let signed = sign_in(&mut db, &mut device, &gateway).await;
    let token = pair(&mut db, &gateway, &signed).await["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    catalog::migrate(&mut db).await.unwrap();
    baskrel_inventory_postgres::migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let grants = [
        Grant::Catalog(Browse),
        Grant::Catalog(Read),
        Grant::Catalog(ArchiveProduct),
        Grant::Inventory(ReadStock),
    ];
    sqlx::query("UPDATE baskrel_access.profiles SET grants=$2 WHERE store=$1")
        .bind(store as i64)
        .bind(grants.map(|g| i64::from(g.code())).as_slice())
        .execute(&mut *tx)
        .await
        .unwrap();
    pg::policy::adopt(&mut tx, store, &policy).await.unwrap();
    for (product_id, title, parent) in [
        (1, "Green tea", 1),
        (2, "Private product", 2),
        (3, "Black tea", 1),
    ] {
        catalog::upsert_product(
            &mut tx,
            store,
            &catalog::ProductInput {
                product_id,
                slug: format!("tea-{product_id}"),
                title: title.into(),
                description: String::new(),
                short_description: String::new(),
                purchase_note: "private".into(),
                status: catalog::ProductStatus::Published,
                tax_class: "standard".into(),
            },
            None,
            7,
            NOW,
        )
        .await
        .unwrap();
        catalog::upsert_variant(
            &mut tx,
            store,
            &catalog::VariantInput {
                variant_id: product_id * 10,
                product_id: parent,
                sku: format!("sku-{product_id}"),
                description: String::new(),
                currency: *b"CAD",
                regular_price_minor: 1234,
                sale_price_minor: None,
                shipping_class: "parcel".into(),
                selling_unit: "box".into(),
                step_thousandths: 1000,
                pieces_per_unit: 12,
                min_thousandths: 1000,
                max_thousandths: None,
                status: catalog::VariantStatus::Active,
            },
            None,
            7,
            NOW,
        )
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO baskrel_inventory.balances(location_id,variant_id,on_hand,blocked_channels)
        VALUES ($1,10,1650,ARRAY['web']),($1,20,2000,'{}'),($1+1,10,3000,'{}')",
    )
    .bind(store as i64 * 100)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    (db, token, device, signed.session.into())
}

fn scope(actor: Actor, store: u64) -> Option<Scope> {
    (actor.store == store && actor.person == 7 && actor.profile == LIMITED).then(|| Scope {
        products: [1].into(),
        channels: [(store as i64 * 100, "web".into())].into(),
    })
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn grouped_replace_is_confirmed_once_and_exact_retry_recovers_receipt() {
    let store = 891;
    let (mut db, token, mut device, current) = shop(store, staff::adopt(1, &[]).unwrap()).await;
    sqlx::query("CREATE SCHEMA staff_grouped_replace_test")
        .execute(&mut db)
        .await
        .unwrap();
    sqlx::query("SET search_path = staff_grouped_replace_test, public")
        .execute(&mut db)
        .await
        .unwrap();
    staff::install_private_inputs(&mut db).await.unwrap();
    sqlx::query("UPDATE baskrel_access.profiles SET grants=array_append(grants,$2) WHERE store=$1 AND profile=8")
        .bind(store as i64)
        .bind(i64::from(Grant::Catalog(ReplaceGrouped).code()))
        .execute(&mut db).await.unwrap();
    sqlx::query("UPDATE baskrel_access.profiles SET grants=array_append(grants,$2) WHERE store=$1 AND profile=8")
        .bind(store as i64)
        .bind(i64::from(Grant::Catalog(DeactivateBundle).code()))
        .execute(&mut db).await.unwrap();
    let original = json!({
        "parent_variant_id":10, "min_slots":1, "max_slots":1,
        "pricing":"Dynamic", "return_policy":"WholeLine",
        "groups":[{"id":1,"min_slots":1,"max_slots":1,"choices":[
            {"variant_id":30,"max_count":1,"target":{"Physical":{
                "location_id":1,"stock_variant_id":30,"quantity_thousandths":1000
            }}}
        ]}]
    });
    let definition = serde_json::from_value(original.clone()).unwrap();
    let mut tx = db.begin().await.unwrap();
    catalog::upsert_grouped(&mut tx, store, &definition, true, None, 7, NOW)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut updated = original.clone();
    updated["return_policy"] = json!("Component");
    let gateway = configured::<StaffCommand>(store, || NOW);
    let tools = staff::registry().unwrap();
    let allowed = Cell::new(true);
    let original_location = Cell::new(true);
    let resolve = |actor| {
        if allowed.get() {
            scope(actor, store).map(|mut scope| {
                if original_location.get() {
                    scope.channels.insert(1, "web".into());
                }
                scope.channels.insert(2, "web".into());
                scope
            })
        } else {
            None
        }
    };
    let mut host = Store::new(&resolve, &[5; 32]);
    let args = json!({
        "definition_json": serde_json::to_string(&updated).unwrap(),
        "expected_revision": "1", "preview": false, "request_key": "grouped-1"
    });
    let call =
        |arguments: Value, id| question(&token, "catalog.replace_grouped", arguments, id, None);
    let pending = body(
        &gateway
            .mcp_with_policy(&mut db, call(args.clone(), 1), &tools, &mut host)
            .await,
    );
    assert_eq!(
        pending["result"]["structuredContent"]["status"], "approval_required",
        "{pending}"
    );
    let (_, private) = host.review.take().unwrap();
    let reviewer = baskrel_staff_postgres::Reviewer {
        current,
        binding: browser().binding,
        reference: &private,
    };
    let prompt = gateway
        .start_approval(&mut db, reviewer, &tools, &mut host)
        .await
        .unwrap();
    let proof = assertion(&mut device, prompt.options);
    gateway
        .approve(
            &mut db,
            reviewer,
            prompt.reference,
            &proof,
            &tools,
            &mut host,
        )
        .await
        .unwrap();
    let first = body(
        &gateway
            .mcp_with_policy(&mut db, call(args.clone(), 2), &tools, &mut host)
            .await,
    );
    assert_eq!(
        first["result"]["structuredContent"]["status"], "committed",
        "{first}"
    );
    let retry = body(
        &gateway
            .mcp_with_policy(&mut db, call(args.clone(), 3), &tools, &mut host)
            .await,
    );
    assert_eq!(
        retry["result"]["structuredContent"],
        first["result"]["structuredContent"]
    );
    let mut different = args.clone();
    different["definition_json"] = json!(serde_json::to_string(&original).unwrap());
    rejected(&body(
        &gateway
            .mcp_with_policy(&mut db, call(different, 4), &tools, &mut host)
            .await,
    ));
    let mut tx = db.begin().await.unwrap();
    let saved = catalog::load_grouped(&mut tx, store, 10)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.revision, 2);
    assert_eq!(serde_json::to_value(saved.definition).unwrap(), updated);
    tx.rollback().await.unwrap();
    let read = || {
        question(
            &token,
            "catalog.get_grouped",
            json!({"parent_variant_id":10}),
            5,
            None,
        )
    };
    let visible = body(
        &gateway
            .mcp_with_policy(&mut db, read(), &tools, &mut host)
            .await,
    );
    assert_eq!(
        visible["result"]["structuredContent"]["active"], true,
        "{visible}"
    );
    let pause_args = json!({"parent_variant_id":10,"expected_revision":"2","preview":false,"request_key":"pause-1"});
    let pause = |id| {
        question(
            &token,
            "catalog.pause_grouped",
            pause_args.clone(),
            id,
            None,
        )
    };
    let pending = body(
        &gateway
            .mcp_with_policy(&mut db, pause(6), &tools, &mut host)
            .await,
    );
    assert_eq!(
        pending["result"]["structuredContent"]["status"], "approval_required",
        "{pending}"
    );
    let (_, private) = host.review.take().unwrap();
    let reviewer = baskrel_staff_postgres::Reviewer {
        current,
        binding: browser().binding,
        reference: &private,
    };
    let prompt = gateway
        .start_approval(&mut db, reviewer, &tools, &mut host)
        .await
        .unwrap();
    let proof = assertion(&mut device, prompt.options);
    gateway
        .approve(
            &mut db,
            reviewer,
            prompt.reference,
            &proof,
            &tools,
            &mut host,
        )
        .await
        .unwrap();
    let paused = body(
        &gateway
            .mcp_with_policy(&mut db, pause(7), &tools, &mut host)
            .await,
    );
    assert_eq!(
        paused["result"]["structuredContent"]["status"], "committed",
        "{paused}"
    );
    let visible = body(
        &gateway
            .mcp_with_policy(&mut db, read(), &tools, &mut host)
            .await,
    );
    assert_eq!(
        visible["result"]["structuredContent"]["active"], false,
        "{visible}"
    );
    let retry = body(
        &gateway
            .mcp_with_policy(&mut db, call(args.clone(), 8), &tools, &mut host)
            .await,
    );
    assert_eq!(
        retry["result"]["structuredContent"], first["result"]["structuredContent"],
        "{retry}"
    );
    let mut tx = db.begin().await.unwrap();
    let saved = catalog::load_grouped(&mut tx, store, 10)
        .await
        .unwrap()
        .unwrap();
    assert!(!saved.active);
    assert_eq!(saved.revision, 3);
    assert_eq!(serde_json::to_value(saved.definition).unwrap(), updated);
    tx.rollback().await.unwrap();
    let mut different = args.clone();
    different["definition_json"] = json!(serde_json::to_string(&original).unwrap());
    rejected(&body(
        &gateway
            .mcp_with_policy(&mut db, call(different, 9), &tools, &mut host)
            .await,
    ));
    sqlx::query("UPDATE baskrel_access.profiles SET grants=array_remove(grants,$2) WHERE store=$1 AND profile=8")
        .bind(store as i64).bind(i64::from(Grant::Catalog(ReplaceGrouped).code())).execute(&mut db).await.unwrap();
    rejected(&body(
        &gateway
            .mcp_with_policy(&mut db, call(args.clone(), 10), &tools, &mut host)
            .await,
    ));
    sqlx::query("UPDATE baskrel_access.profiles SET grants=array_append(grants,$2) WHERE store=$1 AND profile=8")
        .bind(store as i64).bind(i64::from(Grant::Catalog(ReplaceGrouped).code())).execute(&mut db).await.unwrap();
    allowed.set(false);
    rejected(&body(
        &gateway
            .mcp_with_policy(&mut db, call(args.clone(), 11), &tools, &mut host)
            .await,
    ));
    allowed.set(true);
    let mut later = updated.clone();
    later["groups"][0]["choices"][0]["target"]["Physical"]["location_id"] = json!(2);
    let later_definition = serde_json::from_value(later).unwrap();
    let mut tx = db.begin().await.unwrap();
    catalog::upsert_grouped(
        &mut tx,
        store,
        &later_definition,
        false,
        Some(3),
        7,
        NOW + 2,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    original_location.set(false);
    rejected(&body(
        &gateway
            .mcp_with_policy(&mut db, call(args.clone(), 12), &tools, &mut host)
            .await,
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn grouped_creation_binds_nested_revision_at_approval() {
    let store = 892;
    let (mut db, token, mut device, current) = shop(store, staff::adopt(1, &[]).unwrap()).await;
    sqlx::query("CREATE SCHEMA staff_grouped_create_test")
        .execute(&mut db)
        .await
        .unwrap();
    sqlx::query("SET search_path = staff_grouped_create_test, public")
        .execute(&mut db)
        .await
        .unwrap();
    staff::install_private_inputs(&mut db).await.unwrap();
    sqlx::query("UPDATE baskrel_access.profiles SET grants=array_append(grants,$2) WHERE store=$1 AND profile=8")
        .bind(store as i64).bind(i64::from(Grant::Catalog(ReplaceGrouped).code())).execute(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    catalog::upsert_variant(
        &mut tx,
        store,
        &catalog::VariantInput {
            variant_id: 40,
            product_id: 1,
            sku: "kit-part".into(),
            description: String::new(),
            currency: *b"CAD",
            regular_price_minor: 100,
            sale_price_minor: None,
            shipping_class: "parcel".into(),
            selling_unit: "unit".into(),
            step_thousandths: 1000,
            pieces_per_unit: 1,
            min_thousandths: 1000,
            max_thousandths: None,
            status: catalog::VariantStatus::Active,
        },
        None,
        7,
        NOW,
    )
    .await
    .unwrap();
    let child_json = json!({"parent_variant_id":30,"min_slots":1,"max_slots":1,"pricing":"Dynamic","return_policy":"WholeLine",
        "groups":[{"id":2,"min_slots":1,"max_slots":1,"choices":[{"variant_id":40,"max_count":1,
            "target":{"Physical":{"location_id":1,"stock_variant_id":40,"quantity_thousandths":1000}}}]}]});
    let child = serde_json::from_value(child_json.clone()).unwrap();
    catalog::upsert_grouped(&mut tx, store, &child, true, None, 7, NOW)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let parent = json!({"parent_variant_id":10,"min_slots":1,"max_slots":1,"pricing":"Dynamic","return_policy":"WholeLine",
        "groups":[{"id":1,"min_slots":1,"max_slots":1,"choices":[{"variant_id":30,"max_count":1,"target":"Grouped"}]}]});
    let gateway = configured::<StaffCommand>(store, || NOW);
    let tools = staff::registry().unwrap();
    let resolve = |actor| {
        scope(actor, store).map(|mut scope| {
            scope.channels.insert(1, "web".into());
            scope
        })
    };
    let mut host = Store::new(&resolve, &[5; 32]);
    let request = |definition: &Value, revision: &str, key: &str, id| {
        question(
            &token,
            "catalog.replace_grouped",
            json!({"definition_json":serde_json::to_string(definition).unwrap(),"expected_revision":revision,"preview":false,"request_key":key}),
            id,
            None,
        )
    };
    let mut hidden = parent.clone();
    hidden["groups"][0]["choices"][0]["target"] =
        json!({"Physical":{"location_id":1,"stock_variant_id":20,"quantity_thousandths":1000}});
    rejected(&body(
        &gateway
            .mcp_with_policy(
                &mut db,
                request(&hidden, "", "hidden-stock", 10),
                &tools,
                &mut host,
            )
            .await,
    ));
    hidden["groups"][0]["choices"][0]["target"] =
        json!({"Physical":{"location_id":99999,"stock_variant_id":40,"quantity_thousandths":1000}});
    rejected(&body(
        &gateway
            .mcp_with_policy(
                &mut db,
                request(&hidden, "", "hidden-location", 11),
                &tools,
                &mut host,
            )
            .await,
    ));
    let pending = body(
        &gateway
            .mcp_with_policy(
                &mut db,
                request(&parent, "", "nested-create", 1),
                &tools,
                &mut host,
            )
            .await,
    );
    assert_eq!(
        pending["result"]["structuredContent"]["status"], "approval_required",
        "{pending}"
    );
    let (_, private) = host.review.take().unwrap();
    let reviewer = baskrel_staff_postgres::Reviewer {
        current,
        binding: browser().binding,
        reference: &private,
    };
    let prompt = gateway
        .start_approval(&mut db, reviewer, &tools, &mut host)
        .await
        .unwrap();
    let proof = assertion(&mut device, prompt.options);
    gateway
        .approve(
            &mut db,
            reviewer,
            prompt.reference,
            &proof,
            &tools,
            &mut host,
        )
        .await
        .unwrap();
    let first = body(
        &gateway
            .mcp_with_policy(
                &mut db,
                request(&parent, "", "nested-create", 2),
                &tools,
                &mut host,
            )
            .await,
    );
    assert_eq!(
        first["result"]["structuredContent"]["status"], "committed",
        "{first}"
    );
    let mut tx = db.begin().await.unwrap();
    catalog::upsert_variant(
        &mut tx,
        store,
        &catalog::VariantInput {
            variant_id: 50,
            product_id: 1,
            sku: "second-kit".into(),
            description: String::new(),
            currency: *b"CAD",
            regular_price_minor: 100,
            sale_price_minor: None,
            shipping_class: "parcel".into(),
            selling_unit: "unit".into(),
            step_thousandths: 1000,
            pieces_per_unit: 1,
            min_thousandths: 1000,
            max_thousandths: None,
            status: catalog::VariantStatus::Active,
        },
        None,
        7,
        NOW,
    )
    .await
    .unwrap();
    let mut second_json = child_json.clone();
    second_json["parent_variant_id"] = json!(50);
    let second = serde_json::from_value(second_json).unwrap();
    catalog::upsert_grouped(&mut tx, store, &second, true, None, 7, NOW)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut changed = parent.clone();
    changed["return_policy"] = json!("Component");
    changed["groups"][0]["choices"][0]["variant_id"] = json!(50);
    let pending = body(
        &gateway
            .mcp_with_policy(
                &mut db,
                request(&changed, "1", "nested-change", 3),
                &tools,
                &mut host,
            )
            .await,
    );
    assert_eq!(
        pending["result"]["structuredContent"]["status"], "approval_required",
        "{pending}"
    );
    let (_, private) = host.review.take().unwrap();
    let reviewer = baskrel_staff_postgres::Reviewer {
        current,
        binding: browser().binding,
        reference: &private,
    };
    let prompt = gateway
        .start_approval(&mut db, reviewer, &tools, &mut host)
        .await
        .unwrap();
    let proof = assertion(&mut device, prompt.options);
    gateway
        .approve(
            &mut db,
            reviewer,
            prompt.reference,
            &proof,
            &tools,
            &mut host,
        )
        .await
        .unwrap();
    let committed = body(
        &gateway
            .mcp_with_policy(
                &mut db,
                request(&changed, "1", "nested-change", 4),
                &tools,
                &mut host,
            )
            .await,
    );
    assert_eq!(
        committed["result"]["structuredContent"]["status"], "committed",
        "{committed}"
    );
    let pending = body(
        &gateway
            .mcp_with_policy(
                &mut db,
                request(&parent, "2", "nested-stale", 5),
                &tools,
                &mut host,
            )
            .await,
    );
    assert_eq!(
        pending["result"]["structuredContent"]["status"], "approval_required",
        "{pending}"
    );
    let (_, private) = host.review.take().unwrap();
    let mut tx = db.begin().await.unwrap();
    catalog::upsert_grouped(&mut tx, store, &child, true, Some(1), 7, NOW + 1)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let reviewer = baskrel_staff_postgres::Reviewer {
        current,
        binding: browser().binding,
        reference: &private,
    };
    assert!(
        gateway
            .start_approval(&mut db, reviewer, &tools, &mut host)
            .await
            .is_err()
    );
    let mut tx = db.begin().await.unwrap();
    let saved = catalog::load_grouped(&mut tx, store, 10)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.revision, 2);
    assert_eq!(serde_json::to_value(saved.definition).unwrap(), changed);
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn one_profile_filters_catalogue_and_stock() {
    let store = 880;
    let (mut db, token, _, _) = shop(store, staff::adopt(1, &[]).unwrap()).await;
    let gateway = configured::<StaffCommand>(store, || NOW);
    let tools = staff::registry().unwrap();
    let loads = Cell::new(0);
    let resolve = |actor| {
        loads.set(loads.get() + 1);
        scope(actor, store)
    };
    let mut host = Store::new(&resolve, &[5; 32]);
    let inventory = "inventory.get_stock";
    let args = json!({"location_id":88000,"variant_id":10});
    let request = |name, args| question(&token, name, args, 1, None);
    let stock = body(
        &gateway
            .mcp_with_policy(&mut db, request(inventory, args.clone()), &tools, &mut host)
            .await,
    );
    assert_eq!(
        stock["result"]["structuredContent"]["available_thousandths"]["text"], "0",
        "{stock}"
    );
    assert_eq!(
        stock["result"]["structuredContent"]["on_hand_thousandths"]["text"],
        "1650"
    );
    for (name, args) in [
        (inventory, json!({"location_id":88001,"variant_id":10})),
        (inventory, json!({"location_id":88000,"variant_id":20})),
        ("catalog.get_variant", json!({"variant_id":20})),
        (
            "catalog.list_variants",
            json!({"product_id":2, "after_variant_id":"", "limit":50}),
        ),
        ("catalog.get_product", json!({"product_id":2})),
        (
            "catalog.list_products",
            json!({"limit":501,"after_product_id":""}),
        ),
    ] {
        rejected(&body(
            &gateway
                .mcp_with_policy(&mut db, request(name, args), &tools, &mut host)
                .await,
        ));
    }
    sqlx::query("UPDATE baskrel_access.profiles SET grants=array_remove(grants,$2) WHERE store=$1 AND profile=8")
        .bind(store as i64).bind(i64::from(Grant::Inventory(ReadStock).code())).execute(&mut db).await.unwrap();
    let before = loads.get();
    let listed = body(
        &gateway
            .mcp_with_policy(&mut db, rpc(&token, None), &tools, &mut host)
            .await,
    );
    let visible = |name| {
        listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == name)
    };
    assert!(visible("catalog.list_products") && !visible(inventory));
    let hidden = body(
        &gateway
            .mcp_with_policy(&mut db, request(inventory, args), &tools, &mut host)
            .await,
    );
    let unknown = body(
        &gateway
            .mcp_with_policy(
                &mut db,
                request("inventory.unknown", json!({})),
                &tools,
                &mut host,
            )
            .await,
    );
    rejected(&hidden);
    assert_eq!(hidden, unknown);
    assert_eq!(loads.get(), before);
    for (name, args, expected) in [
        (
            "catalog.list_products",
            json!({"after_product_id":"","limit":50}),
            "Green tea",
        ),
        ("catalog.get_product", json!({"product_id":1}), "Green tea"),
        ("catalog.get_variant", json!({"variant_id":10}), "sku-1"),
        (
            "catalog.list_variants",
            json!({"product_id":1, "after_variant_id":"", "limit":50}),
            "sku-1",
        ),
        (
            "catalog.list_categories",
            json!({"after_category_id":"", "limit":50}),
            "[]",
        ),
    ] {
        let result = body(
            &gateway
                .mcp_with_policy(&mut db, request(name, args), &tools, &mut host)
                .await,
        );
        let text = result["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains(expected) && !text.contains("Private") && !text.contains("private"),
            "{result}"
        );
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            result["result"]["structuredContent"]
        );
    }
}

#[test]
fn adoption_keeps_separate_grants_and_the_strongest_alias_tier() {
    let policy = staff::adopt(1, &[]).unwrap();
    for (regular, confirmed) in [
        (UpsertRule, ConfirmUpsertRule),
        (UpsertTierSchedule, ConfirmUpsertTierSchedule),
    ] {
        let (a, b) = (Grant::Coupons(regular), Grant::Coupons(confirmed));
        assert_ne!(a.code(), b.code());
        assert_eq!(a.effect(), b.effect());
        assert_eq!(policy.tier(&[a.effect()]), Ok(Tier::Passkey));
    }
    assert_eq!(Grant::from_code(u32::MAX), None);
    let grants = [Grant::Catalog(ArchiveProduct)].into();
    let tools = staff::registry().unwrap();
    assert!(
        tools
            .select(&grants, "catalog.archive_product", "{}")
            .is_err()
    );
    assert!(
        tools
            .permitted(&grants, "catalog.archive_product")
            .is_none()
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn archive_preview_needs_current_scope_and_an_independent_permit() {
    let store = 881;
    let (mut db, token, mut device, current) = shop(store, staff::adopt(1, &[]).unwrap()).await;
    let gateway = configured::<StaffCommand>(store, || NOW);
    let tools = staff::registry().unwrap();
    let allowed = Cell::new(true);
    let resolve = |actor| {
        if allowed.get() {
            scope(actor, store)
        } else {
            None
        }
    };
    let mut host = Store::new(&resolve, &[5; 32]);
    let archive = |revision: &str, preview, key, id| {
        question(
            &token,
            "catalog.archive_product",
            json!({"product_id":1,"expected_revision":revision,"preview":preview,"request_key":key}),
            id,
            None,
        )
    };
    let preview = body(
        &gateway
            .mcp_with_policy(&mut db, archive("1", true, "", 1), &tools, &mut host)
            .await,
    );
    assert_eq!(
        preview["result"]["structuredContent"]["archive"], true,
        "{preview}"
    );
    let revision = preview["result"]["structuredContent"]["revision"]["text"]
        .as_str()
        .unwrap();
    let archive = |preview, key, id| archive(revision, preview, key, id);
    rejected(&body(
        &gateway
            .mcp_with_policy(&mut db, archive(false, "", 2), &tools, &mut host)
            .await,
    ));
    let proposal = body(
        &gateway
            .mcp_with_policy(&mut db, archive(false, "archive-1", 3), &tools, &mut host)
            .await,
    );
    assert_eq!(
        proposal["result"]["structuredContent"]["status"], "approval_required",
        "{proposal}"
    );
    let terms: Vec<u8> =
        sqlx::query_scalar("SELECT terms FROM baskrel_access.pending WHERE store=$1")
            .bind(store as i64)
            .fetch_one(&mut db)
            .await
            .unwrap();
    let command = StaffCommand::decode(&terms).unwrap();
    assert_eq!(command.encode(), terms);
    assert!(!String::from_utf8_lossy(&terms).contains("private"));
    assert_eq!(command.permission(), Grant::Catalog(ArchiveProduct));
    let actor = Actor {
        store,
        person: 7,
        client: 12,
        profile: LIMITED,
    };
    let grants = [command.permission(), Grant::Catalog(Read)].into();
    assert!(command.in_scope(actor, &grants));
    assert!(!command.in_scope(
        Actor {
            store: 882,
            ..actor
        },
        &grants
    ));
    assert!(!command.in_scope(actor, &[command.permission()].into()));
    let swapped = String::from_utf8(terms.clone())
        .unwrap()
        .replace("Archive", "ArchivePreview");
    assert!(StaffCommand::decode(swapped.as_bytes()).is_none());
    let mut invalid = terms;
    invalid[0] = 255;
    assert!(StaffCommand::decode(&invalid).is_none());
    let (_, private) = host.review.take().unwrap();
    let reviewer = baskrel_staff_postgres::Reviewer {
        current,
        binding: browser().binding,
        reference: &private,
    };
    allowed.set(false);
    assert!(
        gateway
            .start_approval(&mut db, reviewer, &tools, &mut host)
            .await
            .is_err()
    );
    allowed.set(true);
    sqlx::query(
        "UPDATE baskrel_catalog.products SET status='hidden' WHERE store=$1 AND product_id=1",
    )
    .bind(store as i64)
    .execute(&mut db)
    .await
    .unwrap();
    assert!(
        gateway
            .start_approval(&mut db, reviewer, &tools, &mut host)
            .await
            .is_err()
    );
    sqlx::query(
        "UPDATE baskrel_catalog.products SET status='published' WHERE store=$1 AND product_id=1",
    )
    .bind(store as i64)
    .execute(&mut db)
    .await
    .unwrap();
    let prompt = gateway
        .start_approval(&mut db, reviewer, &tools, &mut host)
        .await
        .unwrap();
    let proof = assertion(&mut device, prompt.options);
    gateway
        .approve(
            &mut db,
            reviewer,
            prompt.reference,
            &proof,
            &tools,
            &mut host,
        )
        .await
        .unwrap();
    let retry = body(
        &gateway
            .mcp_with_policy(&mut db, archive(false, "archive-1", 4), &tools, &mut host)
            .await,
    );
    assert_eq!(
        retry["result"]["structuredContent"]["status"], "committed",
        "{retry}"
    );
    allowed.set(false);
    rejected(&body(
        &gateway
            .mcp_with_policy(&mut db, archive(false, "archive-1", 5), &tools, &mut host)
            .await,
    ));
    let mut tx = db.begin().await.unwrap();
    let product = catalog::load_product(&mut tx, store, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            product.status,
            product.revision,
            product.purchase_note.as_str()
        ),
        (catalog::ProductStatus::Archived, 2, "private")
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn routine_archive_requires_both_decisions_when_read_is_ask() {
    let store = 884;
    let policy = Policy::new(
        1,
        1,
        StaffCommand::catalogue().unwrap(),
        &[(Grant::Catalog(Read).effect(), Tier::Ask)],
    )
    .unwrap();
    let (mut db, token, _, _) = shop(store, policy).await;
    let gateway = configured::<StaffCommand>(store, || NOW);
    let tools = staff::registry().unwrap();
    let resolve = |actor| scope(actor, store);
    let mut host = Store::new(&resolve, &[5; 32]);
    let archive = |id, answer| {
        question(
            &token,
            "catalog.archive_product",
            json!({"product_id":1,"expected_revision":"1","preview":false,"request_key":"tea"}),
            id,
            answer,
        )
    };
    let read = body(
        &gateway
            .mcp_with_policy(&mut db, archive(1, None), &tools, &mut host)
            .await,
    );
    let write = body(
        &gateway
            .mcp_with_policy(
                &mut db,
                archive(2, Some((state(&read), true))),
                &tools,
                &mut host,
            )
            .await,
    );
    assert_ne!(state(&read), state(&write));
    let mut tx = db.begin().await.unwrap();
    let product = catalog::load_product(&mut tx, store, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(product.status, catalog::ProductStatus::Published);
    tx.commit().await.unwrap();
    let receipt = body(
        &gateway
            .mcp_with_policy(
                &mut db,
                archive(3, Some((state(&write), true))),
                &tools,
                &mut host,
            )
            .await,
    );
    assert_eq!(
        receipt["result"]["structuredContent"]["status"],
        "committed"
    );
    let retry = body(
        &gateway
            .mcp_with_policy(&mut db, archive(4, None), &tools, &mut host)
            .await,
    );
    assert_eq!(retry["result"], receipt["result"]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn browse_aliases_recheck_their_own_projected_rows_before_answering() {
    let store = 882;
    let policy = staff::adopt(1, &[(Grant::Catalog(Browse).effect(), Tier::Ask)]).unwrap();
    let (mut db, token, _, _) = shop(store, policy).await;
    let gateway = configured::<StaffCommand>(store, || NOW);
    let tools = staff::registry().unwrap();
    let resolve = |actor| scope(actor, store);
    let mut host = Store::new(&resolve, &[5; 32]);
    let variant = |id, answer| {
        question(
            &token,
            "catalog.get_variant",
            json!({"variant_id":10}),
            id,
            answer,
        )
    };
    let variants = |id, answer| {
        question(
            &token,
            "catalog.list_variants",
            json!({"product_id":1, "after_variant_id":"", "limit":50}),
            id,
            answer,
        )
    };
    let single = body(
        &gateway
            .mcp_with_policy(&mut db, variant(1, None), &tools, &mut host)
            .await,
    );
    let list = body(
        &gateway
            .mcp_with_policy(&mut db, variants(2, None), &tools, &mut host)
            .await,
    );
    let first = single["result"]["requestState"].as_str().unwrap();
    let second = list["result"]["requestState"].as_str().unwrap();
    assert!(!single.to_string().contains("sku-1") && !list.to_string().contains("sku-1"));
    let saved: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT terms FROM baskrel_access.pending WHERE store=$1")
            .bind(store as i64)
            .fetch_all(&mut db)
            .await
            .unwrap();
    assert_eq!(saved.len(), 2);
    for terms in saved {
        assert!(!String::from_utf8_lossy(&terms).contains("sku-1"));
        let command = StaffCommand::decode(&terms).unwrap();
        assert_eq!(
            command.policy_terms().unwrap().1,
            &[Grant::Catalog(Browse).effect()]
        );
    }
    rejected(&body(
        &gateway
            .mcp_with_policy(&mut db, variants(3, Some((first, true))), &tools, &mut host)
            .await,
    ));
    let approved = body(
        &gateway
            .mcp_with_policy(&mut db, variant(4, Some((first, true))), &tools, &mut host)
            .await,
    );
    assert!(
        approved["result"]["structuredContent"]
            .to_string()
            .contains("sku-1"),
        "{approved}"
    );
    sqlx::query(
        "UPDATE baskrel_catalog.variants SET sku='new-sku' WHERE store=$1 AND variant_id=10",
    )
    .bind(store as i64)
    .execute(&mut db)
    .await
    .unwrap();
    rejected(&body(
        &gateway
            .mcp_with_policy(
                &mut db,
                variants(5, Some((second, true))),
                &tools,
                &mut host,
            )
            .await,
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn catalogue_pages_skip_excluded_rows_before_limiting() {
    let store = 883;
    let (mut db, token, _, _) = shop(store, staff::adopt(1, &[]).unwrap()).await;
    let mut tx = db.begin().await.unwrap();
    for (term_id, taxonomy) in [(1, "category"), (2, "brand"), (3, "category")] {
        catalog::upsert_taxonomy_term(
            &mut tx,
            store,
            &catalog::TaxonomyTermInput {
                term_id,
                taxonomy: taxonomy.into(),
                slug: format!("term-{term_id}"),
                label: format!("Term {term_id}"),
            },
            None,
            7,
            NOW,
        )
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    let gateway = configured::<StaffCommand>(store, || NOW);
    let tools = staff::registry().unwrap();
    let resolve = |actor| {
        let mut scope = scope(actor, store)?;
        scope.products.insert(3);
        Some(scope)
    };
    let mut host = Store::new(&resolve, &[5; 32]);
    for (name, key, first, second) in [
        ("catalog.list_products", "product_id", "1", "3"),
        ("catalog.list_variants", "variant_id", "10", "30"),
        ("catalog.list_categories", "category_id", "1", "3"),
    ] {
        let request = |after: &str, limit| {
            let mut args = json!({format!("after_{key}"):after,"limit":limit});
            if key == "variant_id" {
                args["product_id"] = json!(1);
            }
            question(&token, name, args, 1, None)
        };
        for (after, limit, expected) in [
            ("", 1, vec![first]),
            (first, 1, vec![second]),
            (second, 1, vec![]),
            ("", 50, vec![first, second]),
        ] {
            let answer = body(
                &gateway
                    .mcp_with_policy(&mut db, request(after, limit), &tools, &mut host)
                    .await,
            );
            let text = answer["result"]["structuredContent"]["catalog_json"]["text"]
                .as_str()
                .unwrap_or_else(|| panic!("{name} {answer}"));
            let rows: Vec<Value> = serde_json::from_str(text).unwrap();
            let ids = rows
                .iter()
                .map(|row| row[key].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(ids, expected, "{name}");
        }
        for (after, limit) in [("", 51), ("-1", 1), ("0", 1)] {
            rejected(&body(
                &gateway
                    .mcp_with_policy(&mut db, request(after, limit), &tools, &mut host)
                    .await,
            ));
        }
    }
}
