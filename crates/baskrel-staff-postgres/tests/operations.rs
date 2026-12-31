#![cfg(all(feature = "inventory", feature = "feeds", feature = "register"))]

use baskrel_access::{Access, Actor, Challenge, Operation, Profile, Verifier};
use baskrel_feeds::catalog_feed::{FeedAvailability, FeedItem};
use baskrel_mcp::{Error, Staff};
use baskrel_pos_postgres::reconcile::{
    ArchiveZCloseRequest, PrepareZCloseRequest, archive_z_close, prepare_z_close,
};
use baskrel_reports::close::{DailyCompletionSummary, TenderBucketTotal};
use baskrel_staff_postgres::operations::{
    Catalogue, OperationsCommand, OperationsPermission::*, OperationsScope, OperationsSnapshot,
    REGISTER_FIELDS, Register, Stock, registry,
};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, Postgres, Transaction};
use std::collections::BTreeSet;

const STOCK: &str = "inventory.availability";
const FEED: &str = "feeds.export_catalogue";
const REGISTER: &str = "reports.reconcile_register";
const INVENTORY: &str = r#"{"location_id":"92101","offset":"0","limit":1}"#;
const CSV: &str = r#"{"format":"csv","offset":"0","limit":1}"#;
const DAY: &str = r#"{"report":"z-close","day":"2026-03-08","offset":"0","limit":1}"#;

#[test]
fn disabled_and_restricted_sources_stay_hidden_before_loading() {
    let enabled = registry(&[ExportCatalogue]).unwrap();
    let mut grants = BTreeSet::from([
        Availability,
        ReadStock,
        ExportCatalogue,
        Browse,
        ReadProduct,
        ReadPrice,
    ]);
    assert!(enabled.select(&grants, STOCK, INVENTORY).is_err());
    assert!(enabled.select(&grants, FEED, CSV).is_ok());
    for grant in [ExportCatalogue, Browse, ReadProduct, ReadPrice, ReadStock] {
        grants.remove(&grant);
        assert!(matches!(
            enabled.select(&grants, FEED, "bad json"),
            Err(baskrel_access::Rejected::Hidden(Error::UnknownTool))
        ));
        grants.insert(grant);
    }
}

struct NoProof;
impl Verifier for NoProof {
    type Proof = ();
    fn verify(&self, _: Challenge, _: &()) -> bool {
        false
    }
}

async fn read(
    tx: &mut Transaction<'_, Postgres>,
    scope: &OperationsScope<'_>,
    name: &str,
    raw: &str,
) -> Result<(OperationsSnapshot, Value), Error> {
    let mut access = Access::<OperationsCommand, _>::bootstrap(
        scope.actor.store,
        scope.actor.person,
        scope.grants.iter().copied(),
        1,
        NoProof,
    );
    let session = access.sign_in(scope.actor, 1, 1000).unwrap();
    let registry = registry(&[Availability, ExportCatalogue, ReconcileRegister])?;
    let call = registry.begin(
        Staff {
            access: Some(&mut access),
            session,
            now_ms: 2,
            expires_ms: 500,
        },
        name,
        raw,
    )?;
    let snapshot = OperationsSnapshot::load(tx, scope, call.name(), call.arguments()).await?;
    let reply = call.complete(3, &snapshot, |permit| {
        snapshot.project(&permit.into_parts().1)
    })?;
    Ok((snapshot, reply.result()["structuredContent"].clone()))
}

async fn database() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    baskrel_inventory_postgres::migrate(&mut db).await.unwrap();
    baskrel_evidence_postgres::migrate(&mut db).await.unwrap();
    baskrel_pos_postgres::migrate(&mut db).await.unwrap();
    db
}

fn tea(id: &str) -> FeedItem {
    FeedItem {
        id: id.into(),
        title: "Tea".into(),
        description: "Green".into(),
        url: "https://example.test/tea".into(),
        image_url: None,
        price_minor: 125,
        currency: "CAD".into(),
        currency_scale: 2,
        availability: FeedAvailability::InStock,
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn an_escaped_export_must_bind_the_original_item_identity() {
    let mut db = database().await;
    let mut tx = db.begin().await.unwrap();
    let stock = Stock {
        store: 921,
        locations: &[(92101, "web".into())].into(),
    };
    let grants = [ExportCatalogue, Browse, ReadProduct, ReadPrice, ReadStock].into();
    let ids = ["@tea".into(), "'@tea".into()].into();
    let mut scope = OperationsScope {
        actor: Actor {
            store: 921,
            person: 7,
            profile: Profile::Admin,
            client: 9,
        },
        grants: &grants,
        binding_key: &[7; 32],
        inventory: None,
        register: None,
        catalogue: Some(Catalogue {
            store: 921,
            location: 92101,
            channel: "web",
            stock,
            items: &[tea("@tea")],
            products: &ids,
            prices: &ids,
            stocks: &ids,
        }),
    };
    let (initial, original) = read(&mut tx, &scope, FEED, CSV).await.unwrap();
    let replacement = [tea("'@tea")];
    scope.catalogue.as_mut().unwrap().items = &replacement;
    let (updated, current) = read(&mut tx, &scope, FEED, CSV).await.unwrap();
    assert_eq!(original, current);
    assert!(updated.project(initial.command()).is_err());

    for bad in [
        CSV.replace(":1}", ":51}"),
        CSV.replace("csv", "sql"),
        CSV.replace("0", "01"),
    ] {
        assert!(matches!(
            read(&mut tx, &scope, FEED, &bad).await,
            Err(Error::InvalidArguments)
        ));
    }
    scope.catalogue.as_mut().unwrap().channel = "counter";
    assert!(matches!(
        read(&mut tx, &scope, FEED, CSV).await,
        Err(Error::Unavailable)
    ));
    tx.rollback().await.unwrap();
}

fn daily(store: u64) -> DailyCompletionSummary {
    DailyCompletionSummary {
        store,
        currency: "CAD".into(),
        day: "2026-03-08".into(),
        start_ms: 0,
        end_ms: 100,
        gross_completed_minor: 125,
        refunds_minor: 0,
        tenders: vec![TenderBucketTotal {
            tender_code: "cash".into(),
            captures_minor: 125,
            refunds_minor: 0,
            net_minor: 125,
        }],
    }
}

async fn sessions(tx: &mut Transaction<'_, Postgres>, store: u64) {
    sqlx::query("INSERT INTO baskrel_pos.registers VALUES ($1,1,92101,'A','Counter A','CAD')")
        .bind(store as i64)
        .execute(&mut **tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO baskrel_pos.sessions
            (store_id,session_id,register_id,currency,status,revision,opened_by,opened_at_ms,opened_local_day,
             last_at_ms,closed_by,closed_at_ms,closed_local_day,open_partial_count,request_key)
         SELECT $1,n,1,'CAD','closed',2,7,n*10,'2026-03-08',n*10+8,7,n*10+8,'2026-03-08',0,'session-'||n
         FROM generate_series(1,3) n"
    ).bind(store as i64).execute(&mut **tx).await.unwrap();
}

async fn archive(tx: &mut Transaction<'_, Postgres>, store: u64, session: u64) {
    let request = PrepareZCloseRequest {
        store,
        register_id: 1,
        session_id: session,
        report: "z-close",
        zone: "UTC",
        period_start_ms: None,
        period_end_ms: None,
        document: vec![1],
    };
    let review = prepare_z_close(tx, &request).await.unwrap();
    archive_z_close(
        tx,
        &ArchiveZCloseRequest {
            store: request.store,
            register_id: request.register_id,
            session_id: session,
            report: request.report,
            zone: request.zone,
            period_start_ms: None,
            period_end_ms: None,
            document: request.document,
            expected_fingerprint: review.fingerprint,
            actor: 7,
            now_ms: 200,
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn export_and_reconciliation_keep_source_scope() {
    let mut db = database().await;
    let mut tx = db.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO baskrel_inventory.balances (location_id,variant_id,on_hand,blocked_channels)
         VALUES (92101,10,1450,'{}'), (92101,11,5000,ARRAY['web']), (92102,10,9000,'{}')",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sessions(&mut tx, 921).await;
    archive(&mut tx, 921, 1).await;
    archive(&mut tx, 921, 2).await;
    let items = [tea("tea")];
    let daily = daily(921);
    let grants = [
        Availability,
        ReadStock,
        ExportCatalogue,
        Browse,
        ReadProduct,
        ReadPrice,
        ReconcileRegister,
        ReadSource,
    ]
    .into();
    let tea = ["tea".into()].into();
    let stock = Stock {
        store: 921,
        locations: &[(92101, "web".into())].into(),
    };
    let mut scope = OperationsScope {
        actor: Actor {
            store: 921,
            person: 7,
            profile: Profile::Admin,
            client: 9,
        },
        grants: &grants,
        binding_key: &[7; 32],
        inventory: Some(stock),
        catalogue: Some(Catalogue {
            store: 921,
            location: 92101,
            channel: "web",
            stock,
            items: &items,
            products: &tea,
            prices: &BTreeSet::new(),
            stocks: &tea,
        }),
        register: Some(Register {
            report: "z-close",
            daily: &daily,
            closes: &[(1, 1)].into(),
            fields: &REGISTER_FIELDS.iter().copied().map(String::from).collect(),
        }),
    };

    let foreign_location = read(&mut tx, &scope, STOCK, &INVENTORY.replace("92101", "92102")).await;
    let restricted_feed = read(&mut tx, &scope, FEED, CSV).await;
    let partial_close = read(&mut tx, &scope, REGISTER, DAY).await;
    assert!(matches!(foreign_location, Err(Error::Unavailable)));
    assert!(matches!(restricted_feed, Err(Error::Unavailable)));
    assert!(matches!(partial_close, Err(Error::Unavailable)));

    let closes = [(1, 1), (1, 2)].into();
    scope.register.as_mut().unwrap().closes = &closes;
    scope.catalogue.as_mut().unwrap().prices = &tea;
    let (inventory, first) = read(&mut tx, &scope, STOCK, INVENTORY).await.unwrap();
    assert_eq!(first["next"]["text"], "1");
    let rows: Value = serde_json::from_str(first["rows_json"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        rows,
        json!([{"variant_id":"10","available_thousandths":"1450","blocked":false}])
    );
    let (_, second) = read(&mut tx, &scope, STOCK, &INVENTORY.replace("\"0\"", "\"1\""))
        .await
        .unwrap();
    let rows: Value = serde_json::from_str(second["rows_json"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        rows,
        json!([{"variant_id":"11","available_thousandths":"0","blocked":true}])
    );
    let (_, feed) = read(&mut tx, &scope, FEED, CSV).await.unwrap();
    assert!(feed["feed"]["text"].as_str().unwrap().contains("1.25 CAD"));
    let (_, result) = read(&mut tx, &scope, REGISTER, DAY).await.unwrap();
    let summary: Value =
        serde_json::from_str(result["reconciliation_json"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(summary["status"], "discrepancy");
    assert_eq!(summary["session_count"], "2");
    assert_eq!(summary["gross_delta_minor"], "-125");
    assert_eq!(summary["tenders"][0]["delta_minor"], "-125");
    let original = scope.register;
    let mut restricted = scope.register.unwrap().fields.clone();
    restricted.remove("counted_cash_minor");
    scope.register.as_mut().unwrap().fields = &restricted;
    assert!(matches!(
        read(&mut tx, &scope, REGISTER, DAY).await,
        Err(Error::Unavailable)
    ));
    scope.register = original;
    let archives: i64 =
        sqlx::query_scalar("SELECT count(*) FROM baskrel_evidence.records WHERE store_id=921")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(archives, 2);

    sqlx::query("UPDATE baskrel_inventory.balances SET on_hand=1000 WHERE location_id=92101 AND variant_id=10")
        .execute(&mut *tx).await.unwrap();
    let (new, _) = read(&mut tx, &scope, STOCK, INVENTORY).await.unwrap();
    assert!(new.project(inventory.command()).is_err());
    for (tool, input, grant) in [
        (STOCK, INVENTORY, ReadStock),
        (FEED, CSV, ReadPrice),
        (REGISTER, DAY, ReadSource),
    ] {
        let mut reduced = grants.clone();
        reduced.remove(&grant);
        let denied = OperationsScope {
            grants: &reduced,
            ..scope
        };
        assert!(matches!(
            read(&mut tx, &denied, tool, input).await,
            Err(Error::UnknownTool)
        ));
    }
    scope.actor.store = 922;
    for (tool, input) in [(STOCK, INVENTORY), (FEED, CSV), (REGISTER, DAY)] {
        assert!(matches!(
            read(&mut tx, &scope, tool, input).await,
            Err(Error::Unavailable)
        ));
    }
    assert!(!inventory.command().in_scope(scope.actor, &grants));
    tx.rollback().await.unwrap();
}

async fn reconcile(
    reader: &mut Transaction<'_, Postgres>,
    store: u64,
    closes: &BTreeSet<(i64, i64)>,
) -> Result<Value, Error> {
    let scope = OperationsScope {
        actor: Actor {
            store,
            person: 7,
            profile: Profile::Admin,
            client: 9,
        },
        grants: &[ReadSource, ReconcileRegister].into(),
        binding_key: &[7; 32],
        inventory: None,
        catalogue: None,
        register: Some(Register {
            report: "z-close",
            daily: &daily(store),
            closes,
            fields: &REGISTER_FIELDS.iter().copied().map(String::from).collect(),
        }),
    };
    let (_, output) = read(reader, &scope, REGISTER, DAY).await?;
    Ok(serde_json::from_str(output["reconciliation_json"]["text"].as_str().unwrap()).unwrap())
}

async fn read_during_commit(
    reader: &mut Transaction<'_, Postgres>,
    mut writer: Transaction<'_, Postgres>,
    store: u64,
    closes: &BTreeSet<(i64, i64)>,
) -> Value {
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut **reader)
        .await
        .unwrap();
    let result = reconcile(reader, store, closes);
    tokio::pin!(result);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        tokio::select! {
            result = &mut result => panic!("reader did not wait for writer: {result:?}"),
            blocked = sqlx::query_scalar::<_,bool>("SELECT pg_backend_pid()=ANY(pg_blocking_pids($1))")
                .bind(pid).fetch_one(&mut *writer) => {
                if blocked.unwrap() { break; }
                assert!(std::time::Instant::now() < deadline, "reader never contended");
            }
        }
    }
    let early_variances: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE pid=$1
            AND relation='baskrel_pos.post_close_variances'::regclass)",
    )
    .bind(pid)
    .fetch_one(&mut *writer)
    .await
    .unwrap();
    assert!(!early_variances);
    writer.commit().await.unwrap();
    result.await.unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_late_close_cannot_enter_an_already_scoped_reconciliation() {
    let mut db = database().await;
    let mut other = database().await;
    let mut setup = db.begin().await.unwrap();
    sessions(&mut setup, 9211).await;
    archive(&mut setup, 9211, 1).await;
    setup.commit().await.unwrap();

    let mut writer = db.begin().await.unwrap();
    sqlx::query("SELECT session_id FROM baskrel_pos.z_close_links WHERE store_id=9211 FOR UPDATE")
        .execute(&mut *writer)
        .await
        .unwrap();
    archive(&mut writer, 9211, 2).await;
    let mut reader = other.begin().await.unwrap();
    let allowed = [(1, 1)].into();
    let report = read_during_commit(&mut reader, writer, 9211, &allowed).await;
    assert_eq!(report["session_count"], "1");
    reader.rollback().await.unwrap();

    let mut next = other.begin().await.unwrap();
    assert_eq!(
        reconcile(&mut next, 9211, &allowed).await,
        Err(Error::Unavailable)
    );
    let evidence_read: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE pid=pg_backend_pid()
            AND relation='baskrel_evidence.records'::regclass)",
    )
    .fetch_one(&mut *next)
    .await
    .unwrap();
    assert!(!evidence_read);
    next.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reconciliation_serializes_a_two_session_variance_commit() {
    let mut db = database().await;
    let mut other = database().await;
    let mut setup = db.begin().await.unwrap();
    sessions(&mut setup, 9212).await;
    archive(&mut setup, 9212, 1).await;
    archive(&mut setup, 9212, 2).await;
    archive(&mut setup, 9212, 3).await;
    setup.commit().await.unwrap();

    let mut writer = db.begin().await.unwrap();
    // Session 1 is free. Reading its adjustments before locking 2 and 3 is too early.
    sqlx::raw_sql("SELECT session_id FROM baskrel_pos.sessions WHERE store_id=9212 AND session_id>=2 ORDER BY session_id FOR UPDATE;
        INSERT INTO baskrel_pos.post_close_variances
        (store_id,variance_id,register_id,session_id,delta_minor,reason,recorded_by,at_ms,request_key)
        VALUES (9212,1,1,2,50,'adjustment',7,300,'a'),(9212,2,1,3,-20,'adjustment',7,300,'b')")
        .execute(&mut *writer).await.unwrap();
    let mut reader = other.begin().await.unwrap();
    let report =
        read_during_commit(&mut reader, writer, 9212, &[(1, 1), (1, 2), (1, 3)].into()).await;
    assert_eq!(report["post_close_variance_minor"], "30");
    let unlocked: Vec<i64> = sqlx::query_scalar(
        "SELECT session_id FROM baskrel_pos.sessions
        WHERE store_id=9212 FOR UPDATE SKIP LOCKED",
    )
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert!(unlocked.is_empty());
    reader.rollback().await.unwrap();
}
