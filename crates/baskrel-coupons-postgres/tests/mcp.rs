#![cfg(feature = "mcp")]

use baskrel_access::{
    Access, Actor, Challenge, Change, Outcome, Profile, Request, Session, Verifier,
};
use baskrel_coupons::usage::{CouponUsageRequest, CouponUsageStore, CouponUsageTransition};
use baskrel_coupons_postgres::mcp::{
    CouponAction, CouponCommand, CouponPermission, CouponSnapshot, tools,
};
use baskrel_coupons_postgres::{
    CleanupCandidate, Error as StoreError, PgCouponUsageStore, cleanup_expired_candidates,
    deactivate_rule_checked, load_expired_cleanup_snapshot, load_rule_by_code, load_rule_by_id,
    lock_and_verify_cleanup_candidates, migrate, upsert_rule, upsert_rule_checked,
    upsert_rule_unexhausted, upsert_tier_schedule,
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

type Directory = Access<CouponCommand, Device>;

fn actor(store: u64, person: u64, profile: Profile) -> Actor {
    Actor {
        store,
        person,
        client: 11,
        profile,
    }
}

fn staff(access: &mut Directory, session: Session) -> Staff<'_, CouponCommand, Device> {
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

#[test]
fn coupon_permission_is_exhaustive() {
    let classify = |perm: CouponPermission| match perm {
        CouponPermission::Lookup
        | CouponPermission::List
        | CouponPermission::UpsertRule
        | CouponPermission::UpsertTierSchedule => "routine",
        CouponPermission::ConfirmUpsertRule
        | CouponPermission::DeactivateRule
        | CouponPermission::ConfirmUpsertTierSchedule
        | CouponPermission::CleanupExpired => "confirm",
    };
    assert_eq!(classify(CouponPermission::Lookup), "routine");
    assert_eq!(classify(CouponPermission::ConfirmUpsertRule), "confirm");
    assert_eq!(
        classify(CouponPermission::ConfirmUpsertTierSchedule),
        "confirm"
    );
}

fn setup_access(store: u64) -> (Directory, Session, Session, Session) {
    let all_perms = [
        CouponPermission::Lookup,
        CouponPermission::List,
        CouponPermission::UpsertRule,
        CouponPermission::ConfirmUpsertRule,
        CouponPermission::DeactivateRule,
        CouponPermission::UpsertTierSchedule,
        CouponPermission::ConfirmUpsertTierSchedule,
        CouponPermission::CleanupExpired,
    ];
    let mut access = Access::bootstrap(store, 1, all_perms, 741, Device);
    let admin = access
        .sign_in(actor(store, 1, Profile::Admin), 100, 1_000)
        .unwrap();

    // Viewer profile: Lookup only.
    let create_viewer = Request::Manage(Change::Create(2, [CouponPermission::Lookup].into()));
    let c = access
        .propose(admin, 100, 500, create_viewer.clone())
        .unwrap();
    access.confirm(admin, 100, c, &c, create_viewer).unwrap();
    let assign_viewer = Request::Manage(Change::Assign(2, Profile::Staff(2)));
    let c = access
        .propose(admin, 100, 500, assign_viewer.clone())
        .unwrap();
    access.confirm(admin, 100, c, &c, assign_viewer).unwrap();
    let viewer = access
        .sign_in(actor(store, 2, Profile::Staff(2)), 100, 1_000)
        .unwrap();

    // Unauthorized profile: no coupon permissions.
    let create_none = Request::Manage(Change::Create(3, [].into()));
    let c = access
        .propose(admin, 100, 500, create_none.clone())
        .unwrap();
    access.confirm(admin, 100, c, &c, create_none).unwrap();
    let assign_none = Request::Manage(Change::Assign(3, Profile::Staff(3)));
    let c = access
        .propose(admin, 100, 500, assign_none.clone())
        .unwrap();
    access.confirm(admin, 100, c, &c, assign_none).unwrap();
    let none = access
        .sign_in(actor(store, 3, Profile::Staff(3)), 100, 1_000)
        .unwrap();

    (access, admin, viewer, none)
}

#[test]
fn list_requires_its_own_grant_and_a_valid_page_in_the_session_store() {
    let store = 741_211;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, admin, viewer, _) = setup_access(store);
    let args = r#"{"after_coupon_id":"","limit":10}"#;
    let mut snapshot = CouponSnapshot {
        store,
        ..Default::default()
    };
    assert!(matches!(
        registry.begin(staff(&mut access, viewer), "coupons.list", args),
        Err(McpError::UnknownTool)
    ));
    for invalid in [
        r#"{"after_coupon_id":"","limit":0}"#,
        r#"{"after_coupon_id":"","limit":501}"#,
        r#"{"after_coupon_id":"9223372036854775808","limit":1}"#,
    ] {
        let result = registry.call(
            staff(&mut access, admin),
            "coupons.list",
            invalid,
            &snapshot,
            |_| panic!("invalid page reached handler"),
        );
        assert!(matches!(result, Err(McpError::InvalidArguments)));
    }
    for (page, after_coupon_id) in [
        (args, None),
        (
            r#"{"after_coupon_id":"9007199254740993","limit":10}"#,
            Some(9_007_199_254_740_993),
        ),
    ] {
        registry
            .call(
                staff(&mut access, admin),
                "coupons.list",
                page,
                &snapshot,
                |permit| {
                    let (_, command) = permit.into_parts();
                    assert_eq!(command.store, store);
                    assert_eq!(
                        command.action,
                        CouponAction::List {
                            after_coupon_id,
                            limit: 10
                        }
                    );
                    Ok(Default::default())
                },
            )
            .unwrap();
    }
    snapshot.store += 1;
    let result = registry.call(
        staff(&mut access, admin),
        "coupons.list",
        args,
        &snapshot,
        |_| panic!("wrong store reached handler"),
    );
    assert!(matches!(result, Err(McpError::Denied(_))));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn mcp_discovery_upsert_confirm_and_denial_flows() {
    let mut db = connect().await;
    let store = 741_201;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, admin, viewer, none) = setup_access(store);

    // Grant discovery matches assigned permissions only.
    let admin_tools = registry.list(staff(&mut access, admin)).unwrap();
    assert_eq!(admin_tools["tools"].as_array().unwrap().len(), 8);
    let viewer_tools = registry.list(staff(&mut access, viewer)).unwrap();
    let viewer_names: Vec<&str> = viewer_tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(viewer_names, vec!["coupons.lookup"]);
    let none_tools = registry.list(staff(&mut access, none)).unwrap();
    assert!(none_tools["tools"].as_array().unwrap().is_empty());

    // Unauthorized profile cannot invoke upsert or lookup.
    let denied = registry.begin(
        staff(&mut access, none),
        "coupons.lookup",
        r#"{"code":"SAVE10"}"#,
    );
    assert!(matches!(denied, Err(McpError::UnknownTool)));

    let rule_json = json!({
        "id": 701,
        "currency": [67, 65, 68],
        "benefit": { "Percent": 1000 },
        "minimum": null,
        "maximum": null,
        "cap": null,
        "usage_limit": 1,
        "per_customer_limit": null,
        "item_limit": null,
        "expires_at": 100,
        "individual_use": false,
        "exclude_sale_items": false,
        "recipient_required": false,
        "first_order_only": false,
        "allowed_roles": [],
        "excluded_roles": [],
        "products": [],
        "excluded_products": [],
        "categories": [],
        "excluded_categories": []
    })
    .to_string();
    let upsert_args = json!({
        "code": "save10",
        "rule_json": rule_json,
        "active": true,
        "expected_revision": ""
    })
    .to_string();

    // Viewer cannot call upsert_rule.
    let viewer_upsert = registry.begin(
        staff(&mut access, viewer),
        "coupons.upsert_rule",
        &upsert_args,
    );
    assert!(matches!(viewer_upsert, Err(McpError::UnknownTool)));

    // Admin prepares and executes rule upsert (insert at rev 1) with trusted server_now_sec < expires_at.
    let empty_snapshot = CouponSnapshot {
        store,
        rule: None,
        active_usage_count: 0,
        tier_schedule: None,
        server_now_sec: 50,
        expired_unreferenced: Vec::new(),
    };
    let call = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_rule",
            &upsert_args,
        )
        .unwrap();
    let mut created_rule = None;
    let reply = call
        .complete_async(100, &empty_snapshot, async |permit| {
            let (who, cmd) = permit.into_parts();
            let CouponAction::UpsertRule {
                code,
                rule,
                active,
                expected_revision,
            } = cmd.action
            else {
                panic!("unexpected action");
            };
            let stored = transaction(&mut db, async |tx| {
                upsert_rule_unexhausted(
                    tx,
                    cmd.store,
                    &code,
                    &rule,
                    active,
                    expected_revision,
                    who.person,
                    1_000,
                )
                .await
            })
            .await
            .unwrap();
            created_rule = Some(stored.clone());
            Ok([("revision", Field::Integer(stored.revision as i64))].into())
        })
        .await
        .unwrap();
    assert_eq!(reply.result()["structuredContent"]["revision"], 1);
    let stored_rule = created_rule.unwrap();
    assert_eq!(stored_rule.code, "SAVE10");

    // Viewer can look up the created rule.
    let lookup_snapshot = CouponSnapshot {
        store,
        rule: Some(stored_rule.clone()),
        active_usage_count: 0,
        tier_schedule: None,
        server_now_sec: 50,
        expired_unreferenced: Vec::new(),
    };
    let lookup_reply = registry
        .call(
            staff(&mut access, viewer),
            "coupons.lookup",
            r#"{"code":"  save10 "}"#,
            &lookup_snapshot,
            |permit| {
                let (_, cmd) = permit.into_parts();
                let CouponAction::Lookup { coupon_id, .. } = cmd.action else {
                    panic!("unexpected action");
                };
                Ok([("coupon_id", Field::Integer(coupon_id.unwrap() as i64))].into())
            },
        )
        .unwrap();
    assert_eq!(lookup_reply.result()["structuredContent"]["coupon_id"], 701);

    // Stale expected_revision is rejected during prepare.
    let stale_args = json!({
        "code": "save10",
        "rule_json": rule_json,
        "active": true,
        "expected_revision": "2"
    })
    .to_string();
    let stale_res = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_rule",
            &stale_args,
        )
        .unwrap()
        .complete(100, &lookup_snapshot, |_| panic!("stale must not execute"));
    assert!(matches!(stale_res, Err(McpError::InvalidArguments)));

    // Tier schedule upsert via MCP.
    let schedule_json = json!({
        "id": 801,
        "revision": 1,
        "company_id": 50,
        "currency": [67, 65, 68],
        "priority": 10,
        "tiers": [
            { "minimum_minor": 0, "basis_points": 500 },
            { "minimum_minor": 5000, "basis_points": 1000 }
        ],
        "exclude_sale_items": false
    })
    .to_string();
    let tier_args = json!({
        "schedule_json": schedule_json,
        "active": true,
        "expected_revision": ""
    })
    .to_string();
    let mut stored_tier = None;
    let tier_reply = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_tier_schedule",
            &tier_args,
        )
        .unwrap()
        .complete_async(100, &empty_snapshot, async |permit| {
            let (who, cmd) = permit.into_parts();
            let CouponAction::UpsertTierSchedule {
                schedule,
                active,
                expected_revision,
            } = cmd.action
            else {
                panic!("unexpected action");
            };
            let stored = transaction(&mut db, async |tx| {
                upsert_tier_schedule(
                    tx,
                    cmd.store,
                    &schedule,
                    active,
                    expected_revision,
                    who.person,
                    1_500,
                )
                .await
            })
            .await
            .unwrap();
            stored_tier = Some(stored.clone());
            Ok([("revision", Field::Integer(stored.revision as i64))].into())
        })
        .await
        .unwrap();
    assert_eq!(tier_reply.result()["structuredContent"]["revision"], 1);
    let tier_snapshot = CouponSnapshot {
        store,
        rule: None,
        active_usage_count: 0,
        tier_schedule: stored_tier,
        server_now_sec: 0,
        expired_unreferenced: Vec::new(),
    };

    // Routine upsert_rule cannot deactivate an active rule (must use Confirm deactivate_rule).
    let deactivate_via_upsert = json!({
        "code": "save10",
        "rule_json": rule_json,
        "active": false,
        "expected_revision": "1"
    })
    .to_string();
    let deactivate_res = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_rule",
            &deactivate_via_upsert,
        )
        .unwrap()
        .complete(100, &lookup_snapshot, |_| {
            panic!("deactivation via upsert_rule must not execute")
        });
    assert!(matches!(deactivate_res, Err(McpError::InvalidArguments)));

    // Routine upsert_rule cannot reactivate an inactive rule.
    let mut inactive_rule_snapshot = lookup_snapshot.clone();
    inactive_rule_snapshot.rule.as_mut().unwrap().active = false;
    let reactivate_rule_res = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_rule",
            &json!({
                "code": "save10",
                "rule_json": rule_json,
                "active": true,
                "expected_revision": "1"
            })
            .to_string(),
        )
        .unwrap()
        .complete(100, &inactive_rule_snapshot, |_| {
            panic!("reactivation via upsert_rule must not execute")
        });
    assert!(matches!(
        reactivate_rule_res,
        Err(McpError::InvalidArguments)
    ));

    // Routine upsert_tier_schedule cannot deactivate, reactivate, set 100% bps, or reassign an active schedule's company.
    let deactivate_tier = json!({
        "schedule_json": schedule_json,
        "active": false,
        "expected_revision": "1"
    })
    .to_string();
    let deactivate_tier_res = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_tier_schedule",
            &deactivate_tier,
        )
        .unwrap()
        .complete(100, &tier_snapshot, |_| {
            panic!("deactivation via upsert_tier_schedule must not execute")
        });
    assert!(matches!(
        deactivate_tier_res,
        Err(McpError::InvalidArguments)
    ));

    let mut inactive_tier_snapshot = tier_snapshot.clone();
    inactive_tier_snapshot
        .tier_schedule
        .as_mut()
        .unwrap()
        .active = false;
    let reactivate_tier_res = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_tier_schedule",
            &json!({
                "schedule_json": schedule_json,
                "active": true,
                "expected_revision": "1"
            })
            .to_string(),
        )
        .unwrap()
        .complete(100, &inactive_tier_snapshot, |_| {
            panic!("reactivation via upsert_tier_schedule must not execute")
        });
    assert!(matches!(
        reactivate_tier_res,
        Err(McpError::InvalidArguments)
    ));

    let base_tier_val: serde_json::Value = serde_json::from_str(&schedule_json).unwrap();
    let mut full_rate_tier_new = base_tier_val.clone();
    full_rate_tier_new["id"] = json!(802);
    full_rate_tier_new["tiers"] = json!([{ "minimum_minor": 0, "basis_points": 10_000 }]);
    let mut full_rate_tier_update = base_tier_val.clone();
    full_rate_tier_update["tiers"] = json!([
        { "minimum_minor": 0, "basis_points": 500 },
        { "minimum_minor": 5000, "basis_points": 10_000 }
    ]);
    let mut reassigned_active_tier = base_tier_val.clone();
    reassigned_active_tier["company_id"] = json!(99);

    for (snapshot, expected_rev, active_flag, candidate) in [
        (&empty_snapshot, "", true, full_rate_tier_new.clone()),
        (&tier_snapshot, "1", true, full_rate_tier_update.clone()),
        (&tier_snapshot, "1", true, reassigned_active_tier.clone()),
    ] {
        let args = json!({
            "schedule_json": candidate.to_string(),
            "active": active_flag,
            "expected_revision": expected_rev
        })
        .to_string();
        let res = registry
            .begin(
                staff(&mut access, admin),
                "coupons.upsert_tier_schedule",
                &args,
            )
            .unwrap()
            .complete(100, snapshot, |_| {
                panic!("high-impact tier edit must not execute as Routine")
            });
        assert!(
            matches!(res, Err(McpError::InvalidArguments)),
            "expected rejection for tier {candidate}"
        );
    }

    // Reassigning an inactive schedule without reactivating it stays Routine.
    let reassigned_inactive_reply = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_tier_schedule",
            &json!({
                "schedule_json": reassigned_active_tier.to_string(),
                "active": false,
                "expected_revision": "1"
            })
            .to_string(),
        )
        .unwrap()
        .complete(100, &inactive_tier_snapshot, |_| {
            Ok([("ok", Field::Flag(true))].into())
        })
        .unwrap();
    assert_eq!(
        reassigned_inactive_reply.result()["structuredContent"]["ok"],
        true
    );

    // Confirm path allows full-rate tier schedule and active company reassignment.
    for (snapshot, expected_rev, active_flag, candidate, expected_id) in [
        (&empty_snapshot, "", true, full_rate_tier_new, 802_u64),
        (&tier_snapshot, "1", true, reassigned_active_tier, 801_u64),
        (
            &inactive_tier_snapshot,
            "1",
            true,
            base_tier_val.clone(),
            801_u64,
        ),
    ] {
        let args = json!({
            "schedule_json": candidate.to_string(),
            "active": active_flag,
            "expected_revision": expected_rev
        })
        .to_string();
        let confirm_reply = registry
            .begin(
                staff(&mut access, admin),
                "coupons.upsert_tier_schedule_confirmed",
                &args,
            )
            .unwrap()
            .complete(100, snapshot, |_| {
                panic!("Confirm tier upsert must not execute without confirmation")
            })
            .unwrap();
        let challenge = confirm_reply.challenge().expect("confirm challenge");
        let parsed_schedule = baskrel_coupons::tier::TierDiscountRule {
            id: expected_id,
            revision: candidate["revision"].as_u64().unwrap(),
            company_id: candidate["company_id"].as_u64().unwrap(),
            currency: *b"CAD",
            priority: candidate["priority"].as_i64().unwrap() as i32,
            tiers: candidate["tiers"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| {
                    baskrel_pricing::Tier::new(
                        t["minimum_minor"].as_i64().unwrap(),
                        t["basis_points"].as_u64().unwrap() as u16,
                    )
                })
                .collect(),
            exclude_sale_items: candidate["exclude_sale_items"].as_bool().unwrap(),
        };
        let req = Request::Perform(CouponCommand {
            store,
            action: CouponAction::ConfirmUpsertTierSchedule {
                schedule: parsed_schedule,
                active: active_flag,
                expected_revision: if expected_rev.is_empty() {
                    None
                } else {
                    Some(expected_rev.parse().unwrap())
                },
            },
        });
        let Outcome::Permit(permit) = access
            .confirm(admin, 100, challenge, &challenge, req)
            .unwrap()
        else {
            panic!("expected permit for ConfirmUpsertTierSchedule");
        };
        let (_, cmd) = permit.into_parts();
        assert!(matches!(
            cmd.action,
            CouponAction::ConfirmUpsertTierSchedule { .. }
        ));
    }

    // Routine upsert_rule rejects high-impact edits: 100% discount, unguarded FixedCart/FixedProduct, StoreCredit, removed/raised limits, extended/removed expiry.
    let mut base_rule_val: serde_json::Value = serde_json::from_str(&rule_json).unwrap();
    let mut hundred_pct = base_rule_val.clone();
    hundred_pct["benefit"] = json!({ "Percent": 10_000 });
    let mut hundred_new = hundred_pct.clone();
    hundred_new["id"] = json!(702);

    let mut fixed_cart_no_min = base_rule_val.clone();
    fixed_cart_no_min["id"] = json!(703);
    fixed_cart_no_min["benefit"] = json!({ "FixedCart": 500 });
    fixed_cart_no_min["minimum"] = json!(null);

    let mut fixed_cart_eq_min = fixed_cart_no_min.clone();
    fixed_cart_eq_min["minimum"] = json!(500);

    let mut fixed_cart_lt_min = fixed_cart_no_min.clone();
    fixed_cart_lt_min["minimum"] = json!(499);

    let mut fixed_cart_safe = fixed_cart_no_min.clone();
    fixed_cart_safe["minimum"] = json!(501);

    let mut fixed_product_no_min = base_rule_val.clone();
    fixed_product_no_min["id"] = json!(704);
    fixed_product_no_min["benefit"] = json!({ "FixedProduct": 200 });
    fixed_product_no_min["minimum"] = json!(null);
    fixed_product_no_min["cap"] = json!(1000);

    let mut fixed_product_no_cap = fixed_product_no_min.clone();
    fixed_product_no_cap["minimum"] = json!(500);
    fixed_product_no_cap["cap"] = json!(null);

    let mut fixed_product_eq_min = fixed_product_no_min.clone();
    fixed_product_eq_min["minimum"] = json!(500);
    fixed_product_eq_min["cap"] = json!(500);

    let mut fixed_product_gt_min = fixed_product_no_min.clone();
    fixed_product_gt_min["minimum"] = json!(500);
    fixed_product_gt_min["cap"] = json!(1000);

    let mut fixed_product_zero_min = fixed_product_no_min.clone();
    fixed_product_zero_min["minimum"] = json!(0);
    fixed_product_zero_min["cap"] = json!(100);

    let mut fixed_product_safe = fixed_product_no_min.clone();
    fixed_product_safe["minimum"] = json!(500);
    fixed_product_safe["cap"] = json!(499);

    let mut fixed_cart_zero_min = fixed_cart_no_min.clone();
    fixed_cart_zero_min["minimum"] = json!(0);

    let mut active_now_snapshot = lookup_snapshot.clone();
    active_now_snapshot.server_now_sec = 500;
    let mut past_expiry = base_rule_val.clone();
    past_expiry["expires_at"] = json!(500);
    let mut earlier_expiry = base_rule_val.clone();
    earlier_expiry["expires_at"] = json!(100);

    let mut all_zero_tier = base_tier_val.clone();
    all_zero_tier["tiers"] = json!([
        { "minimum_minor": 0, "basis_points": 0 },
        { "minimum_minor": 5000, "basis_points": 0 }
    ]);
    let all_zero_tier_res = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_tier_schedule",
            &json!({
                "schedule_json": all_zero_tier.to_string(),
                "active": true,
                "expected_revision": "1"
            })
            .to_string(),
        )
        .unwrap()
        .complete(100, &tier_snapshot, |_| {
            panic!("all-zero active tier schedule must not execute as Routine")
        });
    assert!(matches!(all_zero_tier_res, Err(McpError::InvalidArguments)));
    let all_zero_confirm_reply = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_tier_schedule_confirmed",
            &json!({
                "schedule_json": all_zero_tier.to_string(),
                "active": true,
                "expected_revision": "1"
            })
            .to_string(),
        )
        .unwrap()
        .complete(100, &tier_snapshot, |_| {
            panic!("ConfirmUpsertTierSchedule must return challenge")
        })
        .unwrap();
    assert!(all_zero_confirm_reply.challenge().is_some());

    let mut store_credit = base_rule_val.clone();
    store_credit["id"] = json!(705);
    store_credit["benefit"] = json!("StoreCredit");

    let mut no_usage_limit = base_rule_val.clone();
    no_usage_limit["usage_limit"] = json!(null);
    let mut raised_usage_limit = base_rule_val.clone();
    raised_usage_limit["usage_limit"] = json!(5);
    let mut extended_expiry = base_rule_val.clone();
    extended_expiry["expires_at"] = json!(200);
    let mut removed_expiry = base_rule_val.clone();
    removed_expiry["expires_at"] = json!(null);

    for (snapshot, expected_revision, candidate) in [
        (&empty_snapshot, "", hundred_new.clone()),
        (&lookup_snapshot, "1", hundred_pct),
        (&empty_snapshot, "", fixed_cart_no_min.clone()),
        (&empty_snapshot, "", fixed_cart_eq_min),
        (&empty_snapshot, "", fixed_cart_lt_min),
        (&empty_snapshot, "", fixed_cart_zero_min),
        (&empty_snapshot, "", fixed_product_no_min),
        (&empty_snapshot, "", fixed_product_no_cap),
        (&empty_snapshot, "", fixed_product_eq_min.clone()),
        (&empty_snapshot, "", fixed_product_gt_min),
        (&empty_snapshot, "", fixed_product_zero_min),
        (&empty_snapshot, "", store_credit.clone()),
        (&active_now_snapshot, "1", past_expiry.clone()),
        (&active_now_snapshot, "1", earlier_expiry),
        (&lookup_snapshot, "1", no_usage_limit),
        (&lookup_snapshot, "1", raised_usage_limit.clone()),
        (&lookup_snapshot, "1", extended_expiry),
        (&lookup_snapshot, "1", removed_expiry),
    ] {
        let args = json!({
            "code": "save10",
            "rule_json": candidate.to_string(),
            "active": true,
            "expected_revision": expected_revision
        })
        .to_string();
        let res = registry
            .begin(staff(&mut access, admin), "coupons.upsert_rule", &args)
            .unwrap()
            .complete(100, snapshot, |_| {
                panic!("high-impact edit must not execute as Routine")
            });
        assert!(
            matches!(res, Err(McpError::InvalidArguments)),
            "expected rejection for {candidate}"
        );
    }

    // Properly bounded FixedCart and FixedProduct rules remain Routine.
    for safe_rule in [fixed_cart_safe, fixed_product_safe] {
        let args = json!({
            "code": "safe",
            "rule_json": safe_rule.to_string(),
            "active": true,
            "expected_revision": ""
        })
        .to_string();
        let reply = registry
            .begin(staff(&mut access, admin), "coupons.upsert_rule", &args)
            .unwrap()
            .complete(100, &empty_snapshot, |_| {
                Ok([("ok", Field::Flag(true))].into())
            })
            .unwrap();
        assert_eq!(reply.result()["structuredContent"]["ok"], true);
    }

    // Confirm path allows high-impact rule creates, reactivations, and limit loosenings.
    let mut confirm_hundred_rule =
        baskrel_coupons::Rule::new(702, *b"CAD", baskrel_coupons::Benefit::Percent(10_000));
    confirm_hundred_rule.usage_limit = Some(1);
    confirm_hundred_rule.expires_at = Some(100);
    let confirm_rule_reply = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_rule_confirmed",
            &json!({
                "code": "comp100",
                "rule_json": hundred_new.to_string(),
                "active": true,
                "expected_revision": ""
            })
            .to_string(),
        )
        .unwrap()
        .complete(100, &empty_snapshot, |_| {
            panic!("ConfirmUpsertRule must not execute without confirmation")
        })
        .unwrap();
    let confirm_rule_challenge = confirm_rule_reply.challenge().expect("confirm challenge");
    let confirm_rule_req = Request::Perform(CouponCommand {
        store,
        action: CouponAction::ConfirmUpsertRule {
            code: "COMP100".into(),
            rule: Box::new(confirm_hundred_rule),
            active: true,
            expected_revision: None,
            expected_instance_id: None,
        },
    });
    let Outcome::Permit(confirm_rule_permit) = access
        .confirm(
            admin,
            100,
            confirm_rule_challenge,
            &confirm_rule_challenge,
            confirm_rule_req,
        )
        .unwrap()
    else {
        panic!("expected permit for ConfirmUpsertRule");
    };
    let (who, confirmed_cmd) = confirm_rule_permit.into_parts();
    let CouponAction::ConfirmUpsertRule {
        code,
        rule,
        active,
        expected_revision,
        expected_instance_id,
    } = confirmed_cmd.action
    else {
        panic!("unexpected action");
    };
    let persisted_100 = transaction(&mut db, async |tx| {
        upsert_rule_checked(
            tx,
            confirmed_cmd.store,
            &code,
            &rule,
            active,
            expected_revision,
            expected_instance_id,
            who.person,
            1_800,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(persisted_100.code, "COMP100");
    // Remove temporary 702 before cleanup test so cleanup sees exact expected candidate [701].
    sqlx::query("DELETE FROM baskrel_coupons.rules WHERE store = $1 AND coupon_id = 702")
        .bind(store as i64)
        .execute(&mut db)
        .await
        .unwrap();

    for (snapshot, expected_rev, active_flag, candidate) in [
        (&empty_snapshot, "", true, fixed_cart_no_min),
        (&empty_snapshot, "", true, fixed_product_eq_min),
        (&active_now_snapshot, "1", true, past_expiry),
        (&empty_snapshot, "", true, store_credit),
        (&inactive_rule_snapshot, "1", true, base_rule_val.clone()),
        (&lookup_snapshot, "1", true, raised_usage_limit),
    ] {
        let reply = registry
            .begin(
                staff(&mut access, admin),
                "coupons.upsert_rule_confirmed",
                &json!({
                    "code": "save10",
                    "rule_json": candidate.to_string(),
                    "active": active_flag,
                    "expected_revision": expected_rev
                })
                .to_string(),
            )
            .unwrap()
            .complete(100, snapshot, |_| {
                panic!("ConfirmUpsertRule must return challenge")
            })
            .unwrap();
        assert!(reply.challenge().is_some());
    }

    // Per-customer limit removal/raise is also rejected as high-impact.
    let mut pc_snapshot = lookup_snapshot.clone();
    pc_snapshot.rule.as_mut().unwrap().rule.per_customer_limit = Some(1);
    let mut raised_pc = base_rule_val.clone();
    raised_pc["per_customer_limit"] = json!(2);
    for candidate in [base_rule_val.clone(), raised_pc] {
        let args = json!({
            "code": "save10",
            "rule_json": candidate.to_string(),
            "active": true,
            "expected_revision": "1"
        })
        .to_string();
        let res = registry
            .begin(staff(&mut access, admin), "coupons.upsert_rule", &args)
            .unwrap()
            .complete(100, &pc_snapshot, |_| {
                panic!("per_customer_limit loosening must not execute as Routine")
            });
        assert!(matches!(res, Err(McpError::InvalidArguments)));
    }

    // Routine non-deactivating edit (tightening discount, keeping limits and expiry) succeeds.
    base_rule_val["benefit"] = json!({ "Percent": 500 });
    let routine_edit_args = json!({
        "code": "save10",
        "rule_json": base_rule_val.to_string(),
        "active": true,
        "expected_revision": "1"
    })
    .to_string();
    let routine_edit_reply = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_rule",
            &routine_edit_args,
        )
        .unwrap()
        .complete(100, &lookup_snapshot, |permit| {
            let (_, cmd) = permit.into_parts();
            assert!(matches!(cmd.action, CouponAction::UpsertRule { .. }));
            Ok([("ok", Field::Flag(true))].into())
        })
        .unwrap();
    assert_eq!(routine_edit_reply.result()["structuredContent"]["ok"], true);

    // Deactivation requires Confirm (returns pending approval challenge, does not execute).
    let deactivate_reply = registry
        .begin(
            staff(&mut access, admin),
            "coupons.deactivate_rule",
            r#"{"coupon_id":701,"expected_revision":"1"}"#,
        )
        .unwrap()
        .complete(100, &lookup_snapshot, |_| {
            panic!("Confirm operation must not run without confirmation")
        })
        .unwrap();
    let challenge = deactivate_reply.challenge().expect("confirm challenge");
    let req = Request::Perform(CouponCommand {
        store,
        action: CouponAction::DeactivateRule {
            coupon_id: 701,
            expected_revision: 1,
            expected_instance_id: stored_rule.instance_id,
        },
    });
    let Outcome::Permit(permit) = access
        .confirm(admin, 100, challenge, &challenge, req)
        .unwrap()
    else {
        panic!("expected permit");
    };
    let (_, cmd) = permit.into_parts();
    assert_eq!(
        cmd.action,
        CouponAction::DeactivateRule {
            coupon_id: 701,
            expected_revision: 1,
            expected_instance_id: stored_rule.instance_id,
        }
    );
    transaction(&mut db, async |tx| {
        deactivate_rule_checked(tx, store, 701, 1, stored_rule.instance_id, 1, 2_000).await
    })
    .await
    .unwrap();
    assert!(
        !transaction(&mut db, async |tx| load_rule_by_code(tx, store, "SAVE10")
            .await)
        .await
        .unwrap()
        .unwrap()
        .active
    );

    // Cleanup rejects caller-supplied now_sec and binds server clock + exact candidate IDs.
    let future_clock_err = registry.begin(
        staff(&mut access, admin),
        "coupons.cleanup_expired",
        r#"{"now_sec":"9999999999","limit":10}"#,
    );
    assert!(matches!(future_clock_err, Err(McpError::InvalidArguments)));

    // Insert an active single-use rule expiring in the future; it must never be deleted.
    let db_now_sec: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch from clock_timestamp()))::bigint")
            .fetch_one(&mut db)
            .await
            .unwrap();
    let mut active_rule =
        baskrel_coupons::Rule::new(799, *b"CAD", baskrel_coupons::Benefit::Percent(500));
    active_rule.usage_limit = Some(1);
    active_rule.expires_at = Some(db_now_sec + 86_400);
    transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "ACTIVE799", &active_rule, true, None, 1, 2_100).await
    })
    .await
    .unwrap();

    let cleanup_snap = transaction(&mut db, async |tx| {
        load_expired_cleanup_snapshot(tx, store, 10).await
    })
    .await
    .unwrap();
    let server_now_sec = cleanup_snap.server_now_sec;
    let saved_701 = transaction(&mut db, async |tx| load_rule_by_id(tx, store, 701).await)
        .await
        .unwrap()
        .unwrap();
    let saved_799 = transaction(&mut db, async |tx| load_rule_by_id(tx, store, 799).await)
        .await
        .unwrap()
        .unwrap();
    let cand_701 = CleanupCandidate {
        coupon_id: 701,
        instance_id: saved_701.instance_id,
        revision: 2,
    };
    let cand_799 = CleanupCandidate {
        coupon_id: 799,
        instance_id: saved_799.instance_id,
        revision: 1,
    };
    assert_eq!(cleanup_snap.candidates, vec![cand_701]);

    // Future cutoff is rejected by cleanup_expired_candidates as well.
    let bad_cutoff = transaction(&mut db, async |tx| {
        cleanup_expired_candidates(tx, store, db_now_sec + 86_400, &[cand_799]).await
    })
    .await;
    assert!(matches!(bad_cutoff, Err(StoreError::Invalid)));

    // Even if tampered to list active rule 799, cleanup_expired_candidates fails closed with Conflict.
    let tampered_err = transaction(&mut db, async |tx| {
        cleanup_expired_candidates(tx, store, server_now_sec, &[cand_799]).await
    })
    .await;
    assert!(matches!(tampered_err, Err(StoreError::Conflict)));

    // Duplicate or zero candidate triples are rejected as Invalid.
    let dup_err = transaction(&mut db, async |tx| {
        cleanup_expired_candidates(tx, store, server_now_sec, &[cand_701, cand_701]).await
    })
    .await;
    assert!(matches!(dup_err, Err(StoreError::Invalid)));
    let zero_inst_err = transaction(&mut db, async |tx| {
        cleanup_expired_candidates(
            tx,
            store,
            server_now_sec,
            &[CleanupCandidate {
                coupon_id: 701,
                instance_id: 0,
                revision: 2,
            }],
        )
        .await
    })
    .await;
    assert!(matches!(zero_inst_err, Err(StoreError::Invalid)));

    // If a reviewed candidate's revision or instance_id changed before execution, fail closed
    // with Conflict and delete nothing (including sibling candidates in the same batch).
    let mut sibling_expired =
        baskrel_coupons::Rule::new(708, *b"CAD", baskrel_coupons::Benefit::Percent(500));
    sibling_expired.usage_limit = Some(1);
    sibling_expired.expires_at = Some(100);
    let saved_708 = transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "EXP708", &sibling_expired, true, None, 1, 2_200).await
    })
    .await
    .unwrap();
    let cand_708 = CleanupCandidate {
        coupon_id: 708,
        instance_id: saved_708.instance_id,
        revision: 1,
    };
    let rev_conflict = transaction(&mut db, async |tx| {
        cleanup_expired_candidates(
            tx,
            store,
            server_now_sec,
            &[
                CleanupCandidate {
                    revision: 1,
                    ..cand_701
                },
                cand_708,
            ],
        )
        .await
    })
    .await;
    assert!(matches!(rev_conflict, Err(StoreError::Conflict)));
    assert!(
        transaction(&mut db, async |tx| load_rule_by_id(tx, store, 708).await)
            .await
            .unwrap()
            .is_some(),
        "savepoint rollback must preserve sibling candidate when any revision mismatches"
    );

    // Locked reconstruction via lock_and_verify_cleanup_candidates succeeds for exact triples
    // and rejects stale revision, stale instance_id, or unexpired rows before confirmation.
    let verified = transaction(&mut db, async |tx| {
        lock_and_verify_cleanup_candidates(tx, store, server_now_sec, &[cand_708, cand_701]).await
    })
    .await
    .unwrap();
    assert_eq!(verified, vec![cand_701, cand_708]);
    let stale_inst = transaction(&mut db, async |tx| {
        lock_and_verify_cleanup_candidates(
            tx,
            store,
            server_now_sec,
            &[CleanupCandidate {
                instance_id: cand_708.instance_id + 100,
                ..cand_708
            }],
        )
        .await
    })
    .await;
    assert!(matches!(stale_inst, Err(StoreError::Conflict)));

    sqlx::query("DELETE FROM baskrel_coupons.rules WHERE store = $1 AND coupon_id = 708")
        .bind(store as i64)
        .execute(&mut db)
        .await
        .unwrap();

    // prepare_cleanup rejects duplicate coupon_id or zero instance_id/revision in snapshot.
    let bad_cleanup_snapshot = CouponSnapshot {
        store,
        rule: None,
        active_usage_count: 0,
        tier_schedule: None,
        server_now_sec,
        expired_unreferenced: vec![
            cand_701,
            CleanupCandidate {
                revision: 3,
                ..cand_701
            },
        ],
    };
    let bad_snap_res = registry
        .begin(
            staff(&mut access, admin),
            "coupons.cleanup_expired",
            r#"{"limit":10}"#,
        )
        .unwrap()
        .complete(100, &bad_cleanup_snapshot, |_| {
            panic!("duplicate candidate IDs must fail")
        });
    assert!(matches!(bad_snap_res, Err(McpError::InvalidArguments)));

    let cleanup_snapshot = CouponSnapshot {
        store,
        rule: None,
        active_usage_count: 0,
        tier_schedule: None,
        server_now_sec,
        expired_unreferenced: cleanup_snap.candidates,
    };
    let cleanup_reply = registry
        .begin(
            staff(&mut access, admin),
            "coupons.cleanup_expired",
            r#"{"limit":10}"#,
        )
        .unwrap()
        .complete(100, &cleanup_snapshot, |_| {
            panic!("Confirm cleanup must not run without confirmation")
        })
        .unwrap();
    let cleanup_challenge = cleanup_reply.challenge().expect("confirm challenge");
    let expected_candidates = vec![cand_701];
    // N5 single-transaction contract: lock & verify -> confirm -> delete in ONE transaction.
    let report = transaction(&mut db, async |tx| {
        let verified =
            lock_and_verify_cleanup_candidates(tx, store, server_now_sec, &expected_candidates)
                .await?;
        let cleanup_req = Request::Perform(CouponCommand {
            store,
            action: CouponAction::CleanupExpired {
                cutoff_sec: server_now_sec,
                candidates: verified.clone(),
            },
        });
        let Outcome::Permit(cleanup_permit) = access
            .confirm(
                admin,
                100,
                cleanup_challenge,
                &cleanup_challenge,
                cleanup_req,
            )
            .unwrap()
        else {
            panic!("expected permit");
        };
        let (_, cleanup_cmd) = cleanup_permit.into_parts();
        let CouponAction::CleanupExpired {
            cutoff_sec,
            candidates,
        } = cleanup_cmd.action
        else {
            panic!("unexpected action");
        };
        assert_eq!(cutoff_sec, server_now_sec);
        assert_eq!(candidates, verified);
        cleanup_expired_candidates(tx, store, cutoff_sec, &verified).await
    })
    .await
    .unwrap();
    assert_eq!(report.deleted_ids, vec![701]);
    assert!(
        transaction(&mut db, async |tx| load_rule_by_id(tx, store, 799).await)
            .await
            .unwrap()
            .is_some()
    );
}

#[test]
fn c2_routine_upsert_rejects_zero_max_missing_clock_and_over_90_percent() {
    let store = 741_299;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, admin, _, _) = setup_access(store);

    let base_rule = json!({
        "id": 901,
        "currency": [67, 65, 68],
        "benefit": { "Percent": 1000 },
        "minimum": null,
        "maximum": null,
        "cap": null,
        "usage_limit": 1,
        "per_customer_limit": null,
        "item_limit": null,
        "expires_at": 100,
        "individual_use": false,
        "exclude_sale_items": false,
        "recipient_required": false,
        "first_order_only": false,
        "allowed_roles": [],
        "excluded_roles": [],
        "products": [],
        "excluded_products": [],
        "categories": [],
        "excluded_categories": []
    });
    let valid_snap = CouponSnapshot {
        store,
        rule: None,
        active_usage_count: 0,
        tier_schedule: None,
        server_now_sec: 50,
        expired_unreferenced: Vec::new(),
    };
    let zero_clock_snap = CouponSnapshot {
        server_now_sec: 0,
        ..valid_snap.clone()
    };
    let neg_clock_snap = CouponSnapshot {
        server_now_sec: -10,
        ..valid_snap.clone()
    };

    let mut zero_max = base_rule.clone();
    zero_max["maximum"] = json!(0);
    let mut pct_9500 = base_rule.clone();
    pct_9500["benefit"] = json!({ "Percent": 9_500 });
    let mut pct_9000 = base_rule.clone();
    pct_9000["benefit"] = json!({ "Percent": 9_000 });
    let mut no_expiry = base_rule.clone();
    no_expiry["expires_at"] = json!(null);

    // Rejected under Routine.
    for (snap, active, candidate) in [
        (&valid_snap, true, &zero_max),
        (&zero_clock_snap, true, &base_rule),
        (&neg_clock_snap, true, &base_rule),
        (&valid_snap, true, &pct_9500),
    ] {
        let res = registry
            .begin(
                staff(&mut access, admin),
                "coupons.upsert_rule",
                &json!({
                    "code": "c2check",
                    "rule_json": candidate.to_string(),
                    "active": active,
                    "expected_revision": ""
                })
                .to_string(),
            )
            .unwrap()
            .complete(100, snap, |_| panic!("C2 guard must reject Routine upsert"));
        assert!(
            matches!(res, Err(McpError::InvalidArguments)),
            "expected Routine rejection for active={active}, clock={}, rule={candidate}",
            snap.server_now_sec
        );
    }

    // Confirm path allows Percent(9_500) and active maximum: Some(0).
    for candidate in [&pct_9500, &zero_max] {
        let reply = registry
            .begin(
                staff(&mut access, admin),
                "coupons.upsert_rule_confirmed",
                &json!({
                    "code": "c2check",
                    "rule_json": candidate.to_string(),
                    "active": true,
                    "expected_revision": ""
                })
                .to_string(),
            )
            .unwrap()
            .complete(100, &valid_snap, |_| {
                panic!("ConfirmUpsertRule must return challenge")
            })
            .unwrap();
        assert!(reply.challenge().is_some());
    }

    // Allowed under Routine: Percent(9_000) with trusted clock, inactive zero-max/expiry, and active rule with no expiry when clock is 0.
    for (snap, active, candidate) in [
        (&valid_snap, true, &pct_9000),
        (&valid_snap, false, &zero_max),
        (&zero_clock_snap, false, &base_rule),
        (&zero_clock_snap, true, &no_expiry),
    ] {
        let reply = registry
            .begin(
                staff(&mut access, admin),
                "coupons.upsert_rule",
                &json!({
                    "code": "c2ok",
                    "rule_json": candidate.to_string(),
                    "active": active,
                    "expected_revision": ""
                })
                .to_string(),
            )
            .unwrap()
            .complete(100, snap, |_| Ok([("ok", Field::Flag(true))].into()))
            .unwrap();
        assert_eq!(reply.result()["structuredContent"]["ok"], true);
    }
}

#[test]
fn c2_routine_tier_rejects_over_90_percent() {
    let store = 741_301;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, admin, _, _) = setup_access(store);
    let snap = CouponSnapshot {
        store,
        rule: None,
        active_usage_count: 0,
        tier_schedule: None,
        server_now_sec: 50,
        expired_unreferenced: Vec::new(),
    };
    let make_tier = |bps: u16| {
        json!({
            "id": 910,
            "revision": 1,
            "company_id": 50,
            "currency": [67, 65, 68],
            "priority": 10,
            "tiers": [{ "minimum_minor": 0, "basis_points": bps }],
            "exclude_sale_items": false
        })
        .to_string()
    };

    for bps in [9_001_u16, 9_999] {
        let args = json!({
            "schedule_json": make_tier(bps),
            "active": true,
            "expected_revision": ""
        })
        .to_string();
        let res = registry
            .begin(
                staff(&mut access, admin),
                "coupons.upsert_tier_schedule",
                &args,
            )
            .unwrap()
            .complete(100, &snap, |_| {
                panic!("tier above 9_000 bps must not execute as Routine")
            });
        assert!(
            matches!(res, Err(McpError::InvalidArguments)),
            "expected Routine rejection for bps={bps}"
        );

        let confirm_reply = registry
            .begin(
                staff(&mut access, admin),
                "coupons.upsert_tier_schedule_confirmed",
                &args,
            )
            .unwrap()
            .complete(100, &snap, |_| {
                panic!("ConfirmUpsertTierSchedule must return challenge")
            })
            .unwrap();
        assert!(confirm_reply.challenge().is_some());
    }

    let ok_reply = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_tier_schedule",
            &json!({
                "schedule_json": make_tier(9_000),
                "active": true,
                "expected_revision": ""
            })
            .to_string(),
        )
        .unwrap()
        .complete(100, &snap, |_| Ok([("ok", Field::Flag(true))].into()))
        .unwrap();
    assert_eq!(ok_reply.result()["structuredContent"]["ok"], true);
}

#[test]
fn c2_routine_rule_rejects_contradictory_eligibility() {
    let store = 741_302;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, admin, _, _) = setup_access(store);
    let snap = CouponSnapshot {
        store,
        rule: None,
        active_usage_count: 0,
        tier_schedule: None,
        server_now_sec: 50,
        expired_unreferenced: Vec::new(),
    };
    let base_rule = json!({
        "id": 920,
        "currency": [67, 65, 68],
        "benefit": { "Percent": 1_000 },
        "minimum": null,
        "maximum": null,
        "cap": null,
        "usage_limit": 1,
        "per_customer_limit": null,
        "item_limit": null,
        "expires_at": 100,
        "individual_use": false,
        "exclude_sale_items": false,
        "recipient_required": false,
        "first_order_only": false,
        "allowed_roles": [],
        "excluded_roles": [],
        "products": [],
        "excluded_products": [],
        "categories": [],
        "excluded_categories": []
    });

    let mut prod_conflict = base_rule.clone();
    prod_conflict["products"] = json!([10, 20]);
    prod_conflict["excluded_products"] = json!([20, 10, 30]);

    let mut cat_conflict = base_rule.clone();
    cat_conflict["categories"] = json!([5, 6]);
    cat_conflict["excluded_categories"] = json!([6, 5]);

    let mut role_conflict = base_rule.clone();
    role_conflict["allowed_roles"] = json!(["vip", "wholesale"]);
    role_conflict["excluded_roles"] = json!(["wholesale", "vip"]);

    for candidate in [&prod_conflict, &cat_conflict, &role_conflict] {
        let active_args = json!({
            "code": "contra",
            "rule_json": candidate.to_string(),
            "active": true,
            "expected_revision": ""
        })
        .to_string();
        let res = registry
            .begin(
                staff(&mut access, admin),
                "coupons.upsert_rule",
                &active_args,
            )
            .unwrap()
            .complete(100, &snap, |_| {
                panic!("contradictory active rule must fail Routine")
            });
        assert!(
            matches!(res, Err(McpError::InvalidArguments)),
            "expected rejection for contradictory rule {candidate}"
        );

        let confirm_reply = registry
            .begin(
                staff(&mut access, admin),
                "coupons.upsert_rule_confirmed",
                &active_args,
            )
            .unwrap()
            .complete(100, &snap, |_| {
                panic!("ConfirmUpsertRule must return challenge")
            })
            .unwrap();
        assert!(confirm_reply.challenge().is_some());

        let inactive_reply = registry
            .begin(
                staff(&mut access, admin),
                "coupons.upsert_rule",
                &json!({
                    "code": "contra",
                    "rule_json": candidate.to_string(),
                    "active": false,
                    "expected_revision": ""
                })
                .to_string(),
            )
            .unwrap()
            .complete(100, &snap, |_| Ok([("ok", Field::Flag(true))].into()))
            .unwrap();
        assert_eq!(inactive_reply.result()["structuredContent"]["ok"], true);
    }

    // Partial overlap leaves at least one eligible product/category/role, so Routine succeeds.
    let mut partial = base_rule;
    partial["products"] = json!([10, 20]);
    partial["excluded_products"] = json!([10]);
    partial["categories"] = json!([5, 6]);
    partial["excluded_categories"] = json!([5]);
    partial["allowed_roles"] = json!(["vip", "retail"]);
    partial["excluded_roles"] = json!(["vip"]);
    let ok_reply = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_rule",
            &json!({
                "code": "partial",
                "rule_json": partial.to_string(),
                "active": true,
                "expected_revision": ""
            })
            .to_string(),
        )
        .unwrap()
        .complete(100, &snap, |_| Ok([("ok", Field::Flag(true))].into()))
        .unwrap();
    assert_eq!(ok_reply.result()["structuredContent"]["ok"], true);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn l4_confirmed_rule_mutations_reject_recreated_instance() {
    let mut db = connect().await;
    let store = 741_303;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, admin, _, _) = setup_access(store);

    let mut rule1 =
        baskrel_coupons::Rule::new(701, *b"CAD", baskrel_coupons::Benefit::Percent(1_000));
    rule1.usage_limit = Some(1);
    rule1.expires_at = Some(100);
    let inst1 = transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "INST701", &rule1, true, None, 1, 1_000).await
    })
    .await
    .unwrap();
    assert_eq!(inst1.revision, 1);

    let snap_inst1 = CouponSnapshot {
        store,
        rule: Some(inst1.clone()),
        active_usage_count: 0,
        tier_schedule: None,
        server_now_sec: 50,
        expired_unreferenced: Vec::new(),
    };

    // Confirm both DeactivateRule and ConfirmUpsertRule targeting (701, inst1, rev1).
    let deact_reply = registry
        .begin(
            staff(&mut access, admin),
            "coupons.deactivate_rule",
            r#"{"coupon_id":701,"expected_revision":"1"}"#,
        )
        .unwrap()
        .complete(100, &snap_inst1, |_| panic!("must require confirm"))
        .unwrap();
    let deact_chal = deact_reply.challenge().unwrap();
    let Outcome::Permit(deact_permit) = access
        .confirm(
            admin,
            100,
            deact_chal,
            &deact_chal,
            Request::Perform(CouponCommand {
                store,
                action: CouponAction::DeactivateRule {
                    coupon_id: 701,
                    expected_revision: 1,
                    expected_instance_id: inst1.instance_id,
                },
            }),
        )
        .unwrap()
    else {
        panic!("expected permit");
    };
    let (_, deact_cmd) = deact_permit.into_parts();
    let CouponAction::DeactivateRule {
        coupon_id: deact_id,
        expected_revision: deact_rev,
        expected_instance_id: deact_inst,
    } = deact_cmd.action
    else {
        panic!("unexpected action");
    };
    assert_eq!(deact_inst, inst1.instance_id);

    let mut rule1_updated = rule1.clone();
    rule1_updated.benefit = baskrel_coupons::Benefit::Percent(9_500);
    let upsert_json = json!({
        "id": 701,
        "currency": [67, 65, 68],
        "benefit": { "Percent": 9_500 },
        "minimum": null,
        "maximum": null,
        "cap": null,
        "usage_limit": 1,
        "per_customer_limit": null,
        "item_limit": null,
        "expires_at": 100,
        "individual_use": false,
        "exclude_sale_items": false,
        "recipient_required": false,
        "first_order_only": false,
        "allowed_roles": [],
        "excluded_roles": [],
        "products": [],
        "excluded_products": [],
        "categories": [],
        "excluded_categories": []
    })
    .to_string();
    let upsert_reply = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_rule_confirmed",
            &json!({
                "code": "INST701",
                "rule_json": upsert_json,
                "active": true,
                "expected_revision": "1"
            })
            .to_string(),
        )
        .unwrap()
        .complete(100, &snap_inst1, |_| panic!("must require confirm"))
        .unwrap();
    let upsert_chal = upsert_reply.challenge().unwrap();
    let Outcome::Permit(upsert_permit) = access
        .confirm(
            admin,
            100,
            upsert_chal,
            &upsert_chal,
            Request::Perform(CouponCommand {
                store,
                action: CouponAction::ConfirmUpsertRule {
                    code: "INST701".into(),
                    rule: Box::new(rule1_updated.clone()),
                    active: true,
                    expected_revision: Some(1),
                    expected_instance_id: Some(inst1.instance_id),
                },
            }),
        )
        .unwrap()
    else {
        panic!("expected permit");
    };
    let (_, upsert_cmd) = upsert_permit.into_parts();
    let CouponAction::ConfirmUpsertRule {
        code: up_code,
        rule: up_rule,
        active: up_active,
        expected_revision: up_rev,
        expected_instance_id: up_inst,
    } = upsert_cmd.action
    else {
        panic!("unexpected action");
    };
    assert_eq!(up_inst, Some(inst1.instance_id));

    // Delete (701, inst1, rev1) and recreate (701, inst2, rev1).
    sqlx::query("DELETE FROM baskrel_coupons.rules WHERE store = $1 AND coupon_id = 701")
        .bind(store as i64)
        .execute(&mut db)
        .await
        .unwrap();
    let inst2 = transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "INST701", &rule1, true, None, 1, 2_000).await
    })
    .await
    .unwrap();
    assert_eq!(inst2.revision, 1);
    assert_ne!(inst2.instance_id, inst1.instance_id);

    // Both confirmed mutations targeting inst1 must fail with Conflict.
    let deact_err = transaction(&mut db, async |tx| {
        deactivate_rule_checked(tx, store, deact_id, deact_rev, deact_inst, 1, 3_000).await
    })
    .await;
    assert!(matches!(deact_err, Err(StoreError::Conflict)));

    let upsert_err = transaction(&mut db, async |tx| {
        upsert_rule_checked(
            tx, store, &up_code, &up_rule, up_active, up_rev, up_inst, 1, 3_000,
        )
        .await
    })
    .await;
    assert!(matches!(upsert_err, Err(StoreError::Conflict)));

    // Replacement rule (701, inst2, rev1) survives untouched and active.
    let survivor = transaction(&mut db, async |tx| load_rule_by_id(tx, store, 701).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(survivor.instance_id, inst2.instance_id);
    assert_eq!(survivor.revision, 1);
    assert!(survivor.active);
    assert_eq!(
        survivor.rule.benefit,
        baskrel_coupons::Benefit::Percent(1_000)
    );

    // Mismatched expected_revision/expected_instance_id pairs fail Invalid.
    let invalid_pair = transaction(&mut db, async |tx| {
        upsert_rule_checked(
            tx,
            store,
            "INST701",
            &rule1_updated,
            true,
            Some(1),
            None,
            1,
            3_100,
        )
        .await
    })
    .await;
    assert!(matches!(invalid_pair, Err(StoreError::Invalid)));

    // Targeting inst2 succeeds cleanly.
    let updated = transaction(&mut db, async |tx| {
        upsert_rule_checked(
            tx,
            store,
            "INST701",
            &rule1_updated,
            true,
            Some(1),
            Some(inst2.instance_id),
            1,
            3_200,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(updated.instance_id, inst2.instance_id);
    assert_eq!(updated.revision, 2);
    let deactivated = transaction(&mut db, async |tx| {
        deactivate_rule_checked(tx, store, 701, 2, inst2.instance_id, 1, 3_300).await
    })
    .await
    .unwrap();
    assert!(!deactivated.active);
    assert_eq!(deactivated.revision, 3);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn routine_upsert_rejects_exhausting_usage_limit_edit() {
    let mut db = connect().await;
    let store = 741_304;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, admin, _, _) = setup_access(store);
    let usage = PgCouponUsageStore;

    let mut rule =
        baskrel_coupons::Rule::new(710, *b"CAD", baskrel_coupons::Benefit::Percent(1_000));
    rule.usage_limit = Some(100);
    rule.expires_at = Some(1_000);
    let created = transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "LIMIT100", &rule, true, None, 1, 1_000).await
    })
    .await
    .unwrap();
    assert_eq!(created.revision, 1);

    // Commit one redemption against coupon 710.
    transaction(&mut db, async |tx| {
        usage
            .reserve_usage(
                tx,
                &CouponUsageRequest {
                    store,
                    order_id: 910,
                    coupon_id: 710,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                    request_key: "lim-res-1".into(),
                    at_ms: 1_100,
                },
            )
            .await
            .map_err(StoreError::Usage)?;
        usage
            .commit_usage(
                tx,
                &CouponUsageTransition {
                    store,
                    order_id: 910,
                    coupon_id: 710,
                    request_key: "lim-com-1".into(),
                    at_ms: 1_200,
                },
            )
            .await
            .map_err(StoreError::Usage)
    })
    .await
    .unwrap();

    let rule_json = |usage_limit: u64, exclude_sale_items: bool| {
        json!({
            "id": 710,
            "currency": [67, 65, 68],
            "benefit": { "Percent": 1_000 },
            "minimum": null,
            "maximum": null,
            "cap": null,
            "usage_limit": usage_limit,
            "per_customer_limit": null,
            "item_limit": null,
            "expires_at": 1_000,
            "individual_use": false,
            "exclude_sale_items": exclude_sale_items,
            "recipient_required": false,
            "first_order_only": false,
            "allowed_roles": [],
            "excluded_roles": [],
            "products": [],
            "excluded_products": [],
            "categories": [],
            "excluded_categories": []
        })
        .to_string()
    };

    let fresh_snap = CouponSnapshot {
        store,
        rule: Some(created.clone()),
        active_usage_count: 1,
        tier_schedule: None,
        server_now_sec: 50,
        expired_unreferenced: Vec::new(),
    };
    let stale_snap = CouponSnapshot {
        active_usage_count: 0,
        ..fresh_snap.clone()
    };
    let exhaust_args = json!({
        "code": "LIMIT100",
        "rule_json": rule_json(1, false),
        "active": true,
        "expected_revision": "1"
    })
    .to_string();

    // (1a) Routine rejects usage_limit = 1 when active_usage_count = 1.
    let routine_err = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_rule",
            &exhaust_args,
        )
        .unwrap()
        .complete(100, &fresh_snap, |_| {
            panic!("exhausting Routine edit must be rejected")
        });
    assert!(matches!(routine_err, Err(McpError::InvalidArguments)));

    // Also rejects creating an active rule when snapshot reports active_usage_count >= usage_limit.
    let create_exhaust_err = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_rule",
            &json!({
                "code": "NEWEXHAUST",
                "rule_json": rule_json(1, false),
                "active": true,
                "expected_revision": ""
            })
            .to_string(),
        )
        .unwrap()
        .complete(
            100,
            &CouponSnapshot {
                store,
                rule: None,
                active_usage_count: 1,
                tier_schedule: None,
                server_now_sec: 50,
                expired_unreferenced: Vec::new(),
            },
            |_| panic!("exhausted active create must be rejected"),
        );
    assert!(matches!(
        create_exhaust_err,
        Err(McpError::InvalidArguments)
    ));

    // (1b) Even with a stale snapshot (active_usage_count = 0), upsert_rule_unexhausted rejects with Conflict.
    let stale_exec_err = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_rule",
            &exhaust_args,
        )
        .unwrap()
        .complete_async(100, &stale_snap, async |permit| {
            let (who, cmd) = permit.into_parts();
            let CouponAction::UpsertRule {
                code,
                rule,
                active,
                expected_revision,
            } = cmd.action
            else {
                panic!("unexpected action");
            };
            let res = transaction(&mut db, async |tx| {
                upsert_rule_unexhausted(
                    tx,
                    cmd.store,
                    &code,
                    &rule,
                    active,
                    expected_revision,
                    who.person,
                    1_500,
                )
                .await
            })
            .await;
            assert!(matches!(res, Err(StoreError::Conflict)));
            Err(McpError::InvalidArguments)
        })
        .await;
    assert!(matches!(stale_exec_err, Err(McpError::InvalidArguments)));

    // (2) Tightening usage_limit from 100 to 2 with 1 committed redemption succeeds under Routine and upsert_rule_unexhausted.
    let mut rev2_holder = None;
    let tighten_reply = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_rule",
            &json!({
                "code": "LIMIT100",
                "rule_json": rule_json(2, false),
                "active": true,
                "expected_revision": "1"
            })
            .to_string(),
        )
        .unwrap()
        .complete_async(100, &fresh_snap, async |permit| {
            let (who, cmd) = permit.into_parts();
            let CouponAction::UpsertRule {
                code,
                rule,
                active,
                expected_revision,
            } = cmd.action
            else {
                panic!("unexpected action");
            };
            let stored = transaction(&mut db, async |tx| {
                upsert_rule_unexhausted(
                    tx,
                    cmd.store,
                    &code,
                    &rule,
                    active,
                    expected_revision,
                    who.person,
                    1_600,
                )
                .await
            })
            .await
            .unwrap();
            rev2_holder = Some(stored.clone());
            Ok([("revision", Field::Integer(stored.revision as i64))].into())
        })
        .await
        .unwrap();
    assert_eq!(tighten_reply.result()["structuredContent"]["revision"], 2);
    let rev2 = rev2_holder.unwrap();

    // (1c) Confirm path (coupons.upsert_rule_confirmed + upsert_rule_checked) allows usage_limit = 1.
    let rev2_snap = CouponSnapshot {
        store,
        rule: Some(rev2.clone()),
        active_usage_count: 1,
        tier_schedule: None,
        server_now_sec: 50,
        expired_unreferenced: Vec::new(),
    };
    let confirm_reply = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_rule_confirmed",
            &json!({
                "code": "LIMIT100",
                "rule_json": rule_json(1, false),
                "active": true,
                "expected_revision": "2"
            })
            .to_string(),
        )
        .unwrap()
        .complete(100, &rev2_snap, |_| panic!("must require confirmation"))
        .unwrap();
    let challenge = confirm_reply.challenge().expect("confirm challenge");
    let mut exhausted_rule = rule.clone();
    exhausted_rule.usage_limit = Some(1);
    let Outcome::Permit(permit) = access
        .confirm(
            admin,
            100,
            challenge,
            &challenge,
            Request::Perform(CouponCommand {
                store,
                action: CouponAction::ConfirmUpsertRule {
                    code: "LIMIT100".into(),
                    rule: Box::new(exhausted_rule),
                    active: true,
                    expected_revision: Some(2),
                    expected_instance_id: Some(rev2.instance_id),
                },
            }),
        )
        .unwrap()
    else {
        panic!("expected confirm permit");
    };
    let (who, confirmed_cmd) = permit.into_parts();
    let CouponAction::ConfirmUpsertRule {
        code,
        rule: c_rule,
        active,
        expected_revision,
        expected_instance_id,
    } = confirmed_cmd.action
    else {
        panic!("unexpected action");
    };
    let rev3 = transaction(&mut db, async |tx| {
        upsert_rule_checked(
            tx,
            confirmed_cmd.store,
            &code,
            &c_rule,
            active,
            expected_revision,
            expected_instance_id,
            who.person,
            1_700,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(rev3.revision, 3);
    assert_eq!(rev3.rule.usage_limit, Some(1));

    // (3) Editing an unrelated field without changing usage_limit remains allowed on an exhausted rule.
    let rev3_snap = CouponSnapshot {
        store,
        rule: Some(rev3),
        active_usage_count: 1,
        tier_schedule: None,
        server_now_sec: 50,
        expired_unreferenced: Vec::new(),
    };
    let unrelated_reply = registry
        .begin(
            staff(&mut access, admin),
            "coupons.upsert_rule",
            &json!({
                "code": "LIMIT100",
                "rule_json": rule_json(1, true),
                "active": true,
                "expected_revision": "3"
            })
            .to_string(),
        )
        .unwrap()
        .complete_async(100, &rev3_snap, async |permit| {
            let (who, cmd) = permit.into_parts();
            let CouponAction::UpsertRule {
                code,
                rule,
                active,
                expected_revision,
            } = cmd.action
            else {
                panic!("unexpected action");
            };
            let stored = transaction(&mut db, async |tx| {
                upsert_rule_unexhausted(
                    tx,
                    cmd.store,
                    &code,
                    &rule,
                    active,
                    expected_revision,
                    who.person,
                    1_800,
                )
                .await
            })
            .await
            .unwrap();
            assert!(stored.rule.exclude_sale_items);
            assert_eq!(stored.rule.usage_limit, Some(1));
            Ok([("revision", Field::Integer(stored.revision as i64))].into())
        })
        .await
        .unwrap();
    assert_eq!(unrelated_reply.result()["structuredContent"]["revision"], 4);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn upsert_rule_unexhausted_waits_for_pending_reservation_and_conflicts() {
    let mut db_a = connect().await;
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db_b = PgConnection::connect(&url).await.unwrap();
    let mut db_obs = PgConnection::connect(&url).await.unwrap();

    let store = 741_305_u64;
    let admin_person = 7_u64;
    let coupon_id = 711_u64;
    let mut rule =
        baskrel_coupons::Rule::new(coupon_id, *b"CAD", baskrel_coupons::Benefit::Percent(1_000));
    rule.usage_limit = Some(10);
    rule.expires_at = Some(1_000);

    let created = transaction(&mut db_a, async |tx| {
        upsert_rule(tx, store, "RACELIM", &rule, true, None, admin_person, 1_000).await
    })
    .await
    .unwrap();
    assert_eq!(created.revision, 1);
    assert_eq!(created.rule.usage_limit, Some(10));

    // Connection A holds an uncommitted READ COMMITTED reservation (and the rules FOR UPDATE lock).
    let mut tx_a = db_a.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx_a)
        .await
        .unwrap();
    PgCouponUsageStore
        .reserve_usage(
            &mut tx_a,
            &CouponUsageRequest {
                store,
                order_id: 911,
                coupon_id,
                customer_id: None,
                expected_rule_revision: Some(1),
                request_key: "racelim-res-1".into(),
                at_ms: 1_100,
            },
        )
        .await
        .unwrap();

    let mut tightened = rule.clone();
    tightened.usage_limit = Some(1);
    let b_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut db_b)
        .await
        .unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let handle = tokio::spawn(async move {
        let mut tx_b = db_b.begin().await.unwrap();
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx_b)
            .await
            .unwrap();
        let _ = started_tx.send(());
        let res = upsert_rule_unexhausted(
            &mut tx_b,
            store,
            "RACELIM",
            &tightened,
            true,
            Some(1),
            admin_person,
            1_200,
        )
        .await;
        if res.is_ok() {
            tx_b.commit().await.unwrap();
        } else {
            tx_b.rollback().await.unwrap();
        }
        res
    });

    started_rx.await.unwrap();
    let mut saw_lock_wait = false;
    for _ in 0..400 {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM pg_stat_activity
                 WHERE pid = $1
                   AND state = 'active'
                   AND wait_event_type = 'Lock'
             )",
        )
        .bind(b_pid)
        .fetch_one(&mut db_obs)
        .await
        .unwrap();
        if waiting {
            saw_lock_wait = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    // Commit A before asserting so B is never left stranded on failure.
    tx_a.commit().await.unwrap();
    let res = tokio::time::timeout(std::time::Duration::from_secs(3), handle)
        .await
        .expect("connection B timed out")
        .expect("connection B panicked");

    assert!(
        saw_lock_wait,
        "expected upsert_rule_unexhausted to wait on the rules row lock"
    );
    assert!(
        matches!(res, Err(StoreError::Conflict)),
        "expected Conflict after reservation commit, got {res:?}"
    );

    let after = transaction(&mut db_a, async |tx| {
        load_rule_by_id(tx, store, coupon_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(after.rule.usage_limit, Some(10));
    assert_eq!(after.revision, 1);
}
