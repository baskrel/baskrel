use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use baskrel_catalog::choices::{Attribute, Prepared, VariantChoice};
use baskrel_postgres::transaction;
use baskrel_search::catalogue::{CatalogueQuery, Context, Mode, Projection, TextScope};
use baskrel_search::{
    Availability, Dictionary, FacetBuckets, FacetCount, FacetFilter, SearchDocument, SearchQuery,
    SortOrder, Visibility,
};
use baskrel_search_postgres::{
    Change, Error, ExtensionConfig, SearchPool, UpsertOutcome, activate, begin_build, claim,
    complete_scan, delete, enqueue, finish, freshness, install_extensions, lock_for_stage, migrate,
    probe_extensions, publish, retire, search, search_limits, set_search_limits, stage, upsert,
};
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row};

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn attrs(pairs: &[(&str, &[&str])]) -> BTreeMap<String, BTreeSet<String>> {
    pairs
        .iter()
        .map(|(k, vals)| ((*k).to_owned(), set(vals)))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn doc(
    store: u64,
    doc_id: u64,
    revision: u64,
    sku: Option<&str>,
    title: &str,
    body: &str,
    visibility: Visibility,
    availability: Availability,
    price: Option<(i64, [u8; 3])>,
    categories: &[&str],
    tags: &[&str],
    attributes: &[(&str, &[&str])],
    updated_at_ms: i64,
) -> SearchDocument {
    SearchDocument {
        store,
        doc_id,
        revision,
        sku: sku.map(str::to_owned),
        title: title.to_owned(),
        body: body.to_owned(),
        visibility,
        availability,
        price_cents: price.map(|(cents, _)| cents),
        currency: price.map(|(_, currency)| currency),
        categories: set(categories),
        tags: set(tags),
        attributes: attrs(attributes),
        updated_at_ms,
    }
}

fn base_db_url() -> String {
    std::env::var("BASKREL_TEST_DATABASE_URL").expect("BASKREL_TEST_DATABASE_URL")
}

fn db_url_for(db_name: &str) -> String {
    let base = base_db_url();
    let replaced = base.replacen("/postgres?", &format!("/{db_name}?"), 1);
    assert_ne!(replaced, base, "expected /postgres? in test database URL");
    replaced
}

async fn connect_isolated(db_name: &str) -> (String, PgConnection) {
    let mut admin = PgConnection::connect(&base_db_url()).await.unwrap();
    let create = format!("CREATE DATABASE \"{db_name}\"");
    sqlx::query(AssertSqlSafe(create))
        .execute(&mut admin)
        .await
        .unwrap();
    let url = db_url_for(db_name);
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    migrate(&mut db).await.unwrap();
    (url, db)
}

async fn wait_for_session(db: &mut PgConnection, condition: &'static str) {
    tokio::time::timeout(Duration::from_secs(1), async {
        while !sqlx::query_scalar::<_, bool>(condition)
            .fetch_one(&mut *db)
            .await
            .unwrap()
        {}
    })
    .await
    .unwrap_or_else(|_| panic!("session condition never held: {condition}"));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cancelled_search_never_holds_checkout_capacity() {
    const DISCONNECTED: &str = "SELECT NOT EXISTS (SELECT FROM pg_stat_activity
        WHERE datname = current_database() AND application_name = 'managed')";
    let (url, mut observer) = connect_isolated("search_cancel").await;
    let mut edit = observer.begin().await.unwrap();
    set_search_limits(&mut edit, 1, 1, 2000).await.unwrap();
    edit.commit().await.unwrap();

    let checkout = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    let mut purchase = checkout.begin().await.unwrap();
    let dedicated = PgPoolOptions::new()
        .max_connections(1)
        .test_before_acquire(false)
        .connect(&format!("{url}&application_name=managed"))
        .await
        .unwrap();
    let pool = SearchPool::new(dedicated.clone());
    let query = SearchQuery::storefront_default(1);
    let ext = ExtensionConfig::default();

    // The warm pool skips its ping, so one poll sends BEGIN. A fast reply lets that poll send
    // the next statement too, so check for the open transaction and not its last query.
    let mut starting = Box::pin(pool.documents(&query, &ext));
    std::future::poll_fn(|cx| {
        assert!(starting.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    wait_for_session(
        &mut observer,
        "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database()
         AND application_name = 'managed' AND state = 'idle in transaction')",
    )
    .await;
    drop(starting);
    wait_for_session(&mut observer, DISCONNECTED).await;
    assert_eq!(pool.active(), 0);

    let mut blocker = PgConnection::connect(&url).await.unwrap();
    let mut lock = blocker.begin().await.unwrap();
    sqlx::query("LOCK TABLE baskrel_search.documents IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let worker = pool.clone();
    let blocked = tokio::spawn(async move {
        worker
            .documents(
                &SearchQuery::storefront_default(1),
                &ExtensionConfig::default(),
            )
            .await
    });
    wait_for_session(
        &mut observer,
        "SELECT EXISTS (SELECT FROM pg_stat_activity a JOIN pg_locks l USING (pid)
          WHERE datname = current_database() AND application_name = 'managed'
            AND wait_event_type = 'Lock' AND locktype = 'advisory' AND objid > 0 AND granted)",
    )
    .await;
    assert_eq!(pool.active(), 1);
    let invalid = SearchQuery {
        limit: 0,
        ..query.clone()
    };
    assert!(matches!(
        pool.documents(&invalid, &ext).await,
        Err(Error::Invalid(_))
    ));
    let overflow = pool.clone().documents(&query, &ext).await;
    assert!(matches!(overflow, Err(Error::Busy)));
    sqlx::query("CREATE TEMP TABLE checkout_receipt AS SELECT 1 AS id")
        .execute(&mut *purchase)
        .await
        .unwrap();
    let checkout_committed = purchase.commit().await.is_ok();
    blocked.abort();
    assert!(blocked.await.unwrap_err().is_cancelled());

    wait_for_session(&mut observer, DISCONNECTED).await;
    let slow = tokio::time::timeout(Duration::from_secs(1), pool.documents(&query, &ext))
        .await
        .expect("total deadline must beat the 2 s policy");
    assert!(matches!(slow, Err(Error::Timeout)));
    lock.rollback().await.unwrap();
    wait_for_session(
        &mut observer,
        "SELECT NOT EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database()
         AND application_name = 'managed' AND xact_start IS NOT NULL)",
    )
    .await;
    let (idle_open_transactions, abandoned_slots): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE state LIKE 'idle in transaction%'),
                count(*) FILTER (WHERE locktype = 'advisory' AND objid > 0)
           FROM pg_stat_activity LEFT JOIN pg_locks USING (pid)
          WHERE datname = current_database() AND application_name = 'managed'",
    )
    .fetch_one(&mut observer)
    .await
    .unwrap();
    assert_eq!(
        (pool.active(), idle_open_transactions, abandoned_slots),
        (0, 0, 0)
    );
    let next_search = pool.documents(&query, &ext).await;
    assert!(checkout_committed && next_search.is_ok());

    let held = dedicated.acquire().await.unwrap();
    let unavailable = tokio::time::timeout(Duration::from_secs(1), pool.documents(&query, &ext))
        .await
        .expect("total deadline must include acquisition");
    assert!(matches!(unavailable, Err(Error::Timeout)));
    assert_eq!(pool.active(), 0);
    drop(held);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn managed_clones_shed_excess_before_reading_a_blocked_policy() {
    let (url, mut admin) = connect_isolated("search_local_cap").await;
    let pool = SearchPool::new(
        PgPoolOptions::new()
            .max_connections(3)
            .connect(&url)
            .await
            .unwrap(),
    );
    let clone = pool.clone();
    let query = SearchQuery::storefront_default(1);
    let catalogue = CatalogueQuery::storefront(shirt().0);
    let ext = ExtensionConfig::default();

    for (revision, cap) in [(1, 1), (2, 2), (3, 1)] {
        let mut edit = admin.begin().await.unwrap();
        set_search_limits(&mut edit, revision, cap, 250)
            .await
            .unwrap();
        edit.commit().await.unwrap();
        clone.catalogue(&catalogue, &ext).await.unwrap();

        let mut lock = admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE baskrel_search.search_limits IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *lock)
            .await
            .unwrap();
        let mut first = Box::pin(pool.documents(&query, &ext));
        let mut second = Box::pin(clone.documents(&query, &ext));
        std::future::poll_fn(|cx| {
            assert!(first.as_mut().poll(cx).is_pending());
            let result = second.as_mut().poll(cx);
            if cap == 1 {
                assert!(matches!(result, std::task::Poll::Ready(Err(Error::Busy))));
            } else {
                assert!(result.is_pending());
            }
            std::task::Poll::Ready(())
        })
        .await;
        assert_eq!(pool.active(), cap as usize);
        lock.rollback().await.unwrap();
        first.await.unwrap();
        if cap == 2 {
            second.await.unwrap();
        }
        assert_eq!(pool.active(), 0);
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn delayed_policy_read_leaves_only_remaining_time_for_admission() {
    let (url, mut admin) = connect_isolated("search_delayed_admission").await;
    sqlx::raw_sql(
        "ALTER TABLE baskrel_search.search_limits RENAME TO policy;
         CREATE VIEW baskrel_search.search_limits AS
         SELECT policy.* FROM baskrel_search.policy, pg_sleep(0.18)",
    )
    .execute(&mut admin)
    .await
    .unwrap();
    let pool = SearchPool::new(sqlx::PgPool::connect(&url).await.unwrap());

    // Stall the ownership check after the policy read has spent most of the budget.
    let mut lock = admin.begin().await.unwrap();
    sqlx::query("LOCK TABLE pg_catalog.pg_locks IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let mut observer = PgConnection::connect(&url).await.unwrap();
    let blocked = tokio::spawn(async move {
        pool.documents(
            &SearchQuery::storefront_default(1),
            &ExtensionConfig::default(),
        )
        .await
    });
    wait_for_session(
        &mut observer,
        "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database()
         AND wait_event_type = 'Lock' AND cardinality(pg_blocking_pids(pid)) > 0)",
    )
    .await;
    assert!(matches!(blocked.await.unwrap(), Err(Error::Timeout)));

    // A disconnected backend still waiting for the original 300 ms would block edits.
    tokio::time::timeout(
        Duration::from_millis(90),
        wait_for_session(
            &mut observer,
            "SELECT pg_try_advisory_xact_lock(1112755020, 0)",
        ),
    )
    .await
    .expect("the shared policy lock outlived the managed deadline");
    lock.rollback().await.unwrap();
}

async fn expose_statement_settings(admin: &mut PgConnection) {
    // Observe the transaction settings from inside the actual search statement.
    sqlx::query(
        "CREATE VIEW baskrel_search.documents AS
         SELECT 1::bigint AS store, pg_backend_pid()::bigint AS doc_id,
                current_setting('transaction_read_only') AS title,
                setting::bigint AS updated_at_ms, NULL::text AS sku,
                'public'::text AS visibility, 'in_stock'::text AS availability,
                NULL::bigint AS price_cents, NULL::text AS currency,
                '{}'::text[] AS categories, '{}'::text[] AS tags
           FROM pg_show_all_settings() WHERE name = 'statement_timeout'",
    )
    .execute(admin)
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn managed_search_reuses_clean_connections_and_keeps_stricter_limits() {
    let (url, mut admin) = connect_isolated("search_reuse").await;
    let dedicated = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&dedicated)
        .await
        .unwrap();
    sqlx::query("SET statement_timeout = 100")
        .execute(&dedicated)
        .await
        .unwrap();
    let pool = SearchPool::new(dedicated);
    let query = SearchQuery::storefront_default(1);
    let ext = ExtensionConfig::default();

    sqlx::query("ALTER TABLE baskrel_search.documents RENAME TO original_documents")
        .execute(&mut admin)
        .await
        .unwrap();
    let failed = pool.documents(&query, &ext).await;
    assert!(
        matches!(failed, Err(Error::Database(sqlx::Error::Database(e))) if e.code().as_deref() == Some("42P01"))
    );

    expose_statement_settings(&mut admin).await;
    for _ in 0..2 {
        let result = pool.documents(&query, &ext).await.unwrap();
        let hit = &result.hits[0];
        assert_eq!(hit.doc_id, pid as u64);
        assert_eq!(hit.title, "on");
        assert_eq!(hit.updated_at_ms, 100);
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn only_an_admin_can_change_live_limits() {
    let (url, mut owner) = connect_isolated("search_limits").await;
    sqlx::raw_sql(
        "CREATE ROLE limits_admin LOGIN;
         CREATE ROLE limits_worker LOGIN;
         GRANT USAGE ON SCHEMA baskrel_search TO limits_admin, limits_worker;
         GRANT SELECT ON baskrel_search.search_limits TO limits_admin, limits_worker;
         GRANT UPDATE ON baskrel_search.search_limits TO limits_admin;",
    )
    .execute(&mut owner)
    .await
    .unwrap();

    let admin_url = url.replace("postgresql://postgres@", "postgresql://limits_admin@");
    let mut admin = PgConnection::connect(&admin_url).await.unwrap();
    let mut tx = admin.begin().await.unwrap();
    let initial = search_limits(&mut tx).await.unwrap();
    assert_eq!(
        (
            initial.max_concurrent,
            initial.statement_timeout_ms,
            initial.revision
        ),
        (2, 250, 1)
    );
    let updated = set_search_limits(&mut tx, initial.revision, 8, 175)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let worker_url = url.replace("postgresql://postgres@", "postgresql://limits_worker@");
    let mut worker = PgConnection::connect(&worker_url).await.unwrap();
    let mut tx = worker.begin().await.unwrap();
    let reloaded = search_limits(&mut tx).await.unwrap();
    assert_eq!(reloaded, updated);
    assert_eq!(
        (
            reloaded.max_concurrent,
            reloaded.statement_timeout_ms,
            reloaded.revision
        ),
        (8, 175, 2)
    );
    let denied = set_search_limits(&mut tx, initial.revision, 2, 250).await;
    assert!(
        matches!(denied, Err(Error::Database(sqlx::Error::Database(e))) if e.code().as_deref() == Some("42501"))
    );
    tx.rollback().await.unwrap();

    let mut tx = admin.begin().await.unwrap();
    let stale = set_search_limits(&mut tx, initial.revision, 2, 250).await;
    assert!(matches!(stale, Err(Error::Conflict)));
    for (cap, timeout) in [(0, 250), (2, 0), (u32::MAX, 250), (2, u32::MAX)] {
        let invalid = set_search_limits(&mut tx, updated.revision, cap, timeout).await;
        assert!(matches!(invalid, Err(Error::Invalid(_))));
    }
    assert_eq!(search_limits(&mut tx).await.unwrap(), updated);
    tx.rollback().await.unwrap();

    sqlx::query("DELETE FROM baskrel_search.search_limits")
        .execute(&mut owner)
        .await
        .unwrap();
    let mut tx = worker.begin().await.unwrap();
    assert!(matches!(
        search_limits(&mut tx).await,
        Err(Error::InvalidState)
    ));
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn admission_is_global_and_reentrant() {
    let (url, mut admin) = connect_isolated("search_admission").await;
    let mut a = PgConnection::connect(&url).await.unwrap();
    let mut b = PgConnection::connect(&url).await.unwrap();
    let mut c = PgConnection::connect(&url).await.unwrap();
    let ext = ExtensionConfig::default();
    let query = SearchQuery::storefront_default(1);
    let mut staff = query.clone();
    staff.include_hidden = true;

    let mut first = a.begin().await.unwrap();
    let mut repeat = b.begin().await.unwrap();
    sqlx::query("SET LOCAL statement_timeout = 50")
        .execute(&mut *repeat)
        .await
        .unwrap();
    assert_eq!(search(&mut first, &query, &ext).await.unwrap().total, 0);
    search(&mut repeat, &staff, &ext).await.unwrap();
    let mut other = c.begin().await.unwrap();
    let invalid = SearchQuery {
        limit: 0,
        ..query.clone()
    };
    assert!(matches!(
        search(&mut other, &invalid, &ext).await,
        Err(Error::Invalid(_))
    ));
    // A different resource in the same namespace cannot stand in for a valid slot.
    sqlx::query("SELECT pg_advisory_xact_lock($1, 99)")
        .bind(i32::from_be_bytes(*b"BSKL"))
        .execute(&mut *other)
        .await
        .unwrap();
    let third = search(&mut other, &staff, &ext).await;
    assert!(matches!(third, Err(Error::Busy)));
    other.rollback().await.unwrap();

    first.rollback().await.unwrap();
    search(&mut repeat, &query, &ext).await.unwrap();
    let held_by_repeat_caller: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_locks WHERE pid = pg_backend_pid()
         AND locktype = 'advisory' AND objsubid = 2 AND objid > 0 AND granted",
    )
    .fetch_one(&mut *repeat)
    .await
    .unwrap();
    assert_eq!(held_by_repeat_caller, 1);
    let restored_timeout_ms: i32 =
        sqlx::query_scalar("SELECT setting::int FROM pg_settings WHERE name = 'statement_timeout'")
            .fetch_one(&mut *repeat)
            .await
            .unwrap();
    assert_eq!(restored_timeout_ms, 50);
    let mut other = c.begin().await.unwrap();
    search(&mut other, &query, &ext).await.unwrap();

    let mut edit = admin.begin().await.unwrap();
    sqlx::query("SET LOCAL statement_timeout = 50")
        .execute(&mut *edit)
        .await
        .unwrap();
    assert!(matches!(
        set_search_limits(&mut edit, 1, 1, 250).await,
        Err(Error::Timeout)
    ));
    edit.rollback().await.unwrap();
    other.rollback().await.unwrap();
    repeat.commit().await.unwrap();

    let mut edit = admin.begin().await.unwrap();
    let after_drain = set_search_limits(&mut edit, 1, 1, 250).await.unwrap();
    assert_eq!(after_drain.max_concurrent, 1);
    let mut other = c.begin().await.unwrap();
    assert!(matches!(
        search(&mut other, &query, &ext).await,
        Err(Error::Busy)
    ));
    other.rollback().await.unwrap();
    edit.commit().await.unwrap();

    let mut holder = a.begin().await.unwrap();
    search(&mut holder, &staff, &ext).await.unwrap();
    let mut other = c.begin().await.unwrap();
    assert!(matches!(
        search(&mut other, &query, &ext).await,
        Err(Error::Busy)
    ));
    other.rollback().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT pg_terminate_backend($1, 2000)")
            .bind(pid)
            .fetch_one(&mut admin)
            .await
            .unwrap()
    );
    let mut fresh = PgConnection::connect(&url).await.unwrap();
    let mut tx = fresh.begin().await.unwrap();
    let after_disconnect = search(&mut tx, &query, &ext).await;
    assert!(after_disconnect.is_ok());
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn policy_edits_require_a_fresh_transaction_without_a_search_slot() {
    let (_, mut db) = connect_isolated("search_transactions").await;
    let query = SearchQuery::storefront_default(1);
    let ext = ExtensionConfig::default();

    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(matches!(
        search(&mut tx, &query, &ext).await,
        Err(Error::InvalidState)
    ));
    tx.rollback().await.unwrap();

    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(matches!(
        set_search_limits(&mut tx, 1, 1, 100).await,
        Err(Error::InvalidState)
    ));
    tx.rollback().await.unwrap();

    let mut tx = db.begin().await.unwrap();
    search(&mut tx, &query, &ext).await.unwrap();
    assert!(matches!(
        set_search_limits(&mut tx, 1, 1, 100).await,
        Err(Error::Busy)
    ));
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn blocked_search_obeys_the_stricter_statement_timeout() {
    let (url, mut admin) = connect_isolated("search_timeout").await;
    let mut db = PgConnection::connect(&url).await.unwrap();
    let query = SearchQuery::storefront_default(1);
    let ext = ExtensionConfig::default();

    sqlx::query("ALTER TABLE baskrel_search.documents RENAME TO original_documents")
        .execute(&mut admin)
        .await
        .unwrap();
    expose_statement_settings(&mut admin).await;
    for (revision, policy, caller) in [(1, 2000, 50), (2, 50, 0)] {
        let mut edit = admin.begin().await.unwrap();
        set_search_limits(&mut edit, revision, 1, policy)
            .await
            .unwrap();
        edit.commit().await.unwrap();
        sqlx::query("SELECT set_config('statement_timeout', $1, false)")
            .bind(caller.to_string())
            .execute(&mut db)
            .await
            .unwrap();
        let mut tx = db.begin().await.unwrap();
        let result = search(&mut tx, &query, &ext).await.unwrap();
        assert_eq!(result.hits[0].updated_at_ms, 50);
        tx.commit().await.unwrap();

        let mut blocker = admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE baskrel_search.documents IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *blocker)
            .await
            .unwrap();
        let mut tx = db.begin().await.unwrap();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            search(&mut tx, &query, &ext),
        )
        .await
        .expect("the database should cancel the blocked statement first");
        assert!(matches!(result, Err(Error::Timeout)));
        tx.rollback().await.unwrap();
        blocker.rollback().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn extension_free_fts_trigram_facets_visibility_and_revision_monotonicity() {
    let (_, mut db) = connect_isolated("search_ext_free").await;
    let ext = ExtensionConfig::default();

    // Verify no extensions are installed in the fresh isolated database.
    let status = transaction::<_, Error>(&mut db, async |tx| probe_extensions(tx, None).await)
        .await
        .unwrap();
    assert_eq!(status.unaccent_schema, None);
    assert_eq!(status.pg_trgm_schema, None);

    let creme = doc(
        1,
        10,
        2,
        Some("CB-01"),
        "Crème Brûlée",
        "Classic vanilla custard dessert with caramelized sugar",
        Visibility::Public,
        Availability::InStock,
        Some((1200, *b"CAD")),
        &["desserts", "french"],
        &["sweet", "classic"],
        &[("flavor", &["vanilla"]), ("size", &["small", "large"])],
        200,
    );
    let macaron = doc(
        1,
        11,
        1,
        Some("MC-01"),
        "Macaron Assorti",
        "Almond meringue cookie box with raspberry and pistachio",
        Visibility::Public,
        Availability::InStock,
        Some((2400, *b"CAD")),
        &["desserts", "gift"],
        &["sweet", "box"],
        &[("flavor", &["raspberry"]), ("size", &["large"])],
        300,
    );
    let tea = doc(
        1,
        12,
        1,
        Some("TE-01"),
        "Thé Épicé",
        "Warm spiced black tea blend",
        Visibility::Public,
        Availability::Backorder,
        Some((1800, *b"CAD")),
        &["drinks"],
        &["spiced"],
        &[("flavor", &["cinnamon"]), ("size", &["small"])],
        100,
    );
    let usd_item = doc(
        1,
        13,
        1,
        Some("US-01"),
        "Maple Syrup",
        "Pure amber maple syrup bottled in Quebec",
        Visibility::Public,
        Availability::OutOfStock,
        Some((1500, *b"USD")),
        &["pantry"],
        &["sweet"],
        &[("origin", &["quebec"])],
        400,
    );
    let hidden = doc(
        1,
        14,
        1,
        Some("HD-01"),
        "Hidden Crème",
        "Staff-only crème sample",
        Visibility::Hidden,
        Availability::InStock,
        Some((500, *b"CAD")),
        &["desserts"],
        &["internal"],
        &[("flavor", &["vanilla"])],
        500,
    );
    let archived = doc(
        1,
        15,
        1,
        Some("AR-01"),
        "Archived Crème",
        "Discontinued crème recipe",
        Visibility::Archived,
        Availability::OutOfStock,
        Some((600, *b"CAD")),
        &["desserts"],
        &["legacy"],
        &[("flavor", &["vanilla"])],
        600,
    );
    // Concise document in store 3 so single-word typo "brullee" has Jaccard in (0.20, 0.30)
    // — below pg_trgm's default 0.30 GUC threshold, proving GUC-free matching.
    let fuzzy_doc = doc(
        3,
        20,
        1,
        None,
        "Crème Brûlée",
        "",
        Visibility::Public,
        Availability::InStock,
        Some((900, *b"CAD")),
        &["pastry"],
        &["hot"],
        &[],
        150,
    );

    // Verify rollback leaves the index untouched.
    let rollback_err = transaction::<(), Error>(&mut db, async |tx| {
        let out = upsert(tx, &creme, Dictionary::French, &ext).await?;
        assert_eq!(out, UpsertOutcome::Applied { revision: 2 });
        Err(Error::InvalidState)
    })
    .await;
    assert!(matches!(rollback_err, Err(Error::InvalidState)));

    let empty = transaction::<_, Error>(&mut db, async |tx| {
        search(tx, &SearchQuery::storefront_default(1), &ext).await
    })
    .await
    .unwrap();
    assert_eq!(empty.total, 0);
    assert!(empty.hits.is_empty());

    // Insert all documents and verify revision monotonicity.
    transaction::<_, Error>(&mut db, async |tx| {
        assert_eq!(
            upsert(tx, &creme, Dictionary::French, &ext).await?,
            UpsertOutcome::Applied { revision: 2 }
        );
        assert_eq!(
            upsert(tx, &creme, Dictionary::French, &ext).await?,
            UpsertOutcome::AlreadyCurrent { revision: 2 }
        );
        let mut stale = creme.clone();
        stale.revision = 1;
        stale.title = "Stale Title".to_owned();
        assert_eq!(
            upsert(tx, &stale, Dictionary::French, &ext).await?,
            UpsertOutcome::Stale {
                current_revision: 2
            }
        );

        assert_eq!(
            upsert(tx, &macaron, Dictionary::French, &ext).await?,
            UpsertOutcome::Applied { revision: 1 }
        );
        assert_eq!(
            upsert(tx, &tea, Dictionary::French, &ext).await?,
            UpsertOutcome::Applied { revision: 1 }
        );
        assert_eq!(
            upsert(tx, &usd_item, Dictionary::English, &ext).await?,
            UpsertOutcome::Applied { revision: 1 }
        );
        assert_eq!(
            upsert(tx, &hidden, Dictionary::French, &ext).await?,
            UpsertOutcome::Applied { revision: 1 }
        );
        assert_eq!(
            upsert(tx, &archived, Dictionary::French, &ext).await?,
            UpsertOutcome::Applied { revision: 1 }
        );
        assert_eq!(
            upsert(tx, &fuzzy_doc, Dictionary::French, &ext).await?,
            UpsertOutcome::Applied { revision: 1 }
        );
        Ok(())
    })
    .await
    .unwrap();

    // Update revision 2 -> 3 and verify old attribute is replaced cleanly.
    let mut creme_v3 = creme.clone();
    creme_v3.revision = 3;
    creme_v3.attributes = attrs(&[("flavor", &["caramel"]), ("size", &["small", "large"])]);
    transaction::<_, Error>(&mut db, async |tx| {
        assert_eq!(
            upsert(tx, &creme_v3, Dictionary::French, &ext).await?,
            UpsertOutcome::Applied { revision: 3 }
        );
        Ok(())
    })
    .await
    .unwrap();

    // Accent-folded search "creme" finds public "Crème Brûlée" only by default.
    let mut q_creme = SearchQuery::storefront_default(1);
    q_creme.dictionary = Dictionary::French;
    q_creme.text = Some("creme".to_owned());
    let res = transaction::<_, Error>(&mut db, async |tx| search(tx, &q_creme, &ext).await)
        .await
        .unwrap();
    assert_eq!(res.total, 1);
    assert_eq!(res.hits[0].doc_id, 10);
    assert_eq!(res.hits[0].title, "Crème Brûlée");
    assert_eq!(
        res.facets.attributes.get("flavor"),
        Some(&vec![FacetCount {
            value: "caramel".to_owned(),
            count: 1
        }])
    );

    // Visibility opt-in flags expose Hidden and Archived separately.
    let mut q_hidden = q_creme.clone();
    q_hidden.include_hidden = true;
    let res_hidden = transaction::<_, Error>(&mut db, async |tx| search(tx, &q_hidden, &ext).await)
        .await
        .unwrap();
    assert_eq!(res_hidden.total, 2);

    let mut q_all = q_hidden.clone();
    q_all.include_archived = true;
    let res_all = transaction::<_, Error>(&mut db, async |tx| search(tx, &q_all, &ext).await)
        .await
        .unwrap();
    assert_eq!(res_all.total, 3);

    // Fuzzy typo "brullee" matches via Rust trigram Jaccard overlap at threshold 0.2.
    let mut q_fuzzy = SearchQuery::storefront_default(3);
    q_fuzzy.dictionary = Dictionary::French;
    q_fuzzy.text = Some("brullee".to_owned());
    q_fuzzy.fuzzy_threshold = Some(0.2);
    let res_fuzzy = transaction::<_, Error>(&mut db, async |tx| search(tx, &q_fuzzy, &ext).await)
        .await
        .unwrap();
    assert_eq!(res_fuzzy.total, 1);
    assert_eq!(res_fuzzy.hits[0].doc_id, 20);
    assert!(
        res_fuzzy.hits[0].score >= 0.2 && res_fuzzy.hits[0].score < 0.3,
        "expected score in [0.2, 0.3), got {}",
        res_fuzzy.hits[0].score
    );

    // At threshold 0.3 or without fuzzy matching, typo "brullee" does not match.
    q_fuzzy.fuzzy_threshold = Some(0.3);
    let res_high = transaction::<_, Error>(&mut db, async |tx| search(tx, &q_fuzzy, &ext).await)
        .await
        .unwrap();
    assert_eq!(res_high.total, 0);

    q_fuzzy.fuzzy_threshold = None;
    let res_strict = transaction::<_, Error>(&mut db, async |tx| search(tx, &q_fuzzy, &ext).await)
        .await
        .unwrap();
    assert_eq!(res_strict.total, 0);

    // Multi-facet filtering: categories OR, tags OR, attributes OR within key + AND across keys,
    // availability OR, currency-scoped price range.
    let mut q_facet = SearchQuery::storefront_default(1);
    q_facet.facets = FacetFilter {
        categories: set(&["desserts", "drinks"]),
        tags: set(&["sweet", "spiced"]),
        availability: [Availability::InStock, Availability::Backorder]
            .into_iter()
            .collect(),
        attributes: attrs(&[("flavor", &["caramel", "raspberry"]), ("size", &["large"])]),
        currency: Some(*b"CAD"),
        min_price_cents: Some(1000),
        max_price_cents: Some(2500),
    };
    q_facet.sort = SortOrder::PriceAsc;
    let res_facet = transaction::<_, Error>(&mut db, async |tx| search(tx, &q_facet, &ext).await)
        .await
        .unwrap();
    let ids: Vec<u64> = res_facet.hits.iter().map(|h| h.doc_id).collect();
    assert_eq!(ids, vec![10, 11]);
    assert_eq!(res_facet.total, 2);

    // Deterministic facet counts across unpaginated storefront catalog (4 public docs).
    let mut q_catalog = SearchQuery::storefront_default(1);
    q_catalog.limit = 2;
    q_catalog.offset = 0;
    q_catalog.sort = SortOrder::UpdatedDesc;
    let page1 = transaction::<_, Error>(&mut db, async |tx| search(tx, &q_catalog, &ext).await)
        .await
        .unwrap();
    assert_eq!(page1.total, 4);
    assert_eq!(
        page1.hits.iter().map(|h| h.doc_id).collect::<Vec<_>>(),
        vec![13, 11]
    );
    assert_eq!(
        page1.facets.categories,
        vec![
            FacetCount {
                value: "desserts".to_owned(),
                count: 2
            },
            FacetCount {
                value: "drinks".to_owned(),
                count: 1
            },
            FacetCount {
                value: "french".to_owned(),
                count: 1
            },
            FacetCount {
                value: "gift".to_owned(),
                count: 1
            },
            FacetCount {
                value: "pantry".to_owned(),
                count: 1
            },
        ]
    );
    assert_eq!(
        page1.facets.tags,
        vec![
            FacetCount {
                value: "sweet".to_owned(),
                count: 3
            },
            FacetCount {
                value: "box".to_owned(),
                count: 1
            },
            FacetCount {
                value: "classic".to_owned(),
                count: 1
            },
            FacetCount {
                value: "spiced".to_owned(),
                count: 1
            },
        ]
    );
    assert_eq!(
        page1.facets.availability,
        vec![
            FacetCount {
                value: "in_stock".to_owned(),
                count: 2
            },
            FacetCount {
                value: "backorder".to_owned(),
                count: 1
            },
            FacetCount {
                value: "out_of_stock".to_owned(),
                count: 1
            },
        ]
    );

    // Pagination page 2 + remaining sort orders.
    q_catalog.offset = 2;
    let page2 = transaction::<_, Error>(&mut db, async |tx| search(tx, &q_catalog, &ext).await)
        .await
        .unwrap();
    assert_eq!(page2.total, 4);
    assert_eq!(
        page2.hits.iter().map(|h| h.doc_id).collect::<Vec<_>>(),
        vec![10, 12]
    );
    assert_eq!(page2.facets, page1.facets);

    let mut q_sort = SearchQuery::storefront_default(1);
    q_sort.sort = SortOrder::PriceDesc;
    let err_no_curr_desc =
        transaction::<_, Error>(&mut db, async |tx| search(tx, &q_sort, &ext).await).await;
    assert!(matches!(
        err_no_curr_desc,
        Err(Error::Invalid(baskrel_search::Error::InvalidFacet))
    ));
    q_sort.sort = SortOrder::PriceAsc;
    let err_no_curr_asc =
        transaction::<_, Error>(&mut db, async |tx| search(tx, &q_sort, &ext).await).await;
    assert!(matches!(
        err_no_curr_asc,
        Err(Error::Invalid(baskrel_search::Error::InvalidFacet))
    ));

    // Price sorts filter strictly to the requested currency (excluding USD doc 13).
    q_sort.facets.currency = Some(*b"CAD");
    q_sort.sort = SortOrder::PriceDesc;
    let by_price_desc =
        transaction::<_, Error>(&mut db, async |tx| search(tx, &q_sort, &ext).await)
            .await
            .unwrap();
    assert_eq!(
        by_price_desc
            .hits
            .iter()
            .map(|h| h.doc_id)
            .collect::<Vec<_>>(),
        vec![11, 12, 10]
    );
    q_sort.sort = SortOrder::PriceAsc;
    let by_price_asc = transaction::<_, Error>(&mut db, async |tx| search(tx, &q_sort, &ext).await)
        .await
        .unwrap();
    assert_eq!(
        by_price_asc
            .hits
            .iter()
            .map(|h| h.doc_id)
            .collect::<Vec<_>>(),
        vec![10, 12, 11]
    );

    q_sort.facets.currency = None;
    q_sort.sort = SortOrder::TitleAsc;
    let by_title = transaction::<_, Error>(&mut db, async |tx| search(tx, &q_sort, &ext).await)
        .await
        .unwrap();
    assert_eq!(
        by_title.hits.iter().map(|h| h.doc_id).collect::<Vec<_>>(),
        vec![10, 11, 13, 12]
    );

    // Delete with revision tombstone removes document and cascades document_attributes.
    let (deleted_first, deleted_second) = transaction::<_, Error>(&mut db, async |tx| {
        Ok((delete(tx, 1, 10, 4).await?, delete(tx, 1, 10, 4).await?))
    })
    .await
    .unwrap();
    assert!(deleted_first);
    assert!(!deleted_second);

    let remaining_attrs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_search.document_attributes WHERE store = 1 AND doc_id = 10",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(remaining_attrs, 0);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn custom_extension_schema_works_for_non_superuser_with_empty_search_path() {
    let (db_url, mut admin) = connect_isolated("search_custom_ext").await;

    // Install extensions into custom schema `search_ext`, NOT `public`.
    install_extensions(&mut admin, "search_ext").await.unwrap();
    // Idempotent when called again with the same schema.
    install_extensions(&mut admin, "search_ext").await.unwrap();

    // Installing into a mismatched second schema must fail cleanly.
    let mismatch = install_extensions(&mut admin, "other_ext").await;
    assert!(matches!(mismatch, Err(Error::ExtensionSchemaMismatch)));

    // Verify neither extension landed in `public`.
    let public_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_catalog.pg_extension e
         JOIN pg_catalog.pg_namespace n ON n.oid = e.extnamespace
         WHERE e.extname IN ('unaccent', 'pg_trgm') AND n.nspname = 'public'",
    )
    .fetch_one(&mut admin)
    .await
    .unwrap();
    assert_eq!(public_count, 0);

    // Create a non-superuser role with search_path = pg_catalog and minimal grants.
    sqlx::query("CREATE ROLE search_reader LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT")
        .execute(&mut admin)
        .await
        .unwrap();
    sqlx::query("ALTER ROLE search_reader SET search_path = pg_catalog")
        .execute(&mut admin)
        .await
        .unwrap();
    sqlx::query("REVOKE ALL ON SCHEMA public FROM PUBLIC")
        .execute(&mut admin)
        .await
        .unwrap();
    sqlx::query("GRANT USAGE ON SCHEMA baskrel_search, search_ext TO search_reader")
        .execute(&mut admin)
        .await
        .unwrap();
    sqlx::query(
        "GRANT SELECT, INSERT, UPDATE, DELETE ON baskrel_search.documents, baskrel_search.document_attributes, baskrel_search.document_revisions TO search_reader",
    )
    .execute(&mut admin)
    .await
    .unwrap();

    sqlx::query("GRANT SELECT ON baskrel_search.search_limits TO search_reader")
        .execute(&mut admin)
        .await
        .unwrap();
    let reader_url = db_url.replace("postgresql://postgres@", "postgresql://search_reader@");
    let mut reader = PgConnection::connect(&reader_url).await.unwrap();
    let ext = ExtensionConfig::with_schema("search_ext").unwrap();

    let probed = transaction::<_, Error>(&mut reader, async |tx| {
        probe_extensions(tx, Some("search_ext")).await
    })
    .await
    .unwrap();
    assert_eq!(probed.unaccent_schema.as_deref(), Some("search_ext"));
    assert_eq!(probed.pg_trgm_schema.as_deref(), Some("search_ext"));

    let wrong_schema_probe = transaction::<_, Error>(&mut reader, async |tx| {
        probe_extensions(tx, Some("wrong_schema")).await
    })
    .await;
    assert!(matches!(
        wrong_schema_probe,
        Err(Error::ExtensionSchemaMismatch)
    ));

    let d1 = doc(
        7,
        1,
        1,
        None,
        "Crème Brûlée",
        "Pâtisserie",
        Visibility::Public,
        Availability::InStock,
        Some((1450, *b"CAD")),
        &[],
        &[],
        &[],
        100,
    );
    let d2 = doc(
        7,
        2,
        1,
        Some("EN-01"),
        "Café au Lait",
        "Smooth espresso and steamed milk",
        Visibility::Public,
        Availability::InStock,
        Some((650, *b"CAD")),
        &["boissons"],
        &["cafe"],
        &[("style", &["chaud"])],
        200,
    );

    transaction::<_, Error>(&mut reader, async |tx| {
        assert_eq!(
            upsert(tx, &d1, Dictionary::French, &ext).await?,
            UpsertOutcome::Applied { revision: 1 }
        );
        assert_eq!(
            upsert(tx, &d2, Dictionary::Simple, &ext).await?,
            UpsertOutcome::Applied { revision: 1 }
        );
        Ok(())
    })
    .await
    .unwrap();

    // Accent-insensitive FTS via schema-qualified unaccent.
    let mut q_fts = SearchQuery::storefront_default(7);
    q_fts.dictionary = Dictionary::French;
    q_fts.text = Some("patisserie".to_owned());
    let fts_res = transaction::<_, Error>(&mut reader, async |tx| search(tx, &q_fts, &ext).await)
        .await
        .unwrap();
    assert_eq!(fts_res.total, 1);
    assert_eq!(fts_res.hits[0].doc_id, 1);

    // Fuzzy similarity via schema-qualified pg_trgm (and GUC-free below 0.30).
    let mut q_fuzzy = SearchQuery::storefront_default(7);
    q_fuzzy.dictionary = Dictionary::Simple;
    q_fuzzy.text = Some("brullee".to_owned());
    q_fuzzy.fuzzy_threshold = Some(0.2);
    let fuzzy_res =
        transaction::<_, Error>(&mut reader, async |tx| search(tx, &q_fuzzy, &ext).await)
            .await
            .unwrap();
    assert_eq!(fuzzy_res.total, 1);
    assert_eq!(fuzzy_res.hits[0].doc_id, 1);
    assert!(
        fuzzy_res.hits[0].score >= 0.2 && fuzzy_res.hits[0].score < 0.3,
        "expected score in [0.2, 0.3), got {}",
        fuzzy_res.hits[0].score
    );

    // Ensure mismatched ExtensionConfig on upsert/search returns ExtensionSchemaMismatch.
    let bad_ext = ExtensionConfig::with_schema("public").unwrap();
    let bad_search =
        transaction::<_, Error>(&mut reader, async |tx| search(tx, &q_fts, &bad_ext).await).await;
    assert!(matches!(bad_search, Err(Error::ExtensionSchemaMismatch)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn store_isolation_and_no_cross_schema_dependencies() {
    let (_, mut db) = connect_isolated("search_isolation").await;
    let ext = ExtensionConfig::default();

    let s1 = doc(
        1,
        1,
        1,
        Some("S1"),
        "Maple Cookie",
        "Sweet biscuit",
        Visibility::Public,
        Availability::InStock,
        Some((500, *b"CAD")),
        &["cookies"],
        &["maple"],
        &[("flavor", &["maple"])],
        10,
    );
    let s2 = doc(
        2,
        1,
        1,
        Some("S2"),
        "Maple Tart",
        "Sweet tart",
        Visibility::Public,
        Availability::InStock,
        Some((700, *b"CAD")),
        &["tarts"],
        &["maple"],
        &[("flavor", &["pecan"])],
        20,
    );

    transaction::<_, Error>(&mut db, async |tx| {
        upsert(tx, &s1, Dictionary::English, &ext).await?;
        upsert(tx, &s2, Dictionary::English, &ext).await?;
        Ok(())
    })
    .await
    .unwrap();

    let mut q1 = SearchQuery::storefront_default(1);
    q1.dictionary = Dictionary::English;
    q1.text = Some("maple".to_owned());
    let r1 = transaction::<_, Error>(&mut db, async |tx| search(tx, &q1, &ext).await)
        .await
        .unwrap();
    assert_eq!(r1.total, 1);
    assert_eq!(r1.hits[0].title, "Maple Cookie");
    assert_eq!(
        r1.facets.categories,
        vec![FacetCount {
            value: "cookies".to_owned(),
            count: 1
        }]
    );
    assert_eq!(
        r1.facets.attributes.get("flavor"),
        Some(&vec![FacetCount {
            value: "maple".to_owned(),
            count: 1
        }])
    );

    // Deleting store 2 doc_id 1 must not affect store 1 doc_id 1.
    let deleted = transaction::<_, Error>(&mut db, async |tx| delete(tx, 2, 1, 2).await)
        .await
        .unwrap();
    assert!(deleted);
    let r1_after = transaction::<_, Error>(&mut db, async |tx| search(tx, &q1, &ext).await)
        .await
        .unwrap();
    assert_eq!(r1_after.total, 1);

    // Zero triggers, zero functions, and zero cross-schema foreign keys in baskrel_search.
    let trigger_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_catalog.pg_trigger t
         JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'baskrel_search' AND NOT t.tgisinternal",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(trigger_count, 0);

    let function_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_catalog.pg_proc p
         JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
         WHERE n.nspname = 'baskrel_search'",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(function_count, 0);

    let cross_schema_fks: Vec<String> = sqlx::query(
        "SELECT rn.nspname AS ref_schema
         FROM pg_catalog.pg_constraint con
         JOIN pg_catalog.pg_class c ON c.oid = con.conrelid
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         JOIN pg_catalog.pg_class rc ON rc.oid = con.confrelid
         JOIN pg_catalog.pg_namespace rn ON rn.oid = rc.relnamespace
         WHERE con.contype = 'f' AND n.nspname = 'baskrel_search' AND rn.nspname <> 'baskrel_search'",
    )
    .fetch_all(&mut db)
    .await
    .unwrap()
    .into_iter()
    .map(|row| row.get("ref_schema"))
    .collect();
    assert!(cross_schema_fks.is_empty());
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn malformed_query_syntax_and_injection_inputs_stay_safe() {
    let (_, mut db) = connect_isolated("search_malformed").await;
    let ext = ExtensionConfig::default();

    let item = doc(
        1,
        1,
        1,
        Some("FOO-1"),
        "Foo Bar",
        "Sample document body",
        Visibility::Public,
        Availability::InStock,
        Some((1000, *b"CAD")),
        &["general"],
        &[],
        &[],
        100,
    );
    transaction::<_, Error>(&mut db, async |tx| {
        upsert(tx, &item, Dictionary::Simple, &ext).await
    })
    .await
    .unwrap();

    // Malformed tsquery syntax normalizes cleanly and finds "foo".
    let mut q_syntax = SearchQuery::storefront_default(1);
    q_syntax.text = Some("foo & | ! :* ( )".to_owned());
    let syntax_res = transaction::<_, Error>(&mut db, async |tx| search(tx, &q_syntax, &ext).await)
        .await
        .unwrap();
    assert_eq!(syntax_res.total, 1);

    // Non-empty query normalizing to zero tokens returns empty hits & empty facets
    // instead of scanning the catalog.
    for raw in ["& | ! ( )", "!!!", "©®"] {
        let mut q_punct = SearchQuery::storefront_default(1);
        q_punct.text = Some(raw.to_owned());
        let punct_res =
            transaction::<_, Error>(&mut db, async |tx| search(tx, &q_punct, &ext).await)
                .await
                .unwrap();
        assert_eq!(punct_res.total, 0, "query={raw:?}");
        assert!(punct_res.hits.is_empty(), "query={raw:?}");
        assert!(punct_res.facets.categories.is_empty(), "query={raw:?}");
    }

    // Intentionally empty (None / whitespace-only) still browses storefront docs.
    for raw in [None, Some("   ")] {
        let mut q_browse = SearchQuery::storefront_default(1);
        q_browse.text = raw.map(str::to_owned);
        let browse_res =
            transaction::<_, Error>(&mut db, async |tx| search(tx, &q_browse, &ext).await)
                .await
                .unwrap();
        assert_eq!(browse_res.total, 1, "query={raw:?}");
    }

    // SQL injection payload is treated strictly as data; table remains intact.
    let mut q_inj = SearchQuery::storefront_default(1);
    q_inj.text = Some("'; DROP TABLE baskrel_search.documents;--".to_owned());
    let inj_res = transaction::<_, Error>(&mut db, async |tx| search(tx, &q_inj, &ext).await)
        .await
        .unwrap();
    assert_eq!(inj_res.total, 0);

    let still_there: i64 = sqlx::query_scalar("SELECT count(*) FROM baskrel_search.documents")
        .fetch_one(&mut db)
        .await
        .unwrap();
    assert_eq!(still_there, 1);

    // Non-NFD Latin folding works end-to-end through PostgreSQL indexing and querying.
    let latin_doc = doc(
        1,
        2,
        1,
        Some("LAT-1"),
        "Bœuf Bourguignon & Cœur",
        "Served with smørrebrød ø",
        Visibility::Public,
        Availability::InStock,
        Some((2100, *b"CAD")),
        &["bistro"],
        &[],
        &[],
        200,
    );
    transaction::<_, Error>(&mut db, async |tx| {
        upsert(tx, &latin_doc, Dictionary::French, &ext).await
    })
    .await
    .unwrap();
    for term in ["boeuf", "coeur", "o"] {
        let mut q_latin = SearchQuery::storefront_default(1);
        q_latin.dictionary = Dictionary::French;
        q_latin.text = Some(term.to_owned());
        let res = transaction::<_, Error>(&mut db, async |tx| search(tx, &q_latin, &ext).await)
            .await
            .unwrap();
        assert_eq!(res.total, 1, "term={term}");
        assert_eq!(res.hits[0].doc_id, 2, "term={term}");
    }

    // Mixed-currency price filter never matches CAD documents; price without currency fails.
    let mut q_usd = SearchQuery::storefront_default(1);
    q_usd.facets.currency = Some(*b"USD");
    q_usd.facets.min_price_cents = Some(100);
    q_usd.facets.max_price_cents = Some(5000);
    let usd_res = transaction::<_, Error>(&mut db, async |tx| search(tx, &q_usd, &ext).await)
        .await
        .unwrap();
    assert_eq!(usd_res.total, 0);

    let mut q_no_currency = SearchQuery::storefront_default(1);
    q_no_currency.facets.min_price_cents = Some(100);
    let err =
        transaction::<_, Error>(&mut db, async |tx| search(tx, &q_no_currency, &ext).await).await;
    assert!(matches!(
        err,
        Err(Error::Invalid(baskrel_search::Error::InvalidFacet))
    ));

    // Invalid ExtensionConfig schema names are rejected before issuing SQL.
    assert!(matches!(
        ExtensionConfig::with_schema("public; DROP TABLE x"),
        Err(Error::Invalid(baskrel_search::Error::InvalidIdentifier))
    ));
    let tampered = ExtensionConfig {
        schema: Some("BadSchema".to_owned()),
    };
    let err_tampered =
        transaction::<_, Error>(&mut db, async |tx| search(tx, &q_syntax, &tampered).await).await;
    assert!(matches!(
        err_tampered,
        Err(Error::Invalid(baskrel_search::Error::InvalidIdentifier))
    ));

    // MissingExtension returned when schema is requested without extensions installed.
    let missing_ext = ExtensionConfig::with_schema("search_ext").unwrap();
    let err_missing = transaction::<_, Error>(&mut db, async |tx| {
        search(tx, &q_syntax, &missing_ext).await
    })
    .await;
    assert!(matches!(err_missing, Err(Error::MissingExtension)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_initial_upserts_serialize_under_read_committed() {
    let (db_url, mut db1) = connect_isolated("search_concurrency").await;
    let mut db2 = PgConnection::connect(&db_url).await.unwrap();
    let mut observer = PgConnection::connect(&db_url).await.unwrap();
    let ext = ExtensionConfig::default();

    let v1 = doc(
        9,
        42,
        1,
        Some("RACE-1"),
        "First Revision",
        "Initial content",
        Visibility::Public,
        Availability::InStock,
        Some((100, *b"CAD")),
        &["race"],
        &[],
        &[],
        10,
    );
    let mut v2 = v1.clone();
    v2.revision = 2;
    v2.title = "Second Revision".to_owned();

    // Begin tx1 and insert v2 without committing yet, holding the primary key lock.
    let mut tx1 = db1.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx1)
        .await
        .unwrap();
    let out1 = upsert(&mut tx1, &v2, Dictionary::Simple, &ext)
        .await
        .unwrap();
    assert_eq!(out1, UpsertOutcome::Applied { revision: 2 });

    // Launch tx2 inserting older v1 concurrently and wait until Postgres reports lock wait.
    let handle2 = tokio::spawn(async move {
        transaction::<_, Error>(&mut db2, async |tx2| {
            upsert(tx2, &v1, Dictionary::Simple, &ext).await
        })
        .await
    });
    let mut saw_lock_wait = false;
    for _ in 0..200 {
        tokio::task::yield_now().await;
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1
                FROM pg_catalog.pg_stat_activity
                WHERE datname = current_database()
                  AND wait_event_type = 'Lock'
                  AND state = 'active'
            )",
        )
        .fetch_one(&mut observer)
        .await
        .unwrap();
        if waiting {
            saw_lock_wait = true;
            break;
        }
    }
    assert!(saw_lock_wait, "expected tx2 to block on row/PK lock");
    tx1.commit().await.unwrap();

    let out2 = handle2.await.unwrap().unwrap();
    assert_eq!(
        out2,
        UpsertOutcome::Stale {
            current_revision: 2
        }
    );

    let final_title: String = sqlx::query_scalar(
        "SELECT title FROM baskrel_search.documents WHERE store = 9 AND doc_id = 42",
    )
    .fetch_one(&mut db1)
    .await
    .unwrap();
    assert_eq!(final_title, "Second Revision");
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reserved_keyword_extension_schema_and_custom_regconfig_work_under_pg_catalog() {
    let (_, mut db) = connect_isolated("search_reserved_schema").await;
    install_extensions(&mut db, "order").await.unwrap();
    sqlx::query("SET search_path = pg_catalog")
        .execute(&mut db)
        .await
        .unwrap();

    let ext = ExtensionConfig::with_schema("order").unwrap();
    let item = doc(
        1,
        1,
        1,
        None,
        "Crème Brûlée",
        "Pâtisserie",
        Visibility::Public,
        Availability::InStock,
        Some((900, *b"CAD")),
        &[],
        &[],
        &[],
        10,
    );
    transaction::<_, Error>(&mut db, async |tx| {
        upsert(tx, &item, Dictionary::French, &ext).await
    })
    .await
    .unwrap();

    let mut q = SearchQuery::storefront_default(1);
    q.dictionary = Dictionary::French;
    q.text = Some("patisserie".to_owned());
    let res = transaction::<_, Error>(&mut db, async |tx| search(tx, &q, &ext).await)
        .await
        .unwrap();
    assert_eq!(res.total, 1);
    assert_eq!(res.hits[0].doc_id, 1);

    // Custom regconfig named after a SQL reserved keyword resolves cleanly when quoted
    // (unqualified custom regconfigs resolve through the session search_path).
    sqlx::query("CREATE TEXT SEARCH CONFIGURATION public.\"order\" (COPY = pg_catalog.simple)")
        .execute(&mut db)
        .await
        .unwrap();
    sqlx::query("SET search_path = public, pg_catalog")
        .execute(&mut db)
        .await
        .unwrap();
    let mut item_v2 = item;
    item_v2.revision = 2;
    transaction::<_, Error>(&mut db, async |tx| {
        upsert(tx, &item_v2, Dictionary::Custom("order".to_owned()), &ext).await
    })
    .await
    .unwrap();

    q.dictionary = Dictionary::Custom("order".to_owned());
    let res_custom = transaction::<_, Error>(&mut db, async |tx| search(tx, &q, &ext).await)
        .await
        .unwrap();
    assert_eq!(res_custom.total, 1);
    assert_eq!(res_custom.hits[0].doc_id, 1);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn delete_tombstones_block_stale_and_current_upserts_and_serialize_concurrency() {
    let (db_url, mut db1) = connect_isolated("search_tombstones").await;
    let mut db2 = PgConnection::connect(&db_url).await.unwrap();
    let mut observer = PgConnection::connect(&db_url).await.unwrap();
    let ext = ExtensionConfig::default();

    let v = |rev: u64, title: &str| {
        doc(
            5,
            77,
            rev,
            None,
            title,
            "Body",
            Visibility::Public,
            Availability::InStock,
            Some((500, *b"CAD")),
            &[],
            &[],
            &[],
            rev as i64 * 10,
        )
    };

    transaction::<_, Error>(&mut db1, async |tx| {
        assert_eq!(
            upsert(tx, &v(2, "Rev2"), Dictionary::Simple, &ext).await?,
            UpsertOutcome::Applied { revision: 2 }
        );
        assert!(!delete(tx, 5, 77, 1).await?);
        assert!(!delete(tx, 5, 77, 2).await?);
        assert!(delete(tx, 5, 77, 3).await?);
        assert!(!delete(tx, 5, 77, 3).await?);
        assert_eq!(
            upsert(tx, &v(1, "Rev1"), Dictionary::Simple, &ext).await?,
            UpsertOutcome::Stale {
                current_revision: 3
            }
        );
        assert_eq!(
            upsert(tx, &v(2, "Rev2Again"), Dictionary::Simple, &ext).await?,
            UpsertOutcome::Stale {
                current_revision: 3
            }
        );
        assert_eq!(
            upsert(tx, &v(3, "Rev3"), Dictionary::Simple, &ext).await?,
            UpsertOutcome::AlreadyCurrent { revision: 3 }
        );
        Ok(())
    })
    .await
    .unwrap();

    // Document must remain absent after stale and AlreadyCurrent upserts.
    let count_after_tombstone: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_search.documents WHERE store = 5 AND doc_id = 77",
    )
    .fetch_one(&mut db1)
    .await
    .unwrap();
    assert_eq!(count_after_tombstone, 0);

    // Higher revision 4 resurrects the document cleanly.
    transaction::<_, Error>(&mut db1, async |tx| {
        assert_eq!(
            upsert(tx, &v(4, "Rev4"), Dictionary::Simple, &ext).await?,
            UpsertOutcome::Applied { revision: 4 }
        );
        Ok(())
    })
    .await
    .unwrap();

    // Concurrent delete(rev 6) blocks upsert(rev 5) until commit, leaving doc absent.
    let mut tx1 = db1.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx1)
        .await
        .unwrap();
    assert!(delete(&mut tx1, 5, 77, 6).await.unwrap());

    let rev5 = v(5, "Rev5");
    let handle2 = tokio::spawn(async move {
        transaction::<_, Error>(&mut db2, async |tx2| {
            upsert(tx2, &rev5, Dictionary::Simple, &ext).await
        })
        .await
    });
    let mut saw_lock_wait = false;
    for _ in 0..200 {
        tokio::task::yield_now().await;
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1
                FROM pg_catalog.pg_stat_activity
                WHERE datname = current_database()
                  AND wait_event_type = 'Lock'
                  AND state = 'active'
            )",
        )
        .fetch_one(&mut observer)
        .await
        .unwrap();
        if waiting {
            saw_lock_wait = true;
            break;
        }
    }
    assert!(saw_lock_wait, "expected upsert to block on tombstone lock");
    tx1.commit().await.unwrap();

    let race_out = handle2.await.unwrap().unwrap();
    assert_eq!(
        race_out,
        UpsertOutcome::Stale {
            current_revision: 6
        }
    );
    let final_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_search.documents WHERE store = 5 AND doc_id = 77",
    )
    .fetch_one(&mut db1)
    .await
    .unwrap();
    assert_eq!(final_count, 0);
}

fn axis(key: &str, values: &[&str]) -> Attribute {
    Attribute {
        key: key.into(),
        values: values.iter().map(|s| s.to_string()).collect(),
        default: None,
        global: false,
    }
}

fn shirt() -> (Context, SearchDocument, Vec<SearchDocument>, Prepared) {
    let context = Context {
        store: 1,
        channel: "web".into(),
        currency: *b"TST",
    };
    let shared = doc(
        1,
        41,
        1,
        None,
        "Shirt",
        "",
        Visibility::Public,
        Availability::InStock,
        None,
        &["clothing"],
        &["summer"],
        &[],
        5,
    );
    let wildcard = SearchDocument {
        doc_id: 4101,
        sku: Some("SHIRT".into()),
        price_cents: Some(1200),
        currency: Some(*b"TST"),
        ..shared.clone()
    };
    let exact = SearchDocument {
        doc_id: 4102,
        sku: Some("SHIRT-RED-XL".into()),
        price_cents: Some(900),
        availability: Availability::OutOfStock,
        ..wildcard.clone()
    };
    (
        context,
        shared,
        vec![wildcard, exact],
        shirt_choices(&["red", "blue"]),
    )
}

fn shirt_choices(colours: &[&str]) -> Prepared {
    Prepared::new(
        41,
        &[axis("colour", colours), axis("size", &["S", "M", "XL"])],
        &[
            VariantChoice {
                variant_id: 4101,
                values: BTreeMap::new(),
            },
            VariantChoice {
                variant_id: 4102,
                values: BTreeMap::from([
                    ("colour".into(), "red".into()),
                    ("size".into(), "XL".into()),
                ]),
            },
        ],
    )
    .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn projection_is_atomic_and_scoped() {
    async fn snapshot(db: &mut PgConnection, channel: &str) -> Option<(i64, i64, i64, i64)> {
        sqlx::query_as(
            "SELECT generation,count(DISTINCT variant),count(ordinal),count(DISTINCT product)
            FROM baskrel_search.products
            LEFT JOIN baskrel_search.offers USING (store,channel,currency,build,product)
            LEFT JOIN baskrel_search.offer_groups USING (store,channel,currency,build,product,variant)
            WHERE channel=$1 AND store=1 AND currency='TST' AND build=1 AND product=41
            GROUP BY generation",
        )
        .bind(channel)
        .fetch_optional(db)
        .await
        .unwrap()
    }
    let (_, mut db) = connect_isolated("search_projection").await;
    let (context, shared, variants, choices) = shirt();
    let projection = |context: Context, generation, variants| {
        Projection::from_catalogue(
            context,
            generation,
            shared.clone(),
            variants,
            Some(&choices),
        )
    };
    let web = projection(context.clone(), 1, variants.clone()).unwrap();
    let other = projection(
        Context {
            channel: "shop".into(),
            ..context.clone()
        },
        1,
        variants.clone(),
    )
    .unwrap();
    let ext = ExtensionConfig::default();
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(
        "CREATE ROLE catalogue_publisher;
        GRANT USAGE ON SCHEMA baskrel_search TO catalogue_publisher;
        GRANT SELECT, INSERT, UPDATE ON baskrel_search.product_revisions, baskrel_search.product_generations TO catalogue_publisher;
        GRANT SELECT ON baskrel_search.search_builds TO catalogue_publisher;
        GRANT SELECT, INSERT, UPDATE, DELETE ON baskrel_search.products TO catalogue_publisher;
        GRANT SELECT, INSERT ON baskrel_search.offers, baskrel_search.offer_groups TO catalogue_publisher;
        SET LOCAL ROLE catalogue_publisher",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    for p in [&web, &other] {
        assert_eq!(
            publish(&mut tx, p, Dictionary::Simple, &ext).await.unwrap(),
            UpsertOutcome::Applied { revision: 1 }
        );
    }
    tx.commit().await.unwrap();
    let before = snapshot(&mut db, "web").await;
    let before_other = snapshot(&mut db, "shop").await;
    let (_, variant_rows, group_rows, summary_rows) = before.unwrap();
    assert_eq!((variant_rows, group_rows, summary_rows), (2, 3, 1));
    assert_eq!(before_other, before);

    // The hidden exception still wins red XL, so the wildcard cannot sell it.
    let hidden = projection(
        context.clone(),
        2,
        vec![SearchDocument {
            attributes: attrs(&[("fabric", &["cotton"])]),
            ..variants[0].clone()
        }],
    )
    .unwrap();
    let mut tx = db.begin().await.unwrap();
    // Simulate an older summary that highlighted the now-hidden exception.
    sqlx::query(
        r#"UPDATE baskrel_search.products SET representative_variant=4102,
        sku='SHIRT-RED-XL', price_cents=900, availability='out_of_stock',
        availability_buckets=ARRAY['out_of_stock'], attributes='{"fabric":["silk"]}'
        WHERE channel='web'"#,
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    publish(&mut tx, &hidden, Dictionary::English, &ext)
        .await
        .unwrap();
    assert_eq!(snapshot(&mut tx, "web").await, Some((2, 1, 2, 1)));
    assert!(
        sqlx::query_scalar::<_, bool>(
            r#"SELECT title='Shirt' AND search_vector @@ to_tsquery('english','shirt')
        AND NOT (search_vector @@ to_tsquery('english','red | cotton'))
        AND representative_variant IS NOT DISTINCT FROM 4101
        AND attributes @> '{"fabric":["cotton"]}'
        AND NOT ('out_of_stock'=ANY(availability_buckets))
        AND NOT (attributes @> '{"fabric":["silk"]}')
        FROM baskrel_search.products WHERE channel='web'"#
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap()
    );
    assert!(
        sqlx::query_scalar::<_, bool>(
            r#"SELECT search_vector @@ to_tsquery('english','red & cotton')
        AND ordinary_text LIKE '%cotton%' AND ordinary_text NOT LIKE '%red%'
        AND ordinary_vector @@ to_tsquery('english','cotton')
        AND NOT (ordinary_vector @@ to_tsquery('english','red'))
        AND attributes @> '{"fabric":["cotton"]}' AND price_cents=1200 AND availability='in_stock'
        FROM baskrel_search.offers WHERE channel='web'"#
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap()
    );
    assert!(
        !sqlx::query_scalar::<_, bool>(
            r#"SELECT EXISTS(SELECT FROM baskrel_search.offer_groups
        WHERE channel='web' AND attributes @> '{"colour":["red"],"size":["XL"]}')"#
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap()
    );
    tx.rollback().await.unwrap();
    let after_rollback = snapshot(&mut db, "web").await;
    assert_eq!(after_rollback, before);

    let withdrawal = projection(context.clone(), 3, vec![]).unwrap();
    let mut tx = db.begin().await.unwrap();
    publish(&mut tx, &withdrawal, Dictionary::Simple, &ext)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    assert_eq!(
        publish(&mut tx, &web, Dictionary::Simple, &ext)
            .await
            .unwrap(),
        UpsertOutcome::Stale {
            current_revision: 3
        }
    );
    assert_eq!(
        publish(&mut tx, &withdrawal, Dictionary::Simple, &ext)
            .await
            .unwrap(),
        UpsertOutcome::AlreadyCurrent { revision: 3 }
    );
    tx.commit().await.unwrap();
    let after_old_retry = snapshot(&mut db, "web").await;
    let untouched_channel = snapshot(&mut db, "shop").await;
    assert_eq!(after_old_retry, None);
    assert_eq!(untouched_channel, before_other);

    let rejected = |variant| projection(context.clone(), 4, vec![variant]);
    let private = rejected(SearchDocument {
        visibility: Visibility::Hidden,
        ..variants[0].clone()
    });
    let mixed_currency = rejected(SearchDocument {
        currency: Some(*b"USD"),
        ..variants[0].clone()
    });
    assert!(private.is_err() && mixed_currency.is_err());
    let simple =
        Projection::from_catalogue(context, 4, shared.clone(), vec![shared], None).unwrap();
    assert_eq!(simple.offers()[0].groups(), &[BTreeMap::new()]);
    install_extensions(&mut db, "search_ext").await.unwrap();
    let extensions = ExtensionConfig::with_schema("search_ext").unwrap();
    let mut tx = db.begin().await.unwrap();
    publish(&mut tx, &simple, Dictionary::Simple, &extensions)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(snapshot(&mut db, "web").await, Some((4, 1, 1, 1)));
}

#[test]
fn projection_preserves_choice_ownership() {
    let (context, shared, variants, choices) = shirt();
    let projection = |context: Context, generation, variants| {
        Projection::from_catalogue(
            context,
            generation,
            shared.clone(),
            variants,
            Some(&choices),
        )
    };
    let rejected = |variant| projection(context.clone(), 4, vec![variant]);
    assert!(
        rejected(SearchDocument {
            attributes: attrs(&[("size", &["S"])]),
            ..variants[0].clone()
        })
        .is_err()
    );
    assert!(
        rejected(SearchDocument {
            tags: set(&["different"]),
            ..variants[0].clone()
        })
        .is_err()
    );
    assert!(projection(context.clone(), 4, vec![variants[0].clone(); 2]).is_err());
    assert!(
        Projection::from_catalogue(
            context.clone(),
            4,
            SearchDocument {
                doc_id: 42,
                ..shared.clone()
            },
            variants.clone(),
            Some(&choices)
        )
        .is_err()
    );

    let shadow = Prepared::new(
        41,
        &[Attribute {
            key: "size".into(),
            values: vec!["XL".into()],
            default: None,
            global: false,
        }],
        &[
            VariantChoice {
                variant_id: 4101,
                values: BTreeMap::new(),
            },
            VariantChoice {
                variant_id: 4102,
                values: BTreeMap::from([("size".into(), "XL".into())]),
            },
        ],
    )
    .unwrap();
    assert!(
        Projection::from_catalogue(
            context.clone(),
            4,
            shared.clone(),
            vec![variants[0].clone()],
            Some(&shadow)
        )
        .unwrap()
        .offers()
        .is_empty()
    );
}

async fn index_product(db: &mut PgConnection, projection: Projection) {
    let mut tx = db.begin().await.unwrap();
    publish(
        &mut tx,
        &projection,
        Dictionary::Simple,
        &ExtensionConfig::default(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn summary_matches_grouped_results() {
    let (url, mut db) = connect_isolated("search_summary").await;
    let (context, shared, mut variants, choices) = shirt();
    variants[1].updated_at_ms = 10;
    index_product(
        &mut db,
        Projection::from_catalogue(context.clone(), 1, shared.clone(), variants, Some(&choices))
            .unwrap(),
    )
    .await;
    let hat = SearchDocument {
        doc_id: 42,
        title: "Hat".into(),
        categories: set(&["clothing", "hats"]),
        tags: set(&["summer", "new"]),
        availability: Availability::Backorder,
        attributes: attrs(&[("colour", &["red", "green"])]),
        ..shared.clone()
    };
    let sold = SearchDocument {
        doc_id: 4201,
        availability: Availability::OutOfStock,
        price_cents: Some(500),
        currency: Some(context.currency),
        ..hat.clone()
    };
    let backorder = SearchDocument {
        doc_id: 4202,
        ..hat.clone()
    };
    index_product(
        &mut db,
        Projection::from_catalogue(context.clone(), 1, hat, vec![sold, backorder], None).unwrap(),
    )
    .await;
    let coat = SearchDocument {
        doc_id: 43,
        title: "Coat".into(),
        tags: set(&["winter"]),
        availability: Availability::OutOfStock,
        ..shared
    };
    index_product(
        &mut db,
        Projection::from_catalogue(context.clone(), 1, coat.clone(), vec![coat], None).unwrap(),
    )
    .await;

    // A summary query must not even require permission to read the underlying offers.
    sqlx::raw_sql(
        "CREATE ROLE summary_reader;
        GRANT USAGE ON SCHEMA baskrel_search TO summary_reader;
        GRANT SELECT ON baskrel_search.search_limits, baskrel_search.products, baskrel_search.refresh_work, baskrel_search.search_builds TO summary_reader",
    )
    .execute(&mut db)
    .await
    .unwrap();
    let reader = PgPoolOptions::new()
        .after_connect(|db, _| {
            Box::pin(async move {
                sqlx::query("SET ROLE summary_reader").execute(db).await?;
                Ok(())
            })
        })
        .connect(&url)
        .await
        .unwrap();
    let reader = SearchPool::new(reader);
    let pool = SearchPool::new(sqlx::PgPool::connect(&url).await.unwrap());
    let ext = ExtensionConfig::default();
    let compare = async |q: &CatalogueQuery| {
        assert!(q.uses_summary());
        let summary = reader.catalogue(q, &ext).await.unwrap();
        // Selecting every availability forces grouping without changing the set of offers.
        let mut reference = q.clone();
        reference.query.facets.availability = BTreeSet::from([
            Availability::InStock,
            Availability::Backorder,
            Availability::OutOfStock,
        ]);
        assert!(!reference.uses_summary());
        let grouped = pool.catalogue(&reference, &ext).await.unwrap();
        assert_eq!(summary, grouped);
        summary
    };
    let mut q = CatalogueQuery::storefront(context);
    let browse = compare(&q).await;
    assert_eq!(browse.total, 3);
    assert_eq!(browse.hits[1].variant, 4202);
    assert_eq!(browse.hits[1].hit.price_cents, None);
    assert_eq!(browse.hits[2].hit.availability, Availability::OutOfStock);
    q.query.facets.categories = set(&["clothing"]);
    q.query.facets.tags = set(&["summer"]);
    q.query.sort = SortOrder::TitleAsc;
    assert_eq!(compare(&q).await.hits[0].product, 42);
    q.query.sort = SortOrder::UpdatedDesc;
    q.query.limit = 1;
    assert_eq!(compare(&q).await.hits[0].hit.updated_at_ms, 10);
    q.query.offset = 2;
    assert!(compare(&q).await.hits.is_empty());
    q.query.offset = 0;
    q.text_scope = TextScope::Shared;
    q.query.text = Some("shirt".into());
    assert_eq!(compare(&q).await.total, 1);
    q.query.text = Some("shirtt".into());
    q.query.fuzzy_threshold = Some(0.15);
    assert_eq!(compare(&q).await.total, 1);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn filters_observe_one_winning_group() {
    let (url, mut db) = connect_isolated("search_winners").await;
    let (context, shared, mut variants, choices) = shirt();
    let pool = SearchPool::new(sqlx::PgPool::connect(&url).await.unwrap());
    let ext = ExtensionConfig::default();
    let mut q = CatalogueQuery::storefront(context.clone());
    variants[0].title = "Basic".into();
    variants[1].updated_at_ms = 10;
    let other = SearchDocument {
        doc_id: 42,
        title: "Hat".into(),
        updated_at_ms: 8,
        ..variants[0].clone()
    };
    index_product(
        &mut db,
        Projection::from_catalogue(context.clone(), 1, other.clone(), vec![other], None).unwrap(),
    )
    .await;
    let project = |context, generation, docs| {
        Projection::from_catalogue(context, generation, shared.clone(), docs, Some(&choices))
            .unwrap()
    };
    index_product(&mut db, project(context.clone(), 1, variants.clone())).await;
    let hidden = Context {
        channel: "shop".into(),
        ..context
    };
    index_product(
        &mut db,
        project(hidden.clone(), 1, vec![variants[0].clone()]),
    )
    .await;

    q.query.facets.attributes = attrs(&[("colour", &["red"])]);
    let red_products = pool.catalogue(&q, &ext).await.unwrap();
    q.mode = Mode::Variant;
    let red_variants = pool.catalogue(&q, &ext).await.unwrap();
    assert_eq!((red_products.total, red_variants.total), (1, 2));
    assert_eq!(red_products.hits[0].variant, 4101);
    assert_eq!(red_products.hits[0].hit.title, "Shirt");
    assert_eq!(red_products.hits[0].hit.doc_id, 41);
    assert_eq!(red_products.hits[0].hit.updated_at_ms, 10);
    assert_eq!(red_variants.hits[0].hit.doc_id, 4101);
    assert_eq!(red_products.hits[0].hit.price_cents, Some(1200));
    assert_eq!(red_variants.hits[0].hit.title, "Basic");

    q.mode = Mode::Product;
    q.query
        .facets
        .attributes
        .insert("size".into(), set(&["XL"]));
    let red_xl = pool.catalogue(&q, &ext).await.unwrap();
    assert_eq!(red_xl.hits[0].variant, 4102);
    assert_eq!(red_xl.hits[0].hit.availability, Availability::OutOfStock);
    assert_eq!(red_xl.hits[0].hit.price_cents, Some(900));
    let hidden_xl = pool
        .catalogue(
            &CatalogueQuery {
                context: hidden,
                ..q.clone()
            },
            &ext,
        )
        .await
        .unwrap();
    q.query.facets.availability.insert(Availability::InStock);
    let red_xl_available = pool.catalogue(&q, &ext).await.unwrap();
    q.query.facets.availability.clear();
    q.query.facets.currency = Some(*b"TST");
    q.query.facets.min_price_cents = Some(1000);
    let wrong_price = pool.catalogue(&q, &ext).await.unwrap();
    assert_eq!(
        (red_xl_available.total, wrong_price.total, hidden_xl.total),
        (0, 0, 0)
    );

    q.query.facets.attributes.clear();
    q.query.limit = 1;
    q.query.sort = SortOrder::UpdatedDesc;
    assert_eq!(pool.catalogue(&q, &ext).await.unwrap().hits[0].product, 42);
    q.query.facets.min_price_cents = None;
    assert_eq!(pool.catalogue(&q, &ext).await.unwrap().hits[0].product, 41);
    q.query.sort = SortOrder::TitleAsc;
    assert_eq!(pool.catalogue(&q, &ext).await.unwrap().hits[0].product, 42);
    q.query.sort = SortOrder::PriceAsc;
    let first_page = pool.catalogue(&q, &ext).await.unwrap();
    assert_eq!((first_page.total, first_page.hits[0].product), (2, 41));
    q.query.offset = 3;
    let past_end = pool.catalogue(&q, &ext).await.unwrap();
    assert!(past_end.hits.is_empty());
    assert_eq!(past_end.total, 2);
    assert_eq!(past_end.facets, first_page.facets);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn indexed_offer_values_are_candidates_until_one_group_matches() {
    let (url, mut db) = connect_isolated("search_candidate_values").await;
    let (context, mut shared, mut variants, choices) = shirt();
    shared.attributes = attrs(&[("trim", &["red", "gold"])]);
    variants[0].attributes = shared.attributes.clone();
    // The exact winner is hidden. Red and XL remain individually reachable.
    variants.truncate(1);
    index_product(
        &mut db,
        Projection::from_catalogue(context.clone(), 1, shared, variants, Some(&choices)).unwrap(),
    )
    .await;
    let mut q = CatalogueQuery::storefront(context);
    q.query.facets.attributes =
        attrs(&[("trim", &["red"]), ("colour", &["red"]), ("size", &["XL"])]);
    let candidates: Vec<i64> =
        sqlx::query_scalar("SELECT variant FROM baskrel_search.offers WHERE attributes @> $1")
            .bind(sqlx::types::Json(&q.query.facets.attributes))
            .fetch_all(&mut db)
            .await
            .unwrap();
    assert_eq!(candidates, [4101]);

    let pool = SearchPool::new(sqlx::PgPool::connect(&url).await.unwrap());
    let ext = ExtensionConfig::default();
    assert_eq!(pool.catalogue(&q, &ext).await.unwrap().total, 0);
    q.query
        .facets
        .attributes
        .insert("colour".into(), set(&["blue"]));
    let blue = pool.catalogue(&q, &ext).await.unwrap();
    assert_eq!(blue.total, 1);
    assert_eq!(
        blue.facets.attributes["trim"],
        [FacetCount {
            value: "red".into(),
            count: 1
        }]
    );
    assert_eq!(blue.facets.attributes["colour"][0].value, "blue");
    q.query.text = Some("red".into());
    // Ordinary text can match the trim without reviving the hidden colour.
    assert_eq!(pool.catalogue(&q, &ext).await.unwrap().facets, blue.facets);
    q.text_scope = TextScope::Shared;
    q.query
        .facets
        .attributes
        .insert("colour".into(), set(&["blue", "red"]));
    assert_eq!(pool.catalogue(&q, &ext).await.unwrap().facets, blue.facets);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn catalogue_rejects_unsafe_scope_before_admission() {
    let (url, mut db) = connect_isolated("search_catalogue_scope").await;
    let ext = ExtensionConfig::default();
    let pool = SearchPool::new(sqlx::PgPool::connect(&url).await.unwrap());
    let q = CatalogueQuery::storefront(shirt().0);
    let mut tx = db.begin().await.unwrap();
    set_search_limits(&mut tx, 1, 1, 250).await.unwrap();
    assert!(matches!(pool.catalogue(&q, &ext).await, Err(Error::Busy)));
    for edit in [
        |q: &mut SearchQuery| q.include_hidden = true,
        |q: &mut SearchQuery| q.include_archived = true,
        |q: &mut SearchQuery| q.store = 2,
        |q: &mut SearchQuery| q.facets.currency = Some(*b"USD"),
        |q: &mut SearchQuery| q.limit = 201,
        |q: &mut SearchQuery| q.text = Some("shirt ".repeat(17)),
    ] {
        let mut invalid = q.clone();
        edit(&mut invalid.query);
        assert!(matches!(
            pool.catalogue(&invalid, &ext).await,
            Err(Error::Invalid(_))
        ));
    }
    tx.rollback().await.unwrap();
}

type FacetIds = BTreeMap<String, BTreeSet<u64>>;

fn counted(ids: FacetIds) -> Vec<FacetCount> {
    let mut counts: Vec<_> = ids
        .into_iter()
        .map(|(value, ids)| FacetCount {
            value,
            count: ids.len() as u64,
        })
        .collect();
    counts.sort_by_key(|c| (std::cmp::Reverse(c.count), c.value.clone()));
    counts
}

fn enumerate(
    selections: &[(u64, SearchDocument)],
    q: &CatalogueQuery,
) -> (Vec<(u64, u64)>, u64, FacetBuckets) {
    let filter = &q.query.facets;
    let mut cards = BTreeMap::new();
    let mut categories = FacetIds::new();
    let mut tags = FacetIds::new();
    let mut availability = FacetIds::new();
    let mut attributes = BTreeMap::<String, FacetIds>::new();
    let preference = |d: &SearchDocument| {
        let tier = match d.availability {
            Availability::InStock => 0,
            Availability::Backorder => 1,
            Availability::OutOfStock => 2,
        };
        (tier, d.price_cents.is_none(), d.price_cents, d.doc_id)
    };
    for (product, d) in selections {
        if !baskrel_search::matches_facets(d, filter) {
            continue;
        }
        let id = if q.mode == Mode::Product {
            *product
        } else {
            d.doc_id
        };
        let card = cards.entry(id).or_insert((*product, d));
        if preference(d) < preference(card.1) {
            card.1 = d;
        }
        for (values, allowed, counts) in [
            (&d.categories, &filter.categories, &mut categories),
            (&d.tags, &filter.tags, &mut tags),
        ] {
            for v in values {
                if allowed.is_empty() || allowed.contains(v) {
                    counts.entry(v.clone()).or_default().insert(id);
                }
            }
        }
        availability
            .entry(d.availability.as_str().into())
            .or_default()
            .insert(id);
        for (key, values) in &d.attributes {
            for v in values {
                if filter
                    .attributes
                    .get(key)
                    .is_none_or(|allowed| allowed.contains(v))
                {
                    attributes
                        .entry(key.clone())
                        .or_default()
                        .entry(v.clone())
                        .or_default()
                        .insert(id);
                }
            }
        }
    }
    let page = cards
        .values()
        .skip(q.query.offset as usize)
        .take(q.query.limit as usize)
        .map(|(p, d)| (*p, d.doc_id))
        .collect();
    (
        page,
        cards.len() as u64,
        FacetBuckets {
            categories: counted(categories),
            tags: counted(tags),
            availability: counted(availability),
            attributes: attributes
                .into_iter()
                .map(|(k, v)| (k, counted(v)))
                .collect(),
        },
    )
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn enumerated_answers_match_both_modes() {
    let (url, mut db) = connect_isolated("search_enumerated").await;
    let (context, mut shared, _, _) = shirt();
    shared.categories = set(&["clothing", "shirts"]);
    shared.tags = set(&["summer", "new"]);
    let mut seed = 0x00ba_5ea5u32;
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed >> 16
    };
    let mut selections = Vec::new();
    let colours = ["red", "blue"];
    let sizes = ["S", "M", "XL"];
    for product in 1..=5 {
        shared.doc_id = product;
        let exception = (colours[next() as usize % 2], sizes[next() as usize % 3]);
        let mut offers = Vec::new();
        for i in 0..2 {
            let price = [None, Some(900), Some(1200)][next() as usize % 3];
            offers.push(SearchDocument {
                doc_id: product * 100 + i,
                price_cents: price,
                currency: price.map(|_| context.currency),
                availability: [
                    Availability::Backorder,
                    Availability::OutOfStock,
                    Availability::InStock,
                ][next() as usize % 3],
                attributes: attrs(&[(
                    "material",
                    if i == 0 {
                        &["linen", "cotton"]
                    } else {
                        &["wool"]
                    },
                )]),
                ..shared.clone()
            });
        }
        // Evaluate every complete selection directly, without consulting Prepared or its groups.
        for colour in colours {
            for size in sizes {
                let mut winner = offers[usize::from((colour, size) == exception)].clone();
                winner
                    .attributes
                    .extend(attrs(&[("colour", &[colour]), ("size", &[size])]));
                selections.push((product, winner));
            }
        }
        let choices = Prepared::new(
            product as i64,
            &[axis("colour", &colours), axis("size", &sizes)],
            &[
                VariantChoice {
                    variant_id: offers[0].doc_id as i64,
                    values: BTreeMap::new(),
                },
                VariantChoice {
                    variant_id: offers[1].doc_id as i64,
                    values: BTreeMap::from([
                        ("colour".into(), exception.0.into()),
                        ("size".into(), exception.1.into()),
                    ]),
                },
            ],
        )
        .unwrap();
        index_product(
            &mut db,
            Projection::from_catalogue(context.clone(), 1, shared.clone(), offers, Some(&choices))
                .unwrap(),
        )
        .await;
    }
    let pool = SearchPool::new(sqlx::PgPool::connect(&url).await.unwrap());
    let mut q = CatalogueQuery::storefront(context);
    q.query.limit = 2;
    for filter in [
        FacetFilter::default(),
        FacetFilter {
            currency: Some(*b"TST"),
            ..Default::default()
        },
        FacetFilter {
            attributes: attrs(&[
                ("colour", &["red"]),
                ("size", &["XL", "M"]),
                ("material", &["linen"]),
            ]),
            categories: set(&["shirts"]),
            tags: set(&["new"]),
            ..Default::default()
        },
        FacetFilter {
            attributes: attrs(&[("colour", &["blue", "red"]), ("size", &["S"])]),
            availability: BTreeSet::from([Availability::InStock, Availability::Backorder]),
            ..Default::default()
        },
        FacetFilter {
            currency: Some(*b"TST"),
            max_price_cents: Some(900),
            ..Default::default()
        },
    ] {
        q.query.facets = filter;
        for mode in [Mode::Product, Mode::Variant] {
            q.mode = mode;
            for offset in (0..=10).step_by(2) {
                q.query.offset = offset;
                let expected = enumerate(&selections, &q);
                let result = pool
                    .catalogue(&q, &ExtensionConfig::default())
                    .await
                    .unwrap();
                let actual_ids = result
                    .hits
                    .iter()
                    .map(|h| (h.product, h.variant))
                    .collect::<Vec<_>>();
                assert_eq!((actual_ids, result.total, result.facets), expected);
            }
        }
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn text_requires_compatible_values() {
    let (url, mut db) = connect_isolated("search_choice_text").await;
    let pool = SearchPool::new(sqlx::PgPool::connect(&url).await.unwrap());
    install_extensions(&mut db, "search_ext").await.unwrap();
    let choices = shirt_choices(&["red", "blue", "Crème Roses", "rose"]);
    let (context, mut shared, mut variants, _) = shirt();
    variants[1].sku = Some("SPECIAL".into());
    let mut generation = 0;
    for ext in [
        ExtensionConfig::default(),
        ExtensionConfig::with_schema("search_ext").unwrap(),
    ] {
        for dictionary in [Dictionary::Simple, Dictionary::English] {
            let mut q = CatalogueQuery::storefront(context.clone());
            q.query.dictionary = dictionary.clone();
            let search = async |q: &CatalogueQuery, text: &str| {
                let mut query = q.clone();
                query.query.text = Some(text.into());
                pool.catalogue(&query, &ext).await.unwrap()
            };
            let mut project = async |generation, title: &str| {
                shared.title = title.into();
                let projection = Projection::from_catalogue(
                    context.clone(),
                    generation,
                    shared.clone(),
                    variants.clone(),
                    Some(&choices),
                )
                .unwrap();
                let mut tx = db.begin().await.unwrap();
                publish(&mut tx, &projection, dictionary.clone(), &ext)
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
            };
            generation += 2;
            project(generation - 1, "Shirt").await;
            q.query.facets.attributes = attrs(&[("colour", &["blue"])]);
            let red_with_blue_filter = search(&q, "red").await;
            q.query.facets.attributes.clear();
            let red_and_blue = search(&q, "red blue").await;
            assert_eq!((red_with_blue_filter.total, red_and_blue.total), (0, 0));
            let red_xl = search(&q, "red XL").await;
            let sixteen = format!("{}red XL", "shirt ".repeat(14));
            assert_eq!(search(&q, &sixteen).await.hits[0].variant, 4102);
            assert_eq!(red_xl.hits[0].variant, 4102);
            let red = search(&q, "red").await;
            assert_eq!(
                red.facets.attributes["colour"],
                [FacetCount {
                    value: "red".into(),
                    count: 1
                }]
            );
            assert!(red.hits[0].hit.score > 0.0);
            let text = if dictionary == Dictionary::English {
                "the shirt creme rose"
            } else {
                "shirt creme roses"
            };
            let multiword = search(&q, text).await;
            assert_eq!(
                multiword.facets.attributes["colour"][0].value,
                "Crème Roses"
            );
            q.query.facets.attributes = attrs(&[("colour", &["Crème Roses"])]);
            assert_eq!(
                search(&q, text).await.hits[0].hit.score,
                multiword.hits[0].hit.score
            );
            q.query.dictionary = Dictionary::English;
            assert_eq!(
                search(&q, "rose").await.total,
                u64::from(dictionary == Dictionary::English)
            );
            q.query.dictionary = dictionary.clone();
            q.query.facets.attributes.clear();
            assert_eq!(search(&q, "special").await.hits[0].variant, 4102);
            q.text_scope = TextScope::Shared;
            assert_eq!(search(&q, "special").await.total, 0);
            q.text_scope = TextScope::All;
            q.query.dictionary = Dictionary::Custom("unused_missing_config".into());
            let no_tokens = search(&q, "!!!").await;
            q.query.dictionary = dictionary.clone();
            assert_eq!(search(&q, "rroses").await.total, 0);
            q.query.fuzzy_threshold = Some(0.05);
            q.mode = Mode::Variant;
            assert_eq!(search(&q, text).await.total, 2);
            q.query.facets.availability.insert(Availability::InStock);
            let fuzzy_multiword = search(&q, text).await;
            assert_eq!(
                fuzzy_multiword.facets.attributes["colour"],
                multiword.facets.attributes["colour"]
            );
            q.mode = Mode::Product;
            q.query.facets.availability.clear();
            assert_eq!(search(&q, "rroses").await.total, 1);
            q.query.facets.attributes = attrs(&[("colour", &["blue"])]);
            assert_eq!(search(&q, "rroses").await.total, 0);
            q.query.facets.attributes = attrs(&[("colour", &["red"]), ("size", &["XL"])]);
            q.query.facets.availability.insert(Availability::InStock);
            let fuzzy_with_impossible_filters = search(&q, "shirtt").await;
            assert_eq!(
                (no_tokens.total, fuzzy_with_impossible_filters.total),
                (0, 0)
            );
            q.query.facets = FacetFilter::default();
            q.query.fuzzy_threshold = None;
            project(generation, "Red Blue Shirt").await;
            let shared_title = search(&q, "red blue").await;
            assert_eq!((multiword.total, shared_title.total), (1, 1));
            q.text_scope = TextScope::Shared;
            assert_eq!(search(&q, "red blue").await.total, 1);
        }
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn catalogue_extension_similarity_beyond_trigram_cap() {
    let (url, mut db) = connect_isolated("search_long_text").await;
    let pool = SearchPool::new(sqlx::PgPool::connect(&url).await.unwrap());
    install_extensions(&mut db, "search_ext").await.unwrap();
    let ext = ExtensionConfig::with_schema("search_ext").unwrap();
    let (context, mut shared, _, _) = shirt();
    shared.body = (0..1000).map(|i| format!("{i} ")).collect();
    shared.body.push_str("zucchini");
    let projection = Projection::from_catalogue(
        context.clone(),
        1,
        shared.clone(),
        vec![shared.clone()],
        None,
    )
    .unwrap();
    let mut tx = db.begin().await.unwrap();
    publish(&mut tx, &projection, Dictionary::Simple, &ext)
        .await
        .unwrap();
    upsert(&mut tx, &shared, Dictionary::Simple, &ext)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut q = CatalogueQuery::storefront(context);
    q.query.text = Some("xucchini".into());
    q.query.fuzzy_threshold = Some(0.001);
    let tokens = baskrel_search::query_tokens(q.query.text.as_deref().unwrap())
        .unwrap()
        .join(" ");
    let postgres: Vec<String> = sqlx::query_scalar("SELECT search_ext.show_trgm($1)")
        .bind(&tokens)
        .fetch_one(&mut db)
        .await
        .unwrap();
    assert_eq!(
        postgres.into_iter().collect::<BTreeSet<_>>(),
        baskrel_search::trigrams(&tokens)
    );
    let documents = pool.documents(&q.query, &ext).await.unwrap();
    assert_eq!(documents.total, 1);
    for scope in [TextScope::Shared, TextScope::All] {
        q.text_scope = scope;
        let result = pool.catalogue(&q, &ext).await.unwrap();
        assert_eq!(result.total, 1);
        assert_eq!(result.hits[0].hit.score, documents.hits[0].score);
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn withdrawal_beats_a_late_refresh() {
    let (url, mut db) = connect_isolated("search_withdrawal").await;
    let maintenance = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .unwrap();
    let reader = SearchPool::new(sqlx::PgPool::connect(&url).await.unwrap());
    let ext = ExtensionConfig::default();
    let (ctx, shared, offers, choices) = shirt();
    let project = |generation, offers| {
        Projection::from_catalogue(
            ctx.clone(),
            generation,
            shared.clone(),
            offers,
            Some(&choices),
        )
        .unwrap()
    };
    index_product(&mut db, project(8, offers.clone())).await;
    let mut q = CatalogueQuery::storefront(ctx.clone());
    assert_eq!(reader.catalogue(&q, &ext).await.unwrap().total, 1);
    sqlx::raw_sql(
        "CREATE TABLE publication (visible boolean);
         CREATE ROLE refresh_source;
         GRANT USAGE ON SCHEMA baskrel_search TO refresh_source;
         GRANT INSERT ON baskrel_search.refresh_work TO refresh_source;
         GRANT INSERT, UPDATE ON publication TO refresh_source;
         SET ROLE refresh_source",
    )
    .execute(&mut db)
    .await
    .unwrap();
    let mut source = db.begin().await.unwrap();
    sqlx::query("INSERT INTO publication VALUES (true)")
        .execute(&mut *source)
        .await
        .unwrap();
    enqueue(&mut source, &ctx, 41, Change::Rebuild)
        .await
        .unwrap();
    source.commit().await.unwrap();

    let mut worker = maintenance.begin().await.unwrap();
    let work = claim(&mut worker, 1).await.unwrap().pop().unwrap();
    assert_eq!(work.generation, 9);
    let reread = async |tx: &mut baskrel_search_postgres::Tx<'_>, generation| {
        let visible: bool = sqlx::query_scalar("SELECT visible FROM publication")
            .fetch_one(&mut **tx)
            .await
            .unwrap();
        project(generation, if visible { offers.clone() } else { vec![] })
    };
    let old = reread(&mut worker, work.generation).await;
    let mut source = db.begin().await.unwrap();
    sqlx::query("UPDATE publication SET visible=false")
        .execute(&mut *source)
        .await
        .unwrap();
    enqueue(&mut source, &ctx, 41, Change::Withdraw)
        .await
        .unwrap();
    source.commit().await.unwrap();
    let cards = reader.catalogue(&q, &ext).await.unwrap();
    q.mode = Mode::Variant;
    let variants = reader.catalogue(&q, &ext).await.unwrap();
    assert_eq!((cards.total, variants.total), (0, 0));
    assert!(cards.facets.attributes.is_empty());
    assert_eq!(variants.facets, FacetBuckets::default());
    let mut competing = maintenance.begin().await.unwrap();
    assert!(claim(&mut competing, 2).await.unwrap().is_empty());
    competing.rollback().await.unwrap();

    finish(&mut worker, &work, &old, Dictionary::Simple, &ext)
        .await
        .unwrap();
    worker.commit().await.unwrap();
    q.mode = Mode::Product;
    let after_worker = reader.catalogue(&q, &ext).await.unwrap();
    assert_eq!(after_worker.total, 0);

    let mut worker = maintenance.begin().await.unwrap();
    let withdrawal = claim(&mut worker, 2).await.unwrap().pop().unwrap();
    assert_eq!(withdrawal.events[0].1, Change::Withdraw);
    assert!(
        finish(&mut worker, &withdrawal, &old, Dictionary::Simple, &ext)
            .await
            .is_err()
    );
    worker.rollback().await.unwrap();
    let mut worker = maintenance.begin().await.unwrap();
    let mut altered = claim(&mut worker, 1).await.unwrap().pop().unwrap();
    altered.events[0].1 = Change::Offer(4101);
    let current = reread(&mut worker, altered.generation).await;
    assert!(
        finish(&mut worker, &altered, &current, Dictionary::Simple, &ext)
            .await
            .is_err()
    );
    worker.rollback().await.unwrap();

    let mut worker = maintenance.begin().await.unwrap();
    let retry = claim(&mut worker, 1).await.unwrap().pop().unwrap();
    let current = reread(&mut worker, retry.generation).await;
    assert!(
        finish(&mut worker, &withdrawal, &current, Dictionary::Simple, &ext)
            .await
            .is_err()
    );
    worker.rollback().await.unwrap();
    for commit in [false, true] {
        let mut worker = maintenance.begin().await.unwrap();
        let retry = claim(&mut worker, 1).await.unwrap().pop().unwrap();
        let current = reread(&mut worker, retry.generation).await;
        finish(&mut worker, &retry, &current, Dictionary::Simple, &ext)
            .await
            .unwrap();
        if commit {
            worker.commit().await.unwrap();
        } else {
            worker.rollback().await.unwrap();
        }
        assert_eq!(reader.catalogue(&q, &ext).await.unwrap().total, 0);
    }
    sqlx::query("RESET ROLE").execute(&mut db).await.unwrap();
    index_product(&mut db, old).await;
    assert_eq!(reader.catalogue(&q, &ext).await.unwrap().total, 0);
    // An inventory update after deletion must leave the tombstone intact.
    let mut source = db.begin().await.unwrap();
    enqueue(&mut source, &ctx, 41, Change::Offer(4102))
        .await
        .unwrap();
    source.commit().await.unwrap();
    let mut worker = maintenance.begin().await.unwrap();
    let pending = claim(&mut worker, 2).await.unwrap();
    assert_eq!(pending[0].events.len(), 1);
    let current = reread(&mut worker, pending[0].generation).await;
    finish(&mut worker, &pending[0], &current, Dictionary::Simple, &ext)
        .await
        .unwrap();
    worker.commit().await.unwrap();
    assert_eq!(reader.catalogue(&q, &ext).await.unwrap().total, 0);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn event_ids_are_not_commit_order() {
    let (url, mut db) = connect_isolated("search_events").await;
    let maintenance = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    let ext = ExtensionConfig::default();
    let (ctx, shared, mut offers, choices) = shirt();
    let project = |generation, offers| {
        Projection::from_catalogue(
            ctx.clone(),
            generation,
            shared.clone(),
            offers,
            Some(&choices),
        )
        .unwrap()
    };
    index_product(&mut db, project(1, offers.clone())).await;
    // Physical group versions must survive an offer-only refresh.
    let groups = async |db: &mut PgConnection| {
        sqlx::query_scalar::<_, String>(
            "SELECT xmin::text FROM baskrel_search.offer_groups ORDER BY variant,ordinal",
        )
        .fetch_all(db)
        .await
        .unwrap()
    };
    let groups_before = groups(&mut db).await;
    sqlx::raw_sql(
        "CREATE TABLE balance (units integer); INSERT INTO balance VALUES (1);
        CREATE TABLE price (cents bigint); INSERT INTO price VALUES (900)",
    )
    .execute(&mut db)
    .await
    .unwrap();
    let stock = async |tx: &mut baskrel_search_postgres::Tx<'_>, units: i32| {
        sqlx::query("UPDATE balance SET units=$1")
            .bind(units)
            .execute(&mut **tx)
            .await
            .unwrap();
        for offer in &offers {
            enqueue(tx, &ctx, 41, Change::Offer(offer.doc_id))
                .await
                .unwrap();
        }
    };
    let mut source = db.begin().await.unwrap();
    stock(&mut source, 2).await;
    source.rollback().await.unwrap();
    let mut late = db.begin().await.unwrap();
    stock(&mut late, 0).await;
    let late_id: i64 = sqlx::query_scalar("SELECT min(id) FROM baskrel_search.refresh_work")
        .fetch_one(&mut *late)
        .await
        .unwrap();

    let mut prices = PgConnection::connect(&url).await.unwrap();
    let mut price = prices.begin().await.unwrap();
    sqlx::query("UPDATE price SET cents=800")
        .execute(&mut *price)
        .await
        .unwrap();
    enqueue(&mut price, &ctx, 41, Change::Offer(4102))
        .await
        .unwrap();
    price.commit().await.unwrap();
    let mut worker = maintenance.begin().await.unwrap();
    let batch = claim(&mut worker, 8).await.unwrap();
    assert_eq!(batch.len(), 1);
    let price = &batch[0];
    assert_eq!(price.events.len(), 1);
    assert!(price.events[0].0 > late_id);
    assert_eq!(
        sqlx::query_scalar::<_, i32>("SELECT units FROM balance")
            .fetch_one(&mut *worker)
            .await
            .unwrap(),
        1
    );
    offers[1].price_cents = sqlx::query_scalar("SELECT cents FROM price")
        .fetch_one(&mut *worker)
        .await
        .unwrap();
    let priced = project(price.generation, offers.clone());
    late.commit().await.unwrap();
    finish(&mut worker, price, &priced, Dictionary::Simple, &ext)
        .await
        .unwrap();
    worker.commit().await.unwrap();

    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT price_cents FROM baskrel_search.offers WHERE variant=4102"
        )
        .fetch_one(&mut db)
        .await
        .unwrap(),
        800
    );

    let mut worker = maintenance.begin().await.unwrap();
    let batch = claim(&mut worker, 1).await.unwrap();
    assert_eq!(batch[0].events.len(), 1);
    worker.rollback().await.unwrap();
    let mut worker = maintenance.begin().await.unwrap();
    let batch = claim(&mut worker, 8).await.unwrap();
    assert_eq!(batch.len(), 1);
    let retry = &batch[0];
    let retry_ids: Vec<_> = retry.events.iter().map(|&(id, _)| id).collect();
    assert!(retry_ids.contains(&late_id));
    assert_eq!(retry_ids.len(), 2);
    assert_eq!(retry.generation, price.generation + 1);
    let units: i32 = sqlx::query_scalar("SELECT units FROM balance")
        .fetch_one(&mut *worker)
        .await
        .unwrap();
    assert_eq!(units, 0);
    for offer in &mut offers {
        offer.availability = Availability::Backorder;
        offer.updated_at_ms = 17;
    }
    let refreshed = project(retry.generation, offers);
    finish(&mut worker, retry, &refreshed, Dictionary::Simple, &ext)
        .await
        .unwrap();
    worker.commit().await.unwrap();
    let groups_after = groups(&mut db).await;
    assert_eq!(groups_before, groups_after);
    let remaining_events: i64 =
        sqlx::query_scalar("SELECT count(*) FROM baskrel_search.refresh_work")
            .fetch_one(&mut db)
            .await
            .unwrap();
    assert_eq!(remaining_events, 0);
    let reader = SearchPool::new(sqlx::PgPool::connect(&url).await.unwrap());
    let mut q = CatalogueQuery::storefront(ctx);
    let cards = reader.catalogue(&q, &ext).await.unwrap();
    assert_eq!(cards.hits[0].variant, 4102);
    assert_eq!(cards.hits[0].hit.price_cents, Some(800));
    assert_eq!(cards.hits[0].hit.updated_at_ms, 17);
    q.mode = Mode::Variant;
    let variants = reader.catalogue(&q, &ext).await.unwrap();
    assert_eq!(variants.total, 2);
    assert!(
        variants
            .hits
            .iter()
            .all(|v| v.hit.availability == Availability::Backorder)
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cutover_preserves_late_deletions() {
    let (url, mut db) = connect_isolated("search_cutover").await;
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let reader = SearchPool::new(pool.clone());
    let ext = ExtensionConfig::default();
    let (ctx, shared, mut offers, choices) = shirt();
    let shirt = |generation, variants| {
        Projection::from_catalogue(
            ctx.clone(),
            generation,
            shared.clone(),
            variants,
            Some(&choices),
        )
        .unwrap()
    };
    let hat = |generation, visible| {
        let doc = SearchDocument {
            doc_id: 42,
            title: "Hat".into(),
            ..shared.clone()
        };
        let offers = if visible { vec![doc.clone()] } else { vec![] };
        Projection::from_catalogue(ctx.clone(), generation, doc, offers, None).unwrap()
    };
    let both = async || {
        let mut q = CatalogueQuery::storefront(ctx.clone());
        let cards = reader.catalogue(&q, &ext).await.unwrap();
        q.mode = Mode::Variant;
        (cards, reader.catalogue(&q, &ext).await.unwrap())
    };
    let previous = shirt(5, offers.clone());
    index_product(&mut db, previous.clone()).await;
    let mut authoritative = both().await;
    authoritative.0.hits[0].hit.price_cents = Some(1100);
    authoritative
        .1
        .hits
        .iter_mut()
        .find(|h| h.variant == 4101)
        .unwrap()
        .hit
        .price_cents = Some(1100);
    index_product(&mut db, hat(1, true)).await;
    let before = both().await;
    let original_live = 1;
    let mut tx = db.begin().await.unwrap();
    let build = begin_build(&mut tx, &ctx).await.unwrap();
    tx.commit().await.unwrap();

    let mut tx = db.begin().await.unwrap();
    let generation = lock_for_stage(&mut tx, &ctx, build, 42).await.unwrap();
    let old = hat(generation, true);
    stage(&mut tx, build, &old, Dictionary::Simple, &ext)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(both().await, before);
    let mut tx = db.begin().await.unwrap();
    let premature = activate(&mut tx, &ctx, original_live, build).await;
    tx.rollback().await.unwrap();
    for protected in [original_live, build] {
        let mut tx = db.begin().await.unwrap();
        assert!(retire(&mut tx, &ctx, protected, 1).await.is_err());
        tx.rollback().await.unwrap();
    }

    // A price event reaches a product the scan has not yet visited.
    offers[0].price_cents = Some(1100);
    let mut source = pool.begin().await.unwrap();
    enqueue(&mut source, &ctx, 41, Change::Offer(4101))
        .await
        .unwrap();
    source.commit().await.unwrap();
    let mut worker = pool.begin().await.unwrap();
    let work = claim(&mut worker, 1).await.unwrap().pop().unwrap();
    finish(
        &mut worker,
        &work,
        &shirt(work.generation, offers.clone()),
        Dictionary::Simple,
        &ext,
    )
    .await
    .unwrap();
    worker.commit().await.unwrap();
    let prices: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT build,price_cents FROM baskrel_search.products WHERE product=41 ORDER BY build",
    )
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(prices, [(original_live, 1100), (build, 1100)]);
    let mut tx = db.begin().await.unwrap();
    assert!(
        stage(&mut tx, build, &previous, Dictionary::Simple, &ext)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let generation = lock_for_stage(&mut tx, &ctx, build, 41).await.unwrap();
    stage(
        &mut tx,
        build,
        &shirt(generation, offers),
        Dictionary::Simple,
        &ext,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let mut source = pool.begin().await.unwrap();
    enqueue(&mut source, &ctx, 42, Change::Withdraw)
        .await
        .unwrap();
    source.commit().await.unwrap();
    assert_eq!(both().await, authoritative);
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        freshness(&mut tx, &ctx).await.unwrap(),
        (1, Some(_))
    ));
    complete_scan(&mut tx, &ctx, build).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    assert!(activate(&mut tx, &ctx, original_live, build).await.is_err());
    tx.rollback().await.unwrap();

    let mut worker = pool.begin().await.unwrap();
    let deletion = claim(&mut worker, 1).await.unwrap().pop().unwrap();
    finish(
        &mut worker,
        &deletion,
        &hat(deletion.generation, false),
        Dictionary::Simple,
        &ext,
    )
    .await
    .unwrap();
    worker.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    assert!(
        stage(&mut tx, build, &old, Dictionary::Simple, &ext)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    assert_eq!(both().await, authoritative);
    let mut tx = db.begin().await.unwrap();
    activate(&mut tx, &ctx, original_live, build).await.unwrap();
    tx.rollback().await.unwrap();
    let live = async |db: &mut PgConnection| {
        sqlx::query_scalar::<_, i64>("SELECT live FROM baskrel_search.search_builds")
            .fetch_one(db)
            .await
            .unwrap()
    };
    let live_after_abort = live(&mut db).await;
    let mut tx = db.begin().await.unwrap();
    let stale_switch = activate(&mut tx, &ctx, build, build).await;
    tx.rollback().await.unwrap();
    assert!(premature.is_err() && stale_switch.is_err());
    assert_eq!(live_after_abort, original_live);
    let mut tx = db.begin().await.unwrap();
    activate(&mut tx, &ctx, original_live, build).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(live(&mut db).await, build);
    assert_eq!(both().await, authoritative);
    for n in [1, 1, 0] {
        let mut tx = db.begin().await.unwrap();
        assert_eq!(retire(&mut tx, &ctx, original_live, 1).await.unwrap(), n);
        tx.commit().await.unwrap();
    }
    index_product(&mut db, old).await;
    let after_switch = both().await;
    let mut tx = db.begin().await.unwrap();
    let lag = freshness(&mut tx, &ctx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(after_switch, authoritative);
    assert_eq!(lag, (0, None));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn first_build_distinguishes_unseen_products_from_old_withdrawals() {
    let (url, mut db) = connect_isolated("search_first_build").await;
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let reader = SearchPool::new(pool.clone());
    let ext = ExtensionConfig::default();
    let (ctx, shared, offers, choices) = shirt();
    let q = CatalogueQuery::storefront(ctx.clone());
    let old = |generation, visible| {
        let doc = SearchDocument {
            doc_id: 42,
            ..shared.clone()
        };
        let variants = if visible { vec![doc.clone()] } else { vec![] };
        Projection::from_catalogue(ctx.clone(), generation, doc, variants, None).unwrap()
    };
    index_product(&mut db, old(9, false)).await;

    let stock_update = async || {
        let mut source = pool.begin().await.unwrap();
        enqueue(&mut source, &ctx, 41, Change::Offer(4101))
            .await
            .unwrap();
        source.commit().await.unwrap();
        let mut worker = pool.begin().await.unwrap();
        let work = claim(&mut worker, 1).await.unwrap().pop().unwrap();
        let p = Projection::from_catalogue(
            ctx.clone(),
            work.generation,
            shared.clone(),
            offers.clone(),
            Some(&choices),
        )
        .unwrap();
        finish(&mut worker, &work, &p, Dictionary::Simple, &ext)
            .await
            .unwrap();
        worker.commit().await.unwrap();
        assert_eq!(reader.catalogue(&q, &ext).await.unwrap().total, 0);
    };
    stock_update().await;
    let mut tx = db.begin().await.unwrap();
    let build = begin_build(&mut tx, &ctx).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    assert!(
        stage(&mut tx, build, &old(9, true), Dictionary::Simple, &ext)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();

    stock_update().await;
    let mut tx = db.begin().await.unwrap();
    let generation = lock_for_stage(&mut tx, &ctx, build, 41).await.unwrap();
    let p = Projection::from_catalogue(
        ctx.clone(),
        generation,
        shared.clone(),
        offers,
        Some(&choices),
    )
    .unwrap();
    stage(&mut tx, build, &p, Dictionary::Simple, &ext)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    complete_scan(&mut tx, &ctx, build).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    activate(&mut tx, &ctx, 1, build).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM baskrel_search.products WHERE build=$1 AND product=41"
        )
        .bind(build)
        .fetch_one(&mut *tx)
        .await
        .unwrap(),
        1
    );
    // Checkout can still commit a withdrawal while cutover holds the context lock.
    let mut source = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout='500ms'")
        .execute(&mut *source)
        .await
        .unwrap();
    enqueue(&mut source, &ctx, 41, Change::Withdraw)
        .await
        .unwrap();
    source.commit().await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(reader.catalogue(&q, &ext).await.unwrap().total, 0);
    let mut worker = pool.begin().await.unwrap();
    let withdrawal = claim(&mut worker, 1).await.unwrap().pop().unwrap();
    let withdrawn = Projection::from_catalogue(
        ctx.clone(),
        withdrawal.generation,
        shared.clone(),
        vec![],
        Some(&choices),
    )
    .unwrap();
    finish(
        &mut worker,
        &withdrawal,
        &withdrawn,
        Dictionary::Simple,
        &ext,
    )
    .await
    .unwrap();
    worker.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    retire(&mut tx, &ctx, 1, 8).await.unwrap();
    assert_eq!(
        publish(&mut tx, &old(8, true), Dictionary::Simple, &ext)
            .await
            .unwrap(),
        UpsertOutcome::Stale {
            current_revision: 9
        }
    );
    tx.commit().await.unwrap();
    assert_eq!(reader.catalogue(&q, &ext).await.unwrap().total, 0);
}
