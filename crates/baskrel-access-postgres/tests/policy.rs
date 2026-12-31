use baskrel_access::*;
use baskrel_access_postgres::{
    requests::{self, Claim},
    *,
};
use sqlx::{Connection, PgConnection};
use std::collections::BTreeSet;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Edit;
impl Permission for Edit {
    fn protection(self) -> Protection {
        Protection::Routine
    }
}
impl StoredPermission for Edit {
    fn code(self) -> u32 {
        1
    }
    fn from_code(code: u32) -> Option<Self> {
        (code == 1).then_some(Edit)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Command<const VERSION: u32 = 1> {
    id: u64,
    revision: u64,
    actions: [u32; 1],
}
impl<const V: u32> Operation for Command<V> {
    type Permission = Edit;
    fn permission(&self) -> Edit {
        Edit
    }
    fn target(&self) -> u64 {
        self.id
    }
    fn policy_terms(&self) -> Option<(u64, &[u32])> {
        (V != 0).then_some((self.revision, &self.actions))
    }
    fn in_scope(&self, _: Actor, _: &BTreeSet<Edit>) -> bool {
        true
    }
}
impl<const V: u32> StoredOperation for Command<V> {
    fn catalogue() -> Option<&'static [Effect]> {
        match V {
            0 => None,
            1 => Some(CATALOGUE),
            _ => Some(&[Effect {
                code: 1,
                kind: Kind::Money,
            }]),
        }
    }
    fn command_id(&self) -> u64 {
        self.id
    }
    fn encode(&self) -> Vec<u8> {
        [self.id, self.revision, u64::from(self.actions[0])]
            .into_iter()
            .flat_map(u64::to_be_bytes)
            .collect()
    }
    fn decode(bytes: &[u8]) -> Option<Self> {
        let &[id, revision, action] = bytes.as_chunks::<8>().0 else {
            return None;
        };
        Some(Self {
            id: u64::from_be_bytes(id),
            revision: u64::from_be_bytes(revision),
            actions: [u64::from_be_bytes(action).try_into().ok()?],
        })
    }
}
const CATALOGUE: &[Effect] = &[
    Effect {
        code: 1,
        kind: Kind::Configurable,
    },
    Effect {
        code: 2,
        kind: Kind::Configurable,
    },
    Effect {
        code: 3,
        kind: Kind::PolicyChange,
    },
    Effect {
        code: 4,
        kind: Kind::Configurable,
    },
];
fn command(id: u64, code: u32) -> Command {
    Command {
        id,
        revision: 1,
        actions: [code],
    }
}
struct Device;
impl Verifier for Device {
    type Proof = Challenge;
    fn verify(&self, c: Challenge, p: &Challenge) -> bool {
        c == *p
    }
}
type Directory = Access<Command, Device>;
async fn db() -> PgConnection {
    let mut c = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut c).await.unwrap();
    c
}
async fn setup(store: u64) -> (PgConnection, Session) {
    let mut c = db().await;
    bootstrap(
        &mut c,
        Directory::bootstrap(store, 2, [Edit], store as u128, Device),
    )
    .await
    .unwrap();
    let mut tx = c.begin().await.unwrap();
    policy::adopt(
        &mut tx,
        store,
        &Policy::new(1, 2, CATALOGUE, &[(2, Tier::Ask), (4, Tier::Passkey)]).unwrap(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let actor = Actor {
        store,
        person: 2,
        client: 4,
        profile: Profile::Admin,
    };
    let s = run(&mut c, store, Device, async |_, a: &mut Directory| {
        Ok(a.sign_in(actor, 1, 500_000)?)
    })
    .await
    .unwrap();
    (c, s)
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn retry_survives_a_lost_reply() {
    let (mut a, s) = setup(301).await;
    let mut b = db().await;
    sqlx::query("CREATE TABLE policy_writes(command text)")
        .execute(&mut a)
        .await
        .unwrap();
    let other = run(&mut a, 301, Device, async |_, a: &mut Directory| {
        Ok(a.sign_in(s.actor(), 1, 500_000)?)
    })
    .await
    .unwrap();
    let input = b"orders.edit:restricted reference";
    let lost = run(&mut a, 301, Device, async |tx, a: &mut Directory| {
        assert_eq!(
            requests::begin(tx, s, "key", input, 10, async |_| Ok(9)).await?,
            Claim::New(9)
        );
        a.authorize(s, 10, command(9, 1))?;
        requests::complete(tx, s, &command(9, 1), None, 10).await?;
        sqlx::query("INSERT INTO policy_writes VALUES ('rollback')")
            .execute(&mut **tx)
            .await?;
        Err::<(), _>(Error::Conflict)
    })
    .await;
    assert!(matches!(lost, Err(Error::Conflict)));
    let initial_id = run(&mut a, 301, Device, async |tx, a: &mut Directory| {
        let Claim::New(id) =
            requests::begin(tx, s, "key", input, 10, async |_| Ok(u64::MAX)).await?
        else {
            panic!()
        };
        let cmd = command(id, 1);
        a.authorize(s, 10, cmd)?;
        requests::complete(tx, s, &cmd, None, 10).await?;
        sqlx::query("INSERT INTO policy_writes VALUES ($1)")
            .bind(id.to_string())
            .execute(&mut **tx)
            .await?;
        Ok(id)
    })
    .await
    .unwrap();
    // The next RPC carries the same canonical tool + input, independently of its envelope.
    let retry_id = run(&mut b, 301, Device, async |tx, a: &mut Directory| {
        let Claim::Completed(id) =
            requests::begin(tx, s, "key", input, 11, async |_| panic!("allocated twice")).await?
        else {
            panic!()
        };
        let cmd = requests::receipt::<Command>(tx, s, id).await?;
        a.authorize(s, 11, cmd)?;
        assert_eq!(cmd, command(initial_id, 1));
        for (session, args) in [(s, b"orders.edit:changed".as_slice()), (other, input)] {
            assert!(matches!(
                requests::begin(tx, session, "key", args, 11, async |_| panic!()).await,
                Err(Error::Conflict)
            ));
        }
        for key in ["", "space key", "å", &"a".repeat(129)] {
            assert!(
                requests::begin(tx, s, key, input, 11, async |_| panic!())
                    .await
                    .is_err()
            );
        }
        assert_eq!(
            requests::begin(tx, s, "pending", input, 11, async |_| Ok(12)).await?,
            Claim::New(12)
        );
        Ok(id)
    })
    .await
    .unwrap();
    assert_eq!(initial_id, retry_id);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM policy_writes")
            .fetch_one(&mut b)
            .await
            .unwrap(),
        1
    );
    sqlx::query("UPDATE baskrel_access.receipts SET terms=$1 WHERE store=301")
        .bind(command(initial_id, 2).encode())
        .execute(&mut b)
        .await
        .unwrap();
    run(&mut b, 301, Device, async |tx, _: &mut Directory| {
        assert!(
            requests::receipt::<Command>(tx, s, initial_id)
                .await
                .is_err()
        );
        Ok(())
    })
    .await
    .unwrap();
    let (mut c, foreign) = setup(302).await;
    run(&mut c, 302, Device, async |tx, _: &mut Directory| {
        assert!(
            requests::receipt::<Command>(tx, foreign, retry_id)
                .await
                .is_err()
        );
        assert_eq!(
            requests::begin(tx, foreign, "key", input, 13, async |_| Ok(17)).await?,
            Claim::New(17)
        );
        Ok(())
    })
    .await
    .unwrap();
    run(&mut a, 301, Device, async |tx, _: &mut Directory| {
        for (now, claim) in [
            (120_010, Claim::Pending(12)),
            (120_011, Claim::Closed(12)),
            (120_012, Claim::Closed(12)),
        ] {
            assert_eq!(
                requests::begin(tx, s, "pending", input, now, async |_| panic!()).await?,
                claim
            );
        }
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn missing_policy_or_wrong_worker_blocks_the_handler() {
    let (mut c, s) = setup(303).await;
    run(&mut c, 303, Device, async |_, a: &mut Directory| {
        assert!(matches!(
            a.authorize(s, 20, command(1, 2)),
            Err(Denied::ConfirmationRequired)
        ));
        Ok(())
    })
    .await
    .unwrap();
    async fn blocked<const V: u32>(c: &mut PgConnection) {
        let result = run(
            c,
            303,
            Device,
            async |_, _: &mut Access<Command<V>, Device>| -> Result<(), Error> {
                panic!("unusable policy")
            },
        )
        .await;
        assert!(matches!(result, Err(Error::Invalid)));
    }
    blocked::<0>(&mut c).await;
    blocked::<2>(&mut c).await;
    let digest: Vec<u8> =
        sqlx::query_scalar("SELECT policy_digest FROM baskrel_access.authorities WHERE store=303")
            .fetch_one(&mut c)
            .await
            .unwrap();
    sqlx::query("UPDATE baskrel_access.authorities SET policy_digest=NULL WHERE store=303")
        .execute(&mut c)
        .await
        .unwrap();
    blocked::<0>(&mut c).await;
    sqlx::query("UPDATE baskrel_access.authorities SET policy_digest=$1 WHERE store=303")
        .bind(digest)
        .execute(&mut c)
        .await
        .unwrap();
    sqlx::query("UPDATE baskrel_access.policies SET ask=ARRAY[2,4],passkey=ARRAY[]::bigint[] WHERE store=303")
        .execute(&mut c).await.unwrap();
    blocked::<1>(&mut c).await;
    sqlx::query("DELETE FROM baskrel_access.policies WHERE store=303")
        .execute(&mut c)
        .await
        .unwrap();
    blocked::<1>(&mut c).await;
    blocked::<0>(&mut c).await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn policy_write_needs_its_own_confirmation_and_invalidates_competing_proposals() {
    let (mut c, s) = setup(304).await;
    let cmd = command(45, 3);
    let input = b"policy.reset:2";
    fn reset(cmd: &Command) -> Option<(u32, Tier)> {
        (cmd.actions == [3]).then_some((2, Tier::Routine))
    }
    let (challenge, other) = run(&mut c, 304, Device, async |tx, a: &mut Directory| {
        assert_eq!(
            requests::begin(tx, s, "reset", input, 2, async |_| Ok(45)).await?,
            Claim::New(45)
        );
        assert_eq!(
            requests::begin(tx, s, "other", b"orders.edit", 2, async |_| Ok(46)).await?,
            Claim::New(46)
        );
        let challenge = a.propose(s, 2, 500, Request::Perform(cmd))?;
        let other = a.propose(s, 2, 500, Request::Perform(command(46, 2)))?;
        Ok((challenge, other))
    })
    .await
    .unwrap();
    let unapproved = run(&mut c, 304, Device, async |tx, _: &mut Directory| {
        policy::change(tx, s.actor(), &cmd, reset, 3).await
    })
    .await;
    assert!(unapproved.is_err());
    let forged = run(&mut c, 304, Device, async |tx, _: &mut Directory| {
        requests::complete(tx, s, &cmd, Some(challenge), 3).await?;
        policy::change(tx, s.actor(), &cmd, reset, 3).await
    })
    .await;
    assert!(forged.is_err());
    run(&mut c, 304, Device, async |tx, a: &mut Directory| {
        a.propose(s, 4, 500, Request::Perform(command(47, 2)))?;
        let result = execute(
            tx,
            a,
            Confirmation {
                session: s,
                challenge: challenge.key(),
                proof: &challenge,
                now_ms: 4,
                current: cmd,
            },
            async |tx, permit| {
                let (actor, authorized) = permit.into_parts();
                assert_eq!(policy::change(tx, actor, &authorized, reset, 4).await?, 2);
                Ok(())
            },
        )
        .await?;
        assert_eq!(result, Delivery::Committed);
        requests::complete(tx, s, &cmd, Some(challenge), 4).await?;
        Ok(())
    })
    .await
    .unwrap();
    let mut other_worker = db().await;
    run(
        &mut other_worker,
        304,
        Device,
        async |tx, a: &mut Directory| {
            assert_eq!(a.policy().unwrap().tier(&[2])?, Tier::Routine);
            assert!(a.challenge(s, other.key()).is_err());
            assert_eq!(
                requests::begin(tx, s, "other", b"orders.edit", 5, async |_| panic!()).await?,
                Claim::Closed(46)
            );
            assert_eq!(
                requests::begin(tx, s, "reset", input, 5, async |_| panic!()).await?,
                Claim::Completed(45)
            );
            assert_eq!(requests::receipt::<Command>(tx, s, 45).await?, cmd);
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM baskrel_access.pending WHERE store=304")
            .fetch_one(&mut c)
            .await
            .unwrap(),
        0
    );
    let log = sqlx::query_as::<_, (i64, i64, i64, i64, String, String)>(
        "SELECT person,at_ms,revision,action,old_tier,new_tier FROM baskrel_access.policy_audit WHERE store=304",
    )
    .fetch_all(&mut c)
    .await
    .unwrap();
    assert_eq!(log, [(2, 4, 2, 2, "ask".to_owned(), "routine".to_owned())]);
}

use requests::{Lookup, Prompt, Step, approve, lookup, retire, stage};

fn prompt<'a>(
    challenge: Challenge,
    command: &'a Command,
    reference: &'a str,
) -> Prompt<'a, Command> {
    Prompt {
        challenge,
        command,
        reference,
        name: "orders.edit",
        input: b"orders.edit:820",
        rpc_id: b"123",
        step: Step::Read,
        mutation: None,
        reviewer: None,
        expires_ms: 100,
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn disclosure_and_write_have_distinct_one_use_prompts() {
    let (mut a, s) = setup(305).await;
    let mut b = db().await;
    let input = b"orders.edit:820";
    let read = command(51, 2);
    let write = command(52, 2);
    let other = run(&mut a, 305, Device, async |tx, a: &mut Directory| {
        let other = a.sign_in(s.actor(), 2, 200)?;
        assert_eq!(
            requests::begin(tx, s, "edit", input, 2, async |_| Ok(52)).await?,
            Claim::New(52)
        );
        let c = a.propose(s, 2, 100, Request::Perform(read))?;
        stage(
            tx,
            s,
            2,
            Prompt {
                mutation: Some(&write),
                ..prompt(c, &read, "read-state")
            },
        )
        .await?;
        Ok(other)
    })
    .await
    .unwrap();
    run(&mut b, 305, Device, async |tx, _: &mut Directory| {
        sqlx::query("UPDATE baskrel_access.reviews SET staged=$1 WHERE store=305")
            .bind(command(52, 1).encode())
            .execute(&mut **tx)
            .await?;
        assert!(
            lookup::<Command>(tx, s, Lookup::Mutation(52), 3)
                .await
                .is_err()
        );
        Err::<(), _>(Error::Conflict)
    })
    .await
    .unwrap_err();
    run(&mut b, 305, Device, async |tx, a: &mut Directory| {
        assert!(
            lookup::<Command>(tx, other, Lookup::Reference("read-state"), 3)
                .await
                .is_err()
        );
        let initial = lookup::<Command>(tx, s, Lookup::Mutation(52), 3).await?;
        for rpc_id in 200..262 {
            requests::reissue(tx, s, &initial, rpc_id.to_string().as_bytes()).await?;
        }
        assert!(requests::reissue(tx, s, &initial, b"262").await.is_err());
        let review = lookup::<Command>(tx, s, Lookup::Mutation(52), 3).await?;
        assert!(review.check_answer("orders.edit", input, b"201").is_err());
        assert_eq!(review.step, Step::Read);
        assert_eq!(review.mutation, Some(write));
        assert!(review.check_answer("orders.edit", input, b"123").is_err());
        assert!(
            review
                .check_answer("orders.edit", b"orders.edit:821", b"124")
                .is_err()
        );
        assert!(review.check_answer("orders.cancel", input, b"124").is_err());
        review.check_answer("orders.edit", input, br#""123""#)?;
        let c = a.challenge(s, review.challenge)?;
        let (_, authorized) = a
            .answer(s, 3, c, review.command, true)?
            .unwrap()
            .into_parts();
        assert_eq!(authorized, read);
        retire(tx, s, &review).await?;
        let next = a.propose(s, 3, 100, Request::Perform(write))?;
        stage(
            tx,
            s,
            3,
            Prompt {
                step: Step::Write,
                mutation: Some(&write),
                rpc_id: b"124",
                ..prompt(next, &write, "write-state")
            },
        )
        .await?;
        Ok(())
    })
    .await
    .unwrap();
    run(&mut a, 305, Device, async |tx, a: &mut Directory| {
        assert!(
            lookup::<Command>(tx, s, Lookup::Reference("read-state"), 4)
                .await
                .is_err()
        );
        let review = lookup::<Command>(tx, s, Lookup::Reference("write-state"), 4).await?;
        assert_eq!(review.command, write);
        assert_eq!(review.step, Step::Write);
        assert!(review.check_answer("orders.edit", input, b"123").is_err());
        assert!(review.check_answer("orders.edit", input, b"124").is_err());
        assert!(review.check_answer("orders.edit", input, b"261").is_err());
        assert!(requests::reissue(tx, s, &review, b"262").await.is_err());
        review.check_answer("orders.edit", input, b"125")?;
        let c = a.challenge(s, review.challenge)?;
        assert!(a.answer(s, 4, c, write, false)?.is_none());
        retire(tx, s, &review).await?;
        requests::close(tx, s, 52).await
    })
    .await
    .unwrap();
    run(&mut b, 305, Device, async |tx, _: &mut Directory| {
        assert!(
            lookup::<Command>(tx, s, Lookup::Mutation(52), 5)
                .await
                .is_err()
        );
        assert_eq!(
            requests::begin(tx, s, "edit", input, 5, async |_| panic!()).await?,
            Claim::Closed(52)
        );
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn protected_read_result_needs_a_receipt_and_is_delivered_once() {
    let (mut a, s) = setup(306).await;
    let mut b = db().await;
    let read = command(53, 4);
    run(&mut a, 306, Device, async |tx, a: &mut Directory| {
        let c = a.propose(s, 2, 100, Request::Perform(read))?;
        stage(
            tx,
            s,
            2,
            Prompt {
                reviewer: Some("website"),
                ..prompt(c, &read, "result")
            },
        )
        .await
    })
    .await
    .unwrap();
    run(&mut b, 306, Device, async |tx, a: &mut Directory| {
        assert!(
            lookup::<Command>(tx, s, Lookup::Reviewer("result"), 3)
                .await
                .is_err()
        );
        let review = lookup::<Command>(tx, s, Lookup::Reviewer("website"), 3).await?;
        assert!(!review.approved);
        assert!(approve(tx, s, &review).await.is_err());
        assert!(
            review
                .check_answer("orders.edit", b"orders.edit:820", b"456")
                .is_err()
        );
        let c = a.challenge(s, review.challenge)?;
        execute(
            tx,
            a,
            Confirmation {
                session: s,
                challenge: c.key(),
                proof: &c,
                now_ms: 3,
                current: read,
            },
            async |_, _| Ok(()),
        )
        .await?;
        approve(tx, s, &review).await
    })
    .await
    .unwrap();
    sqlx::query("UPDATE baskrel_access.authorities SET pending_per_person=1 WHERE store=306")
        .execute(&mut a)
        .await
        .unwrap();
    let full = run(&mut a, 306, Device, async |tx, a: &mut Directory| {
        let c = a.propose(s, 4, 100, Request::Perform(read))?;
        stage(tx, s, 4, prompt(c, &read, "another")).await
    })
    .await;
    assert!(matches!(full, Err(Error::Denied(Denied::Capacity))));
    async fn deliver(db: &mut PgConnection, s: Session) -> Result<Command, Error> {
        run(db, 306, Device, async |tx, _: &mut Directory| {
            assert!(
                lookup::<Command>(tx, s, Lookup::Reviewer("website"), 4)
                    .await
                    .is_err()
            );
            let review = lookup::<Command>(tx, s, Lookup::Reference("result"), 4).await?;
            assert!(review.approved);
            retire(tx, s, &review).await?;
            Ok(review.command)
        })
        .await
    }
    let (x, y) = tokio::join!(deliver(&mut a, s), deliver(&mut b, s));
    assert_ne!(x.is_ok(), y.is_ok());
    assert_eq!(x.or(y).unwrap(), read);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn expiration_and_revocation_remove_review_material() {
    let (mut a, s) = setup(307).await;
    run(&mut a, 307, Device, async |tx, a: &mut Directory| {
        let read = command(60, 2);
        for (end, reference) in [(10, "expires"), (20, "revoked")] {
            let challenge = a.propose(s, 2, end, Request::Perform(read))?;
            stage(
                tx,
                s,
                2,
                Prompt {
                    expires_ms: end,
                    ..prompt(challenge, &read, reference)
                },
            )
            .await?;
        }
        Ok(())
    })
    .await
    .unwrap();
    run(&mut a, 307, Device, async |tx, a: &mut Directory| {
        assert!(
            lookup::<Command>(tx, s, Lookup::Reference("expires"), 10)
                .await
                .is_err()
        );
        lookup::<Command>(tx, s, Lookup::Reference("revoked"), 10).await?;
        a.revoke_sessions(s.actor().person, 10)?;
        Ok(())
    })
    .await
    .unwrap();
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM baskrel_access.reviews WHERE store=307")
            .fetch_one(&mut a)
            .await
            .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn first_retry_at_shorter_prompt_deadline_closes_the_key() {
    let (mut db, session) = setup(308).await;
    let input = b"orders.edit:820";
    let write = command(61, 2);
    run(&mut db, 308, Device, async |tx, a: &mut Directory| {
        requests::begin(tx, session, "edit", input, 2, async |_| Ok(61)).await?;
        let challenge = a.propose(session, 2, 100, Request::Perform(write))?;
        stage(
            tx,
            session,
            2,
            Prompt {
                mutation: Some(&write),
                step: Step::Write,
                ..prompt(challenge, &write, "edit-state")
            },
        )
        .await
    })
    .await
    .unwrap();
    run(&mut db, 308, Device, async |tx, _: &mut Directory| {
        let retry = requests::begin(tx, session, "edit", input, 100, async |_| {
            panic!("expired key reallocated")
        })
        .await?;
        assert_eq!(retry, Claim::Closed(61));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn conflicting_confirmations_keep_denial_evidence_across_rollback() {
    let (mut db, session) = setup(309).await;
    let routine = command(62, 1);
    let ask = command(63, 2);
    let challenge = run(&mut db, 309, Device, async |tx, a: &mut Directory| {
        requests::begin(tx, session, "routine", b"orders.edit:820", 2, async |_| {
            Ok(62)
        })
        .await?;
        a.authorize(session, 2, routine)?;
        requests::complete(tx, session, &routine, None, 2).await?;
        requests::begin(tx, session, "ask", b"orders.edit:821", 2, async |_| Ok(63)).await?;
        let c = a.propose(session, 2, 100, Request::Perform(ask))?;
        a.answer(session, 3, c, ask, true)?.unwrap();
        requests::complete(tx, session, &ask, Some(c), 3).await?;
        Ok(c)
    })
    .await
    .unwrap();
    let attempts = "SELECT attempts FROM baskrel_access.attempts WHERE store=309 AND person=2";
    let before: i64 = sqlx::query_scalar(attempts)
        .fetch_one(&mut db)
        .await
        .unwrap();
    for current in [routine, ask] {
        let result = run(&mut db, 309, Device, async |tx, a: &mut Directory| {
            execute(
                tx,
                a,
                Confirmation {
                    session,
                    challenge: challenge.key(),
                    proof: &challenge,
                    now_ms: 4,
                    current,
                },
                async |_, _| panic!("repeated effect"),
            )
            .await
        })
        .await;
        assert!(matches!(result, Err(Error::Denied(Denied::Mismatch))));
    }
    let after: i64 = sqlx::query_scalar(attempts)
        .fetch_one(&mut db)
        .await
        .unwrap();
    assert_eq!(after, before + 2);
    let targets: Vec<i64> = sqlx::query_scalar(
        "SELECT target::bigint FROM baskrel_access.audit WHERE store=309 AND at_ms=4
         AND outcome='denied:Mismatch' ORDER BY event",
    )
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(targets, [62, 63]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_waiting_owner_cannot_read_policy_after_session_revocation() {
    let (mut writer, session) = setup(310).await;
    let mut reader = db().await;
    let mut read = reader.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *read)
        .await
        .unwrap();

    let (locked, wait) = tokio::sync::oneshot::channel();
    let revoke = run(
        &mut writer,
        310,
        Device,
        async move |tx, a: &mut Directory| {
            a.revoke_sessions(session.actor().person, 2)?;
            locked.send(()).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !sqlx::query_scalar::<_, bool>(
                "SELECT pg_backend_pid() = ANY(pg_blocking_pids($1))",
            )
            .bind(pid)
            .fetch_one(&mut **tx)
            .await?
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "policy read never waited for revocation"
                );
            }
            Ok(())
        },
    );
    let lookup = async {
        wait.await.unwrap();
        policy::for_owner::<Command>(&mut read, session, 3).await
    };
    let (revoked, result) = tokio::join!(revoke, lookup);
    revoked.unwrap();
    assert!(
        matches!(result, Err(Error::Denied(Denied::Session))),
        "{result:?}"
    );
}
