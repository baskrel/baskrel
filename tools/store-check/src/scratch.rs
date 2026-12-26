//! Scratch directories for tests. Each is created by the test, privately, and
//! creation fails if anything is already there, so removal never reaches
//! contents which the test did not make.
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Scratch(PathBuf);

impl Scratch {
    pub fn at(path: PathBuf) -> std::io::Result<Self> {
        std::fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }

    /// A fresh directory in `base`. `/tmp` keeps a socket path short.
    pub fn new(base: impl AsRef<Path>, name: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path = base.as_ref().join(format!(
            "bk-{name}.{}.{unique}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        Self::at(path).expect("scratch directory")
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
