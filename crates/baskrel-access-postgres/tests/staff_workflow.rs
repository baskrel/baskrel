//! A transport-independent rehearsal. The software authenticator simulates
//! user verification. No browser, real credential or payment gateway is used.
use baskrel_access::{
    Access, Actor, Denied, Operation, Permission, Profile, Protection, Request, Reviewed,
};
use baskrel_access_postgres::{self as pg, StoredOperation, StoredPermission};
use baskrel_mcp::{Registry, Staff, Tool};
use baskrel_passkeys::{Passkeys, Proof};
use sqlx::{Connection, PgConnection};
use std::collections::BTreeSet;
use webauthn_authenticator_rs::{
    prelude::{Url, WebauthnAuthenticator},
    softpasskey::SoftPasskey,
};

const STORE: u64 = 8501;
const PERSON: u64 = 7;
const ORIGIN: &str = "https://auth.example.com";
type Directory = Access<Refund, Passkeys>;

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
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

// The fixture has one store, order, CAD capture and invoice revision.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
struct Refund {
    cents: u64,
    assigned_to: u64,
}

impl Refund {
    async fn locked(db: &mut PgConnection) -> Result<Self, pg::Error> {
        let (cents, assigned): (i64, i64) = sqlx::query_as(
            "SELECT cents,assigned FROM baskrel_access.fixture_orders WHERE id=42 FOR UPDATE",
        )
        .fetch_one(db)
        .await?;
        Ok(Self {
            cents: cents.try_into()?,
            assigned_to: assigned.try_into()?,
        })
    }
}
impl Operation for Refund {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        Grant::Refund
    }
    fn target(&self) -> u64 {
        42
    }
    fn in_scope(&self, actor: Actor, _: &BTreeSet<Grant>) -> bool {
        actor.store == STORE
            && actor.person == self.assigned_to
            && (1..=23800).contains(&self.cents)
    }
}
impl StoredOperation for Refund {
    fn command_id(&self) -> u64 {
        1
    }
    fn encode(&self) -> Vec<u8> {
        [self.cents.to_be_bytes(), self.assigned_to.to_be_bytes()].concat()
    }
    fn decode(bytes: &[u8]) -> Option<Self> {
        Some(Self {
            cents: u64::from_be_bytes(bytes.get(..8)?.try_into().ok()?),
            assigned_to: u64::from_be_bytes(bytes.get(8..)?.try_into().ok()?),
        })
    }
}

fn registered_admin(keys: &Passkeys, device: &mut SoftPasskey) -> Actor {
    let origin = Url::parse(ORIGIN).unwrap();
    let (options, state) = keys.start_registration(PERSON, "Staff", 40).unwrap();
    let registration = device.do_registration(origin.clone(), options).unwrap();
    keys.finish_registration(state, &registration).unwrap();
    let (options, state) = keys.start_login(PERSON, 40).unwrap();
    let login = device.do_authentication(origin, options).unwrap();
    let person = keys.finish_login(state, &login).unwrap();
    Actor {
        store: STORE,
        person,
        client: 3,
        profile: Profile::Admin,
    }
}

fn sign(keys: &Passkeys, device: &mut SoftPasskey, reviewed: Reviewed) -> Proof {
    let (options, state) = keys.start_approval(reviewed, 40).unwrap();
    let response = device
        .do_authentication(Url::parse(ORIGIN).unwrap(), options)
        .unwrap();
    state.respond(response)
}

type Reference = (u128, u64);
struct Proposal {
    actor: Actor,
    session: Reference,
    request: Reference,
}

fn registry() -> Registry<Refund, Refund> {
    Registry::new([Tool {
        name: "payments.refund",
        description: "Propose a refund for the selected order",
        permission: Grant::Refund,
        inputs: &[],
        prepare: |snapshot: &Refund, _| Ok(*snapshot),
    }])
    .unwrap()
}
impl Proposal {
    async fn via_mcp(db: &mut PgConnection, keys: &Passkeys, actor: Actor) -> Self {
        pg::run(db, STORE, keys.clone(), async |tx, a: &mut Directory| {
            let session = a.sign_in(actor, 10, 100)?;
            let command = Refund::locked(tx).await?;
            let staff = Staff {
                access: Some(a),
                session,
                now_ms: 10,
                expires_ms: 50,
            };
            let reply = registry()
                .call(staff, "payments.refund", "{}", &command, |_| {
                    panic!("MCP executed a protected operation")
                })
                .unwrap();
            Ok(Self {
                actor,
                session: session.key(),
                request: reply.challenge().unwrap().key(),
            })
        })
        .await
        .unwrap()
    }

    async fn review(&self, db: &mut PgConnection, keys: &Passkeys) -> Result<Reviewed, pg::Error> {
        pg::run(db, STORE, keys.clone(), async |tx, a: &mut Directory| {
            let session = a.resume(self.actor, self.session)?;
            let challenge = a.challenge(session, self.request)?;
            let current = Refund::locked(tx).await?;
            Ok(a.review_for_approval(session, 10, challenge, &Request::Perform(current))?)
        })
        .await
    }

    async fn submit(
        &self,
        db: &mut PgConnection,
        keys: &Passkeys,
        proof: &Proof,
        rollback: bool,
    ) -> Result<pg::Delivery, pg::Error> {
        pg::run(db, STORE, keys.clone(), async |tx, a: &mut Directory| {
            let session = a.resume(self.actor, self.session)?;
            let current = Refund::locked(tx).await?;
            pg::execute(
                tx,
                a,
                pg::Confirmation {
                    session,
                    challenge: self.request,
                    proof,
                    now_ms: 10,
                    current,
                },
                async |tx, permit| {
                    let (owner, refund) = permit.into_parts();
                    assert_eq!(owner, self.actor);
                    sqlx::query("INSERT INTO pending_refunds VALUES ($1)")
                        .bind(refund.cents as i64)
                        .execute(&mut **tx)
                        .await?;
                    if rollback {
                        return Err(pg::Error::Conflict);
                    }
                    Ok(())
                },
            )
            .await
        })
        .await
    }

    async fn reject_unknown(&self, db: &mut PgConnection, keys: &Passkeys) {
        let attempt = pg::run(db, STORE, keys.clone(), async |tx, a: &mut Directory| {
            let session = a.resume(self.actor, self.session)?;
            let command = Refund::locked(tx).await?;
            let staff = Staff {
                access: Some(a),
                session,
                now_ms: 10,
                expires_ms: 50,
            };
            assert!(matches!(
                registry().call(staff, "unknown", "{}", &command, |_| panic!()),
                Err(baskrel_mcp::Error::UnknownTool)
            ));
            Err::<(), _>(pg::Error::Conflict)
        })
        .await;
        assert!(matches!(attempt, Err(pg::Error::Conflict)));
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM baskrel_access.audit WHERE store=$1 AND operation='invocation' AND outcome LIKE 'denied:%'").bind(STORE as i64).fetch_one(db).await.unwrap();
        assert_eq!(count, 1);
    }
}

async fn assign(db: &mut PgConnection, person: u64) {
    sqlx::query("UPDATE baskrel_access.fixture_orders SET assigned=$1 WHERE id=42")
        .bind(person as i64)
        .execute(db)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn proposed_refund_requires_independent_proof_across_reconnect() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let mut db = PgConnection::connect(&url).await.unwrap();
    pg::migrate(&mut db).await.unwrap();
    let keys = Passkeys::new(STORE, "auth.example.com", ORIGIN, || 10).unwrap();
    let mut device = SoftPasskey::new(true);
    let actor = registered_admin(&keys, &mut device);
    pg::bootstrap(
        &mut db,
        Directory::bootstrap(STORE, PERSON, [Grant::Refund], 4567, keys.clone()),
    )
    .await
    .unwrap();
    sqlx::query("CREATE TABLE baskrel_access.fixture_orders(id bigint PRIMARY KEY, cents bigint NOT NULL, assigned bigint NOT NULL)").execute(&mut db).await.unwrap();
    sqlx::query("INSERT INTO baskrel_access.fixture_orders VALUES (42,23800,$1)")
        .bind(PERSON as i64)
        .execute(&mut db)
        .await
        .unwrap();
    let proposal = Proposal::via_mcp(&mut db, &keys, actor).await;
    db.close().await.unwrap();

    let mut db = PgConnection::connect(&url).await.unwrap();
    sqlx::query("CREATE TEMP TABLE pending_refunds (amount bigint NOT NULL)")
        .execute(&mut db)
        .await
        .unwrap();
    proposal.reject_unknown(&mut db, &keys).await;

    // The confirmation page and execution both reload the current assignment.
    assign(&mut db, PERSON + 1).await;
    assert!(matches!(
        proposal.review(&mut db, &keys).await,
        Err(pg::Error::Denied(Denied::Scope))
    ));
    assign(&mut db, PERSON).await;
    let approved = sign(
        &keys,
        &mut device,
        proposal.review(&mut db, &keys).await.unwrap(),
    );
    assign(&mut db, PERSON + 1).await;
    assert!(matches!(
        proposal.submit(&mut db, &keys, &approved, false).await,
        Err(pg::Error::Denied(Denied::Scope))
    ));
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM baskrel_access.receipts WHERE store=$1")
            .bind(STORE as i64)
            .fetch_one(&mut db)
            .await
            .unwrap();
    assert_eq!(rows, 0);
    assign(&mut db, PERSON).await;

    // No transaction stays open while the user reviews and signs.
    let first = sign(
        &keys,
        &mut device,
        proposal.review(&mut db, &keys).await.unwrap(),
    );
    assert!(matches!(
        proposal.submit(&mut db, &keys, &first, true).await,
        Err(pg::Error::Conflict)
    ));
    // PostgreSQL rollback preserves the proposal, never the spent assertion.
    assert!(matches!(
        proposal.submit(&mut db, &keys, &first, false).await,
        Err(pg::Error::Denied(Denied::Proof))
    ));
    let fresh = sign(
        &keys,
        &mut device,
        proposal.review(&mut db, &keys).await.unwrap(),
    );
    for expected in [pg::Delivery::Committed, pg::Delivery::Replay] {
        assert_eq!(
            proposal
                .submit(&mut db, &keys, &fresh, false)
                .await
                .unwrap(),
            expected
        );
    }
    let amounts: Vec<i64> = sqlx::query_scalar("SELECT amount FROM pending_refunds")
        .fetch_all(&mut db)
        .await
        .unwrap();
    assert_eq!(amounts, [23800]);
}
