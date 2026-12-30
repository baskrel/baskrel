use baskrel_templates_postgres::{
    ContentSchedule, Error, Kind, Published, ScheduledRevision, Scope, append, append_scheduled,
    load_active, load_page_block, migrate,
};
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Payload {
    label: String,
}

fn scope(store: u64, kind: Kind, key: &str) -> Scope<'_> {
    Scope { store, kind, key }
}

fn payload(label: &str) -> Payload {
    Payload {
        label: label.into(),
    }
}

async fn database() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn scheduled_banners_and_popups_respect_active_windows_and_latest_revision_supersedes()
-> Result<(), Error> {
    let mut db = database().await;
    let mut tx = db.begin().await?;

    // Reject non-notice kinds on append_scheduled and load_active.
    let valid_sched = ContentSchedule {
        start_at_ms: 100,
        end_at_ms: 200,
        priority: 1,
        enabled: true,
    };
    for bad_kind in [Kind::Invoice, Kind::Email, Kind::Receipt, Kind::PageBlock] {
        assert!(matches!(
            append_scheduled(
                &mut tx,
                scope(1, bad_kind, "bad"),
                0,
                1,
                valid_sched,
                &payload("nope"),
                |_| true,
            )
            .await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            load_active::<Payload>(&mut tx, 1, bad_kind, 150).await,
            Err(Error::Invalid)
        ));
    }

    // Reject invalid windows without leaving the tx aborted or creating a revision.
    for bad_sched in [
        ContentSchedule {
            start_at_ms: -1,
            end_at_ms: 100,
            priority: 1,
            enabled: true,
        },
        ContentSchedule {
            start_at_ms: 100,
            end_at_ms: 100,
            priority: 1,
            enabled: true,
        },
        ContentSchedule {
            start_at_ms: 200,
            end_at_ms: 100,
            priority: 1,
            enabled: true,
        },
    ] {
        assert!(matches!(
            append_scheduled(
                &mut tx,
                scope(1, Kind::Banner, "invalid-win"),
                0,
                1,
                bad_sched,
                &payload("bad"),
                |_| true,
            )
            .await,
            Err(Error::Invalid)
        ));
    }

    // Half-open window [start_at_ms, end_at_ms), including start_at_ms == 0.
    let zero_sched = ContentSchedule {
        start_at_ms: 0,
        end_at_ms: 50,
        priority: 5,
        enabled: true,
    };
    assert_eq!(
        append_scheduled(
            &mut tx,
            scope(1, Kind::Banner, "zero"),
            0,
            10,
            zero_sched,
            &payload("zero-v1"),
            |_| true,
        )
        .await?,
        1
    );
    assert!(
        load_active::<Payload>(&mut tx, 1, Kind::Banner, -1)
            .await?
            .is_empty()
    );
    assert_eq!(
        load_active::<Payload>(&mut tx, 1, Kind::Banner, 0)
            .await?
            .len(),
        1
    );
    assert_eq!(
        load_active::<Payload>(&mut tx, 1, Kind::Banner, 49)
            .await?
            .len(),
        1
    );
    assert!(
        load_active::<Payload>(&mut tx, 1, Kind::Banner, 50)
            .await?
            .is_empty()
    );

    // Revision 2 disabled supersedes active revision 1 (rev 1 must NOT reappear).
    assert_eq!(
        append_scheduled(
            &mut tx,
            scope(1, Kind::Banner, "disabled-override"),
            0,
            10,
            ContentSchedule {
                start_at_ms: 100,
                end_at_ms: 300,
                priority: 1,
                enabled: true,
            },
            &payload("rev1"),
            |_| true,
        )
        .await?,
        1
    );
    assert_eq!(
        load_active::<Payload>(&mut tx, 1, Kind::Banner, 150)
            .await?
            .len(),
        1
    );
    assert_eq!(
        append_scheduled(
            &mut tx,
            scope(1, Kind::Banner, "disabled-override"),
            1,
            11,
            ContentSchedule {
                start_at_ms: 100,
                end_at_ms: 300,
                priority: 1,
                enabled: false,
            },
            &payload("rev2-disabled"),
            |_| true,
        )
        .await?,
        2
    );
    assert!(
        load_active::<Payload>(&mut tx, 1, Kind::Banner, 150)
            .await?
            .is_empty()
    );

    // Revision 2 future-dated supersedes active revision 1 (rev 1 must NOT reappear).
    assert_eq!(
        append_scheduled(
            &mut tx,
            scope(1, Kind::Banner, "future-override"),
            0,
            10,
            ContentSchedule {
                start_at_ms: 100,
                end_at_ms: 300,
                priority: 1,
                enabled: true,
            },
            &payload("rev1"),
            |_| true,
        )
        .await?,
        1
    );
    assert_eq!(
        append_scheduled(
            &mut tx,
            scope(1, Kind::Banner, "future-override"),
            1,
            12,
            ContentSchedule {
                start_at_ms: 500,
                end_at_ms: 600,
                priority: 1,
                enabled: true,
            },
            &payload("rev2-future"),
            |_| true,
        )
        .await?,
        2
    );
    assert!(
        load_active::<Payload>(&mut tx, 1, Kind::Banner, 150)
            .await?
            .is_empty()
    );
    assert_eq!(
        load_active::<Payload>(&mut tx, 1, Kind::Banner, 500).await?,
        vec![ScheduledRevision {
            key: "future-override".into(),
            revision: 2,
            actor: 12,
            schedule: ContentSchedule {
                start_at_ms: 500,
                end_at_ms: 600,
                priority: 1,
                enabled: true,
            },
            template: payload("rev2-future"),
        }]
    );

    // Ordering: priority ASC, start_at_ms ASC, template_key ASC.
    for (key, start, end, priority) in [
        ("b-tie", 100, 250, 2),
        ("a-tie", 100, 250, 2),
        ("earlier", 90, 250, 2),
        ("urgent", 120, 250, 1),
    ] {
        append_scheduled(
            &mut tx,
            scope(1, Kind::Banner, key),
            0,
            15,
            ContentSchedule {
                start_at_ms: start,
                end_at_ms: end,
                priority,
                enabled: true,
            },
            &payload(key),
            |_| true,
        )
        .await?;
    }
    let ordered: Vec<String> = load_active::<Payload>(&mut tx, 1, Kind::Banner, 150)
        .await?
        .into_iter()
        .map(|r| r.key)
        .collect();
    assert_eq!(ordered, vec!["urgent", "earlier", "a-tie", "b-tie"]);

    // Kind isolation (Banner vs Popup) and store isolation (store 1 vs store 2).
    append_scheduled(
        &mut tx,
        scope(1, Kind::Popup, "popup-only"),
        0,
        20,
        ContentSchedule {
            start_at_ms: 100,
            end_at_ms: 200,
            priority: 1,
            enabled: true,
        },
        &payload("popup"),
        |_| true,
    )
    .await?;
    append_scheduled(
        &mut tx,
        scope(2, Kind::Banner, "store2-banner"),
        0,
        21,
        ContentSchedule {
            start_at_ms: 100,
            end_at_ms: 200,
            priority: 1,
            enabled: true,
        },
        &payload("s2"),
        |_| true,
    )
    .await?;
    assert_eq!(
        load_active::<Payload>(&mut tx, 1, Kind::Popup, 150)
            .await?
            .into_iter()
            .map(|r| r.key)
            .collect::<Vec<_>>(),
        vec!["popup-only"]
    );
    assert_eq!(
        load_active::<Payload>(&mut tx, 2, Kind::Banner, 150)
            .await?
            .into_iter()
            .map(|r| r.key)
            .collect::<Vec<_>>(),
        vec!["store2-banner"]
    );

    // Revision 2 inserted without a schedule row still supersedes active revision 1.
    append(
        &mut tx,
        scope(1, Kind::Popup, "popup-only"),
        1,
        22,
        &payload("unscheduled-v2"),
        |_| true,
    )
    .await?;
    assert!(
        load_active::<Payload>(&mut tx, 1, Kind::Popup, 150)
            .await?
            .is_empty()
    );

    // Optimistic conflict on stale expected_revision leaves tx usable.
    assert!(matches!(
        append_scheduled(
            &mut tx,
            scope(1, Kind::Banner, "urgent"),
            0,
            30,
            valid_sched,
            &payload("stale"),
            |_| true,
        )
        .await,
        Err(Error::Conflict)
    ));

    // PageBlock works with append + load_page_block.
    assert_eq!(
        append(
            &mut tx,
            scope(1, Kind::PageBlock, "home.hero"),
            0,
            40,
            &payload("hero-v1"),
            |_| true,
        )
        .await?,
        1
    );
    assert_eq!(
        append(
            &mut tx,
            scope(1, Kind::PageBlock, "home.hero"),
            1,
            41,
            &payload("hero-v2"),
            |_| true,
        )
        .await?,
        2
    );
    assert_eq!(
        load_page_block::<Payload>(&mut tx, 1, "home.hero", Some(1)).await?,
        Some(Published {
            revision: 1,
            actor: 40,
            template: payload("hero-v1"),
        })
    );
    assert_eq!(
        load_page_block::<Payload>(&mut tx, 1, "home.hero", None).await?,
        Some(Published {
            revision: 2,
            actor: 41,
            template: payload("hero-v2"),
        })
    );
    assert!(
        load_page_block::<Payload>(&mut tx, 2, "home.hero", None)
            .await?
            .is_none()
    );
    tx.commit().await?;

    // Verify 0002_scheduled_content.sql adds no triggers, no functions/procs, and no cross-schema FKs.
    let triggers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.triggers
         WHERE trigger_schema = 'baskrel_templates'",
    )
    .fetch_one(&mut db)
    .await?;
    assert_eq!(triggers, 0);

    let routines: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.routines
         WHERE routine_schema = 'baskrel_templates'",
    )
    .fetch_one(&mut db)
    .await?;
    assert_eq!(routines, 0);

    let cross_schema_fks: i64 = sqlx::query_scalar(
        "SELECT count(*)
         FROM pg_constraint c
         JOIN pg_class tbl ON tbl.oid = c.conrelid
         JOIN pg_namespace ns ON ns.oid = tbl.relnamespace
         JOIN pg_class ref_tbl ON ref_tbl.oid = c.confrelid
         JOIN pg_namespace ref_ns ON ref_ns.oid = ref_tbl.relnamespace
         WHERE c.contype = 'f'
           AND ns.nspname = 'baskrel_templates'
           AND ref_ns.nspname <> 'baskrel_templates'",
    )
    .fetch_one(&mut db)
    .await?;
    assert_eq!(cross_schema_fks, 0);

    let restrict_fk: i64 = sqlx::query_scalar(
        "SELECT count(*)
         FROM pg_constraint c
         JOIN pg_class tbl ON tbl.oid = c.conrelid
         JOIN pg_namespace ns ON ns.oid = tbl.relnamespace
         JOIN pg_class ref_tbl ON ref_tbl.oid = c.confrelid
         JOIN pg_namespace ref_ns ON ref_ns.oid = ref_tbl.relnamespace
         WHERE c.contype = 'f'
           AND ns.nspname = 'baskrel_templates'
           AND tbl.relname = 'schedules'
           AND ref_ns.nspname = 'baskrel_templates'
           AND ref_tbl.relname = 'revisions'
           AND c.confdeltype = 'r'",
    )
    .fetch_one(&mut db)
    .await?;
    assert_eq!(restrict_fk, 1);

    Ok(())
}

async fn publish_notice(db: &mut PgConnection, actor: u64, expected: u64) -> Result<u64, Error> {
    let mut tx = db.begin().await?;
    let result = append_scheduled(
        &mut tx,
        scope(9, Kind::Banner, "race"),
        expected,
        actor,
        ContentSchedule {
            start_at_ms: 10,
            end_at_ms: 100,
            priority: 1,
            enabled: true,
        },
        &payload(&format!("winner-{actor}")),
        |_| true,
    )
    .await;
    if result.is_ok() {
        tx.commit().await?;
    } else {
        // Confirm losing transaction stays usable for a follow-up query before rollback.
        let _ = load_active::<Payload>(&mut tx, 9, Kind::Banner, 50).await?;
        tx.rollback().await?;
    }
    result
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_append_scheduled_allows_only_one_winner_per_revision() -> Result<(), Error> {
    let mut a = database().await;
    let mut b = database().await;
    for expected in [0, 1] {
        let (one, two) = tokio::join!(
            publish_notice(&mut a, 51, expected),
            publish_notice(&mut b, 52, expected)
        );
        let winner = match (one, two) {
            (Ok(n), Err(Error::Conflict)) if n == expected + 1 => 51,
            (Err(Error::Conflict), Ok(n)) if n == expected + 1 => 52,
            other => panic!("expected one winner and one conflict, got {other:?}"),
        };
        let mut tx = a.begin().await?;
        let active = load_active::<Payload>(&mut tx, 9, Kind::Banner, 50).await?;
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].revision, expected + 1);
        assert_eq!(active[0].actor, winner);
        tx.rollback().await?;
    }
    Ok(())
}
