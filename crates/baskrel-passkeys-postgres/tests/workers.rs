use baskrel_access::{Access, Actor, Operation, Permission, Profile, Protection, Session};
use baskrel_access_postgres::{self as pg, StoredOperation, StoredPermission};
use baskrel_passkeys::{Passkeys, PublicKeyCredential};
use baskrel_passkeys_postgres::{self as storage, Kind, Reference, Site, Staff};
use sqlx::{Connection, PgConnection};
use std::collections::BTreeSet;
use webauthn_authenticator_rs::{
    prelude::{Url, WebauthnAuthenticator},
    softpasskey::SoftPasskey,
};

const RP: &str = "staff.example.com";
const ORIGIN: &str = "https://staff.example.com";
fn origin() -> Url {
    Url::parse(ORIGIN).unwrap()
}
type Directory = Access<Edit, Passkeys>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Edit;
impl Permission for Edit {
    fn protection(self) -> Protection {
        Protection::Confirm
    }
}
impl StoredPermission for Edit {
    fn code(self) -> u32 {
        1
    }
    fn from_code(c: u32) -> Option<Self> {
        (c == 1).then_some(Edit)
    }
}
impl Operation for Edit {
    type Permission = Edit;
    fn permission(&self) -> Edit {
        Edit
    }
    fn target(&self) -> u64 {
        8
    }
    fn in_scope(&self, _: Actor, _: &BTreeSet<Edit>) -> bool {
        true
    }
}
impl StoredOperation for Edit {
    fn command_id(&self) -> u64 {
        1
    }
    fn encode(&self) -> Vec<u8> {
        vec![1]
    }
    fn decode(b: &[u8]) -> Option<Self> {
        (b == [1]).then_some(Edit)
    }
}
async fn connection() -> PgConnection {
    PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap()
}
fn worker() -> Site {
    Site::new(RP, ORIGIN, || 10).unwrap()
}
async fn setup(store: u64) -> (PgConnection, Staff) {
    let mut db = connection().await;
    pg::migrate(&mut db).await.unwrap();
    storage::migrate(&mut db).await.unwrap();
    let staff = Staff {
        actor: Actor {
            store,
            person: 7,
            profile: Profile::Admin,
            client: 42,
        },
        binding: [5; 32],
    };
    pg::bootstrap(
        &mut db,
        Access::<Edit, ()>::bootstrap(store, 7, [Edit], store as u128, ()),
    )
    .await
    .unwrap();
    (db, staff)
}
async fn enroll(db: &mut PgConnection, staff: Staff, device: &mut SoftPasskey) -> Vec<u8> {
    let (options, reference) = worker()
        .run(db, staff, async |tx, _: &mut Directory, account| {
            account.start_registration(tx, "Staff", 100).await
        })
        .await
        .unwrap();
    let response = device.do_registration(origin(), options).unwrap();
    let attempt = worker()
        .claim(db, staff, Kind::Registration, &reference)
        .await
        .unwrap();
    worker()
        .run(db, staff, async move |tx, _: &mut Directory, account| {
            account.finish_registration(tx, attempt, &response).await
        })
        .await
        .unwrap()
}
async fn login_request(
    db: &mut PgConnection,
    staff: Staff,
    device: &mut SoftPasskey,
) -> (Reference, PublicKeyCredential) {
    let (options, reference) = worker()
        .run(db, staff, async |tx, _: &mut Directory, account| {
            account.start_login(tx, 100).await
        })
        .await
        .unwrap();
    (
        reference,
        device.do_authentication(origin(), options).unwrap(),
    )
}
async fn login(
    db: &mut PgConnection,
    staff: Staff,
    (reference, response): (Reference, PublicKeyCredential),
) -> Result<Session, pg::Error> {
    let attempt = worker().claim(db, staff, Kind::Login, &reference).await?;
    worker()
        .run(
            db,
            staff,
            async move |_, access: &mut Directory, account| {
                account.finish_login(access, attempt, &response, 200)
            },
        )
        .await
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn login_survives_restart_binds_client_and_preserves_latest_counter() {
    let (mut db, staff) = setup(101).await;
    let mut device = SoftPasskey::new(true);
    enroll(&mut db, staff, &mut device).await;
    let older = login_request(&mut db, staff, &mut device).await;
    let newer = login_request(&mut db, staff, &mut device).await;
    db.close().await.unwrap();
    let mut db = connection().await;
    let mut other = staff;
    other.actor.client += 1;
    assert!(
        worker()
            .claim(&mut db, other, Kind::Login, &newer.0)
            .await
            .is_err()
    );
    let session = login(&mut db, staff, newer).await.unwrap();
    assert_eq!(session.actor(), staff.actor);
    let reference = older.0;
    assert!(login(&mut db, staff, older).await.is_err());
    assert!(
        worker()
            .claim(&mut db, staff, Kind::Login, &reference)
            .await
            .is_err()
    );
}

use baskrel_access::{Challenge, Request};

async fn active(db: &mut PgConnection, staff: Staff, device: &mut SoftPasskey) -> Session {
    let (id, response) = login_request(db, staff, device).await;
    login(db, staff, (id, response)).await.unwrap()
}
async fn propose(db: &mut PgConnection, staff: Staff, s: Session) -> Challenge {
    worker()
        .run(db, staff, async |_, access: &mut Directory, _| {
            Ok(access.propose(s, 10, 110, Request::Perform(Edit))?)
        })
        .await
        .unwrap()
}
async fn prompt(
    db: &mut PgConnection,
    staff: Staff,
    s: Session,
    c: Challenge,
    device: &mut SoftPasskey,
) -> (Reference, PublicKeyCredential) {
    let (options, id) = worker()
        .run(db, staff, async |tx, a: &mut Directory, account| {
            let review = a.review_for_approval(s, 10, c, &Request::Perform(Edit))?;
            account.start_approval(tx, review, 90).await
        })
        .await
        .unwrap();
    (id, device.do_authentication(origin(), options).unwrap())
}
async fn submit(
    db: &mut PgConnection,
    staff: Staff,
    s: Session,
    c: Challenge,
    (id, response): (Reference, PublicKeyCredential),
    fail: bool,
) -> Result<pg::Delivery, pg::Error> {
    let attempt = worker().claim(db, staff, Kind::Approval, &id).await?;
    worker()
        .run(db, staff, async move |tx, a: &mut Directory, account| {
            let challenge = a.challenge(s, c.key())?;
            let proof = account.proof(challenge, attempt, response)?;
            pg::execute(
                tx,
                a,
                pg::Confirmation {
                    session: s,
                    challenge: c.key(),
                    proof: &proof,
                    now_ms: 10,
                    current: Edit,
                },
                async |tx, _| {
                    sqlx::query("INSERT INTO baskrel_passkeys.test_edits VALUES (8)")
                        .execute(&mut **tx)
                        .await?;
                    if fail {
                        return Err(pg::Error::Conflict);
                    }
                    Ok(())
                },
            )
            .await
        })
        .await
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn rollback_burns_the_signature_then_one_worker_can_commit_a_fresh_approval() {
    let (mut db, staff) = setup(102).await;
    sqlx::query("CREATE TABLE baskrel_passkeys.test_edits (id bigint)")
        .execute(&mut db)
        .await
        .unwrap();
    let mut device = SoftPasskey::new(true);
    enroll(&mut db, staff, &mut device).await;
    let session = active(&mut db, staff, &mut device).await;
    let c = propose(&mut db, staff, session).await;
    let first = prompt(&mut db, staff, session, c, &mut device).await;
    let id = first.0;
    assert!(matches!(
        submit(&mut db, staff, session, c, first, true).await,
        Err(pg::Error::Conflict)
    ));
    assert!(
        worker()
            .claim(&mut db, staff, Kind::Approval, &id)
            .await
            .is_err()
    );
    let fresh = prompt(&mut db, staff, session, c, &mut device).await;
    let mut second = connection().await;
    let (a, b) = tokio::join!(
        submit(&mut db, staff, session, c, fresh.clone(), false),
        submit(&mut second, staff, session, c, fresh, false)
    );
    assert!(matches!(
        (a, b),
        (Ok(pg::Delivery::Committed), Err(pg::Error::Invalid))
            | (Err(pg::Error::Invalid), Ok(pg::Delivery::Committed))
    ));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM baskrel_passkeys.test_edits")
            .fetch_one(&mut db)
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn recovery_rolls_back_together_then_invalidates_even_an_already_claimed_login() {
    let (mut db, staff) = setup(103).await;
    let mut device = SoftPasskey::new(true);
    enroll(&mut db, staff, &mut device).await;
    let s = active(&mut db, staff, &mut device).await;
    let c = propose(&mut db, staff, s).await;
    let (id, response) = login_request(&mut db, staff, &mut device).await;
    let attempt = worker()
        .claim(&mut db, staff, Kind::Login, &id)
        .await
        .unwrap();
    let (pending, _) = prompt(&mut db, staff, s, c, &mut device).await;
    let mut second = connection().await;
    let result = worker()
        .run(
            &mut second,
            staff,
            async |tx, a: &mut Directory, account| {
                assert_eq!(account.reset(tx, a).await?, 1);
                Err::<(), _>(pg::Error::Conflict)
            },
        )
        .await;
    assert!(matches!(result, Err(pg::Error::Conflict)));
    worker()
        .run(
            &mut second,
            staff,
            async |tx, a: &mut Directory, account| {
                a.resume(staff.actor, s.key())?;
                a.challenge(s, c.key())?;
                assert_eq!(account.reset(tx, a).await?, 1);
                Ok(())
            },
        )
        .await
        .unwrap();
    assert!(
        worker()
            .claim(&mut db, staff, Kind::Approval, &pending)
            .await
            .is_err()
    );
    assert!(
        worker()
            .run(
                &mut db,
                staff,
                async move |_, a: &mut Directory, account| {
                    account.finish_login(a, attempt, &response, 200)
                }
            )
            .await
            .is_err()
    );
    worker()
        .run(&mut db, staff, async |tx, a: &mut Directory, account| {
            assert!(a.resume(staff.actor, s.key()).is_err());
            assert!(a.challenge(s, c.key()).is_err());
            assert!(account.start_login(tx, 100).await.is_err());
            Ok(())
        })
        .await
        .unwrap();
    let mut replacement = SoftPasskey::new(true);
    enroll(&mut db, staff, &mut replacement).await;
    assert_eq!(
        active(&mut db, staff, &mut replacement).await.actor(),
        staff.actor
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn losing_one_key_requires_fresh_sign_in_but_retains_the_other_device() {
    let (mut db, staff) = setup(104).await;
    let mut device = SoftPasskey::new(true);
    let lost = enroll(&mut db, staff, &mut device).await;
    let mut backup = SoftPasskey::new(true);
    enroll(&mut db, staff, &mut backup).await;
    let s = active(&mut db, staff, &mut device).await;
    let pending = login_request(&mut db, staff, &mut device).await;
    worker()
        .run(&mut db, staff, async |tx, a: &mut Directory, account| {
            assert_eq!(account.revoke_key(tx, a, &lost).await?, 1);
            assert!(a.resume(staff.actor, s.key()).is_err());
            Ok(())
        })
        .await
        .unwrap();
    assert!(login(&mut db, staff, pending).await.is_err());
    assert_eq!(
        active(&mut db, staff, &mut backup).await.actor(),
        staff.actor
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn an_id_already_issued_under_this_rp_cannot_be_enrolled_again() {
    use sha2::{Digest, Sha256};
    let (mut db, staff) = setup(105).await;
    let mut device = SoftPasskey::new(true);
    let (options, id) = worker()
        .run(&mut db, staff, async |tx, _: &mut Directory, account| {
            account.start_registration(tx, "Staff", 100).await
        })
        .await
        .unwrap();
    let response = device.do_registration(origin(), options).unwrap();
    // Simulate an existing credential with the same id elsewhere on this relying party.
    let digest = Sha256::digest(&response.raw_id);
    sqlx::query("INSERT INTO baskrel_passkeys.issued(rp,digest) VALUES ($1,$2)")
        .bind(RP)
        .bind(digest.as_slice())
        .execute(&mut db)
        .await
        .unwrap();
    let attempt = worker()
        .claim(&mut db, staff, Kind::Registration, &id)
        .await
        .unwrap();
    let result = worker()
        .run(
            &mut db,
            staff,
            async move |tx, _: &mut Directory, account| {
                account.finish_registration(tx, attempt, &response).await
            },
        )
        .await;
    assert!(result.is_err());
    assert!(
        worker()
            .run(&mut db, staff, async |tx, _: &mut Directory, account| {
                account.start_login(tx, 100).await
            })
            .await
            .is_err()
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn held_attempt_cannot_outlive_a_newer_clock_observation_on_another_worker() {
    let (mut db, staff) = setup(106).await;
    let mut device = SoftPasskey::new(true);
    enroll(&mut db, staff, &mut device).await;
    let (id, response) = login_request(&mut db, staff, &mut device).await;
    let held = worker()
        .claim(&mut db, staff, Kind::Login, &id)
        .await
        .unwrap();
    let later = Site::new(RP, ORIGIN, || 100).unwrap();
    let mut other = connection().await;
    assert!(
        later
            .claim(&mut other, staff, Kind::Login, &id)
            .await
            .is_err()
    );
    let result = worker()
        .run(
            &mut db,
            staff,
            async move |_, a: &mut Directory, account| {
                account.finish_login(a, held, &response, 200)
            },
        )
        .await;
    assert!(result.is_err());
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_review_for_a_different_client_cannot_issue_options() {
    let (mut db, staff) = setup(107).await;
    let mut device = SoftPasskey::new(true);
    enroll(&mut db, staff, &mut device).await;
    let s = active(&mut db, staff, &mut device).await;
    let c = propose(&mut db, staff, s).await;
    let mut other = staff;
    other.actor.client += 1;
    let result = worker()
        .run(&mut db, other, async |tx, a: &mut Directory, account| {
            let review = a.review_for_approval(s, 10, c, &Request::Perform(Edit))?;
            account.start_approval(tx, review, 90).await
        })
        .await;
    assert!(result.is_err());
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn interrupted_initial_enrollment_can_resume_but_revocation_never_reopens_it() {
    let (mut db, staff) = setup(126).await;
    worker()
        .run(&mut db, staff, async |tx, _: &mut Directory, account| {
            assert!(account.first_enrollment_pending()?);
            account.start_registration(tx, "Staff", 100).await?;
            Ok(())
        })
        .await
        .unwrap();
    worker()
        .run(&mut db, staff, async |_, _: &mut Directory, account| {
            assert!(account.first_enrollment_pending()?);
            Ok(())
        })
        .await
        .unwrap();
    let credential = enroll(&mut db, staff, &mut SoftPasskey::new(true)).await;
    worker()
        .run(&mut db, staff, async |tx, a: &mut Directory, account| {
            assert!(!account.first_enrollment_pending()?);
            account.revoke_key(tx, a, &credential).await?;
            Ok(())
        })
        .await
        .unwrap();
    worker()
        .run(&mut db, staff, async |_, _: &mut Directory, account| {
            assert!(!account.first_enrollment_pending()?);
            Ok(())
        })
        .await
        .unwrap();
}
