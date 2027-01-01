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

use baskrel_access::{Dispatch, Operation, Policy, Tier};
use baskrel_customer_accounts_postgres::{
    Tx, erase_account_personal_data, list_account_events,
    mcp::profile::{self, ProfileCommand, ProfilePermission, ProfileScope, ProfileSnapshot},
};
use serde_json::{Value, json};

#[derive(Debug, Eq, PartialEq)]
struct Adopted(ProfileCommand);

impl Operation for Adopted {
    type Permission = ProfilePermission;

    fn permission(&self) -> ProfilePermission {
        self.0.permission()
    }
    fn target(&self) -> u64 {
        self.0.target()
    }
    fn in_scope(
        &self,
        actor: Actor,
        grants: &std::collections::BTreeSet<ProfilePermission>,
    ) -> bool {
        self.0.in_scope(actor, grants)
    }
    fn policy_terms(&self) -> Option<(u64, &[u32])> {
        use ProfilePermission::*;
        Some((
            1,
            match self.permission() {
                UpdateProfile => &[1],
                DefineTier => &[3],
                Register => &[4],
                DefineField => &[5],
            },
        ))
    }
}

struct Profiles {
    registry: Registry<ProfileCommand, ProfileSnapshot>,
    access: Access<ProfileCommand, Device>,
    session: Session,
    scope: ProfileScope,
}

impl Profiles {
    fn new(store: u64, grants: &[ProfilePermission]) -> Self {
        let mut access = Access::bootstrap(store, 1, grants.iter().copied(), 812, Device);
        let session = access
            .sign_in(actor(store, 1, Profile::Admin), 100, 1000)
            .unwrap();
        Self {
            registry: Registry::new(profile::tools()).unwrap(),
            access,
            session,
            scope: ProfileScope {
                actor: session.actor(),
                account: Some((10, 100)),
                fields: ["name".into(), "phone".into()].into(),
            },
        }
    }

    async fn prepare(
        &mut self,
        tx: &mut Tx<'_>,
        name: &str,
        args: &Value,
    ) -> Result<(ProfileSnapshot, ProfileCommand), McpError> {
        let staff = Staff {
            access: Some(&mut self.access),
            session: self.session,
            now_ms: 100,
            expires_ms: 500,
        };
        let call = self.registry.begin(staff, name, &args.to_string())?;
        let snapshot = ProfileSnapshot::load(tx, &self.scope, name, call.arguments()).await?;
        let tool = profile::tools()
            .into_iter()
            .find(|t| t.name == name)
            .unwrap();
        let cmd = (tool.prepare)(&snapshot, call.arguments())?;
        Ok((snapshot, cmd))
    }

    async fn run(
        &mut self,
        tx: &mut Tx<'_>,
        name: &str,
        args: &Value,
    ) -> Result<Output<ProfilePermission>, McpError> {
        let (snapshot, cmd) = self.prepare(tx, name, args).await?;
        let permit = self.access.authorize(self.session, 100, cmd)?;
        let (actor, command) = permit.into_parts();
        snapshot.apply(tx, actor, 100, command).await
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn profile_edits_preserve_hidden_fields_and_standing_rules() {
    use ProfilePermission::*;
    let store = 811_002;
    let mut db = connect().await;
    let mut tx = db.begin().await.unwrap();
    let mut host = Profiles::new(store, &[Register, UpdateProfile, DefineTier, DefineField]);
    let mut hidden = Profiles::new(store, &[Register]);
    assert!(matches!(
        hidden
            .prepare(&mut tx, "accounts.update_profile", &json!({}))
            .await,
        Err(McpError::UnknownTool)
    ));
    upsert_tier_def(
        &mut tx,
        store,
        TierDefInput {
            tier_key: "retail".into(),
            approval_required: false,
            active: true,
        },
        None,
        1,
        100,
    )
    .await
    .unwrap();
    let field = |key, active, revision: &str| {
        json!({"field_key":key, "active":active,
        "expected_revision": revision, "max_len":32, "required":false,
        "preview":false,"request_key":format!("field-{key}-{revision}")})
    };
    for key in ["name", "phone"] {
        host.run(&mut tx, "accounts.define_field", &field(key, true, ""))
            .await
            .unwrap();
    }
    let registration = json!({"customer_id":"100", "tier_key":"retail",
        "profile_json":r#"{"name":"Jo","phone":"555-0199"}"#, "request_key":"registration-1","preview":false});
    let mut preview = registration.clone();
    preview["request_key"] = json!("");
    assert!(
        host.prepare(&mut tx, "accounts.register", &preview)
            .await
            .is_err()
    );
    preview["preview"] = json!(true);
    let (snapshot, cmd) = host
        .prepare(&mut tx, "accounts.register", &preview)
        .await
        .unwrap();
    assert!(matches!(
        snapshot.preview(&cmd).unwrap()["approval_required"],
        Field::Flag(false)
    ));
    assert!(
        snapshot
            .apply(&mut tx, host.session.actor(), 100, cmd)
            .await
            .is_err()
    );
    assert!(load_account(&mut tx, store, 10).await.unwrap().is_none());
    for expected in [false, true] {
        let receipt = host
            .run(&mut tx, "accounts.register", &registration)
            .await
            .unwrap();
        assert!(matches!(receipt["replayed"], Field::Flag(replayed) if replayed == expected));
    }
    baskrel_customer_accounts_postgres::register_verified_account(
        &mut tx,
        store,
        &RegistrationInput {
            account_id: 12,
            customer_id: 100,
            request_key: "second".into(),
            tier_key: "retail".into(),
            profile: Default::default(),
        },
        1,
        100,
    )
    .await
    .unwrap();
    assert!(
        host.prepare(&mut tx, "accounts.register", &preview)
            .await
            .is_err()
    );
    let mut collision = registration.clone();
    collision["customer_id"] = json!("101");
    hidden.scope.account = Some((11, 101));
    assert!(matches!(
        hidden
            .prepare(&mut tx, "accounts.register", &collision)
            .await,
        Err(McpError::Unavailable)
    ));
    let mut changed = registration.clone();
    changed["profile_json"] = json!(r#"{"name":"Kim"}"#);
    assert!(
        host.run(&mut tx, "accounts.register", &changed)
            .await
            .is_err()
    );
    assert_eq!(
        list_account_events(&mut tx, store, 10).await.unwrap().len(),
        1
    );
    let before = load_account(&mut tx, store, 10).await.unwrap().unwrap();

    host.scope.fields.remove("phone");
    let edit = |revision: &str, patch: &str| {
        json!({"account_id":"10",
        "expected_revision":revision, "profile_json":patch, "preview":false,"request_key":"edit-1"})
    };
    for patch in [
        r#"{"phone":"unknown"}"#,
        r#"{"name":"Kim","name":"Leo"}"#,
        r#"{"unknown":"x"}"#,
    ] {
        assert!(
            host.prepare(&mut tx, "accounts.update_profile", &edit("1", patch))
                .await
                .is_err()
        );
    }
    let edit_name = edit("1", r#"{"name":"Kim"}"#);
    let (snapshot, command) = host
        .prepare(&mut tx, "accounts.update_profile", &edit_name)
        .await
        .unwrap();
    let review = snapshot.preview(&command).unwrap();
    let Field::Untrusted { text, .. } = &review["changes"] else {
        panic!()
    };
    assert!(!text.contains("555-0199"));
    assert_eq!(
        serde_json::from_str::<Value>(text).unwrap(),
        json!({"name":"Kim"})
    );
    let encoded = serde_json::to_string(&command).unwrap();
    for private in ["Kim", "555-0199", "edit-1"] {
        assert!(!encoded.contains(private));
        assert!(!format!("{command:?}").contains(private));
    }
    assert_eq!(
        serde_json::from_str::<ProfileCommand>(&encoded).unwrap(),
        command
    );
    let mut other = host.session.actor();
    other.store += 1;
    assert!(!command.in_scope(other, &[UpdateProfile].into()));

    let policy = Policy::new(
        1,
        1,
        &[
            command.permission().effect(1),
            AccountPermission::AssignTier.effect(2),
            DefineTier.effect(3),
        ],
        &[(1, Tier::Ask)],
    )
    .unwrap();
    assert_eq!(policy.tier(&[1]), Ok(Tier::Ask));
    let mut adopted = Access::bootstrap(store, 1, [UpdateProfile, DefineTier], 813, Device);
    adopted.install_policy(policy.clone()).unwrap();
    let session = adopted.sign_in(host.session.actor(), 100, 1000).unwrap();
    let Dispatch::Pending(question) = adopted
        .dispatch::<Denied>(session, 100, 500, |_| Ok(Adopted(command)))
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(
        load_account(&mut tx, store, 10).await.unwrap().unwrap(),
        before
    );
    tx.commit().await.unwrap();

    let mut tx = db.begin().await.unwrap();
    let (_, altered) = host
        .prepare(
            &mut tx,
            "accounts.update_profile",
            &edit("1", r#"{"name":"Lee"}"#),
        )
        .await
        .unwrap();
    assert!(
        adopted
            .answer(session, 101, question, Adopted(altered), true)
            .is_err()
    );
    let (snapshot, current) = host
        .prepare(&mut tx, "accounts.update_profile", &edit_name)
        .await
        .unwrap();
    let permit = adopted
        .answer(session, 101, question, Adopted(current), true)
        .unwrap()
        .unwrap();
    let (staff_actor, Adopted(command)) = permit.into_parts();
    snapshot
        .apply(&mut tx, staff_actor, 101, command)
        .await
        .unwrap();
    let after = load_account(&mut tx, store, 10).await.unwrap().unwrap();
    assert_eq!(after.profile["phone"], before.profile["phone"]);
    assert_eq!(after.profile["name"], "Kim");
    assert_eq!(after.revision, 2);
    assert!(
        host.prepare(&mut tx, "accounts.update_profile", &edit_name)
            .await
            .is_err()
    );

    let tier = json!({"tier_key":"retail", "approval_required":true, "active":true,
        "expected_revision":"1","preview":false,"request_key":"tier-rules"});
    let (rules, cmd) = host
        .prepare(&mut tx, "accounts.define_tier", &tier)
        .await
        .unwrap();
    assert_eq!(
        (policy.tier(&[2]).unwrap(), policy.tier(&[3]).unwrap()),
        (Tier::Routine, Tier::Passkey)
    );
    let review = rules.preview(&cmd).unwrap();
    assert!(matches!(
        review["previous_approval_required"],
        Field::Flag(false)
    ));
    assert!(matches!(review["approval_required"], Field::Flag(true)));
    assert!(matches!(
        adopted.authorize(session, 101, Adopted(cmd.clone())),
        Err(Denied::ConfirmationRequired)
    ));
    let challenge = adopted
        .propose(session, 101, 500, Request::Perform(Adopted(cmd.clone())))
        .unwrap();
    assert!(
        adopted
            .answer(session, 101, challenge, Adopted(cmd.clone()), true)
            .is_err()
    );
    let Outcome::Permit(permit) = adopted
        .confirm(
            session,
            101,
            challenge,
            &challenge,
            Request::Perform(Adopted(cmd)),
        )
        .unwrap()
    else {
        panic!()
    };
    let (actor, Adopted(cmd)) = permit.into_parts();
    rules.apply(&mut tx, actor, 101, cmd).await.unwrap();
    assert_eq!(
        load_account(&mut tx, store, 10).await.unwrap().unwrap(),
        after
    );

    let retry = edit("2", r#"{"name":"Lou"}"#);
    let (stale, prior) = host
        .prepare(&mut tx, "accounts.update_profile", &retry)
        .await
        .unwrap();
    let permit = host.access.authorize(host.session, 100, prior).unwrap();
    let (actor, command) = permit.into_parts();
    let mut changed_definition = field("name", true, "1");
    changed_definition["max_len"] = json!(16);
    host.run(&mut tx, "accounts.define_field", &changed_definition)
        .await
        .unwrap();
    let (fresh, rebuilt) = host
        .prepare(&mut tx, "accounts.update_profile", &retry)
        .await
        .unwrap();
    assert_ne!(command, rebuilt);
    assert!(fresh.preview(&command).is_err());
    assert!(stale.apply(&mut tx, actor, 101, command).await.is_err());

    host.scope.fields.insert("phone".into());
    host.run(
        &mut tx,
        "accounts.define_field",
        &field("phone", false, "1"),
    )
    .await
    .unwrap();
    // Retry after a profile edit and a field deactivation. Only the original receipt survives.
    let events = list_account_events(&mut tx, store, 10).await.unwrap();
    let (replay, cmd) = host
        .prepare(&mut tx, "accounts.register", &registration)
        .await
        .unwrap();
    let review = replay.preview(&cmd).unwrap();
    let receipt = host
        .run(&mut tx, "accounts.register", &registration)
        .await
        .unwrap();
    for output in [review, receipt] {
        assert_eq!(output.len(), 3);
        assert!(matches!(output["replayed"], Field::Flag(true)));
        assert!(matches!(&output["account_id"], Field::Untrusted { text, .. } if text == "10"));
        assert!(matches!(&output["revision"], Field::Untrusted { text, .. } if text == "1"));
    }
    assert_eq!(
        list_account_events(&mut tx, store, 10).await.unwrap(),
        events
    );
    assert_eq!(
        load_account(&mut tx, store, 10).await.unwrap().unwrap(),
        after
    );
    host.scope.fields.remove("phone");
    assert!(
        host.prepare(&mut tx, "accounts.register", &registration)
            .await
            .is_err()
    );
    let inactive = host
        .prepare(
            &mut tx,
            "accounts.update_profile",
            &edit("2", r#"{"name":"Lou"}"#),
        )
        .await;
    erase_account_personal_data(&mut tx, store, Some(10), None, 1, 101)
        .await
        .unwrap();
    let erased = host
        .prepare(
            &mut tx,
            "accounts.update_profile",
            &edit("3", r#"{"name":"Lou"}"#),
        )
        .await;
    assert!(inactive.is_err() && erased.is_err());
    host.scope.fields.insert("phone".into());
    assert!(
        host.prepare(&mut tx, "accounts.register", &registration)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
}
