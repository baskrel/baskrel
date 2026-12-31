use super::*;
use baskrel_access::{Effect, Kind as EffectKind, Policy, Tier};
use baskrel_staff_postgres::policy::{
    self as owner, PolicyCommand, PolicyPermission, PolicySnapshot,
};

const SHIPPING: u32 = 10;
const CUSTOM: u32 = 11;
const LIST: u32 = 12;
const CHANGE: u32 = 13;
const ACTIONS: &[Effect] = &[
    Effect {
        code: SHIPPING,
        kind: EffectKind::Configurable,
    },
    Effect {
        code: CUSTOM,
        kind: EffectKind::Configurable,
    },
    Effect {
        code: LIST,
        kind: EffectKind::PolicyList,
    },
    Effect {
        code: CHANGE,
        kind: EffectKind::PolicyChange,
    },
];

use super::ask::{question, rejected};
use baskrel_access::Authorized;
use baskrel_mcp::{Arguments, Error as ToolError};
use baskrel_staff_postgres::{Binding, Current, Reviewer, StaffHost};
use pg::Error;
type Tx<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

#[derive(Clone, Copy, PartialEq, Eq, Ord, PartialOrd, Debug)]
enum Grant {
    Legacy(Command),
    Policy(PolicyPermission),
}
impl Permission for Grant {
    fn protection(self) -> Protection {
        match self {
            Self::Legacy(c) => c.protection(),
            Self::Policy(p) => p.protection(),
        }
    }
}
impl StoredPermission for Grant {
    fn code(self) -> u32 {
        match self {
            Self::Legacy(c) => c.code(),
            Self::Policy(PolicyPermission::List) => LIST,
            Self::Policy(PolicyPermission::Change) => CHANGE,
        }
    }
    fn from_code(code: u32) -> Option<Self> {
        Some(match code {
            LIST => Self::Policy(PolicyPermission::List),
            CHANGE => Self::Policy(PolicyPermission::Change),
            _ => Self::Legacy(Command::from_code(code)?),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Terms(PolicyCommand);
impl Operation for Terms {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        Grant::Policy(self.0.permission())
    }
    fn target(&self) -> u64 {
        self.0.target()
    }
    fn policy_terms(&self) -> Option<(u64, &[u32])> {
        self.0.policy_terms()
    }
    fn in_scope(&self, actor: Actor, _: &BTreeSet<Grant>) -> bool {
        self.0.in_scope(actor, &BTreeSet::new())
    }
}
impl StoredOperation for Terms {
    fn catalogue() -> Option<&'static [Effect]> {
        Some(ACTIONS)
    }
    fn command_id(&self) -> u64 {
        self.0.id()
    }
    fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(&self.0).unwrap()
    }
    fn decode(bytes: &[u8]) -> Option<Self> {
        serde_json::from_slice(bytes).ok().map(Self)
    }
}

fn registry() -> Registry<Terms, PolicySnapshot> {
    let mut tools = Registry::new([]).unwrap();
    tools
        .extend_mapped(
            owner::registry().unwrap(),
            |s| Some(s),
            Terms,
            Grant::Policy,
        )
        .unwrap();
    tools
}

#[derive(Default)]
struct Host {
    loads: usize,
    reviewer: String,
}
impl StaffHost<Terms, PolicySnapshot> for Host {
    fn policy_command(command: &Terms) -> Option<&PolicyCommand> {
        Some(&command.0)
    }
    async fn load(
        &mut self,
        tx: &mut Tx<'_>,
        binding: Binding,
        grants: &BTreeSet<Grant>,
        _: &str,
        _: &Arguments,
    ) -> Result<PolicySnapshot, Error> {
        self.loads += 1;
        assert!(grants.iter().all(|g| matches!(g, Grant::Legacy(_))));
        PolicySnapshot::load::<Terms>(tx, binding).await
    }
    async fn reload(
        &mut self,
        tx: &mut Tx<'_>,
        binding: Binding,
        _: &Terms,
    ) -> Result<PolicySnapshot, Error> {
        self.loads += 1;
        PolicySnapshot::load::<Terms>(tx, binding).await
    }
    fn rebuild(&self, s: &PolicySnapshot, c: &Terms) -> Result<Terms, Error> {
        s.rebuild(&c.0).map(Terms)
    }
    fn disclosure(&self, s: &PolicySnapshot, c: &Terms) -> Result<Terms, Error> {
        s.disclosure(&c.0).map(Terms)
    }
    fn previewed(&self, s: &PolicySnapshot, c: &Terms) -> Result<Terms, Error> {
        s.previewed(&c.0).map(Terms)
    }
    fn preview(&self, s: &PolicySnapshot, c: &Terms) -> Result<Output<Grant>, ToolError> {
        s.preview(&c.0)
    }
    async fn receipt(
        &mut self,
        _: &mut Tx<'_>,
        b: Binding,
        _: &BTreeSet<Grant>,
        c: &Terms,
    ) -> Result<Terms, Error> {
        c.0.receipt(b).map(Terms)
    }
    async fn apply(
        &mut self,
        _: &mut Tx<'_>,
        s: &PolicySnapshot,
        permit: Authorized<Terms>,
    ) -> Result<Output<Grant>, ToolError> {
        let (_, c) = permit.into_parts();
        assert_eq!(c.0.permission(), PolicyPermission::List);
        self.preview(s, &c)
    }
    async fn review(&mut self, _: &mut Tx<'_>, _: Binding, reference: &str) -> Result<(), Error> {
        self.reviewer = reference.into();
        Ok(())
    }
}

async fn login(
    db: &mut Db,
    store: u64,
    device: &mut SoftPasskey,
    person: u64,
    profile: Profile,
) -> (String, Current) {
    let g = gateway(store);
    let browser = Browser {
        person,
        profile,
        ..browser()
    };
    let auth = g.oauth().authorize(&oauth(STATE)).unwrap();
    let (options, id) = g.start_login(db, browser, &auth, 6000).await.unwrap();
    let signed = g
        .approve_login(db, browser, auth, id, &assertion(device, options), 800_000)
        .await
        .unwrap();
    let token = pair(db, &g, &signed).await["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    (token, signed.session.into())
}

async fn call(db: &mut Db, g: &Gateway<Terms>, host: &mut Host, req: Request<Vec<u8>>) -> Value {
    body(&g.mcp_with_policy(db, req, &registry(), host).await)
}

fn list(token: &str) -> Request<Vec<u8>> {
    question(
        token,
        "policy.list",
        json!({"after": "", "limit": 50}),
        1,
        None,
    )
}

fn set(token: &str, action: u32, tier: &str, rev: u64, key: &str) -> Request<Vec<u8>> {
    question(
        token,
        "policy.set",
        json!({"action":action, "tier":tier, "expected_revision":rev.to_string(), "preview":false, "request_key":key}),
        2,
        None,
    )
}

fn reset(token: &str, action: u32, rev: u64, key: &str) -> Request<Vec<u8>> {
    question(
        token,
        "policy.reset",
        json!({"action":action,"expected_revision":rev.to_string(), "preview":false, "request_key":key}),
        3,
        None,
    )
}

fn reviewer(current: Current, reference: &str) -> Reviewer<'_> {
    Reviewer {
        current,
        reference,
        binding: browser().binding,
    }
}

async fn approve(
    db: &mut Db,
    g: &Gateway<Terms>,
    host: &mut Host,
    current: Current,
    device: &mut SoftPasskey,
) -> String {
    let private = std::mem::take(&mut host.reviewer);
    let review = reviewer(current, &private);
    let prompt = g
        .start_approval(db, review, &registry(), host)
        .await
        .unwrap();
    g.approve(
        db,
        review,
        prompt.reference,
        &assertion(device, prompt.options),
        &registry(),
        host,
    )
    .await
    .unwrap();
    prompt.message
}

async fn adopt(db: &mut Db, store: u64, overrides: &[(u32, Tier)]) {
    let policy = Policy::from_legacy(
        7,
        ACTIONS,
        &[
            (CUSTOM, Protection::Confirm),
            (SHIPPING, Protection::Routine),
        ],
        overrides,
    )
    .unwrap();
    let mut tx = db.begin().await.unwrap();
    pg::policy::adopt(&mut tx, store, &policy).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn sole_owner_changes_policy_without_self_assignment() {
    let store = 775;
    let (mut db, mut device) = setup(store).await;
    let (token, current) = login(&mut db, store, &mut device, 7, Profile::Admin).await;
    let (staff, _) = login(&mut db, store, &mut device, 7, LIMITED).await;
    let mut second = enroll(
        &mut db,
        Actor {
            person: 1,
            ..current.actor
        },
    )
    .await;
    let (admin, other) = login(&mut db, store, &mut second, 1, Profile::Admin).await;
    adopt(&mut db, store, &[]).await;

    let g = configured(store, || NOW);
    let mut host = Host::default();
    for hidden in [&admin, &staff] {
        let listed = call(&mut db, &g, &mut host, rpc(hidden, None)).await;
        assert_eq!(listed["result"]["tools"], json!([]));
        rejected(&call(&mut db, &g, &mut host, list(hidden)).await);
        rejected(
            &call(
                &mut db,
                &g,
                &mut host,
                set(hidden, SHIPPING, "ask", 1, "denied"),
            )
            .await,
        );
    }
    assert_eq!(host.loads, 0);
    let listed = call(&mut db, &g, &mut host, rpc(&token, None)).await;
    assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), 4);
    let data = call(&mut db, &g, &mut host, list(&token)).await;
    let data = &data["result"]["structuredContent"];
    let rows: Value = serde_json::from_str(data["actions"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(rows[0]["effective"], "routine");
    assert_eq!(
        rows[1],
        json!({"action":CUSTOM,"effective":"passkey","default":"routine","fixed":false})
    );
    assert_eq!(rows[3]["fixed"], true);
    assert_eq!(data["revision"]["text"], "1");

    rejected(
        &call(
            &mut db,
            &g,
            &mut host,
            set(&token, CHANGE, "routine", 1, "lower"),
        )
        .await,
    );
    rejected(&call(&mut db, &g, &mut host, reset(&token, CHANGE, 1, "lower")).await);
    let raise = || set(&token, SHIPPING, "ask", 1, "shipping");
    let pending = call(&mut db, &g, &mut host, raise()).await;
    assert_eq!(
        pending["result"]["structuredContent"]["status"],
        "approval_required"
    );
    let loads = host.loads;
    let private = host.reviewer.clone();
    assert!(
        g.start_approval(&mut db, reviewer(other, &private), &registry(), &mut host)
            .await
            .is_err()
    );
    assert_eq!(host.loads, loads);
    let summary = approve(&mut db, &g, &mut host, current, &mut device).await;
    assert!(summary.contains("ask") && summary.contains("routine"));
    let reference = &pending["result"]["structuredContent"]["reference"];
    let poll = question(
        &token,
        "requests.result",
        json!({"reference":reference}),
        4,
        None,
    );
    rejected(&call(&mut db, &g, &mut host, poll).await);
    let replay = call(&mut db, &g, &mut host, raise()).await;
    assert_eq!(replay["result"]["structuredContent"]["status"], "committed");
    rejected(
        &call(
            &mut db,
            &g,
            &mut host,
            set(&token, SHIPPING, "routine", 1, "stale"),
        )
        .await,
    );

    let compete = || set(&token, CUSTOM, "ask", 2, "compete");
    call(&mut db, &g, &mut host, compete()).await;
    let private = std::mem::take(&mut host.reviewer);
    let competing = reviewer(current, &private);
    let challenge = g
        .start_approval(&mut db, competing, &registry(), &mut host)
        .await
        .unwrap();
    call(&mut db, &g, &mut host, reset(&token, SHIPPING, 2, "reset")).await;
    approve(&mut db, &g, &mut host, current, &mut device).await;
    assert!(
        g.approve(
            &mut db,
            competing,
            challenge.reference,
            &assertion(&mut device, challenge.options),
            &registry(),
            &mut host
        )
        .await
        .is_err()
    );
    rejected(&call(&mut db, &g, &mut host, compete()).await);
    assert_eq!(
        call(&mut db, &g, &mut host, raise()).await["result"],
        replay["result"]
    );
    let audit: Vec<(i64, i64, i64, i64, i64, String, String)> = sqlx::query_as(
        "SELECT revision,person,client,at_ms,action,old_tier,new_tier
         FROM baskrel_access.policy_audit WHERE store=775 ORDER BY revision",
    )
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(
        audit,
        [
            (2, 7, 12, NOW, 10, "routine".into(), "ask".into()),
            (3, 7, 12, NOW, 10, "ask".into(), "routine".into())
        ]
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_protected_preview_keeps_its_own_identity_until_answered() {
    let store = 776;
    let (mut db, mut device) = setup(store).await;
    let (token, current) = login(&mut db, store, &mut device, 7, Profile::Admin).await;
    pg::run(
        &mut db,
        store,
        Fixture,
        async |_, a: &mut Access<Command, Fixture>| {
            let session = a.resume(current.actor, current.key)?;
            let revoke = Action::Manage(Change::Revoke(1, Profile::Admin));
            let id = a.propose(session, NOW, NOW + 1, revoke.clone())?;
            a.confirm(session, NOW, id, &id, revoke)?;
            Ok(())
        },
    )
    .await
    .unwrap();
    adopt(&mut db, store, &[(LIST, Tier::Ask)]).await;
    let g = configured(store, || NOW);
    let mut host = Host::default();
    let preview = |action, id, answer| {
        question(
            &token,
            "policy.reset",
            json!({"action":action, "expected_revision":"1","preview":true,"request_key":""}),
            id,
            answer,
        )
    };
    let ask = call(&mut db, &g, &mut host, preview(CUSTOM, 1, None)).await;
    let state = ask["result"]["requestState"].as_str().unwrap();
    let answer = Some((state, true));
    rejected(&call(&mut db, &g, &mut host, preview(CUSTOM, 1, answer)).await);
    rejected(&call(&mut db, &g, &mut host, preview(SHIPPING, 2, answer)).await);
    let result = call(&mut db, &g, &mut host, preview(CUSTOM, 3, answer)).await;
    assert_eq!(
        result["result"]["structuredContent"]["old_tier"]["text"], "passkey",
        "{result}"
    );
    rejected(&call(&mut db, &g, &mut host, preview(CUSTOM, 4, answer)).await);

    let pending = call(&mut db, &g, &mut host, list(&token)).await;
    let stale = pending["result"]["requestState"].as_str().unwrap();
    let reset = call(&mut db, &g, &mut host, reset(&token, LIST, 1, "restore")).await;
    let state = reset["result"]["requestState"].as_str().unwrap();
    let confirmed = question(
        &token,
        "policy.reset",
        json!({"action":LIST,"expected_revision":"1","preview":false,"request_key":"restore"}),
        5,
        Some((state, true)),
    );
    let next = call(&mut db, &g, &mut host, confirmed).await;
    assert_eq!(
        next["result"]["structuredContent"]["status"],
        "approval_required"
    );
    approve(&mut db, &g, &mut host, current, &mut device).await;
    let old = question(
        &token,
        "policy.list",
        json!({"after":"","limit":50}),
        6,
        Some((stale, true)),
    );
    rejected(&call(&mut db, &g, &mut host, old).await);
    assert_eq!(
        call(&mut db, &g, &mut host, list(&token)).await["result"]["structuredContent"]["revision"]
            ["text"],
        "2"
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn revoking_admin_after_independent_read_and_review_blocks_the_change() {
    let store = 777;
    let (mut db, mut device) = setup(store).await;
    let (token, current) = login(&mut db, store, &mut device, 7, Profile::Admin).await;
    adopt(&mut db, store, &[(LIST, Tier::Passkey)]).await;
    let g = configured(store, || NOW);
    let mut host = Host::default();
    let submit = |id| {
        question(
            &token,
            "policy.reset",
            json!({"action":CUSTOM,"expected_revision":"1","preview":false,"request_key":"reset"}),
            id,
            None,
        )
    };
    call(&mut db, &g, &mut host, submit(1)).await;
    let disclosure = approve(&mut db, &g, &mut host, current, &mut device).await;
    assert!(!disclosure.contains("passkey") && !disclosure.contains("routine"));
    call(&mut db, &g, &mut host, submit(2)).await;
    let private = std::mem::take(&mut host.reviewer);
    let review = reviewer(current, &private);
    let write = g
        .start_approval(&mut db, review, &registry(), &mut host)
        .await
        .unwrap();
    assert!(write.message.contains("passkey") && write.message.contains("routine"));
    let loads = host.loads;
    let session = pg::run(
        &mut db,
        store,
        Fixture,
        async |_, a: &mut Access<Terms, Fixture>| {
            let session = a.resume(current.actor, current.key)?;
            let admin = a.sign_in(
                Actor {
                    person: 1,
                    ..current.actor
                },
                NOW,
                NOW + 2,
            )?;
            let revoke = Action::Manage(Change::Revoke(7, Profile::Admin));
            let id = a.propose(admin, NOW, NOW + 1, revoke.clone())?;
            a.confirm(admin, NOW, id, &id, revoke)?;
            Ok(session)
        },
    )
    .await
    .unwrap();
    assert!(
        g.start_approval(&mut db, review, &registry(), &mut host)
            .await
            .is_err()
    );
    assert!(
        g.approve(
            &mut db,
            review,
            write.reference,
            &assertion(&mut device, write.options),
            &registry(),
            &mut host
        )
        .await
        .is_err()
    );
    assert_eq!(host.loads, loads);
    let mut tx = db.begin().await.unwrap();
    assert!(
        pg::policy::for_owner::<Terms>(&mut tx, session, NOW)
            .await
            .is_err()
    );
    let revision: i64 =
        sqlx::query_scalar("SELECT revision FROM baskrel_access.policies WHERE store=777")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(revision, 1);
}
