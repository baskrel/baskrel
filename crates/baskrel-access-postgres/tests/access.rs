use baskrel_access::*;
use baskrel_access_postgres::*;
use sqlx::{Connection, PgConnection};
use std::collections::BTreeSet;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Grant {
    Refund,
}
impl Permission for Grant {
    fn protection(self) -> Protection {
        Protection::Confirm
    }
}
impl StoredPermission for Grant {
    fn code(self) -> u32 {
        1
    }
    fn from_code(code: u32) -> Option<Self> {
        (code == 1).then_some(Self::Refund)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Refund {
    command: u64,
    order: u64,
    amount: u64,
    revision: u64,
}
impl Operation for Refund {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        Grant::Refund
    }
    fn target(&self) -> u64 {
        self.order
    }
    fn in_scope(&self, _: Actor, _: &BTreeSet<Grant>) -> bool {
        self.amount > 0
    }
}
impl StoredOperation for Refund {
    fn command_id(&self) -> u64 {
        self.command
    }
    fn encode(&self) -> Vec<u8> {
        [self.command, self.order, self.amount, self.revision]
            .into_iter()
            .flat_map(u64::to_be_bytes)
            .collect()
    }
    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != 32 {
            return None;
        }
        let mut fields = bytes
            .as_chunks::<8>()
            .0
            .iter()
            .copied()
            .map(u64::from_be_bytes);
        Some(Self {
            command: fields.next()?,
            order: fields.next()?,
            amount: fields.next()?,
            revision: fields.next()?,
        })
    }
}
struct Device;
impl Verifier for Device {
    type Proof = Challenge;
    fn verify(&self, c: Challenge, p: &Challenge) -> bool {
        c == *p
    }
}
type Directory = Access<Refund, Device>;
const REFUND: Refund = Refund {
    command: 9,
    order: 34,
    amount: 111,
    revision: 7,
};
async fn db() -> PgConnection {
    let mut c = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut c).await.unwrap();
    c
}
fn admin(store: u64) -> Actor {
    Actor {
        store,
        client: 4,
        person: 2,
        profile: Profile::Admin,
    }
}
async fn setup(store: u64) -> (PgConnection, Session, Challenge) {
    let mut c = db().await;
    bootstrap(
        &mut c,
        Directory::bootstrap(store, 2, [Grant::Refund], store as u128, Device),
    )
    .await
    .unwrap();
    let (s, k) = run(&mut c, store, Device, async |_, a: &mut Directory| {
        let s = a.sign_in(admin(store), 10, 100)?;
        Ok((s, a.propose(s, 11, 70, Request::Perform(REFUND))?))
    })
    .await
    .unwrap();
    (c, s, k)
}
async fn perform(
    c: &mut PgConnection,
    s: Session,
    k: Challenge,
    cmd: Refund,
    fail: bool,
) -> Result<Delivery, Error> {
    run(c, s.actor().store, Device, async |tx, a: &mut Directory| {
        let live = a.resume(s.actor(), s.key())?;
        execute(
            tx,
            a,
            Confirmation {
                session: live,
                challenge: k.key(),
                proof: &k,
                now_ms: 20,
                current: cmd,
            },
            async |tx, permit| {
                let (actor, command) = permit.into_parts();
                sqlx::query("INSERT INTO baskrel_access.test_effects VALUES ($1,$2)")
                    .bind(actor.store as i64)
                    .bind(command.amount as i64)
                    .execute(&mut **tx)
                    .await?;
                if fail {
                    return Err(Error::Conflict);
                }
                Ok(())
            },
        )
        .await
    })
    .await
}
async fn effects(c: &mut PgConnection, store: i64) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM baskrel_access.test_effects WHERE store=$1")
        .bind(store)
        .fetch_one(c)
        .await
        .unwrap()
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn one_approval_survives_rollback_then_commits_once_across_connections() {
    let (mut a, s, k) = setup(11).await;
    sqlx::query("CREATE TABLE baskrel_access.test_effects(store bigint,amount bigint)")
        .execute(&mut a)
        .await
        .unwrap();
    assert!(matches!(
        perform(&mut a, s, k, REFUND, true).await,
        Err(Error::Conflict)
    ));
    assert_eq!(effects(&mut a, 11).await, 0);
    let mut b = db().await;
    let (x, y) = tokio::join!(
        perform(&mut a, s, k, REFUND, false),
        perform(&mut b, s, k, REFUND, false)
    );
    let pair = (x.unwrap(), y.unwrap());
    assert!(matches!(
        pair,
        (Delivery::Committed, Delivery::Replay) | (Delivery::Replay, Delivery::Committed)
    ));
    let mut c = db().await;
    assert_eq!(
        perform(&mut c, s, k, REFUND, false).await.unwrap(),
        Delivery::Replay
    );
    for change in [
        Refund {
            amount: 300,
            ..REFUND
        },
        Refund {
            revision: 8,
            ..REFUND
        },
        Refund {
            order: 42,
            ..REFUND
        },
    ] {
        assert!(perform(&mut c, s, k, change, false).await.is_err());
    }
    assert_eq!(effects(&mut c, 11).await, 1);
    for (sql, n) in [
        (
            "SELECT count(*) FROM baskrel_access.audit WHERE store=11 AND stage='confirm' AND outcome='allowed'",
            1,
        ),
        (
            "SELECT count(*) FROM baskrel_access.audit WHERE store=11 AND outcome='rolled_back'",
            1,
        ),
        (
            "SELECT count(*) FROM baskrel_access.receipts WHERE store=11",
            1,
        ),
        (
            "SELECT count(*) FROM baskrel_access.pending WHERE store=11",
            0,
        ),
    ] {
        assert_eq!(
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(&mut c)
                .await
                .unwrap(),
            n
        );
    }
}
async fn propose(c: &mut PgConnection, s: Session, request: Request<Refund>) -> Challenge {
    run(c, s.actor().store, Device, async |_, a: &mut Directory| {
        Ok(a.propose(s, 20, 50, request)?)
    })
    .await
    .unwrap()
}
async fn apply(
    c: &mut PgConnection,
    s: Session,
    k: Challenge,
    request: Request<Refund>,
) -> Result<Outcome<Refund>, Error> {
    run(c, s.actor().store, Device, async |_, a: &mut Directory| {
        let session = a.resume(s.actor(), s.key())?;
        let key = a.challenge(session, k.key())?;
        a.review(session, 20, key, &request)?;
        Ok(a.confirm(session, 20, key, &k, request)?)
    })
    .await
}
const STAFF: Profile = Profile::Staff(2);
async fn staff(c: &mut PgConnection, s: Session) -> Session {
    for edit in [
        Change::Create(2, [Grant::Refund].into()),
        Change::Assign(3, STAFF),
    ] {
        let req = Request::Manage(edit);
        let id = propose(c, s, req.clone()).await;
        apply(c, s, id, req).await.unwrap();
    }
    run(c, s.actor().store, Device, async |_, a: &mut Directory| {
        Ok(a.sign_in(
            Actor {
                person: 3,
                profile: STAFF,
                ..s.actor()
            },
            20,
            90,
        )?)
    })
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn grant_reduction_serializes_with_execution_and_regrant_requires_reauthentication() {
    let (mut c, owner, other) = setup(12).await;
    let user = staff(&mut c, owner).await;
    let k = propose(&mut c, user, Request::Perform(REFUND)).await;
    let revoke = Request::Manage(Change::Replace(2, BTreeSet::new()));
    let admin_key = propose(&mut c, owner, revoke.clone()).await;
    let mut worker = db().await;
    let (locked, wait) = tokio::sync::oneshot::channel();
    let (a, b) = tokio::join!(
        run(&mut c, 12, Device, async |_, access: &mut Directory| {
            access.confirm(owner, 20, admin_key, &admin_key, revoke)?;
            locked.send(()).unwrap();
            tokio::task::yield_now().await;
            Ok(())
        }),
        async {
            wait.await.unwrap();
            perform(&mut worker, user, k, REFUND, false).await
        }
    );
    a.unwrap();
    assert!(matches!(b, Err(Error::Denied(_))));
    run(&mut worker, 12, Device, async |_, a: &mut Directory| {
        assert!(a.permissions(user, 20)?.is_empty());
        let key = a.challenge(owner, other.key())?;
        a.review(owner, 20, key, &Request::Perform(REFUND))?;
        Ok(())
    })
    .await
    .unwrap();
    let add = Request::Manage(Change::Replace(2, [Grant::Refund].into()));
    let upgrade = propose(&mut c, owner, add.clone()).await;
    apply(&mut worker, owner, upgrade, add).await.unwrap();
    run(&mut c, 12, Device, async |_, a: &mut Directory| {
        assert_eq!(a.resume(user.actor(), user.key()), Err(Denied::Session));
        let fresh = a.sign_in(user.actor(), 20, 90)?;
        assert!(a.permissions(fresh, 20)?.contains(&Grant::Refund));
        assert_eq!(a.challenge(fresh, k.key()), Err(Denied::Mismatch));
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM baskrel_access.audit WHERE store=12 AND person=3 AND stage='confirm' AND outcome LIKE 'denied:%'").fetch_one(&mut c).await.unwrap(),1);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn session_rotation_revocation_and_competing_edits_survive_reconnect() {
    let (mut c, owner, _) = setup(13).await;
    let s = staff(&mut c, owner).await;
    let mut b = db().await;
    let grant = Request::Manage(Change::Assign(3, Profile::Admin));
    let key = propose(&mut c, owner, grant.clone()).await;
    apply(&mut b, owner, key, grant).await.unwrap();
    let switch = Request::Switch(Profile::Admin);
    let id = propose(&mut c, s, switch.clone()).await;
    let stale = propose(&mut c, s, Request::Perform(REFUND)).await;
    let Outcome::Switched(other) = apply(&mut b, s, id, switch).await.unwrap() else {
        panic!()
    };
    run(&mut c, 13, Device, async |_, a: &mut Directory| {
        for actor in [
            Actor {
                person: 2,
                ..other.actor()
            },
            Actor {
                client: 9,
                ..other.actor()
            },
            Actor {
                store: 14,
                ..other.actor()
            },
        ] {
            assert_eq!(a.resume(actor, other.key()), Err(Denied::Session));
        }
        assert_eq!(a.resume(s.actor(), s.key()), Err(Denied::Session));
        assert!(a.challenge(other, stale.key()).is_err());
        Ok(())
    })
    .await
    .unwrap();
    let first = Request::Manage(Change::Revoke(2, Profile::Admin));
    let second = Request::Manage(Change::Revoke(3, Profile::Admin));
    let id = propose(&mut c, other, first.clone()).await;
    let competitor = propose(&mut b, owner, second.clone()).await;
    let (x, y) = tokio::join!(
        apply(&mut c, other, id, first),
        apply(&mut b, owner, competitor, second)
    );
    assert_ne!(x.is_ok(), y.is_ok());
    let (only, removed) = if x.is_ok() {
        (other, owner)
    } else {
        (owner, other)
    };
    run(&mut c, 13, Device, async |_, a: &mut Directory| {
        a.resume(only.actor(), only.key())?;
        assert!(a.resume(removed.actor(), removed.key()).is_err());
        let edit = Request::Manage(Change::Revoke(only.actor().person, Profile::Admin));
        assert_eq!(a.propose(only, 21, 30, edit), Err(Denied::InvalidChange));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn competing_workers_share_quota_and_clock_floor_despite_denials() {
    let mut c = db().await;
    let mut b = db().await;
    let limits = Limits {
        pending_per_person: 1,
        attempts_per_minute: 5,
        ..Limits::default()
    };
    bootstrap(
        &mut c,
        Directory::bootstrap_with_limits(14, 2, [Grant::Refund], 14, Device, limits),
    )
    .await
    .unwrap();
    let s = run(&mut c, 14, Device, async |_, a: &mut Directory| {
        Ok(a.sign_in(admin(14), 10, 100000)?)
    })
    .await
    .unwrap();
    async fn attempt(c: &mut PgConnection, s: Session) -> Result<Challenge, Error> {
        run(c, 14, Device, async |_, a: &mut Directory| {
            Ok(a.propose(s, 12, 20, Request::Perform(REFUND))?)
        })
        .await
    }
    let (x, y) = tokio::join!(attempt(&mut c, s), attempt(&mut b, s));
    let k = match (x, y) {
        (Ok(k), Err(Error::Denied(Denied::Capacity)))
        | (Err(Error::Denied(Denied::Capacity)), Ok(k)) => k,
        v => panic!("{v:?}"),
    };
    async fn review(c: &mut PgConnection, s: Session, k: Challenge, now: i64) -> Result<(), Error> {
        run(c, 14, Device, async |_, a: &mut Directory| {
            Ok(a.review(s, now, k, &Request::Perform(REFUND))?)
        })
        .await
    }
    assert!(matches!(
        review(&mut c, s, k, 20).await,
        Err(Error::Denied(Denied::Expired))
    ));
    assert!(matches!(
        review(&mut b, s, k, 19).await,
        Err(Error::Denied(Denied::ClockRegression))
    ));
    assert!(matches!(
        review(&mut b, s, k, 22).await,
        Err(Error::Denied(Denied::RateLimited))
    ));
    run(&mut c, 14, Device, async |_, a: &mut Directory| {
        a.expire(60000);
        Ok(())
    })
    .await
    .unwrap();
    run(&mut b, 14, Device, async |_, a: &mut Directory| {
        assert!(a.challenge(s, k.key()).is_err());
        a.propose(s, 60001, 70000, Request::Perform(REFUND))?;
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn full_audit_or_failed_sql_cannot_consume_pending_proof() {
    let mut c = db().await;
    let limits = Limits {
        audit_capacity: 1,
        ..Limits::default()
    };
    bootstrap(
        &mut c,
        Directory::bootstrap_with_limits(15, 2, [Grant::Refund], 15, Device, limits),
    )
    .await
    .unwrap();
    let s = run(&mut c, 15, Device, async |_, a: &mut Directory| {
        Ok(a.sign_in(admin(15), 10, 100)?)
    })
    .await
    .unwrap();
    let request = Request::Perform(REFUND);
    let k = propose(&mut c, s, request.clone()).await;
    let r = run(&mut c, 15, Device, async |_, a: &mut Directory| {
        a.review(s, 20, k, &request)?;
        Ok(a.confirm(s, 20, k, &k, request.clone())?)
    })
    .await;
    assert!(matches!(r, Err(Error::Denied(Denied::AuditFull))));
    let r = run(&mut c, 15, Device, async |tx, a: &mut Directory| {
        a.confirm(s, 20, k, &k, request.clone())?;
        sqlx::query("SELECT 1/0").execute(&mut **tx).await?;
        Ok(())
    })
    .await;
    assert!(matches!(r, Err(Error::Database(_))));
    let mut b = db().await;
    run(&mut b, 15, Device, async |_, a: &mut Directory| {
        let live = a.resume(s.actor(), s.key())?;
        a.confirm_key(live, 20, k.key(), &k, request.clone())?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM baskrel_access.audit WHERE store=15 AND stage='confirm' AND outcome='rolled_back'").fetch_one(&mut b).await.unwrap(),1);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn rejected_wide_targets_and_missing_challenges_retain_evidence_and_attempts() {
    let (mut c, s, k) = setup(16).await;
    let cmd = Refund {
        order: u64::MAX,
        command: u64::MAX,
        ..REFUND
    };
    let denied = run(&mut c, 16, Device, async |_, a: &mut Directory| {
        Ok(a.authorize(s, 15, cmd)?)
    })
    .await;
    assert!(matches!(
        denied,
        Err(Error::Denied(Denied::ConfirmationRequired))
    ));
    let stale = run(&mut c, 16, Device, async |tx, a: &mut Directory| {
        execute(
            tx,
            a,
            Confirmation {
                session: s,
                challenge: (16, u64::MAX),
                proof: &k,
                current: cmd,
                now_ms: 16,
            },
            async |_, _| panic!("unknown challenge"),
        )
        .await
    })
    .await;
    assert!(matches!(stale, Err(Error::Denied(Denied::Mismatch))));
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM baskrel_access.audit WHERE store=16 AND target::text='18446744073709551615' AND outcome LIKE 'denied:%'").fetch_one(&mut c).await.unwrap(),2);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT attempts FROM baskrel_access.attempts WHERE store=16 AND person=2"
        )
        .fetch_one(&mut c)
        .await
        .unwrap(),
        4
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT last_ms FROM baskrel_access.authorities WHERE store=16"
        )
        .fetch_one(&mut c)
        .await
        .unwrap(),
        16
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_committed_receipt_still_requires_current_grants_and_the_original_actor() {
    let (mut c, owner, _) = setup(17).await;
    let user = staff(&mut c, owner).await;
    let request = Request::Perform(REFUND);
    let k = propose(&mut c, user, request).await;
    run(&mut c, 17, Device, async |tx, a: &mut Directory| {
        let receipt = execute(
            tx,
            a,
            Confirmation {
                session: user,
                challenge: k.key(),
                proof: &k,
                current: REFUND,
                now_ms: 20,
            },
            async |_, _| Ok(()),
        )
        .await?;
        assert_eq!(receipt, Delivery::Committed);
        Ok(())
    })
    .await
    .unwrap();
    let mut reader = db().await;
    assert_eq!(
        perform(&mut reader, user, k, REFUND, false).await.unwrap(),
        Delivery::Replay
    );
    assert!(matches!(
        perform(&mut reader, owner, k, REFUND, false).await,
        Err(Error::Denied(Denied::Mismatch))
    ));
    let edit = Request::Manage(Change::Replace(2, BTreeSet::new()));
    let id = propose(&mut c, owner, edit.clone()).await;
    apply(&mut c, owner, id, edit).await.unwrap();
    assert!(matches!(
        perform(&mut reader, user, k, REFUND, false).await,
        Err(Error::Denied(Denied::Permission))
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn missing_or_unreadable_authority_never_enters_the_command_handler() {
    let mut c = db().await;
    let result = run(
        &mut c,
        18,
        Device,
        async |_, _: &mut Directory| -> Result<(), Error> { panic!("uninitialized authority") },
    )
    .await;
    assert!(matches!(result, Err(Error::Missing)));
    let (mut c, _, _) = setup(18).await;
    sqlx::query("UPDATE baskrel_access.pending SET terms=decode('ff','hex') WHERE store=18")
        .execute(&mut c)
        .await
        .unwrap();
    let result = run(
        &mut c,
        18,
        Device,
        async |_, _: &mut Directory| -> Result<(), Error> { panic!("corrupt proposal") },
    )
    .await;
    assert!(matches!(result, Err(Error::Invalid)));
}

async fn additional_session(c: &mut PgConnection, actor: Actor, now: i64, expiry: i64) -> Session {
    run(c, actor.store, Device, async |_, a: &mut Directory| {
        Ok(a.sign_in(actor, now, expiry)?)
    })
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn recovery_serializes_with_approval_and_preserves_other_people() {
    let (mut db1, owner, owner_action) = setup(19).await;
    let clerk = staff(&mut db1, owner).await;
    let edit = Request::Manage(Change::Assign(3, Profile::Admin));
    let id = propose(&mut db1, owner, edit.clone()).await;
    apply(&mut db1, owner, id, edit).await.unwrap();
    let other_device = additional_session(
        &mut db1,
        Actor {
            profile: Profile::Admin,
            client: 5,
            ..clerk.actor()
        },
        20,
        100,
    )
    .await;
    let refund = propose(&mut db1, clerk, Request::Perform(REFUND)).await;
    let switch = propose(&mut db1, other_device, Request::Switch(STAFF)).await;

    let mut db2 = db().await;
    let (locked, wait) = tokio::sync::oneshot::channel();
    let (reset, execution) = tokio::join!(
        run(&mut db1, 19, Device, async |_, a: &mut Directory| {
            let count = a.revoke_sessions(clerk.actor().person, 20)?;
            locked.send(()).unwrap();
            tokio::task::yield_now().await;
            Ok(count)
        }),
        async {
            wait.await.unwrap();
            apply(&mut db2, clerk, refund, Request::Perform(REFUND)).await
        }
    );
    assert_eq!(reset.unwrap(), 2);
    assert!(matches!(execution, Err(Error::Denied(Denied::Session))));

    let mut fresh = db().await;
    run(&mut fresh, 19, Device, async |_, a: &mut Directory| {
        for (s, k) in [(clerk, refund), (other_device, switch)] {
            assert_eq!(a.resume(s.actor(), s.key()), Err(Denied::Session));
            assert_eq!(a.challenge(s, k.key()), Err(Denied::Mismatch));
        }
        assert_eq!(a.revoke_sessions(3, 21)?, 0);
        let signed_in = a.sign_in(clerk.actor(), 21, 100)?;
        assert_eq!(a.profiles(signed_in, 21)?, [STAFF, Profile::Admin].into());
        a.review(owner, 21, owner_action, &Request::Perform(REFUND))?;
        Ok(())
    })
    .await
    .unwrap();
    let log = sqlx::query_as::<_, (i64, i64)>(
        "SELECT profile::bigint, client::bigint FROM baskrel_access.audit
         WHERE store=19 AND person=3 AND operation='sign_out' AND outcome='allowed'
         ORDER BY client",
    )
    .fetch_all(&mut fresh)
    .await
    .unwrap();
    assert_eq!(log, [(2, 4), (-1, 5)]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn recovery_of_last_admin_rolls_back_with_credentials_and_tolerates_expired_devices() {
    let (mut c, owner, pending) = setup(20).await;
    sqlx::query("CREATE TABLE test_recovery_credential AS SELECT 2 AS person")
        .execute(&mut c)
        .await
        .unwrap();
    let stale = additional_session(
        &mut c,
        Actor {
            client: 7,
            ..owner.actor()
        },
        12,
        18,
    )
    .await;
    let result = run(&mut c, 20, Device, async |tx, a: &mut Directory| {
        sqlx::query("DELETE FROM test_recovery_credential WHERE person=2")
            .execute(&mut **tx)
            .await?;
        assert_eq!(a.revoke_sessions(2, 21)?, 2);
        Err::<(), _>(Error::Conflict)
    })
    .await;
    assert!(matches!(result, Err(Error::Conflict)), "{result:?}");

    let mut worker = db().await;
    let kept: i32 = sqlx::query_scalar("SELECT person FROM test_recovery_credential")
        .fetch_one(&mut worker)
        .await
        .unwrap();
    assert_eq!(kept, 2);
    run(&mut worker, 20, Device, async |tx, a: &mut Directory| {
        a.resume(stale.actor(), stale.key())?;
        a.review(owner, 21, pending, &Request::Perform(REFUND))?;
        sqlx::query("DELETE FROM test_recovery_credential WHERE person=2")
            .execute(&mut **tx)
            .await?;
        assert_eq!(a.revoke_sessions(2, 20)?, 2);
        Ok(())
    })
    .await
    .unwrap();
    run(&mut c, 20, Device, async |tx, a: &mut Directory| {
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM test_recovery_credential")
            .fetch_one(&mut **tx)
            .await?;
        assert_eq!(count, 0);
        assert_eq!(a.resume(owner.actor(), owner.key()), Err(Denied::Session));
        assert_eq!(a.resume(stale.actor(), stale.key()), Err(Denied::Session));
        assert_eq!(
            a.sign_in(owner.actor(), 20, 90),
            Err(Denied::ClockRegression)
        );
        let fresh = a.sign_in(owner.actor(), 22, 90)?;
        assert_eq!(a.profiles(fresh, 22)?, [Profile::Admin].into());
        Ok(())
    })
    .await
    .unwrap();
    let log: Vec<String> = sqlx::query_scalar(
        "SELECT outcome FROM baskrel_access.audit
         WHERE store=20 AND operation='sign_out' AND at_ms=21 ORDER BY event",
    )
    .fetch_all(&mut c)
    .await
    .unwrap();
    assert_eq!(log, ["rolled_back", "rolled_back", "allowed", "allowed"]);
}
