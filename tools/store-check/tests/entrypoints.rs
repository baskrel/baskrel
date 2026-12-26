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
    for name in ["git", "initdb", "postgres", "pg_ctl", "pg_config"] {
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

fn probe(arguments: &[&std::ffi::OsStr], settings: &[(&str, &Path)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_baskrel-store-probe"));
    command.env_clear().args(arguments);
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command.envs(settings.iter().copied()).output().unwrap()
}

fn case_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("cases/counter-shop.json")
}

#[test]
fn no_probe_argument_names_a_server() {
    // A server a careless probe could reach, named every way an older one took.
    let live = PathBuf::from(format!("/tmp/baskrel-check.live{}", std::process::id()));
    std::fs::create_dir_all(&live).unwrap();
    let listener = UnixListener::bind(live.join(".s.PGSQL.5432")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let kept = live.join("kept");
    std::fs::write(&kept, "user data").unwrap();
    let case = case_file();
    let url = format!(
        "postgresql://postgres@localhost/postgres?host={}",
        live.display()
    );
    let refused = [
        vec![
            "seed".as_ref(),
            live.as_os_str(),
            "upgrade".as_ref(),
            case.as_os_str(),
        ],
        vec![
            "read".as_ref(),
            live.as_os_str(),
            "upgrade".as_ref(),
            case.as_os_str(),
        ],
        vec!["new".as_ref(), live.as_os_str(), case.as_os_str()],
        vec!["new".as_ref(), url.as_ref(), case.as_os_str()],
        // `old` writes its dump only to a file which does not exist yet.
        vec!["old".as_ref(), kept.as_os_str(), case.as_os_str()],
    ]
    .map(|arguments| probe(&arguments, &[]).status.code());
    let contacted = listener.accept().is_ok();
    let left = std::fs::read_to_string(&kept).unwrap();
    std::fs::remove_dir_all(&live).unwrap();
    assert_eq!(refused, [Some(2); 5]);
    assert!(!contacted);
    assert_eq!(left, "user data");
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

/// The case which outward signs cannot settle: a private local server, in a
/// directory named like ours, holding someone's data.
#[test]
#[ignore = "needs PostgreSQL server tools; run through scripts/check-postgres.sh"]
fn a_probe_leaves_an_existing_private_cluster_untouched() {
    let theirs = PathBuf::from(format!("/tmp/baskrel-check.theirs{}", std::process::id()));
    std::fs::create_dir(&theirs).unwrap();
    std::fs::set_permissions(&theirs, std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = theirs.join("data");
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
    let options = format!(
        "-k {} -h '' -p 5432 -c log_connections=on",
        theirs.display()
    );
    let log = theirs.join("server.log");
    assert!(control(&[
        "-l",
        log.to_str().unwrap(),
        "-o",
        &options,
        "start"
    ]));
    let sql = |statement: &str| {
        let output = Command::new("psql")
            .args(["-X", "-A", "-t", "-v", "ON_ERROR_STOP=1", "-U", "postgres"])
            .args(["-p", "5432", "-d", "postgres", "-c", statement, "-h"])
            .arg(&theirs)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    sql("CREATE TABLE receipts(total int); INSERT INTO receipts VALUES (1173)");
    let state = "SELECT total, (SELECT count(*) FROM pg_database),
        (SELECT count(*) FROM pg_namespace) FROM receipts";
    let before = sql(state);
    let connections = || {
        let log = std::fs::read_to_string(&log).unwrap();
        log.matches("connection received").count()
    };
    let connected = connections();
    // Every setting which could aim a PostgreSQL client at that server.
    let url = PathBuf::from(format!(
        "postgresql://postgres@localhost/postgres?host={}",
        theirs.display()
    ));
    let settings = [
        ("HOME", theirs.as_path()),
        ("DATABASE_URL", url.as_path()),
        ("BASKREL_TEST_DATABASE_URL", url.as_path()),
    ];
    let scratch = scratch("theirs");
    let dump = scratch.join("store.dump");
    let case = case_file();
    let run = |mode: &str, extra: Option<(&str, &Path)>| {
        let mut all = settings.to_vec();
        all.extend(extra);
        probe(&[mode.as_ref(), dump.as_os_str(), case.as_os_str()], &all)
    };
    let pg: Vec<_> = ["PGHOST", "PGHOSTADDR", "PGDATA", "PGSERVICE", "PGOPTIONS"]
        .map(|name| run("old", Some((name, &theirs))).status.code())
        .into();
    let runs = [run("old", None), run("new", None)];
    let untouched = (sql(state), connections());
    let stopped = control(&["-m", "fast", "stop"]);
    std::fs::remove_dir_all(&theirs).unwrap();
    assert!(stopped);
    assert_eq!(pg, [Some(2); 5]);
    for output in &runs {
        assert!(output.status.success(), "{output:?}");
    }
    // Only the two `sql(state)` calls since the count was taken connected.
    assert_eq!(untouched, (before, connected + 1));
}
