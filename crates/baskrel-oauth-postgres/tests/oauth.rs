use baskrel_access::*;
use baskrel_access_postgres::{self as pg, StoredOperation, StoredPermission};
use baskrel_oauth_postgres::*;
use sqlx::{Connection, PgConnection};
use std::collections::BTreeSet;

const REDIRECT: &str = "https://client.example.com/callback";
const CHALLENGE: [u8; 32] = [7; 32];
const CLIENT: u64 = 28;
#[derive(Debug, Clone, Copy, Ord, PartialOrd, Eq, PartialEq)]
struct Read;
impl Permission for Read {
    fn protection(self) -> Protection {
        Protection::Routine
    }
}
impl StoredPermission for Read {
    fn code(self) -> u32 {
        1
    }
    fn from_code(code: u32) -> Option<Self> {
        (code == 1).then_some(Read)
    }
}
impl Operation for Read {
    type Permission = Read;
    fn permission(&self) -> Read {
        Read
    }
    fn target(&self) -> u64 {
        9
    }
    fn in_scope(&self, _: Actor, _: &BTreeSet<Read>) -> bool {
        true
    }
}
impl StoredOperation for Read {
    fn command_id(&self) -> u64 {
        1
    }
    fn encode(&self) -> Vec<u8> {
        vec![1]
    }
    fn decode(bytes: &[u8]) -> Option<Self> {
        (bytes == [1]).then_some(Read)
    }
}
struct Device;
impl Verifier for Device {
    type Proof = Challenge;
    fn verify(&self, c: Challenge, p: &Challenge) -> bool {
        c == *p
    }
}
type Directory = Access<Read, Device>;
async fn db() -> PgConnection {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    pg::migrate(&mut db).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}
async fn setup(store: u64) -> (PgConnection, Scope<'static>, Session, String) {
    let mut db = db().await;
    let scope = Scope {
        store,
        now_ms: 1_000,
        resource: "https://staff.example.com/mcp",
        issuer: "https://auth.example.com",
    };
    pg::bootstrap(
        &mut db,
        Directory::bootstrap(store, 2, [Read], store as u128, Device),
    )
    .await
    .unwrap();
    let (session, code) = pg::run(&mut db, store, Device, async |tx, a: &mut Directory| {
        let s = a.sign_in(
            Actor {
                store,
                person: 2,
                client: CLIENT,
                profile: Profile::Admin,
            },
            1000,
            601_000,
        )?;
        let code = issue(tx, a, scope, s, CLIENT, REDIRECT, CHALLENGE).await?;
        Ok((s, code))
    })
    .await
    .unwrap();
    (db, scope, session, code)
}
async fn redeem(db: &mut PgConnection, scope: Scope<'_>, code: &str) -> Option<Tokens> {
    pg::run(db, scope.store, Device, async |tx, a: &mut Directory| {
        exchange(tx, a, scope, CLIENT, code, REDIRECT, CHALLENGE).await
    })
    .await
    .unwrap()
}
async fn bearer(db: &mut PgConnection, scope: Scope<'_>, token: &str) -> Option<Session> {
    pg::run(db, scope.store, Device, async |tx, a: &mut Directory| {
        authenticate(tx, a, scope, token).await
    })
    .await
    .unwrap()
}
async fn family_ref(db: &mut PgConnection, scope: Scope<'_>) -> String {
    sqlx::query_scalar("SELECT family_ref::text FROM baskrel_oauth.families WHERE store=$1")
        .bind(i64::try_from(scope.store).unwrap())
        .fetch_one(db)
        .await
        .unwrap()
}

async fn revocations(db: &mut PgConnection, scope: Scope<'_>) -> Vec<(String, i64, i64, String)> {
    sqlx::query_as(
        "SELECT family_ref::text,client,at_ms,reason FROM baskrel_oauth.revocations WHERE store=$1",
    )
    .bind(i64::try_from(scope.store).unwrap())
    .fetch_all(db)
    .await
    .unwrap()
}

async fn assert_revoked(db: &mut PgConnection, scope: Scope<'_>, reference: String, reason: &str) {
    assert_eq!(
        revocations(db, scope).await,
        [(reference, CLIENT as i64, scope.now_ms, reason.to_owned())]
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn competing_exchanges_redeem_once_and_replay_revokes_the_winner() {
    let (mut first, scope, _, code) = setup(201).await;
    let reference = family_ref(&mut first, scope).await;
    let mut second = db().await;
    let (a, b) = tokio::join!(
        redeem(&mut first, scope, &code),
        redeem(&mut second, scope, &code)
    );
    assert_ne!(a.is_some(), b.is_some());
    let winner = a.or(b).unwrap();
    // Repeating the denial on another worker must not duplicate the incident.
    assert!(redeem(&mut second, scope, &code).await.is_none());
    assert_revoked(&mut first, scope, reference, "code_replay").await;
    assert!(
        bearer(&mut first, scope, &winner.access_token)
            .await
            .is_none()
    );
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn wrong_client_issuer_audience_or_purpose_cannot_borrow_authority() {
    let (mut db, scope, session, code) = setup(202).await;
    assert!(bearer(&mut db, scope, &code).await.is_none());
    let alien = Scope {
        resource: "https://staff.example.com/mcp/",
        ..scope
    };
    let issuer = Scope {
        issuer: "https://auth2.example.com",
        ..scope
    };
    assert!(redeem(&mut db, alien, &code).await.is_none());
    assert!(redeem(&mut db, issuer, &code).await.is_none());
    let wrong = pg::run(
        &mut db,
        scope.store,
        Device,
        async |tx, a: &mut Directory| {
            exchange(tx, a, scope, CLIENT + 1, &code, REDIRECT, CHALLENGE).await
        },
    )
    .await
    .unwrap();
    assert!(wrong.is_none());
    let tokens = redeem(&mut db, scope, &code).await.unwrap();
    assert_eq!(tokens.expires_in, 300);
    assert!(
        bearer(&mut db, scope, &tokens.refresh_token)
            .await
            .is_none()
    );
    assert!(
        bearer(&mut db, issuer, &tokens.access_token)
            .await
            .is_none()
    );
    assert!(bearer(&mut db, alien, &tokens.access_token).await.is_none());
    assert_eq!(
        bearer(&mut db, scope, &tokens.access_token).await,
        Some(session)
    );
    assert!(
        bearer(
            &mut db,
            Scope {
                now_ms: 301_000,
                ..scope
            },
            &tokens.access_token
        )
        .await
        .is_none()
    );
    let late = pg::run(
        &mut db,
        scope.store,
        Device,
        async |tx, a: &mut Directory| authenticate(tx, a, scope, &tokens.access_token).await,
    )
    .await;
    assert!(matches!(
        late,
        Err(pg::Error::Denied(Denied::ClockRegression))
    ));
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn exact_redirect_pkce_and_exclusive_deadline_are_required() {
    for (store, redirect, pkce) in [
        (203, REDIRECT, [8; 32]),
        (204, "https://client.example.com/callback/", CHALLENGE),
    ] {
        let (mut db, scope, _, code) = setup(store).await;
        let reference = family_ref(&mut db, scope).await;
        let invalid = pg::run(&mut db, store, Device, async |tx, a: &mut Directory| {
            exchange(tx, a, scope, CLIENT, &code, redirect, pkce).await
        })
        .await
        .unwrap();
        assert!(invalid.is_none());
        assert!(redeem(&mut db, scope, &code).await.is_none());
        assert_revoked(&mut db, scope, reference, "code_binding_mismatch").await;
    }
    let (mut db, scope, _, code) = setup(205).await;
    assert!(
        redeem(
            &mut db,
            Scope {
                now_ms: 61_000,
                ..scope
            },
            &code
        )
        .await
        .is_none()
    );
    let late = pg::run(
        &mut db,
        scope.store,
        Device,
        async |tx, a: &mut Directory| {
            exchange(tx, a, scope, CLIENT, &code, REDIRECT, CHALLENGE).await
        },
    )
    .await;
    assert!(matches!(
        late,
        Err(pg::Error::Denied(Denied::ClockRegression))
    ));
}

async fn rotate(db: &mut PgConnection, scope: Scope<'_>, credential: &str) -> Option<Tokens> {
    pg::run(db, scope.store, Device, async |tx, a: &mut Directory| {
        refresh(tx, a, scope, CLIENT, credential).await
    })
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn refresh_rotation_rejects_older_bearers_and_spent_ancestors() {
    let (mut db, scope, s, code) = setup(206).await;
    let first = redeem(&mut db, scope, &code).await.unwrap();
    let refresh_wrong = pg::run(
        &mut db,
        scope.store,
        Device,
        async |tx, a: &mut Directory| refresh(tx, a, scope, CLIENT + 1, &first.refresh_token).await,
    )
    .await
    .unwrap();
    assert!(refresh_wrong.is_none());
    assert!(
        rotate(
            &mut db,
            Scope {
                resource: "https://elsewhere.example.com/mcp",
                ..scope
            },
            &first.refresh_token
        )
        .await
        .is_none()
    );
    let second = rotate(&mut db, scope, &first.refresh_token).await.unwrap();
    assert!(bearer(&mut db, scope, &first.access_token).await.is_none());
    let third = rotate(&mut db, scope, &second.refresh_token).await.unwrap();
    assert!(bearer(&mut db, scope, &second.access_token).await.is_none());
    assert_eq!(bearer(&mut db, scope, &third.access_token).await, Some(s));
    assert!(rotate(&mut db, scope, &first.refresh_token).await.is_none());
    assert!(bearer(&mut db, scope, &third.access_token).await.is_none());
    assert!(rotate(&mut db, scope, &third.refresh_token).await.is_none());
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn rollback_restores_the_grant_then_a_refresh_race_invalidates_both_tokens() {
    let (mut a, scope, _, code) = setup(207).await;
    let result = pg::run(
        &mut a,
        scope.store,
        Device,
        async |tx, access: &mut Directory| {
            assert!(
                exchange(tx, access, scope, CLIENT, &code, REDIRECT, CHALLENGE)
                    .await?
                    .is_some()
            );
            Err::<(), _>(pg::Error::Conflict)
        },
    )
    .await;
    assert!(matches!(result, Err(pg::Error::Conflict)));
    let mut b = db().await;
    let first = redeem(&mut b, scope, &code).await.unwrap();
    let reference = family_ref(&mut b, scope).await;
    let scope = Scope {
        now_ms: 2356,
        ..scope
    };
    let (x, y) = tokio::join!(
        rotate(&mut a, scope, &first.refresh_token),
        rotate(&mut b, scope, &first.refresh_token)
    );
    assert_ne!(x.is_some(), y.is_some());
    let winner = x.or(y).unwrap();
    assert!(bearer(&mut b, scope, &winner.access_token).await.is_none());
    assert!(rotate(&mut a, scope, &winner.refresh_token).await.is_none());
    assert!(rotate(&mut a, scope, &first.refresh_token).await.is_none());
    assert_revoked(&mut b, scope, reference, "refresh_replay").await;
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn refresh_cannot_extend_the_session_and_prune_cleans_all_rotations() {
    let (mut db, scope, s, code) = setup(208).await;
    let first = redeem(&mut db, scope, &code).await.unwrap();
    let almost = Scope {
        now_ms: 598_500,
        ..scope
    };
    let last = rotate(&mut db, almost, &first.refresh_token).await.unwrap();
    assert_eq!(last.expires_in, 2);
    assert_eq!(bearer(&mut db, almost, &last.access_token).await, Some(s));
    let end = Scope {
        now_ms: 601_000,
        ..scope
    };
    assert!(bearer(&mut db, end, &last.access_token).await.is_none());
    assert!(rotate(&mut db, end, &last.refresh_token).await.is_none());
    let removed = pg::run(
        &mut db,
        scope.store,
        Device,
        async |tx, a: &mut Directory| prune(tx, a, end).await,
    )
    .await
    .unwrap();
    assert_eq!(removed, 1);
}

fn confirm(
    a: &mut Directory,
    s: Session,
    change: Request<Read>,
) -> Result<Outcome<Read>, pg::Error> {
    let challenge = a.propose(s, 1000, 12_000, change.clone())?;
    a.review(s, 1000, challenge, &change)?;
    Ok(a.confirm(s, 1000, challenge, &challenge, change)?)
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn switching_then_recovering_rotates_only_the_selected_persons_credentials() {
    let (mut first, scope, admin, admin_code) = setup(209).await;
    let profile = Profile::Staff(7);
    let (staff, code) = pg::run(
        &mut first,
        scope.store,
        Device,
        async |tx, a: &mut Directory| {
            for change in [
                Change::Create(7, [Read].into()),
                Change::Assign(3, profile),
                Change::Assign(3, Profile::Admin),
            ] {
                confirm(a, admin, Request::Manage(change))?;
            }
            let s = a.sign_in(
                Actor {
                    person: 3,
                    profile,
                    ..admin.actor()
                },
                1000,
                21_000,
            )?;
            let code = issue(tx, a, scope, s, CLIENT, REDIRECT, CHALLENGE).await?;
            Ok((s, code))
        },
    )
    .await
    .unwrap();
    let old = redeem(&mut first, scope, &code).await.unwrap();
    assert_eq!(
        bearer(&mut first, scope, &old.access_token).await,
        Some(staff)
    );
    let mut second = db().await;
    let (switched, code) = pg::run(
        &mut second,
        scope.store,
        Device,
        async |tx, a: &mut Directory| {
            let Outcome::Switched(next) = confirm(a, staff, Request::Switch(Profile::Admin))?
            else {
                panic!()
            };
            let code = issue(tx, a, scope, next, CLIENT, REDIRECT, CHALLENGE).await?;
            Ok((next, code))
        },
    )
    .await
    .unwrap();
    assert!(bearer(&mut first, scope, &old.access_token).await.is_none());
    assert!(
        rotate(&mut first, scope, &old.refresh_token)
            .await
            .is_none()
    );
    let current = redeem(&mut first, scope, &code).await.unwrap();
    assert_eq!(current.expires_in, 20);
    assert_eq!(
        bearer(&mut first, scope, &current.access_token).await,
        Some(switched)
    );
    pg::run(
        &mut second,
        scope.store,
        Device,
        async |_, a: &mut Directory| Ok(a.revoke_sessions(3, 1000)?),
    )
    .await
    .unwrap();
    assert!(
        bearer(&mut first, scope, &current.access_token)
            .await
            .is_none()
    );
    assert!(
        rotate(&mut first, scope, &current.refresh_token)
            .await
            .is_none()
    );
    let other = redeem(&mut first, scope, &admin_code).await.unwrap();
    assert_eq!(
        bearer(&mut first, scope, &other.access_token).await,
        Some(admin)
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn authority_mismatch_cannot_issue_or_prune_another_stores_grant() {
    let (mut first, one, admin, code) = setup(210).await;
    let (mut second, two, _, _) = setup(211).await;
    assert!(redeem(&mut second, two, &code).await.is_none());
    let mismatched = pg::run(
        &mut second,
        two.store,
        Device,
        async |tx, a: &mut Directory| issue(tx, a, two, admin, CLIENT, REDIRECT, CHALLENGE).await,
    )
    .await;
    assert!(matches!(
        mismatched,
        Err(pg::Error::Denied(Denied::Session))
    ));
    let deletion = pg::run(
        &mut second,
        two.store,
        Device,
        async |tx, a: &mut Directory| {
            prune(
                tx,
                a,
                Scope {
                    now_ms: 70_000,
                    ..one
                },
            )
            .await
        },
    )
    .await;
    assert!(matches!(deletion, Err(pg::Error::Invalid)));
    let pair = redeem(&mut first, one, &code).await.unwrap();
    assert!(bearer(&mut second, two, &pair.access_token).await.is_none());
    assert!(
        rotate(&mut second, two, &pair.refresh_token)
            .await
            .is_none()
    );
    pg::run(
        &mut first,
        one.store,
        Device,
        async |_, a: &mut Directory| Ok(a.sign_out(admin, one.now_ms)?),
    )
    .await
    .unwrap();
    assert!(bearer(&mut first, one, &pair.access_token).await.is_none());
    assert!(rotate(&mut first, one, &pair.refresh_token).await.is_none());
}

async fn reject(db: &mut PgConnection, scope: Scope<'_>, client: u64, code: &str) {
    pg::run(db, scope.store, Device, async |tx, a: &mut Directory| {
        reject_code(tx, a, scope, client, code).await
    })
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn rejected_callbacks_only_consume_and_audit_matching_grants() {
    let (mut db, scope, _, code) = setup(212).await;
    let (_, other, _, unused) = setup(213).await;
    let reference = family_ref(&mut db, scope).await;
    let other_reference = family_ref(&mut db, other).await;

    for outside in [
        other,
        Scope {
            issuer: "https://other.example.com",
            ..scope
        },
        Scope {
            resource: "https://other.example.com/mcp",
            ..scope
        },
    ] {
        reject(&mut db, outside, CLIENT, &code).await;
    }
    reject(&mut db, scope, CLIENT + 1, &code).await;
    reject(&mut db, scope, CLIENT, "unknown").await;
    assert!(rotate(&mut db, scope, "unknown").await.is_none());
    assert!(revocations(&mut db, scope).await.is_empty());
    assert!(revocations(&mut db, other).await.is_empty());

    let pair = redeem(&mut db, scope, &code).await.unwrap();
    reject(&mut db, scope, CLIENT, &code).await;
    assert!(bearer(&mut db, scope, &pair.access_token).await.is_none());
    assert_revoked(&mut db, scope, reference, "code_replay").await;

    reject(&mut db, other, CLIENT, &unused).await;
    reject(&mut db, other, CLIENT, &unused).await;
    assert!(redeem(&mut db, other, &unused).await.is_none());
    assert_revoked(&mut db, other, other_reference, "code_binding_mismatch").await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn replay_and_audit_roll_back_together_on_callback_or_commit_failure() {
    let (mut first, scope, session, code) = setup(214).await;
    let mut observer = db().await;
    let original = redeem(&mut first, scope, &code).await.unwrap();
    let current = rotate(&mut first, scope, &original.refresh_token)
        .await
        .unwrap();
    let reference = family_ref(&mut first, scope).await;
    // A deferred uniqueness violation fails only at the outer transaction's commit.
    sqlx::query("CREATE TEMP TABLE fail_commit (x integer UNIQUE DEFERRABLE INITIALLY DEFERRED)")
        .execute(&mut first)
        .await
        .unwrap();
    for fail_commit in [false, true] {
        let outcome = pg::run(
            &mut first,
            scope.store,
            Device,
            async |tx, a: &mut Directory| {
                assert!(
                    refresh(tx, a, scope, CLIENT, &original.refresh_token)
                        .await?
                        .is_none()
                );
                assert_eq!(revocations(tx, scope).await.len(), 1);
                if !fail_commit {
                    return Err(pg::Error::Conflict);
                }
                sqlx::query("INSERT INTO fail_commit VALUES (1), (1)")
                    .execute(&mut **tx)
                    .await?;
                Ok(())
            },
        )
        .await;
        if fail_commit {
            assert!(
                matches!(outcome, Err(pg::Error::Database(sqlx::Error::Database(ref e))) if e.code().as_deref() == Some("23505"))
            );
        } else {
            assert!(matches!(outcome, Err(pg::Error::Conflict)));
        }
        assert!(revocations(&mut observer, scope).await.is_empty());
        assert_eq!(
            bearer(&mut observer, scope, &current.access_token).await,
            Some(session)
        );
    }
    assert!(
        rotate(&mut observer, scope, &original.refresh_token)
            .await
            .is_none()
    );
    assert!(
        bearer(&mut observer, scope, &current.access_token)
            .await
            .is_none()
    );
    assert_revoked(&mut observer, scope, reference, "refresh_replay").await;
}
