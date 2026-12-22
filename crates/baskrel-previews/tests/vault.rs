use baskrel_access::{
    Access, Actor, Challenge, Change, Operation, Permission, Profile, Protection, Request, Session,
    Verifier,
};
use baskrel_previews::{Document, Error, Vault};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Preview;
impl Permission for Preview {
    fn protection(self) -> Protection {
        Protection::Routine
    }
}
impl Operation for Preview {
    type Permission = Self;
    fn permission(&self) -> Preview {
        *self
    }
    fn target(&self) -> u64 {
        1
    }
    fn in_scope(&self, _: Actor, _: &BTreeSet<Preview>) -> bool {
        true
    }
}
struct TestDevice;
impl Verifier for TestDevice {
    type Proof = Challenge;
    fn verify(&self, c: Challenge, p: &Challenge) -> bool {
        c == *p
    }
}

// One staff member, two profiles, and two distinct sign-ins with the same actor.
fn sessions() -> (Session, Session, Session) {
    let mut directory = Access::<Preview, _>::bootstrap(1, 1, [Preview], 7, TestDevice);
    let owner = Actor {
        store: 1,
        person: 1,
        profile: Profile::Admin,
        client: 3,
    };
    let admin = directory.sign_in(owner, 0, 36_000_000).unwrap();
    for id in [1, 2] {
        for change in [
            Change::Create(id, [Preview].into()),
            Change::Assign(2, Profile::Staff(id)),
        ] {
            let request = Request::Manage(change);
            let challenge = directory.propose(admin, 1, 30, request.clone()).unwrap();
            directory
                .confirm(admin, 1, challenge, &challenge, request)
                .unwrap();
        }
    }
    let mut login = |id| {
        directory
            .sign_in(
                Actor {
                    person: 2,
                    profile: Profile::Staff(id),
                    ..owner
                },
                2,
                36_000_000,
            )
            .unwrap()
    };
    (login(1), login(1), login(2))
}

#[test]
fn one_session_and_exact_opaque_path_can_read_until_the_exclusive_deadline() {
    let (owner, second, switched) = sessions();
    let mut vault = Vault::default();
    let path = vault
        .issue(owner, 10, Document::Pdf(vec![0, 255, 42]))
        .unwrap();
    let key = path.strip_prefix("/preview/").unwrap();
    assert!(
        key.len() == 64
            && key
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    );
    let document = vault.read(owner, 28_800_009, &path).unwrap();
    assert_eq!(document.content_type(), "application/pdf");
    assert_eq!(document.bytes(), [0, 255, 42]);
    for other in [second, switched] {
        assert!(vault.read(other, 10, &path).is_none());
    }
    for invalid in [
        key.to_string(),
        format!("{path}/"),
        format!("{path}?v=1"),
        format!("{path}#a"),
        format!("/x/{key}"),
    ] {
        assert!(vault.read(owner, 10, &invalid).is_none());
    }
    assert!(vault.read(owner, 9, &path).is_none());
    assert!(vault.read(owner, 28_800_010, &path).is_none());
}

#[test]
fn repeated_previews_are_independent_and_do_not_displace_live_documents() {
    let (owner, _, _) = sessions();
    let mut vault = Vault::default();
    let first = vault
        .issue(owner, 10, Document::Html("Aperçu".into()))
        .unwrap();
    let second = vault
        .issue(owner, 10, Document::Report("Résumé".into()))
        .unwrap();
    assert!(first != second);
    for (path, expected) in [(&first, "Aperçu"), (&second, "Résumé")] {
        let doc = vault.read(owner, 10, path).unwrap();
        assert_eq!(doc.content_type(), "text/html; charset=utf-8");
        assert_eq!(doc.bytes(), expected.as_bytes());
    }
    for _ in 2..128 {
        vault
            .issue(owner, 10, Document::Html("example".into()))
            .unwrap();
    }
    assert!(matches!(
        vault.issue(owner, 11, Document::Html("one more".into())),
        Err(Error::Capacity)
    ));
    assert!(vault.read(owner, 28_800_009, &first).is_some());
    assert!(matches!(
        vault.issue(owner, 28_800_009, Document::Pdf(vec![1])),
        Err(Error::Capacity)
    ));
    assert!(
        vault
            .issue(owner, 28_800_010, Document::Pdf(vec![1]))
            .is_ok()
    );
    assert!(vault.read(owner, 28_800_010, &first).is_none());
}

#[test]
fn aggregate_memory_and_clock_errors_fail_closed() {
    let (owner, _, _) = sessions();
    let mut vault = Vault::default();
    for invalid in [-1, i64::MAX] {
        assert!(vault.issue(owner, invalid, Document::Pdf(vec![1])).is_err());
    }
    vault.issue(owner, 10, Document::Pdf(vec![1])).unwrap();
    assert!(matches!(
        vault.issue(owner, 11, Document::Pdf(vec![0; 16 * 1024 * 1024])),
        Err(Error::Capacity)
    ));
    assert!(
        vault
            .issue(owner, 12, Document::Report("preview".into()))
            .is_ok()
    );
}

#[test]
fn shutdown_waits_for_newer_previews_without_extending_older_keys() {
    use std::time::Duration;
    let (owner, _, _) = sessions();
    let mut vault = Vault::default();
    assert_eq!(vault.remaining(0), Duration::ZERO);
    let first = vault
        .issue(owner, 0, Document::Report("first".into()))
        .unwrap();
    let last = vault
        .issue(owner, 3_600_000, Document::Html("later".into()))
        .unwrap();
    assert!(vault.read(owner, 28_800_000, &first).is_none());
    assert!(vault.read(owner, 28_800_000, &last).is_some());
    assert_eq!(vault.remaining(28_800_000), Duration::from_secs(3600));
    assert_eq!(vault.remaining(32_400_000), Duration::ZERO);
    assert_eq!(vault.remaining(32_400_001), Duration::ZERO);
}
