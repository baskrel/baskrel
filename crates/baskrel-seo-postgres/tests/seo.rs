use baskrel_postgres::transaction;
use baskrel_seo::editorial::{EditorialOverride, RobotsDirective};
use baskrel_seo::redirects::{RedirectKind, RedirectRule, RedirectStatus};
use baskrel_seo_postgres::{
    Error, delete_editorial, delete_redirect, list_editorial, load_editorial, load_redirects,
    migrate, resolve_and_record_hit, resolve_redirect, upsert_editorial, upsert_redirect,
};
use sqlx::{AssertSqlSafe, Connection, PgConnection};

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

fn rule(
    id: u64,
    pattern: &str,
    kind: RedirectKind,
    status: RedirectStatus,
    target: Option<&str>,
    priority: i32,
    enabled: bool,
) -> RedirectRule {
    RedirectRule {
        id,
        pattern: pattern.into(),
        kind,
        status,
        target: target.map(str::to_owned),
        priority,
        enabled,
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn redirect_crud_precedence_optimistic_revision_and_hit_count_tracking() {
    let (_, mut db) = connect_isolated("seo_redirects").await;

    let r_exact = rule(
        1,
        "/old/product",
        RedirectKind::Exact,
        RedirectStatus::MovedPermanently,
        Some("/new/product"),
        10,
        true,
    );
    let r_prefix = rule(
        2,
        "/old/",
        RedirectKind::Prefix,
        RedirectStatus::Found,
        Some("/archive"),
        20,
        true,
    );
    let r_regex = rule(
        3,
        r"^/legacy/([a-z0-9-]+)$",
        RedirectKind::Regex,
        RedirectStatus::MovedPermanently,
        Some("/catalog/$1"),
        30,
        true,
    );
    let r_gone = rule(
        4,
        "/removed",
        RedirectKind::Exact,
        RedirectStatus::Gone,
        None,
        5,
        true,
    );
    let r_disabled = rule(
        5,
        "/hidden",
        RedirectKind::Exact,
        RedirectStatus::Found,
        Some("/nowhere"),
        1,
        false,
    );

    let saved = transaction::<_, Error>(&mut db, async |tx| {
        let s1 = upsert_redirect(tx, 1, &r_exact, 0, 1_000).await?;
        let _ = upsert_redirect(tx, 1, &r_prefix, 0, 1_000).await?;
        let _ = upsert_redirect(tx, 1, &r_regex, 0, 1_000).await?;
        let _ = upsert_redirect(tx, 1, &r_gone, 0, 1_000).await?;
        let _ = upsert_redirect(tx, 1, &r_disabled, 0, 1_000).await?;
        // Same id/pattern allowed in a different store.
        let _ = upsert_redirect(tx, 2, &r_exact, 0, 1_000).await?;
        Ok(s1)
    })
    .await
    .unwrap();
    assert_eq!(saved.revision, 1);
    assert_eq!(saved.hit_count, 0);
    assert_eq!(saved.last_hit_ms, None);

    // Duplicate create and stale revision return Conflict.
    let dup = transaction::<_, Error>(&mut db, async |tx| {
        upsert_redirect(tx, 1, &r_exact, 0, 2_000).await
    })
    .await;
    assert!(matches!(dup, Err(Error::Conflict)));

    let dup_pattern = rule(
        99,
        "/old/product",
        RedirectKind::Exact,
        RedirectStatus::Found,
        Some("/other"),
        1,
        true,
    );
    let dup_pat_res = transaction::<_, Error>(&mut db, async |tx| {
        upsert_redirect(tx, 1, &dup_pattern, 0, 2_000).await
    })
    .await;
    assert!(matches!(dup_pat_res, Err(Error::Conflict)));

    // Precedence check without recording hit.
    let resolved = transaction::<_, Error>(&mut db, async |tx| {
        resolve_redirect(tx, 1, "/old/product").await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(resolved.rule_id, 1);
    assert_eq!(resolved.location.as_deref(), Some("/new/product"));

    let disabled =
        transaction::<_, Error>(&mut db, async |tx| resolve_redirect(tx, 1, "/hidden").await)
            .await
            .unwrap();
    assert!(disabled.is_none());

    let gone = transaction::<_, Error>(&mut db, async |tx| {
        resolve_redirect(tx, 1, "/removed").await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(gone.status, RedirectStatus::Gone);
    assert_eq!(gone.location, None);

    let after_read = transaction::<_, Error>(&mut db, async |tx| load_redirects(tx, 1, true).await)
        .await
        .unwrap();
    assert_eq!(after_read.len(), 5);
    assert_eq!(
        after_read
            .iter()
            .find(|r| r.rule.id == 1)
            .unwrap()
            .hit_count,
        0
    );

    // resolve_and_record_hit increments hit_count and keeps last_hit_ms monotonic.
    let hit1 = transaction::<_, Error>(&mut db, async |tx| {
        resolve_and_record_hit(tx, 1, "/old/product", 5_000).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(hit1.rule_id, 1);

    let _ = transaction::<_, Error>(&mut db, async |tx| {
        resolve_and_record_hit(tx, 1, "/old/product", 4_000).await
    })
    .await
    .unwrap();

    let after_hits =
        transaction::<_, Error>(&mut db, async |tx| load_redirects(tx, 1, false).await)
            .await
            .unwrap();
    assert_eq!(after_hits.len(), 4);
    let r1 = after_hits.iter().find(|r| r.rule.id == 1).unwrap();
    assert_eq!(r1.hit_count, 2);
    assert_eq!(r1.last_hit_ms, Some(5_000));
    assert_eq!(r1.revision, 1);

    // Store 2 remains isolated.
    let store2 = transaction::<_, Error>(&mut db, async |tx| load_redirects(tx, 2, true).await)
        .await
        .unwrap();
    assert_eq!(store2.len(), 1);
    assert_eq!(store2[0].hit_count, 0);

    // Optimistic update preserves hit_count and increments revision.
    let mut updated_rule = r_exact.clone();
    updated_rule.target = Some("/newest/product".into());
    let stale = transaction::<_, Error>(&mut db, async |tx| {
        upsert_redirect(tx, 1, &updated_rule, 99, 6_000).await
    })
    .await;
    assert!(matches!(stale, Err(Error::Conflict)));

    let updated = transaction::<_, Error>(&mut db, async |tx| {
        upsert_redirect(tx, 1, &updated_rule, 1, 6_000).await
    })
    .await
    .unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(updated.hit_count, 2);
    assert_eq!(updated.last_hit_ms, Some(5_000));
    assert_eq!(updated.rule.target.as_deref(), Some("/newest/product"));

    // Updating (kind, pattern) to collide with another row returns Conflict without poisoning tx.
    let mut colliding = updated_rule.clone();
    colliding.kind = RedirectKind::Prefix;
    colliding.pattern = "/old/".into();
    let still_usable = transaction::<_, Error>(&mut db, async |tx| {
        let res = upsert_redirect(tx, 1, &colliding, 2, 6_500).await;
        assert!(matches!(res, Err(Error::Conflict)));
        let rows = load_redirects(tx, 1, true).await?;
        Ok(rows.len())
    })
    .await
    .unwrap();
    assert_eq!(still_usable, 5);

    // Regex resolve & hit tracking.
    let rx = transaction::<_, Error>(&mut db, async |tx| {
        resolve_and_record_hit(tx, 1, "/legacy/tea-cup", 7_000).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(rx.rule_id, 3);
    assert_eq!(rx.location.as_deref(), Some("/catalog/tea-cup"));

    // Delete with stale revision fails; delete with current revision succeeds.
    let bad_del =
        transaction::<_, Error>(&mut db, async |tx| delete_redirect(tx, 1, 1, 1).await).await;
    assert!(matches!(bad_del, Err(Error::Conflict)));

    transaction::<_, Error>(&mut db, async |tx| delete_redirect(tx, 1, 1, 2).await)
        .await
        .unwrap();
    let after_del = transaction::<_, Error>(&mut db, async |tx| load_redirects(tx, 1, true).await)
        .await
        .unwrap();
    assert!(after_del.iter().all(|r| r.rule.id != 1));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn editorial_override_crud_revision_and_rollback() {
    let (_, mut db) = connect_isolated("seo_editorial").await;

    let entry1 = EditorialOverride {
        canonical_path: "/products/mug".into(),
        title_override: Some("Ceramic Mug".into()),
        description_override: Some("Glazed stoneware".into()),
        robots: Some(RobotsDirective {
            index: false,
            follow: true,
            noarchive: true,
            nosnippet: false,
        }),
        primary_category: Some("mugs".into()),
        canonical_url_override: Some("https://shop.example/products/mug".into()),
        og_image_override: Some("https://images.example/mug.webp".into()),
    };
    let entry2 = EditorialOverride {
        canonical_path: "/collections/winter".into(),
        title_override: Some("Winter Collection".into()),
        description_override: None,
        robots: None,
        primary_category: None,
        canonical_url_override: None,
        og_image_override: None,
    };

    let created = transaction::<_, Error>(&mut db, async |tx| {
        let a = upsert_editorial(tx, 1, &entry1, 0, 1_000).await?;
        let _ = upsert_editorial(tx, 1, &entry2, 0, 1_000).await?;
        let _ = upsert_editorial(tx, 2, &entry1, 0, 1_000).await?;
        Ok(a)
    })
    .await
    .unwrap();
    assert_eq!(created.revision, 1);

    // Load & list with pagination.
    let loaded = transaction::<_, Error>(&mut db, async |tx| {
        load_editorial(tx, 1, "/products/mug").await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(loaded.entry, entry1);

    let page1 = transaction::<_, Error>(&mut db, async |tx| list_editorial(tx, 1, 1, 0).await)
        .await
        .unwrap();
    let page2 = transaction::<_, Error>(&mut db, async |tx| list_editorial(tx, 1, 1, 1).await)
        .await
        .unwrap();
    assert_eq!(page1.len(), 1);
    assert_eq!(page1[0].entry.canonical_path, "/collections/winter");
    assert_eq!(page2.len(), 1);
    assert_eq!(page2[0].entry.canonical_path, "/products/mug");

    // Optimistic update and conflict on stale revision.
    let mut updated_entry = entry1.clone();
    updated_entry.title_override = Some("Updated Mug".into());
    let conflict = transaction::<_, Error>(&mut db, async |tx| {
        upsert_editorial(tx, 1, &updated_entry, 0, 2_000).await
    })
    .await;
    assert!(matches!(conflict, Err(Error::Conflict)));

    // Rolled-back transaction must leave persisted state unchanged.
    let rollback_res = transaction::<_, Error>(&mut db, async |tx| {
        let _ = upsert_editorial(tx, 1, &updated_entry, 1, 2_000).await?;
        Err::<(), Error>(Error::Invalid)
    })
    .await;
    assert!(matches!(rollback_res, Err(Error::Invalid)));

    let after_rollback = transaction::<_, Error>(&mut db, async |tx| {
        load_editorial(tx, 1, "/products/mug").await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(after_rollback.revision, 1);
    assert_eq!(
        after_rollback.entry.title_override.as_deref(),
        Some("Ceramic Mug")
    );

    let updated = transaction::<_, Error>(&mut db, async |tx| {
        upsert_editorial(tx, 1, &updated_entry, 1, 3_000).await
    })
    .await
    .unwrap();
    assert_eq!(updated.revision, 2);

    // Delete checks optimistic revision and store isolation.
    let stale_del = transaction::<_, Error>(&mut db, async |tx| {
        delete_editorial(tx, 1, "/products/mug", 1).await
    })
    .await;
    assert!(matches!(stale_del, Err(Error::Conflict)));

    transaction::<_, Error>(&mut db, async |tx| {
        delete_editorial(tx, 1, "/products/mug", 2).await
    })
    .await
    .unwrap();
    let gone = transaction::<_, Error>(&mut db, async |tx| {
        load_editorial(tx, 1, "/products/mug").await
    })
    .await
    .unwrap();
    assert!(gone.is_none());

    let store2_still = transaction::<_, Error>(&mut db, async |tx| {
        load_editorial(tx, 2, "/products/mug").await
    })
    .await
    .unwrap();
    assert!(store2_still.is_some());

    // Zero triggers, zero functions/procedures, and zero cross-schema foreign keys.
    let triggers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_catalog.pg_trigger t
         JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'baskrel_seo' AND NOT t.tgisinternal",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(triggers, 0);

    let functions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_catalog.pg_proc p
         JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
         WHERE n.nspname = 'baskrel_seo'",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(functions, 0);

    let cross_fks: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_catalog.pg_constraint con
         JOIN pg_catalog.pg_namespace src_ns ON src_ns.oid = con.connamespace
         JOIN pg_catalog.pg_class dst_cls ON dst_cls.oid = con.confrelid
         JOIN pg_catalog.pg_namespace dst_ns ON dst_ns.oid = dst_cls.relnamespace
         WHERE con.contype = 'f'
           AND src_ns.nspname = 'baskrel_seo'
           AND dst_ns.nspname <> 'baskrel_seo'",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(cross_fks, 0);

    // Partial robots columns rejected by DB CHECK constraint.
    let bad_robots = sqlx::query(
        "INSERT INTO baskrel_seo.editorial_overrides (
            store, canonical_path, robots_index, revision, updated_at_ms
         ) VALUES (1, '/bad-robots', false, 1, 1000)",
    )
    .execute(&mut db)
    .await;
    assert!(bad_robots.is_err());

    // Mismatched 410/target rejected by DB CHECK constraint.
    let bad_gone = sqlx::query(
        "INSERT INTO baskrel_seo.redirects (
            store, id, pattern, kind, status, target, priority, enabled, hit_count, revision, updated_at_ms
         ) VALUES (1, 777, '/bad-gone', 'exact', 410, '/should-be-null', 1, true, 0, 1, 1000)",
    )
    .execute(&mut db)
    .await;
    assert!(bad_gone.is_err());
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn resolve_and_record_hit_retries_on_concurrent_rule_change() {
    let (db_url, mut db1) = connect_isolated("seo_hit_race").await;
    let mut db2 = PgConnection::connect(&db_url).await.unwrap();
    let mut observer = PgConnection::connect(&db_url).await.unwrap();

    let v1 = rule(
        10,
        "/race",
        RedirectKind::Exact,
        RedirectStatus::MovedPermanently,
        Some("/v1"),
        1,
        true,
    );
    transaction::<_, Error>(&mut db1, async |tx| {
        upsert_redirect(tx, 1, &v1, 0, 1_000).await
    })
    .await
    .unwrap();

    // Hold row lock in tx1 and modify target to /v2 (revision 2).
    let mut tx1 = db1.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx1)
        .await
        .unwrap();
    let mut v2 = v1.clone();
    v2.target = Some("/v2".into());
    let updated = upsert_redirect(&mut tx1, 1, &v2, 1, 2_000).await.unwrap();
    assert_eq!(updated.revision, 2);

    // Concurrently resolve_and_record_hit sees v1 before tx1 commits, blocks on UPDATE,
    // then must reload and return v2 rather than returning stale /v1.
    let handle2 = tokio::spawn(async move {
        transaction::<_, Error>(&mut db2, async |tx2| {
            resolve_and_record_hit(tx2, 1, "/race", 3_000).await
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
    assert!(saw_lock_wait, "expected hit UPDATE to block on row lock");
    tx1.commit().await.unwrap();

    let resolved = handle2.await.unwrap().unwrap().unwrap();
    assert_eq!(resolved.location.as_deref(), Some("/v2"));
    let loaded = transaction::<_, Error>(&mut db1, async |tx| load_redirects(tx, 1, true).await)
        .await
        .unwrap();
    assert_eq!(loaded[0].revision, 2);
    assert_eq!(loaded[0].hit_count, 1);
    assert_eq!(loaded[0].last_hit_ms, Some(3_000));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn resolve_and_record_hit_retries_when_winner_priority_changes_at_same_revision() {
    let (db_url, mut db1) = connect_isolated("seo_hit_priority_race").await;
    let mut db2 = PgConnection::connect(&db_url).await.unwrap();
    let mut observer = PgConnection::connect(&db_url).await.unwrap();

    let broad = rule(
        10,
        r"^/promo/(.*)$",
        RedirectKind::Regex,
        RedirectStatus::Found,
        Some("/broad/$1"),
        1,
        true,
    );
    let vip = rule(
        20,
        r"^/promo/vip/(.*)$",
        RedirectKind::Regex,
        RedirectStatus::MovedPermanently,
        Some("/vip/$1"),
        10,
        true,
    );
    transaction::<_, Error>(&mut db1, async |tx| {
        upsert_redirect(tx, 1, &broad, 0, 1_000).await?;
        upsert_redirect(tx, 1, &vip, 0, 1_000).await?;
        Ok(())
    })
    .await
    .unwrap();

    // Simulate a delete+recreate at revision 1 that only changes priority (1 -> 50)
    // while holding the row lock so tx2 sees broad (priority 1) as the initial winner.
    let mut tx1 = db1.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx1)
        .await
        .unwrap();
    sqlx::query("UPDATE baskrel_seo.redirects SET priority = 50 WHERE store = 1 AND id = 10")
        .execute(&mut *tx1)
        .await
        .unwrap();

    let handle2 = tokio::spawn(async move {
        transaction::<_, Error>(&mut db2, async |tx2| {
            resolve_and_record_hit(tx2, 1, "/promo/vip/item", 3_000).await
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
    assert!(saw_lock_wait, "expected hit UPDATE to block on row lock");
    tx1.commit().await.unwrap();

    let resolved = handle2.await.unwrap().unwrap().unwrap();
    assert_eq!(resolved.rule_id, 20);
    assert_eq!(resolved.location.as_deref(), Some("/vip/item"));

    let loaded = transaction::<_, Error>(&mut db1, async |tx| load_redirects(tx, 1, true).await)
        .await
        .unwrap();
    let broad_after = loaded.iter().find(|r| r.rule.id == 10).unwrap();
    let vip_after = loaded.iter().find(|r| r.rule.id == 20).unwrap();
    assert_eq!(broad_after.revision, 1);
    assert_eq!(broad_after.rule.priority, 50);
    assert_eq!(broad_after.hit_count, 0);
    assert_eq!(vip_after.hit_count, 1);
    assert_eq!(vip_after.last_hit_ms, Some(3_000));
}
