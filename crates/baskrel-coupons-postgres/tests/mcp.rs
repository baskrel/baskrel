#![cfg(feature = "mcp")]

use baskrel_access::{
    Access, Actor, Challenge, Change, Outcome, Profile, Request, Session, Verifier,
};
use baskrel_coupons_postgres::mcp::{
    CouponAction, CouponCommand, CouponPermission, CouponSnapshot, tools,
};
use baskrel_coupons_postgres::{
    cleanup_expired_single_use, load_rule_by_code, load_rule_by_id, migrate, upsert_rule,
    upsert_tier_schedule,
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

fn setup_access(store: u64) -> (Directory, Session, Session, Session) {
    let all_perms = [
        CouponPermission::Lookup,
        CouponPermission::UpsertRule,
        CouponPermission::DeactivateRule,
        CouponPermission::UpsertTierSchedule,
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

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn mcp_discovery_upsert_confirm_and_denial_flows() {
    let mut db = connect().await;
    let store = 741_201;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, admin, viewer, none) = setup_access(store);

    // Grant discovery matches assigned permissions only.
    let admin_tools = registry.list(staff(&mut access, admin)).unwrap();
    assert_eq!(admin_tools["tools"].as_array().unwrap().len(), 5);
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

    // Admin prepares and executes rule upsert (insert at rev 1).
    let empty_snapshot = CouponSnapshot {
        store,
        rule: None,
        tier_schedule: None,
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
                upsert_rule(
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
        tier_schedule: None,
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
            Ok([("revision", Field::Integer(stored.revision as i64))].into())
        })
        .await
        .unwrap();
    assert_eq!(tier_reply.result()["structuredContent"]["revision"], 1);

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
            expected_revision: 1
        }
    );
    transaction(&mut db, async |tx| {
        let existing = load_rule_by_id(tx, store, 701).await?.unwrap();
        upsert_rule(
            tx,
            store,
            &existing.code,
            &existing.rule,
            false,
            Some(1),
            1,
            2_000,
        )
        .await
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

    // Cleanup also requires Confirm and deletes the expired single-use rule 701 once confirmed.
    let cleanup_reply = registry
        .begin(
            staff(&mut access, admin),
            "coupons.cleanup_expired",
            r#"{"now_sec":"100","limit":10}"#,
        )
        .unwrap()
        .complete(100, &empty_snapshot, |_| {
            panic!("Confirm cleanup must not run without confirmation")
        })
        .unwrap();
    let cleanup_challenge = cleanup_reply.challenge().expect("confirm challenge");
    let cleanup_req = Request::Perform(CouponCommand {
        store,
        action: CouponAction::CleanupExpired {
            now_sec: 100,
            limit: 10,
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
    let CouponAction::CleanupExpired { now_sec, limit } = cleanup_cmd.action else {
        panic!("unexpected action");
    };
    let report = transaction(&mut db, async |tx| {
        cleanup_expired_single_use(tx, store, now_sec, limit).await
    })
    .await
    .unwrap();
    assert_eq!(report.deleted_ids, vec![701]);
}
