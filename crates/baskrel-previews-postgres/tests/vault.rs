use baskrel_access::{
    Access, Actor, Challenge, Operation, Permission, Profile, Protection, Session, Verifier,
};
use baskrel_access_postgres::{self as access, StoredOperation, StoredPermission};
use baskrel_previews::Document;
use baskrel_previews_postgres::{Error, issue, migrate, purge_expired, read};
use sqlx::{Connection, PgConnection};
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Grant {
    Inspect,
    Other,
}
impl Permission for Grant {
    fn protection(self) -> Protection {
        Protection::Routine
    }
}
impl StoredPermission for Grant {
    fn code(self) -> u32 {
        self as u32
    }
    fn from_code(code: u32) -> Option<Self> {
        [Self::Inspect, Self::Other].get(code as usize).copied()
    }
}
#[derive(Clone, PartialEq, Eq)]
struct Preview;
impl Operation for Preview {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        Grant::Inspect
    }
    fn target(&self) -> u64 {
        1
    }
    fn in_scope(&self, _: Actor, _: &BTreeSet<Grant>) -> bool {
        true
    }
}
impl StoredOperation for Preview {
    fn command_id(&self) -> u64 {
        1
    }
    fn encode(&self) -> Vec<u8> {
        vec![1]
    }
    fn decode(data: &[u8]) -> Option<Self> {
        (data == [1]).then_some(Self)
    }
}
struct Device;
impl Verifier for Device {
    type Proof = Challenge;
    fn verify(&self, c: Challenge, p: &Challenge) -> bool {
        *p == c
    }
}

async fn connect() -> PgConnection {
    PgConnection::connect(
        &std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh"),
    )
    .await
    .unwrap()
}

async fn setup(store: u64, expiration: i64) -> (PgConnection, Session, Session) {
    let mut db = connect().await;
    access::migrate(&mut db).await.unwrap();
    migrate(&mut db).await.unwrap();
    access::bootstrap(
        &mut db,
        Access::<Preview, _>::bootstrap(store, 1, [Grant::Inspect], store as u128, Device),
    )
    .await
    .unwrap();
    let actor = Actor {
        store,
        person: 1,
        client: 3,
        profile: Profile::Admin,
    };
    let (first, second) = access::run::<Preview, _, _>(&mut db, store, Device, async |_, a| {
        Ok((
            a.sign_in(actor, 1, expiration)?,
            a.sign_in(actor, 1, expiration)?,
        ))
    })
    .await
    .unwrap();
    (db, first, second)
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn fresh_worker_requires_the_exact_live_binding_and_never_extends_a_link() -> Result<(), Error>
{
    let (mut db, owner, other) = setup(991026, 40_000_000).await;
    let (_, outside, _) = setup(991027, 40_000_000).await;
    let mut tx = db.begin().await?;
    assert!(
        issue(&mut tx, owner, Grant::Other, 10, Document::Pdf(vec![0]))
            .await
            .is_err()
    );
    let path = issue(
        &mut tx,
        owner,
        Grant::Inspect,
        10,
        Document::Pdf(vec![0, 255, 42]),
    )
    .await?;
    let revocable = issue(
        &mut tx,
        owner,
        Grant::Inspect,
        5_000_000,
        Document::Pdf(vec![1]),
    )
    .await?;
    tx.commit().await?;
    drop(db);

    let mut worker = connect().await;
    let mut tx = worker.begin().await?;
    for wrong in [other, outside] {
        assert!(read(&mut tx, wrong, 11, &path).await?.is_none());
    }
    for wrong in [
        path[9..].to_string(),
        format!("{path}/"),
        format!("{path}?x=1"),
    ] {
        assert!(read(&mut tx, owner, 11, &wrong).await?.is_none());
    }
    assert!(read(&mut tx, owner, 9, &path).await?.is_none());
    let digest: Vec<u8> =
        sqlx::query_scalar("SELECT digest FROM baskrel_previews.documents WHERE store=991026")
            .fetch_one(&mut *tx)
            .await?;
    use sha2::{Digest, Sha256};
    assert!(digest.as_slice() == Sha256::digest(path.as_bytes()).as_slice());
    assert_eq!(
        read(&mut tx, owner, 28_800_009, &path)
            .await?
            .unwrap()
            .bytes(),
        [0, 255, 42]
    );
    assert!(read(&mut tx, owner, 28_800_010, &path).await?.is_none());
    tx.commit().await?;
    access::run::<Preview, _, _>(&mut worker, owner.actor().store, Device, async |_, a| {
        a.sign_out(owner, 29_000_000)?;
        Ok(())
    })
    .await
    .unwrap();
    let mut tx = worker.begin().await?;
    assert!(
        read(&mut tx, owner, 29_000_001, &revocable)
            .await?
            .is_none()
    );
    assert!(
        issue(
            &mut tx,
            owner,
            Grant::Inspect,
            13,
            Document::Html("x".into())
        )
        .await
        .is_err()
    );
    Ok(())
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn expiry_and_rollback_free_space_without_evicting_other_live_previews() -> Result<(), Error>
{
    let (mut db, short, _) = setup(991028, 100).await;
    let mut tx = db.begin().await?;
    let draft = issue(
        &mut tx,
        short,
        Grant::Inspect,
        2,
        Document::Html("temporary".into()),
    )
    .await?;
    tx.rollback().await?;
    let mut tx = db.begin().await?;
    assert!(read(&mut tx, short, 3, &draft).await?.is_none());
    let first = issue(
        &mut tx,
        short,
        Grant::Inspect,
        3,
        Document::Report("Rapport".into()),
    )
    .await?;
    assert!(matches!(
        read(&mut tx, short, 99, &first).await?,
        Some(Document::Report(_))
    ));
    assert!(read(&mut tx, short, 100, &first).await?.is_none());
    assert_eq!(purge_expired(&mut tx, 99, 1).await?, 0);
    assert_eq!(purge_expired(&mut tx, 100, 1).await?, 1);
    assert_eq!(purge_expired(&mut tx, 100, 1).await?, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn two_workers_cannot_claim_the_last_bytes_twice() -> Result<(), Error> {
    let (mut db, owner, second) = setup(991029, 60_000_000).await;
    let mut worker = connect().await;
    let mut first = db.begin().await?;
    let mut other = worker.begin().await?;
    let doc = Document::Pdf(vec![1; 16 * 1024 * 1024]);
    let path = issue(&mut first, owner, Grant::Inspect, 2, doc).await?;
    let (committed, contender) = tokio::join!(
        first.commit(),
        issue(
            &mut other,
            second,
            Grant::Inspect,
            3,
            Document::Html("x".into())
        )
    );
    committed?;
    assert!(matches!(contender, Err(Error::Capacity)));
    assert!(read(&mut other, owner, 3, &path).await?.is_some());
    assert!(
        issue(
            &mut other,
            second,
            Grant::Inspect,
            28_800_002,
            Document::Html("x".into())
        )
        .await
        .is_ok()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reducing_permissions_blocks_only_the_affected_document_in_an_active_session()
-> Result<(), Error> {
    use baskrel_access::{Change, Request};
    let store = 991030;
    let (mut db, admin, _) = setup(store, 90_000).await;
    let session = access::run::<Preview, _, _>(&mut db, store, Device, async |_, a| {
        for change in [
            Change::Create(11, [Grant::Inspect, Grant::Other].into()),
            Change::Assign(2, Profile::Staff(11)),
        ] {
            let request = Request::Manage(change);
            let c = a.propose(admin, 2, 9, request.clone())?;
            a.confirm(admin, 2, c, &c, request)?;
        }
        Ok(a.sign_in(
            Actor {
                store,
                person: 2,
                profile: Profile::Staff(11),
                client: 4,
            },
            3,
            60_000,
        )?)
    })
    .await
    .unwrap();
    let mut tx = db.begin().await?;
    let combined = baskrel_previews_postgres::issue_for(
        &mut tx,
        session,
        &[Grant::Other, Grant::Inspect],
        4,
        Document::Html("both".into()),
    )
    .await?;
    assert!(read(&mut tx, session, 4, &combined).await?.is_some());
    let affected = issue(
        &mut tx,
        session,
        Grant::Inspect,
        4,
        Document::Html("a".into()),
    )
    .await?;
    let other = issue(
        &mut tx,
        session,
        Grant::Other,
        4,
        Document::Html("b".into()),
    )
    .await?;
    tx.commit().await?;
    access::run::<Preview, _, _>(&mut db, store, Device, async |_, a| {
        let request = Request::Manage(Change::Replace(11, [Grant::Other].into()));
        let c = a.propose(admin, 5, 9, request.clone())?;
        a.confirm(admin, 5, c, &c, request)?;
        Ok(())
    })
    .await
    .unwrap();
    let mut tx = db.begin().await?;
    assert!(read(&mut tx, session, 6, &combined).await?.is_none());
    assert!(read(&mut tx, session, 6, &affected).await?.is_none());
    assert!(matches!(
        read(&mut tx, session, 6, &other).await?,
        Some(Document::Html(_))
    ));
    Ok(())
}
