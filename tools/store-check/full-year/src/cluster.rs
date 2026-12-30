//! Private ephemeral PostgreSQL cluster and schema migrations for full-year replay.
use crate::{Outcome, text};
use sqlx::{
    Connection, PgConnection, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::fs::File;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const SEARCH_EXT_SCHEMA: &str = "baskrel_search_ext";

/// A cluster created and owned exclusively by this process.
pub struct Cluster {
    directory: PathBuf,
    server: Option<Child>,
}

fn tool(name: &str, home: &Path) -> Process {
    let mut command = Process::new(name);
    command.env_clear().env("HOME", home).env("LC_ALL", "C");
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
}

fn complete(command: &mut Process) -> Outcome<()> {
    let output = command.output().map_err(|e| format!("{command:?}: {e}"))?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        return Err(format!("{:?}: {said}", command.get_program()));
    }
    Ok(())
}

fn validate_db_name(name: &str) -> Outcome<()> {
    let mut bytes = name.bytes();
    let valid_first = bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_');
    let valid_rest = bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if valid_first && valid_rest {
        Ok(())
    } else {
        Err(format!("invalid database name: {name}"))
    }
}

fn reject_pg_env_vars<I, K, V>(vars: I) -> Outcome<()>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<std::ffi::OsStr>,
{
    let mut offending: Vec<String> = vars
        .into_iter()
        .filter_map(|(name, _)| {
            let text = name.as_ref().to_string_lossy();
            text.starts_with("PG").then(|| text.into_owned())
        })
        .collect();
    if offending.is_empty() {
        Ok(())
    } else {
        offending.sort();
        Err(format!(
            "refusing to start cluster with inherited PG* env vars: {}",
            offending.join(", ")
        ))
    }
}

impl Cluster {
    pub async fn start() -> Outcome<Self> {
        reject_pg_env_vars(std::env::vars_os())?;
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(text)?
            .as_nanos();
        // `/tmp` keeps the Unix socket path under platform length limits.
        let directory = PathBuf::from(format!(
            "/tmp/baskrel-fy.{}.{unique}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .map_err(text)?;
        let mut cluster = Self {
            directory,
            server: None,
        };
        let data = cluster.directory.join("data");
        complete(
            tool("initdb", &cluster.directory)
                .arg("-D")
                .arg(&data)
                .args(["-U", "postgres", "--no-locale", "-E", "UTF8"])
                .args(["--auth-local=trust", "--auth-host=reject"]),
        )?;
        let log = cluster.directory.join("server.log");
        let out = File::create(&log).map_err(text)?;
        let server = tool("postgres", &cluster.directory)
            .arg("-D")
            .arg(&data)
            .arg("-k")
            .arg(&cluster.directory)
            .args([
                "-h",
                "",
                "-p",
                "5432",
                "-c",
                "fsync=off",
                "-c",
                "synchronous_commit=off",
                "-c",
                "full_page_writes=off",
                "-c",
                "max_connections=200",
            ])
            .stdin(Stdio::null())
            .stdout(out.try_clone().map_err(text)?)
            .stderr(out)
            .spawn()
            .map_err(|e| format!("postgres: {e}"))?;
        let server = cluster.server.insert(server);
        for _ in 0..600 {
            let lock = std::fs::read_to_string(data.join("postmaster.pid")).unwrap_or_default();
            let lines: Vec<_> = lock.lines().map(str::trim).collect();
            if lines.first() == Some(&server.id().to_string().as_str())
                && lines.get(7) == Some(&"ready")
            {
                return Ok(cluster);
            }
            if server.try_wait().map_err(text)?.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let said = std::fs::read_to_string(log).unwrap_or_default();
        Err(format!("our PostgreSQL server did not start: {said}"))
    }

    fn client(&self, name: &str) -> Process {
        let mut command = tool(name, &self.directory);
        command.arg("-h").arg(&self.directory).args([
            "-p",
            "5432",
            "-U",
            "postgres",
            "--no-password",
        ]);
        command
    }

    fn connect_options(&self, database: &str) -> PgConnectOptions {
        PgConnectOptions::new_without_pgpass()
            .socket(&self.directory)
            .port(5432)
            .username("postgres")
            .database(database)
    }

    async fn connect(&self, database: &str) -> Outcome<PgConnection> {
        PgConnection::connect_with(&self.connect_options(database))
            .await
            .map_err(text)
    }

    pub async fn database(&self, create_sql: &'static str, name: &str) -> Outcome<PgConnection> {
        validate_db_name(name)?;
        let mut admin = self.connect("postgres").await?;
        sqlx::raw_sql(create_sql)
            .execute(&mut admin)
            .await
            .map_err(text)?;
        self.connect(name).await
    }

    pub async fn pool(&self, name: &str) -> Outcome<PgPool> {
        validate_db_name(name)?;
        PgPoolOptions::new()
            .max_connections(16)
            .connect_with(self.connect_options(name))
            .await
            .map_err(text)
    }

    pub fn dump_to(&self, db_name: &str, file: File) -> Outcome<()> {
        validate_db_name(db_name)?;
        let mut command = self.client("pg_dump");
        command.args(["-Fc", db_name]).stdout(file);
        let output = command.output().map_err(|e| format!("pg_dump: {e}"))?;
        if !output.status.success() {
            let said = String::from_utf8_lossy(&output.stderr);
            return Err(format!("pg_dump failed: {said}"));
        }
        Ok(())
    }

    pub fn restore_from(&self, db_name: &str, file: File) -> Outcome<()> {
        validate_db_name(db_name)?;
        let mut command = self.client("pg_restore");
        command
            .arg("--exit-on-error")
            .arg(format!("--dbname={db_name}"))
            .stdin(file);
        complete(&mut command)
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        if let Some(mut server) = self.server.take()
            && matches!(server.try_wait(), Ok(None))
        {
            let stopped = complete(
                tool("pg_ctl", &self.directory)
                    .arg("-D")
                    .arg(self.directory.join("data"))
                    .args(["-m", "immediate", "-w", "stop"]),
            );
            if stopped.is_err() {
                let _ = server.kill();
            }
            let _ = server.wait();
        }
        if let Err(error) = std::fs::remove_dir_all(&self.directory) {
            eprintln!(
                "full-year: remove {} by hand: {error}",
                self.directory.display()
            );
        }
    }
}

/// Apply migrations for every adopted PostgreSQL crate in dependency-safe order,
/// including `unaccent` and `pg_trgm` in [`SEARCH_EXT_SCHEMA`].
pub async fn migrate_all(db: &mut PgConnection, pool: &PgPool) -> Outcome<()> {
    baskrel_sequences_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_mail_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_tax_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_inventory_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_payments_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_orders_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_coupons_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_catalog_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_customer_postgres::migrate(pool)
        .await
        .map_err(text)?;
    baskrel_customer_accounts_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_companies_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_access_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_passkeys_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_carts_postgres::migrate(pool).await.map_err(text)?;
    baskrel_evidence_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_forms_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_gift_cards_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_marketing_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_pos_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_reports_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_search_postgres::install_extensions(&mut *db, SEARCH_EXT_SCHEMA)
        .await
        .map_err(text)?;
    baskrel_search_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_seo_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    baskrel_templates_postgres::migrate(&mut *db)
        .await
        .map_err(text)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_inherited_pg_env_vars() {
        reject_pg_env_vars([("PATH", "/bin"), ("HOME", "/tmp"), ("APP_PGHOST", "x")]).unwrap();
        let err = reject_pg_env_vars([
            ("PATH", "/bin"),
            ("PGHOST", "127.0.0.1"),
            ("PGDATABASE", "prod"),
            ("APP_PGPORT", "5432"),
        ])
        .unwrap_err();
        assert!(err.contains("PGDATABASE, PGHOST"), "{err}");
        assert!(!err.contains("APP_PGPORT"), "{err}");
        assert!(!err.contains("PATH"), "{err}");
    }

    #[tokio::test]
    #[ignore = "needs PostgreSQL server tools; run through scripts/check-postgres.sh"]
    async fn starts_cluster_migrates_all_schemas_and_round_trips_dump() {
        let cluster = Cluster::start().await.unwrap();
        assert!(
            cluster
                .directory
                .to_string_lossy()
                .starts_with("/tmp/baskrel-fy."),
            "{}",
            cluster.directory.display()
        );
        let mut db = cluster
            .database("CREATE DATABASE replay", "replay")
            .await
            .unwrap();
        let pool = cluster.pool("replay").await.unwrap();

        migrate_all(&mut db, &pool).await.unwrap();

        let ext_schemas: Vec<(String, String)> = sqlx::query_as(
            "SELECT e.extname, n.nspname
             FROM pg_extension e
             JOIN pg_namespace n ON n.oid = e.extnamespace
             WHERE e.extname IN ('unaccent', 'pg_trgm')
             ORDER BY e.extname",
        )
        .fetch_all(&mut db)
        .await
        .unwrap();
        assert_eq!(
            ext_schemas,
            vec![
                ("pg_trgm".into(), SEARCH_EXT_SCHEMA.into()),
                ("unaccent".into(), SEARCH_EXT_SCHEMA.into()),
            ]
        );

        let migration_tables: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_tables
             WHERE schemaname = 'public'
               AND tablename LIKE '_baskrel_%_migrations'",
        )
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(migration_tables, 23);

        let dump_path = cluster.directory.join("replay.dump");
        cluster
            .dump_to("replay", File::create_new(&dump_path).unwrap())
            .unwrap();
        let mut restored = cluster
            .database("CREATE DATABASE restored", "restored")
            .await
            .unwrap();
        cluster
            .restore_from("restored", File::open(&dump_path).unwrap())
            .unwrap();
        let restored_pool = cluster.pool("restored").await.unwrap();
        migrate_all(&mut restored, &restored_pool).await.unwrap();
    }
}
