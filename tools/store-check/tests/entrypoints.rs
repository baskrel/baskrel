//! No entrypoint may carry a caller's database settings towards a database.
//! These need no PostgreSQL: they stop before one is used.
#![cfg(unix)]
use std::os::unix::{fs::PermissionsExt, net::UnixListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const AMBIENT: [&str; 8] = [
    "PGHOSTADDR",
    "PGHOST",
    "PGSERVICE",
    "PGOPTIONS",
    "DATABASE_URL",
    "BASKREL_TEST_DATABASE_URL",
    "GIT_DIR",
    "CARGO_TARGET_DIR",
];

fn scratch(name: &str) -> PathBuf {
    let path =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// Stand-ins which record the environment each helper would have received.
fn helpers(directory: &Path) {
    for name in ["git", "initdb", "pg_ctl", "pg_config"] {
        let path = directory.join(name);
        let script = format!(
            "#!/bin/sh\n/usr/bin/env >>'{}'\nexit 1\n",
            directory.join("seen").display()
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn check_store(helper_directory: &Path, arguments: &[&str]) -> Output {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/check-store.sh");
    let path = std::env::var("PATH").unwrap();
    Command::new("bash")
        .arg(script)
        .args(arguments)
        .env("PATH", format!("{}:{path}", helper_directory.display()))
        .envs(AMBIENT.map(|name| (name, "/nowhere/live")))
        .output()
        .unwrap()
}

#[test]
fn no_argument_skips_the_environment_scrub() {
    for (label, arguments) in [
        ("plain", &["HEAD", "HEAD"][..]),
        ("sentinel", &["--clean-env", "HEAD", "HEAD"]),
    ] {
        let directory = scratch(label);
        helpers(&directory);
        let output = check_store(&directory, arguments);
        assert_eq!(output.status.code(), Some(2), "{label}");
        let seen = std::fs::read_to_string(directory.join("seen")).unwrap_or_default();
        // The retired sentinel is now an unknown option which runs nothing.
        assert_eq!(seen.is_empty(), label == "sentinel", "{label}");
        for name in AMBIENT {
            assert!(!seen.contains(&format!("{name}=")), "{label} leaked {name}");
        }
    }
}

#[test]
fn a_probe_run_directly_never_contacts_another_database() {
    // Short enough for a socket path, and a server a careless probe could reach.
    let live = PathBuf::from(format!("/tmp/bk-live.{}", std::process::id()));
    let private = PathBuf::from(format!("/tmp/baskrel-check.test{}", std::process::id()));
    // A private directory whose socket is a link to the other server, and one
    // which others can enter.
    let linked = PathBuf::from(format!("/tmp/baskrel-check.link{}", std::process::id()));
    let open = PathBuf::from(format!("/tmp/baskrel-check.open{}", std::process::id()));
    for (directory, mode) in [
        (&live, 0o700),
        (&private, 0o700),
        (&linked, 0o700),
        (&open, 0o755),
    ] {
        std::fs::create_dir_all(directory.join("data")).unwrap();
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    std::os::unix::fs::symlink(live.join(".s.PGSQL.5432"), linked.join(".s.PGSQL.5432")).unwrap();
    let listeners = [&live, &private, &open].map(|directory| {
        let listener = UnixListener::bind(directory.join(".s.PGSQL.5432")).unwrap();
        listener.set_nonblocking(true).unwrap();
        listener
    });
    let probe = |socket: &Path, setting: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_baskrel-store-probe"));
        let case = Path::new(env!("CARGO_MANIFEST_DIR")).join("cases/counter-shop.json");
        command
            .env_clear()
            .arg("seed")
            .arg(socket)
            .arg("upgrade")
            .arg(case);
        if let Some(name) = setting {
            command.env(name, "/nowhere/live");
        }
        let mut child = command.spawn().unwrap();
        // A probe which did connect would wait for an answer for ever.
        for _ in 0..100 {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let status = child.try_wait().unwrap();
        let _ = child.kill();
        let _ = child.wait();
        status.and_then(|s| s.code())
    };
    let refused = [
        probe(&live, None),
        probe(&private, Some("PGHOSTADDR")),
        probe(&private, Some("PGOPTIONS")),
        probe(&linked, None),
        probe(&open, None),
    ];
    let contacted = listeners.map(|listener| listener.accept().is_ok());
    for directory in [live, private, linked, open] {
        std::fs::remove_dir_all(directory).unwrap();
    }
    assert_eq!(refused, [Some(2); 5]);
    assert_eq!(contacted, [false; 3]);
}

fn succeeds(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{command:?}: {output:?}");
}

#[test]
fn expectations_are_refused_when_the_release_rules_are_broken() {
    let directory = scratch("rules");
    // Only found, never run: the notes are refused before a cluster is needed.
    helpers(&directory);
    std::fs::remove_file(directory.join("git")).unwrap();
    let repo = directory.join("repo");
    let migrations = repo.join("crates/demo/migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    let git = |arguments: &[&str]| {
        succeeds(
            Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args([
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@baskrel.invalid",
                ])
                .args(["-c", "commit.gpgsign=false"])
                .args(arguments),
        );
    };
    git(&["init", "--quiet"]);
    std::fs::write(repo.join("Cargo.toml"), "version = \"0.1.0\"\n").unwrap();
    for sql in ["SELECT 1;", "SELECT 2;"] {
        std::fs::write(migrations.join("0001_a.sql"), sql).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "--quiet", "-m", "test: step"]);
    }
    let expected = directory.join("expected.json");
    std::fs::write(&expected, "{}").unwrap();
    let output = check_store(
        &directory,
        &[
            "--repo",
            repo.to_str().unwrap(),
            "--expected",
            expected.to_str().unwrap(),
            "HEAD~1",
            "HEAD",
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("already shared"), "{stderr}");
    assert!(stderr.contains("break the release rules"), "{stderr}");
}

/// A real server which looks right from outside but holds someone's things.
#[test]
#[ignore = "needs PostgreSQL server tools; run through scripts/check-postgres.sh"]
fn a_probe_writes_only_to_a_cluster_holding_nothing_but_its_own() {
    let cluster = PathBuf::from(format!("/tmp/baskrel-check.real{}", std::process::id()));
    std::fs::create_dir(&cluster).unwrap();
    std::fs::set_permissions(&cluster, std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = cluster.join("data");
    succeeds(
        Command::new("initdb")
            .args([
                "-U",
                "postgres",
                "--no-locale",
                "-E",
                "UTF8",
                "--auth=trust",
                "-D",
            ])
            .arg(&data),
    );
    let control = |arguments: &[&str]| {
        let mut command = Command::new("pg_ctl");
        command.arg("-D").arg(&data).arg("-w").args(arguments);
        // The server keeps these open, so they must not be pipes to this test.
        command.stdout(Stdio::null()).stderr(Stdio::null());
        command.status().unwrap().success()
    };
    let options = format!("-k {} -h '' -p 5432", cluster.display());
    let log = cluster.join("server.log");
    assert!(control(&[
        "-l",
        log.to_str().unwrap(),
        "-o",
        &options,
        "start"
    ]));
    let sql = |database: &str, statement: &str| {
        succeeds(
            Command::new("psql")
                .args([
                    "-X",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "-U",
                    "postgres",
                    "-p",
                    "5432",
                ])
                .arg("-h")
                .arg(&cluster)
                .args(["-d", database, "-c", statement]),
        );
    };
    let case = Path::new(env!("CARGO_MANIFEST_DIR")).join("cases/counter-shop.json");
    let probe = |mode: &str, database: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_baskrel-store-probe"))
            .env_clear()
            .args([mode.as_ref(), cluster.as_os_str(), database.as_ref()])
            .arg(&case)
            .output()
            .unwrap();
        output.status.code()
    };
    let mut results = Vec::new();
    for (make, undo) in [
        ("CREATE DATABASE theirs", "DROP DATABASE theirs"),
        ("CREATE ROLE theirs", "DROP ROLE theirs"),
        ("CREATE TABLE theirs(id int)", "DROP TABLE theirs"),
    ] {
        sql("postgres", make);
        results.push(probe("init", "upgrade"));
        sql("postgres", undo);
    }
    // An existing database which `init` did not create.
    sql("postgres", "CREATE DATABASE upgrade");
    results.push(probe("seed", "upgrade"));
    results.push(probe("read", "upgrade"));
    sql("postgres", "DROP DATABASE upgrade");
    results.push(probe("init", "upgrade"));
    sql("upgrade", "CREATE TABLE theirs(id int)");
    results.push(probe("seed", "upgrade"));
    sql("upgrade", "DROP TABLE theirs");
    results.push(probe("seed", "upgrade"));
    results.push(probe("read", "upgrade"));
    let stopped = control(&["-m", "fast", "stop"]);
    std::fs::remove_dir_all(&cluster).unwrap();
    assert!(stopped);
    let (refused, ran) = (Some(2), Some(0));
    assert_eq!(
        results,
        [
            refused, refused, refused, refused, refused, ran, refused, ran, ran
        ]
    );
}
