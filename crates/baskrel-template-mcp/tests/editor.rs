use baskrel_access::{Access, Actor, Challenge, Outcome, Profile, Request, Session, Verifier};
use baskrel_mcp::{Error, Staff};
use baskrel_previews::{Document, Vault};
use baskrel_template_mcp::*;
use serde_json::json;

struct Device;
impl Verifier for Device {
    type Proof = Challenge;
    fn verify(&self, c: Challenge, p: &Challenge) -> bool {
        c == *p
    }
}
fn setup(grants: Vec<Grant>) -> (Access<Command, Device>, Session) {
    let mut a = Access::bootstrap(1, 1, grants, 7, Device);
    let s = a
        .sign_in(
            Actor {
                store: 1,
                person: 1,
                client: 3,
                profile: Profile::Admin,
            },
            1,
            10000,
        )
        .unwrap();
    (a, s)
}
fn staff(a: &mut Access<Command, Device>, s: Session) -> Staff<'_, Command, Device> {
    Staff {
        access: Some(a),
        session: s,
        now_ms: 10,
        expires_ms: 20,
    }
}
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Layout {
    enabled: bool,
    name: String,
}
fn record(store: u64, rev: u64) -> Record {
    Record::new(
        Identity {
            store,
            id: 7,
            key: "email.news".into(),
            revision: rev,
            kind: Kind::Email,
        },
        &Layout {
            enabled: true,
            name: "Hi".into(),
        },
        json!(["name"]),
        |l| {
            if l.name.is_empty() {
                return Err(Error::InvalidArguments);
            }
            Ok(Document::Html(l.name.clone()))
        },
    )
    .unwrap()
}
fn args(patch: &str) -> String {
    json!({"key":"email.news","revision":"2","patch":patch}).to_string()
}
const VIEW: Grant = Grant::Inspect(Kind::Email);
const PUBLISH: Grant = Grant::Publish(Kind::Email);
#[test]
fn preview_is_keyed_and_readers_cannot_publish_or_escape_the_schema() {
    let (mut a, s) = setup(vec![VIEW]);
    let mut vault = Vault::default();
    let r = record(1, 2);
    let call =
        |a: &mut _, vault: &mut _, name: &str, p: &str| r.call(staff(a, s), name, &args(p), vault);
    let preview = call(
        &mut a,
        &mut vault,
        "templates.preview",
        r#"{"name":"Welcome"}"#,
    )
    .unwrap();
    let path = preview.result()["structuredContent"]["preview_path"]["text"]
        .as_str()
        .unwrap();
    assert_eq!(vault.read(s, 10, path).unwrap().bytes(), b"Welcome");
    assert!(!preview.result().to_string().contains("Welcome"));
    assert!(matches!(
        call(&mut a, &mut vault, "templates.publish", "{}"),
        Err(Error::UnknownTool)
    ));
    for bad in [
        r#"{"enabled":true,"enabled":false}"#,
        r#"{"name":""}"#,
        r#"{"to":"somebody"}"#,
        "[]",
        r#"{"enabled":1}"#,
    ] {
        assert!(call(&mut a, &mut vault, "templates.preview", bad).is_err());
    }
    assert!(
        record(2, 2)
            .call(
                staff(&mut a, s),
                "templates.preview",
                &args("{}"),
                &mut vault
            )
            .is_err()
    );
}
#[test]
fn approval_locks_store_revision_and_every_edit() {
    let (mut a, s) = setup(vec![VIEW, PUBLISH]);
    let r = record(1, 2);
    let patch = r#"{"enabled":false,"name":"New"}"#;
    let mut v = Vault::default();
    let challenge = r
        .call(staff(&mut a, s), "templates.publish", &args(patch), &mut v)
        .unwrap()
        .challenge()
        .unwrap();
    let cmd = r.publication(patch).unwrap();
    assert_ne!(cmd, record(1, 3).publication(patch).unwrap());
    assert_ne!(cmd, r.publication(r#"{"enabled":false}"#).unwrap());
    let Outcome::Permit(auth) = a
        .confirm(s, 11, challenge, &challenge, Request::Perform(cmd))
        .unwrap()
    else {
        panic!()
    };
    let (actor, identity, layout) = r.approved(auth).unwrap().into_parts();
    assert_eq!(r.identity(), &identity);
    assert_eq!(actor.person, 1);
    assert_eq!(layout, json!({"enabled":false,"name":"New"}));
    assert!(
        record(1, 3)
            .call(
                Staff {
                    now_ms: 12,
                    ..staff(&mut a, s)
                },
                "templates.publish",
                &args(patch),
                &mut v
            )
            .is_err()
    );
}

#[test]
fn revoking_the_editing_profile_cancels_a_pending_change() {
    use baskrel_access::Change;
    let (mut a, admin) = setup(vec![VIEW, PUBLISH]);
    for edit in [
        Change::Create(2, [VIEW, PUBLISH].into()),
        Change::Assign(2, Profile::Staff(2)),
    ] {
        let change = Request::Manage(edit);
        let c = a.propose(admin, 2, 30, change.clone()).unwrap();
        a.confirm(admin, 2, c, &c, change).unwrap();
    }
    let user = a
        .sign_in(
            Actor {
                store: 1,
                person: 2,
                client: 3,
                profile: Profile::Staff(2),
            },
            3,
            1000,
        )
        .unwrap();
    let r = record(1, 2);
    let patch = r#"{"enabled":false}"#;
    let c = r
        .call(
            staff(&mut a, user),
            "templates.publish",
            &args(patch),
            &mut Vault::default(),
        )
        .unwrap()
        .challenge()
        .unwrap();
    let revoke = Request::Manage(Change::Revoke(2, Profile::Staff(2)));
    let d = a.propose(admin, 11, 30, revoke.clone()).unwrap();
    a.confirm(admin, 11, d, &d, revoke).unwrap();
    assert!(
        a.confirm(
            user,
            12,
            c,
            &c,
            Request::Perform(r.publication(patch).unwrap())
        )
        .is_err()
    );
}

#[test]
fn thermal_receipts_need_their_own_read_and_publish_grants() {
    let receipt = Record::new(
        Identity {
            store: 1,
            id: 7,
            key: "receipt".into(),
            revision: 1,
            kind: Kind::Receipt,
        },
        &Layout {
            enabled: true,
            name: "Receipt".into(),
        },
        json!({}),
        |l| Ok(Document::Html(l.name.clone())),
    )
    .unwrap();
    let patch = json!({"key":"receipt","revision":"1","patch":r#"{"name":"Updated"}"#}).to_string();
    let mut vault = Vault::default();
    let (mut access, session) = setup(vec![
        VIEW,
        PUBLISH,
        Grant::Inspect(Kind::Invoice),
        Grant::Publish(Kind::Invoice),
    ]);
    assert!(
        receipt
            .call(
                staff(&mut access, session),
                "templates.preview",
                &patch,
                &mut vault
            )
            .is_err()
    );
    let read = Grant::Inspect(Kind::Receipt);
    let (mut access, session) = setup(vec![read, PUBLISH]);
    assert!(
        receipt
            .call(
                staff(&mut access, session),
                "templates.preview",
                &patch,
                &mut vault
            )
            .is_ok()
    );
    assert!(
        receipt
            .call(
                staff(&mut access, session),
                "templates.publish",
                &patch,
                &mut vault
            )
            .is_err()
    );
    let (mut access, session) = setup(vec![read, Grant::Publish(Kind::Receipt)]);
    let reply = receipt
        .call(
            staff(&mut access, session),
            "templates.publish",
            &patch,
            &mut vault,
        )
        .unwrap();
    assert!(reply.challenge().is_some());
}

#[test]
fn combined_authority_gets_the_identical_validated_draft_and_untrusted_inputs() {
    use baskrel_mcp::Field;
    let r = record(1, 2);
    let (layout, proof) = r.draft(r#"{"name":"Revised"}"#).unwrap();
    assert_eq!(proof.bytes(), b"Revised");
    assert_eq!(layout, json!({"enabled":true,"name":"Revised"}));
    let fields = r.inspect::<Grant>();
    let Field::Untrusted { text, .. } = &fields["layout"] else {
        panic!()
    };
    assert_eq!(
        &serde_json::from_str::<serde_json::Value>(text).unwrap(),
        r.layout()
    );
    assert_ne!(r.layout(), &layout);
    for raw in [
        r#"{"name":""}"#,
        r#"{"name":"A","name":"B"}"#,
        r#"{"to":"x"}"#,
    ] {
        assert!(r.draft(raw).is_err());
    }
}
