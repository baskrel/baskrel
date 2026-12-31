#![cfg(feature = "mcp")]

use baskrel_access::{
    Access, Actor, Challenge, Effect, Kind, Operation, Policy, Profile, Request, Session, Tier,
    Verifier,
};
use baskrel_mcp::{Error, Staff};
use baskrel_shipping_postgres::mcp::{
    ShippingCommand,
    ShippingPermission::{self, ReadSettings, ReplaceSettings},
    ShippingSnapshot, registry, tools as definitions,
};
use baskrel_shipping_postgres::{Settings, load, migrate};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, Postgres, Transaction};
use std::collections::BTreeSet;

const GET: &str = "shipping.get_settings";
const REPLACE: &str = "shipping.replace_settings";
const STORE: u64 = 717;

struct NoProof;
impl Verifier for NoProof {
    type Proof = ();
    fn verify(&self, _: Challenge, _: &()) -> bool {
        false
    }
}

struct StaffSession {
    access: Access<ShippingCommand, NoProof>,
    session: Session,
    visible: fn(&Settings) -> bool,
}

impl StaffSession {
    fn new(store: u64, grants: impl IntoIterator<Item = ShippingPermission>) -> Self {
        let actor = Actor {
            store,
            person: 42,
            profile: Profile::Admin,
            client: 5,
        };
        let mut access = Access::bootstrap(store, 42, grants, 17, NoProof);
        let session = access.sign_in(actor, 0, 1000).unwrap();
        Self {
            access,
            session,
            visible: |_| true,
        }
    }

    fn staff(&mut self) -> Staff<'_, ShippingCommand, NoProof> {
        Staff {
            access: Some(&mut self.access),
            session: self.session,
            now_ms: 1,
            expires_ms: 100,
        }
    }

    async fn call(
        &mut self,
        tx: &mut Transaction<'_, Postgres>,
        name: &str,
        args: &Value,
    ) -> Result<Value, Error> {
        let store = self.session.actor().store;
        let visible = self.visible;
        let tools = registry()?;
        let call = tools.begin(self.staff(), name, &args.to_string())?;
        let snapshot = ShippingSnapshot::load(tx, store, visible).await?;
        let response = call
            .complete_async(1, &snapshot, async |permit| {
                permit.into_parts().1.apply(tx).await
            })
            .await?;
        Ok(response.result()["structuredContent"].clone())
    }
}

fn replacement(revision: &str, settings: &Value, preview: bool) -> Value {
    json!({
        "expected_revision": revision,
        "settings_json": settings.to_string(),
        "preview": preview,
        "request_key": if preview { "" } else if revision.is_empty() { "create" } else { "edit" }
    })
}

fn quebec() -> Value {
    json!({
        "currency": "CAD",
        "zones": [
            {"id": "4", "priority": 1, "rules": [
                {"country":"CA","region":"QC","postal":"G1*"},
                {"country":"CA","region":"","postal":""}
            ]},
            {"id": "2", "priority": 7, "rules": [{"country":"US","region":"","postal":""}]}
        ],
        "rates": [
            {"zone":"4", "service":"10", "tax_class":"2", "expires_ns":"2000000000000000123", "formula":{"flat":{"fee":"750"}}},
            {"zone":"4", "service":"20", "tax_class":"2", "expires_ns":"2000000000000000123", "formula":{"percentage_clamped":{"bps":"1000","minimum":"500","maximum":"1200"}}},
            {"zone":"4", "service":"30", "tax_class":"2", "expires_ns":"2000000000000000123", "formula":{"local_pickup":{"fee":"0","location_id":"7"}}},
            {"zone":"4", "service":"40", "tax_class":"2", "expires_ns":"2000000000000000123", "formula":{"free_threshold":{"free_from":"5000"}}}
        ],
        "excluded_classes": ["18446744073709551615", "9"]
    })
}

fn terms(output: &Value, field: &str) -> Value {
    serde_json::from_str(output[field]["text"].as_str().unwrap()).unwrap()
}

// The store attaches the read and replace effects to its command envelope.
#[derive(Clone, Eq, PartialEq)]
struct Edit(ShippingCommand);
impl Operation for Edit {
    type Permission = ShippingPermission;
    fn permission(&self) -> ShippingPermission {
        self.0.permission()
    }
    fn target(&self) -> u64 {
        self.0.target()
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<ShippingPermission>) -> bool {
        self.0.in_scope(actor, grants)
    }
    fn policy_terms(&self) -> Option<(u64, &[u32])> {
        Some((1, &[1, 2]))
    }
}

fn ask_access(actor: Actor) -> (Access<Edit, NoProof>, Session) {
    let mut access = Access::bootstrap(
        STORE,
        actor.person,
        [ReadSettings, ReplaceSettings],
        18,
        NoProof,
    );
    let effects = [1, 2].map(|code| Effect {
        code,
        kind: Kind::Configurable,
    });
    access
        .install_policy(Policy::new(1, actor.person, &effects, &[(2, Tier::Ask)]).unwrap())
        .unwrap();
    let session = access.sign_in(actor, 0, 1000).unwrap();
    (access, session)
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn hidden_or_stale_shipping_settings_cannot_replace() {
    let mut editor = StaffSession::new(STORE, [ReadSettings, ReplaceSettings]);
    let tools = registry().unwrap();
    for grants in [[ReadSettings], [ReplaceSettings]] {
        let mut restricted = StaffSession::new(STORE, grants);
        assert!(matches!(
            tools.begin(restricted.staff(), REPLACE, "{}"),
            Err(Error::UnknownTool)
        ));
    }
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let mut settings = quebec();
    let create = replacement("", &settings, false);
    editor.call(&mut tx, REPLACE, &create).await.unwrap();
    let original = load(&mut tx, 717).await.unwrap().unwrap();
    assert_eq!(original.revision, 1);
    let read = editor.call(&mut tx, GET, &json!({})).await.unwrap();
    assert_eq!(terms(&read, "settings_json"), settings);
    assert_eq!(read["revision"]["text"], "1");

    let mut scoped = StaffSession::new(STORE, [ReadSettings, ReplaceSettings]);
    scoped.visible = |s| !s.excluded_classes.contains(&9);
    let mut partial = settings.clone();
    partial["excluded_classes"].as_array_mut().unwrap().pop();
    for revision in ["1", ""] {
        let result = scoped
            .call(&mut tx, REPLACE, &replacement(revision, &partial, false))
            .await;
        assert_eq!(result, Err(Error::Unavailable));
    }
    scoped.visible = |s| !s.excluded_classes.contains(&11);
    partial["excluded_classes"] = json!(["11"]);
    let disallowed = scoped
        .call(&mut tx, REPLACE, &replacement("1", &partial, true))
        .await;
    assert_eq!(disallowed, Err(Error::Unavailable));
    assert!(editor.call(&mut tx, REPLACE, &create).await.is_err());
    let another_store = ShippingSnapshot::load(&mut tx, 718, |_| true)
        .await
        .unwrap();
    assert!(matches!(
        tools.call(editor.staff(), GET, "{}", &another_store, |_| panic!()),
        Err(Error::Denied(_))
    ));

    settings["rates"].as_array_mut().unwrap().pop();
    settings["rates"][0]["formula"]["flat"]["fee"] = json!("825");
    let mut narrowed = settings.clone();
    narrowed["zones"][0]["rules"] = json!([{"country":"CA","region":"QC","postal":"G2*"}]);
    narrowed["zones"].as_array_mut().unwrap().pop();
    narrowed["excluded_classes"].as_array_mut().unwrap().pop();
    let removed = editor
        .call(&mut tx, REPLACE, &replacement("1", &narrowed, true))
        .await
        .unwrap();
    let removals = terms(&removed, "removed_json");
    assert_eq!(removals["excluded_classes"], json!(["9"]));
    assert_eq!(removals["zones"], json!(["2"]));
    assert_eq!(
        removals["rules"],
        json!([
            {"zone":"4","country":"CA","region":"QC","postal":"G1*"},
            {"zone":"4","country":"CA","region":"","postal":""}
        ])
    );

    let preview = replacement("1", &settings, true);
    let review = editor.call(&mut tx, REPLACE, &preview).await.unwrap();
    assert_eq!(
        terms(&review, "removed_json")["services"],
        json!([{"zone":"4","service":"40"}])
    );
    assert_eq!(terms(&review, "settings_json"), settings);
    assert_eq!(load(&mut tx, 717).await.unwrap().unwrap(), original);

    let edit = replacement("1", &settings, false);
    let tool = definitions()
        .into_iter()
        .find(|t| t.name == REPLACE)
        .unwrap();
    let snapshot = ShippingSnapshot::load(&mut tx, STORE, |_| true)
        .await
        .unwrap();
    let call = tools
        .begin(editor.staff(), REPLACE, &edit.to_string())
        .unwrap();
    let command = (tool.prepare)(&snapshot, call.arguments()).unwrap();
    let (mut access, session) = ask_access(editor.session.actor());
    let decline = access
        .propose(session, 1, 100, Request::Perform(Edit(command.clone())))
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = db.begin().await.unwrap();
    let fresh = ShippingSnapshot::load(&mut tx, STORE, |_| true)
        .await
        .unwrap();
    let checked = Edit(command.rebuild(&fresh).unwrap());
    assert!(
        access
            .answer(session, 2, decline, checked.clone(), false)
            .unwrap()
            .is_none()
    );
    assert_eq!(load(&mut tx, 717).await.unwrap().unwrap(), original);
    let confirm = access
        .propose(session, 3, 100, Request::Perform(checked.clone()))
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = db.begin().await.unwrap();
    let fresh = ShippingSnapshot::load(&mut tx, STORE, |_| true)
        .await
        .unwrap();
    let changed = replacement("1", &narrowed, false);
    let call = tools
        .begin(editor.staff(), REPLACE, &changed.to_string())
        .unwrap();
    let different = (tool.prepare)(&fresh, call.arguments()).unwrap();
    assert!(
        access
            .answer(session, 4, confirm, Edit(different), true)
            .is_err()
    );
    let permit = access
        .answer(
            session,
            4,
            confirm,
            Edit(command.rebuild(&fresh).unwrap()),
            true,
        )
        .unwrap()
        .unwrap();
    let (_, Edit(approved)) = permit.into_parts();
    approved.apply(&mut tx).await.unwrap();
    assert!(access.answer(session, 5, confirm, checked, true).is_err());
    let stale = ShippingSnapshot::load(&mut tx, STORE, |_| true)
        .await
        .unwrap();
    assert!(command.rebuild(&stale).is_err());
    assert!(editor.call(&mut tx, REPLACE, &edit).await.is_err());
    let saved = load(&mut tx, 717).await.unwrap().unwrap();
    assert_eq!(saved.revision, 2);
    assert_eq!(saved.settings.rates.len(), 3);
    assert_eq!(saved.settings.rates[0].revision, 2);
    assert_eq!(saved.settings.rates[1..], original.settings.rates[1..3]);
    assert_eq!(saved.settings.zones, original.settings.zones);
    assert_eq!(
        saved.settings.excluded_classes,
        original.settings.excluded_classes
    );
    assert!(load(&mut tx, 718).await.unwrap().is_none());
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn two_workers_cannot_replace_the_same_revision() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let mut first = PgConnection::connect(&url).await.unwrap();
    let mut second = PgConnection::connect(&url).await.unwrap();
    migrate(&mut first).await.unwrap();
    let mut tx = first.begin().await.unwrap();
    let mut editor = StaffSession::new(719, [ReadSettings, ReplaceSettings]);
    let settings = json!({"currency":"CAD","zones":[],"rates":[],"excluded_classes":[]});
    editor
        .call(&mut tx, REPLACE, &replacement("", &settings, false))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let save = async |db: &mut PgConnection, class: u64| {
        let mut worker = StaffSession::new(719, [ReadSettings, ReplaceSettings]);
        let mut tx = db.begin().await.unwrap();
        let mut changed = settings.clone();
        changed["excluded_classes"] = json!([class.to_string()]);
        let mut edit = replacement("1", &changed, false);
        edit["request_key"] = json!(format!("change-{class}"));
        let result = worker.call(&mut tx, REPLACE, &edit).await;
        if result.is_ok() {
            tx.commit().await.unwrap();
        } else {
            tx.rollback().await.unwrap();
        }
        result.is_ok()
    };
    let (a, b) = tokio::join!(save(&mut first, 9), save(&mut second, 10));
    assert_ne!(a, b);
    let mut tx = first.begin().await.unwrap();
    let saved = load(&mut tx, 719).await.unwrap().unwrap();
    assert_eq!(saved.revision, 2);
    assert_eq!(saved.settings.excluded_classes, [if a { 9 } else { 10 }]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn invalid_preview_and_injected_service_revisions_fail_before_writing() {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let mut editor = StaffSession::new(720, [ReadSettings, ReplaceSettings]);
    let settings = quebec();
    let preview = replacement("", &settings, true);
    let mut invalid = settings.clone();
    invalid["rates"][0]["zone"] = json!("3");
    assert!(
        editor
            .call(&mut tx, REPLACE, &replacement("", &invalid, true))
            .await
            .is_err()
    );
    for extra in [r#""revision":"99","#, r#""service":"1","#] {
        let mut bad = preview.clone();
        bad["settings_json"] = json!(settings.to_string().replacen(
            r#""service":"10""#,
            &format!(r#"{extra}"service":"10""#),
            1
        ));
        assert!(editor.call(&mut tx, REPLACE, &bad).await.is_err());
    }
    let mut edit = replacement("", &settings, false);
    edit["request_key"] = json!("");
    assert!(editor.call(&mut tx, REPLACE, &edit).await.is_err());
    let mut bypass = preview.clone();
    bypass["settings_json"] = json!(r#"["CAD", [], [], []]"#);
    assert!(editor.call(&mut tx, REPLACE, &bypass).await.is_err());
    assert!(load(&mut tx, 720).await.unwrap().is_none());
}
