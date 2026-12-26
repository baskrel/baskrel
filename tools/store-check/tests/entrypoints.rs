//! No entrypoint may carry a caller's database settings towards a database.
//! These need no PostgreSQL: they stop before one is used.
#![cfg(unix)]
use std::os::unix::{fs::PermissionsExt, net::UnixListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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
    for directory in [&live, &private] {
        std::fs::create_dir_all(directory).unwrap();
    }
    let listeners = [&live, &private].map(|directory| {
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
    ];
    let contacted = listeners.map(|listener| listener.accept().is_ok());
    for directory in [live, private] {
        std::fs::remove_dir_all(directory).unwrap();
    }
    assert_eq!(refused, [Some(2); 3]);
    assert_eq!(contacted, [false, false]);
}
