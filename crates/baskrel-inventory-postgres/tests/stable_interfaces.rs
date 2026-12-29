//! The public guide page is the only list of columns that stores may use.
//! Migrations are read from disk, so this crate needs no other adapter.
use sqlx::{Connection, PgConnection, migrate::Migrator, postgres::PgConnectOptions};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn unique_db_name(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = format!("{prefix}_{}_{}_{seq}", std::process::id(), nanos);
    assert!(
        name.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    );
    name
}

/// Backquoted items in one table cell.
fn items(cell: &str) -> Vec<&str> {
    cell.split('`').skip(1).step_by(2).collect()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn documented_columns_and_foreign_key_targets_exist_after_all_migrations() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let options: PgConnectOptions = url.parse().unwrap();
    let mut admin = PgConnection::connect_with(&options).await.unwrap();
    let db_name = unique_db_name("baskrel_stable_if");
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let mut db = PgConnection::connect_with(&options.database(&db_name))
        .await
        .unwrap();

    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for entry in std::fs::read_dir(crates).unwrap() {
        let entry = entry.unwrap();
        let migrations = entry.path().join("migrations");
        if migrations.is_dir() {
            let mut migrator = Migrator::new(migrations).await.unwrap();
            let name = entry.file_name().into_string().unwrap().replace('-', "_");
            migrator.dangerous_set_table_name(format!("_{name}_migrations"));
            migrator.run(&mut db).await.unwrap();
        }
    }

    let page = crates.join("../docs/guide/public/stable-interfaces.md");
    let page = std::fs::read_to_string(page).unwrap();
    let mut tables = 0;
    let mut problems = Vec::new();
    for row in page.lines().filter(|line| line.starts_with("| `baskrel_")) {
        let cells: Vec<_> = row.split('|').collect();
        let [_, table, columns, keys, _] = cells[..] else {
            panic!("expected three cells: {row}");
        };
        let table = items(table)[0];
        tables += 1;
        // SQL ARRAY syntax keeps square brackets out of the public guide.
        let actual: Vec<String> = sqlx::query_scalar(
            "SELECT attname||' '||replace(format_type(atttypid,atttypmod), '[]', ' ARRAY')
             FROM pg_attribute
             WHERE attrelid=to_regclass($1) AND attnum>0 AND NOT attisdropped",
        )
        .bind(table)
        .fetch_all(&mut db)
        .await
        .unwrap();
        let columns = items(columns);
        assert!(!columns.is_empty(), "no columns: {row}");
        for column in &columns {
            if !actual.iter().any(|found| found == column) {
                problems.push(format!("{table}: column {column}"));
            }
        }
        for key in items(keys) {
            let mut names: Vec<_> = key.split(", ").collect();
            for name in &names {
                if !columns.iter().any(|c| c.split(' ').next() == Some(name)) {
                    problems.push(format!("{table}: key column {name} is not readable"));
                }
            }
            names.sort_unstable();
            // The unique constraints that PostgreSQL accepts as a target.
            let unique: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM pg_constraint c
                 WHERE conrelid=to_regclass($1) AND contype IN ('p','u') AND NOT condeferrable
                   AND (SELECT array_agg(attname::text ORDER BY attname::text COLLATE \"C\")
                        FROM pg_attribute WHERE attrelid=conrelid AND attnum=ANY(conkey))=$2)",
            )
            .bind(table)
            .bind(&names)
            .fetch_one(&mut db)
            .await
            .unwrap();
            if !unique {
                problems.push(format!("{table}: foreign key target {key}"));
            }
        }
    }
    assert!(tables > 0, "the page lists no tables");
    assert!(
        problems.is_empty(),
        "Stores rely on these. Restore them or plan a breaking release: {problems:#?}"
    );
    db.close().await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {db_name}"
    )))
    .execute(&mut admin)
    .await
    .unwrap();
}
