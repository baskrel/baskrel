#![cfg(feature = "mcp")]

use baskrel_access::{
    Access, Actor, Challenge, Change, Denied, Outcome, Permission, Profile, Protection, Request,
    Session, Verifier,
};
use baskrel_customer_accounts_postgres::mcp::{
    AccountAction, AccountCommand, AccountPermission, AccountSnapshot, tools,
};
use baskrel_customer_accounts_postgres::{
    ApprovalStatus, RegistrationInput, TierDefInput, block_account, load_account, migrate,
    register_account, upsert_tier_def,
};
use baskrel_mcp::{Error as McpError, Field, Output, Registry, Staff};
use baskrel_postgres::transaction;
use sqlx::{Connection, PgConnection};
use std::collections::BTreeMap;

struct Device;
impl Verifier for Device {
    type Proof = Challenge;
    fn verify(&self, challenge: Challenge, proof: &Challenge) -> bool {
        challenge == *proof
    }
}

type Directory = Access<AccountCommand, Device>;

fn actor(store: u64, person: u64, profile: Profile) -> Actor {
    Actor {
        store,
        person,
        client: 17,
        profile,
    }
}

fn staff(access: &mut Directory, session: Session) -> Staff<'_, AccountCommand, Device> {
    Staff {
        access: Some(access),
        session,
        now_ms: 100,
        expires_ms: 500,
    }
}

fn setup_access(store: u64) -> (Directory, Session, Session, Session) {
    let all_perms = [
        AccountPermission::Lookup,
        AccountPermission::ListDirectory,
        AccountPermission::SetApproval,
        AccountPermission::AssignTier,
        AccountPermission::BlockAccount,
        AccountPermission::UnblockAccount,
    ];
    let mut access = Access::bootstrap(store, 1, all_perms, 811, Device);
    let admin = access
        .sign_in(actor(store, 1, Profile::Admin), 100, 1_000)
        .unwrap();

    let create_reader = Request::Manage(Change::Create(
        2,
        [AccountPermission::Lookup, AccountPermission::ListDirectory].into(),
    ));
    let c = access
        .propose(admin, 100, 500, create_reader.clone())
        .unwrap();
    access.confirm(admin, 100, c, &c, create_reader).unwrap();
    let assign_reader = Request::Manage(Change::Assign(2, Profile::Staff(2)));
    let c = access
        .propose(admin, 100, 500, assign_reader.clone())
        .unwrap();
    access.confirm(admin, 100, c, &c, assign_reader).unwrap();
    let reader = access
        .sign_in(actor(store, 2, Profile::Staff(2)), 100, 1_000)
        .unwrap();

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

    (access, admin, reader, none)
}

async fn connect() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

#[test]
fn account_permission_is_exhaustive_and_protection_matches() {
    let classify = |perm: AccountPermission| match perm {
        AccountPermission::Lookup | AccountPermission::ListDirectory => Protection::Routine,
        AccountPermission::SetApproval
        | AccountPermission::AssignTier
        | AccountPermission::BlockAccount
        | AccountPermission::UnblockAccount => Protection::Confirm,
    };
    for perm in [
        AccountPermission::Lookup,
        AccountPermission::ListDirectory,
        AccountPermission::SetApproval,
        AccountPermission::AssignTier,
        AccountPermission::BlockAccount,
        AccountPermission::UnblockAccount,
    ] {
        assert_eq!(perm.protection(), classify(perm));
    }
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn mcp_discovery_routine_confirm_and_denial_flows() {
    let mut db = connect().await;
    let store = 811_001;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, admin, reader, none) = setup_access(store);

    // Discovery exposes only granted tools.
    let admin_tools = registry.list(staff(&mut access, admin)).unwrap();
    assert_eq!(admin_tools["tools"].as_array().unwrap().len(), 6);
    let reader_tools = registry.list(staff(&mut access, reader)).unwrap();
    let reader_names: Vec<&str> = reader_tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(reader_names, vec!["accounts.list", "accounts.lookup"]);
    let none_tools = registry.list(staff(&mut access, none)).unwrap();
    assert!(none_tools["tools"].as_array().unwrap().is_empty());

    // Reader cannot invoke Confirm mutators.
    assert!(matches!(
        registry.begin(
            staff(&mut access, reader),
            "accounts.set_approval",
            r#"{"account_id":10,"expected_revision":"1","status":"approved","reason_code":""}"#,
        ),
        Err(McpError::UnknownTool)
    ));

    // Seed tier and pending account.
    transaction(&mut db, async |tx| {
        upsert_tier_def(
            tx,
            store,
            TierDefInput {
                tier_key: "wholesale".into(),
                approval_required: true,
                active: true,
            },
            None,
            1,
            1_700_000_000_000,
        )
        .await
    })
    .await
    .unwrap();
    let pending = transaction(&mut db, async |tx| {
        register_account(
            tx,
            store,
            &RegistrationInput {
                account_id: 10,
                customer_id: 100,
                request_key: "mcp-10".into(),
                tier_key: "wholesale".into(),
                profile: BTreeMap::new(),
            },
            1,
            1_700_000_000_000,
        )
        .await
    })
    .await
    .unwrap()
    .account;
    let snap = AccountSnapshot {
        store,
        account: Some(pending.clone()),
        tier_exists: true,
    };

    // Store mismatch is denied by Operation::in_scope.
    let cross_store = AccountCommand {
        store: store + 1,
        action: AccountAction::Lookup { account_id: 10 },
    };
    assert!(matches!(
        access.authorize(admin, 100, cross_store),
        Err(Denied::Scope)
    ));

    // Routine lookup succeeds for matching snapshot and missing snapshot; rejects mismatched snapshot.
    let call = registry
        .begin(
            staff(&mut access, reader),
            "accounts.lookup",
            r#"{"account_id":10}"#,
        )
        .unwrap();
    let reply = call
        .complete(100, &snap, |permit| {
            let (_actor, cmd) = permit.into_parts();
            assert_eq!(
                cmd,
                AccountCommand {
                    store,
                    action: AccountAction::Lookup { account_id: 10 },
                }
            );
            Ok(Output::from([(
                "status",
                Field::Untrusted {
                    source: "accounts.lookup",
                    text: "pending".into(),
                },
            )]))
        })
        .unwrap();
    let _ = reply;

    let missing_snap = AccountSnapshot {
        store,
        account: None,
        tier_exists: false,
    };
    let call = registry
        .begin(
            staff(&mut access, reader),
            "accounts.lookup",
            r#"{"account_id":999}"#,
        )
        .unwrap();
    assert!(
        call.complete(100, &missing_snap, |_| { Ok(Output::new()) })
            .is_ok()
    );

    let wrong_snap = AccountSnapshot {
        store: store + 1,
        account: Some(pending.clone()),
        tier_exists: false,
    };
    let call = registry
        .begin(
            staff(&mut access, reader),
            "accounts.lookup",
            r#"{"account_id":10}"#,
        )
        .unwrap();
    assert!(matches!(
        call.complete(100, &wrong_snap, |_| Ok(Output::new())),
        Err(McpError::InvalidArguments)
    ));

    // List validates status and limit.
    let call = registry
        .begin(
            staff(&mut access, reader),
            "accounts.list",
            r#"{"status":"pending","blocked_only":false,"limit":25}"#,
        )
        .unwrap();
    assert!(
        call.complete(100, &snap, |permit| {
            let (_actor, cmd) = permit.into_parts();
            assert_eq!(
                cmd,
                AccountCommand {
                    store,
                    action: AccountAction::ListDirectory {
                        status: Some(ApprovalStatus::Pending),
                        blocked_only: false,
                        limit: 25,
                    },
                }
            );
            Ok(Output::new())
        })
        .is_ok()
    );
    let call = registry
        .begin(
            staff(&mut access, reader),
            "accounts.list",
            r#"{"status":"bogus","blocked_only":false,"limit":25}"#,
        )
        .unwrap();
    assert!(matches!(
        call.complete(100, &snap, |_| Ok(Output::new())),
        Err(McpError::InvalidArguments)
    ));
    let call = registry
        .begin(
            staff(&mut access, reader),
            "accounts.list",
            r#"{"status":"","blocked_only":false,"limit":501}"#,
        )
        .unwrap();
    assert!(matches!(
        call.complete(100, &snap, |_| Ok(Output::new())),
        Err(McpError::InvalidArguments)
    ));

    // Confirm mutators reject missing account, stale revision, invalid status/tier, bad reason_code.
    let bad_confirm_cases = [
        (
            "accounts.set_approval",
            r#"{"account_id":10,"expected_revision":"2","status":"approved","reason_code":""}"#,
            snap.clone(),
        ),
        (
            "accounts.set_approval",
            r#"{"account_id":10,"expected_revision":"1","status":"approved","reason_code":""}"#,
            missing_snap.clone(),
        ),
        (
            "accounts.set_approval",
            r#"{"account_id":10,"expected_revision":"1","status":"exempt","reason_code":""}"#,
            snap.clone(),
        ),
        (
            "accounts.set_approval",
            r#"{"account_id":10,"expected_revision":"1","status":"unknown","reason_code":""}"#,
            snap.clone(),
        ),
        (
            "accounts.set_approval",
            r#"{"account_id":10,"expected_revision":"1","status":"pending","reason_code":""}"#,
            snap.clone(),
        ),
        (
            "accounts.set_approval",
            r#"{"account_id":10,"expected_revision":"1","status":"approved","reason_code":"BAD CODE"}"#,
            snap.clone(),
        ),
        (
            "accounts.assign_tier",
            r#"{"account_id":10,"expected_revision":"1","tier_key":"retail"}"#,
            AccountSnapshot {
                tier_exists: false,
                ..snap.clone()
            },
        ),
        (
            "accounts.assign_tier",
            r#"{"account_id":10,"expected_revision":"1","tier_key":"wholesale"}"#,
            snap.clone(),
        ),
        (
            "accounts.unblock",
            r#"{"account_id":10,"expected_revision":"1"}"#,
            snap.clone(),
        ),
    ];
    for (tool, args, s) in bad_confirm_cases {
        let call = registry
            .begin(staff(&mut access, admin), tool, args)
            .unwrap();
        assert!(
            matches!(
                call.complete(100, &s, |_| unreachable!("must not execute")),
                Err(McpError::InvalidArguments)
            ),
            "tool={tool} args={args}"
        );
    }

    // Valid Confirm call yields pending challenge bound to expected_revision and exact command.
    let approve_cmd = AccountCommand {
        store,
        action: AccountAction::SetApproval {
            account_id: 10,
            expected_revision: 1,
            status: ApprovalStatus::Approved,
            reason_code: Some("verified".into()),
        },
    };
    let challenge = access
        .propose(admin, 100, 500, Request::Perform(approve_cmd.clone()))
        .unwrap();
    let outcome = access
        .confirm(
            admin,
            100,
            challenge,
            &challenge,
            Request::Perform(approve_cmd.clone()),
        )
        .unwrap();
    match outcome {
        Outcome::Permit(permit) => {
            let (_actor, cmd) = permit.into_parts();
            assert_eq!(cmd, approve_cmd);
        }
        _ => panic!("expected authorized command"),
    }

    // Tool registry complete also returns pending challenge (does not run closure).
    let call = registry
        .begin(
            staff(&mut access, admin),
            "accounts.assign_tier",
            r#"{"account_id":10,"expected_revision":"1","tier_key":"retail"}"#,
        )
        .unwrap();
    let reply = call
        .complete(100, &snap, |_| unreachable!("Confirm must be pending"))
        .unwrap();
    assert_eq!(
        reply.result()["structuredContent"]["status"],
        "approval_required"
    );
    assert!(reply.challenge().is_some());

    let call = registry
        .begin(
            staff(&mut access, admin),
            "accounts.block",
            r#"{"account_id":10,"expected_revision":"1","reason_code":"risk_hold"}"#,
        )
        .unwrap();
    let reply = call
        .complete(100, &snap, |_| unreachable!("Confirm must be pending"))
        .unwrap();
    assert_eq!(
        reply.result()["structuredContent"]["status"],
        "approval_required"
    );
    assert!(reply.challenge().is_some());

    // Once blocked in DB, accounts.block rejects and accounts.unblock returns confirmationRequired.
    let blocked = transaction(&mut db, async |tx| {
        block_account(tx, store, 10, 1, Some("risk_hold"), 9, 1_700_000_000_010).await
    })
    .await
    .unwrap();
    let blocked_snap = AccountSnapshot {
        store,
        account: Some(blocked),
        tier_exists: true,
    };
    let call = registry
        .begin(
            staff(&mut access, admin),
            "accounts.block",
            r#"{"account_id":10,"expected_revision":"2","reason_code":"again"}"#,
        )
        .unwrap();
    assert!(matches!(
        call.complete(100, &blocked_snap, |_| unreachable!("already blocked")),
        Err(McpError::InvalidArguments)
    ));
    let call = registry
        .begin(
            staff(&mut access, admin),
            "accounts.unblock",
            r#"{"account_id":10,"expected_revision":"2"}"#,
        )
        .unwrap();
    let reply = call
        .complete(100, &blocked_snap, |_| {
            unreachable!("Confirm must be pending")
        })
        .unwrap();
    assert_eq!(
        reply.result()["structuredContent"]["status"],
        "approval_required"
    );
    assert!(reply.challenge().is_some());

    // Sanity check loaded account wasn't mutated by unconfirmed MCP calls.
    let current = transaction(&mut db, async |tx| load_account(tx, store, 10).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.revision, 2);
    assert!(current.blocked);
}
