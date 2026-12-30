//! Content-addressed local filesystem media store with atomic writes and symlink rejection.
//!
//! # Trust boundary
//!
//! `std::fs` does not expose portable `openat` with `O_DIRECTORY | O_NOFOLLOW` without `unsafe`
//! or extra crates, so path-based checks in [`LocalMediaStore::get`] and
//! [`LocalMediaStore::delete`] have an inherent TOCTOU window against a hostile local principal
//! with concurrent write access to `root`. Always ensure `root`, `sha256`, and shard directories
//! are owned by and writable only by the trusted service account; symlink checks protect against
//! accidental or static misconfiguration, not untrusted concurrent local writers.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::token::{RetrievalScope, RetrievalToken, SigningKey};
use crate::validate::{MediaDigest, UploadPolicy, ValidatedMedia, sniff_media_type};
use crate::{Error, MediaStore, StoredObject};

const HASH_DIR_NAME: &str = "sha256";
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Local filesystem [`MediaStore`] storing blobs at `<root>/sha256/<hh>/<64-hex>`.
///
/// # Trust boundary
///
/// `root`, `sha256`, and shard directories must be owned by and writable only by the trusted
/// service account (not untrusted local principals). Because `std::fs` lacks portable `openat`
/// (`O_DIRECTORY | O_NOFOLLOW`), symlink checks guard against accidental or static
/// misconfiguration rather than a hostile principal with concurrent write access to `root`.
pub struct LocalMediaStore {
    root: PathBuf,
    canonical_root: PathBuf,
    policy: UploadPolicy,
}

impl fmt::Debug for LocalMediaStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalMediaStore")
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl LocalMediaStore {
    /// Initialize a local media store rooted at `root`, rejecting symlinked roots.
    pub fn new(root: PathBuf, policy: UploadPolicy) -> Result<Self, Error> {
        policy.validate()?;
        if root.as_os_str().is_empty() {
            return Err(Error::InvalidPath);
        }
        match fs::symlink_metadata(&root) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(Error::InvalidPath);
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                fs::create_dir_all(&root)
                    .map_err(|_| Error::Storage("failed to prepare media root".to_string()))?;
                let meta = fs::symlink_metadata(&root).map_err(|_| Error::InvalidPath)?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(Error::InvalidPath);
                }
            }
            Err(_) => return Err(Error::Storage("failed to inspect media root".to_string())),
        }
        let canonical_root = fs::canonicalize(&root).map_err(|_| Error::InvalidPath)?;
        Ok(Self {
            root,
            canonical_root,
            policy,
        })
    }

    fn verify_root(&self) -> Result<(), Error> {
        let meta = fs::symlink_metadata(&self.root).map_err(|_| Error::InvalidPath)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(Error::InvalidPath);
        }
        let canonical = fs::canonicalize(&self.root).map_err(|_| Error::InvalidPath)?;
        if canonical != self.canonical_root {
            return Err(Error::InvalidPath);
        }
        Ok(())
    }

    fn ensure_safe_subdir(&self, dir: &Path) -> Result<(), Error> {
        match fs::symlink_metadata(dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(Error::InvalidPath);
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                match fs::create_dir(dir) {
                    Ok(()) => {}
                    Err(create_err) if create_err.kind() == ErrorKind::AlreadyExists => {}
                    Err(_) => {
                        return Err(Error::Storage(
                            "failed to create media shard directory".to_string(),
                        ));
                    }
                }
                let meta = fs::symlink_metadata(dir).map_err(|_| Error::InvalidPath)?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(Error::InvalidPath);
                }
            }
            Err(_) => {
                return Err(Error::Storage(
                    "failed to inspect media shard directory".to_string(),
                ));
            }
        }
        let canonical = fs::canonicalize(dir).map_err(|_| Error::InvalidPath)?;
        if !canonical.starts_with(&self.canonical_root) {
            return Err(Error::InvalidPath);
        }
        Ok(())
    }

    fn inspect_existing_subdir(&self, dir: &Path) -> Result<bool, Error> {
        match fs::symlink_metadata(dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(Error::InvalidPath);
                }
                let canonical = fs::canonicalize(dir).map_err(|_| Error::InvalidPath)?;
                if !canonical.starts_with(&self.canonical_root) {
                    return Err(Error::InvalidPath);
                }
                Ok(true)
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
            Err(_) => Err(Error::Storage(
                "failed to inspect media shard directory".to_string(),
            )),
        }
    }

    fn object_paths(&self, digest: MediaDigest) -> (PathBuf, PathBuf, PathBuf, String) {
        let hex = digest.to_hex();
        let hash_dir = self.root.join(HASH_DIR_NAME);
        let shard_dir = hash_dir.join(&hex[..2]);
        let target = shard_dir.join(&hex);
        (hash_dir, shard_dir, target, hex)
    }

    fn read_bounded_same_inode(
        &self,
        path: &Path,
        lstat_meta: &fs::Metadata,
    ) -> Result<Vec<u8>, Error> {
        let file = File::open(path)
            .map_err(|_| Error::Storage("failed to open media object".to_string()))?;
        let opened_meta = file
            .metadata()
            .map_err(|_| Error::Storage("failed to inspect media object".to_string()))?;
        if !opened_meta.is_file() || !same_inode(lstat_meta, &opened_meta) {
            return Err(Error::InvalidPath);
        }
        if opened_meta.len() > self.policy.max_bytes as u64 {
            return Err(Error::TooLarge);
        }

        let limit = self.policy.max_bytes.saturating_add(1) as u64;
        let mut bytes = Vec::new();
        file.take(limit)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Storage("failed to read media object".to_string()))?;
        if bytes.is_empty() {
            return Err(Error::Empty);
        }
        if bytes.len() > self.policy.max_bytes {
            return Err(Error::TooLarge);
        }
        Ok(bytes)
    }

    fn check_existing_target(
        &self,
        target: &Path,
        digest: MediaDigest,
        media_type: crate::validate::MediaType,
    ) -> Result<Option<StoredObject>, Error> {
        match fs::symlink_metadata(target) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(Error::InvalidPath);
                }
                let bytes = match self.read_bounded_same_inode(target, &meta) {
                    Ok(bytes) => bytes,
                    Err(Error::Empty | Error::TooLarge) => return Err(Error::InvalidDigest),
                    Err(err) => return Err(err),
                };
                if MediaDigest::from_bytes(&bytes) != digest
                    || sniff_media_type(&bytes) != Some(media_type)
                {
                    return Err(Error::InvalidDigest);
                }
                Ok(Some(StoredObject {
                    digest,
                    media_type,
                    byte_len: bytes.len() as u64,
                    deduplicated: true,
                }))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(_) => Err(Error::Storage("failed to inspect media object".to_string())),
        }
    }

    fn inspect_existing_object(
        &self,
        digest: MediaDigest,
    ) -> Result<Option<(PathBuf, fs::Metadata)>, Error> {
        self.verify_root()?;
        let (hash_dir, shard_dir, target, _) = self.object_paths(digest);
        if !self.inspect_existing_subdir(&hash_dir)? || !self.inspect_existing_subdir(&shard_dir)? {
            return Ok(None);
        }
        match fs::symlink_metadata(&target) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(Error::InvalidPath);
                }
                Ok(Some((target, meta)))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(_) => Err(Error::Storage("failed to inspect media object".to_string())),
        }
    }

    fn write_temp_file(&self, shard_dir: &Path, hex: &str, bytes: &[u8]) -> Result<PathBuf, Error> {
        let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = shard_dir.join(format!(".tmp-{}-{id}-{hex}", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|_| Error::Storage("failed to create temporary media file".to_string()))?;
        if file.write_all(bytes).is_err() || file.sync_all().is_err() {
            drop(file);
            let _ = fs::remove_file(&tmp_path);
            return Err(Error::Storage("failed to write media object".to_string()));
        }
        Ok(tmp_path)
    }
}

impl MediaStore for LocalMediaStore {
    fn put(&self, media: &ValidatedMedia) -> Result<StoredObject, Error> {
        self.policy
            .check_media(media.media_type(), media.byte_len())?;
        self.verify_root()?;
        let (hash_dir, shard_dir, target, hex) = self.object_paths(media.digest());
        self.ensure_safe_subdir(&hash_dir)?;
        self.ensure_safe_subdir(&shard_dir)?;

        if let Some(existing) =
            self.check_existing_target(&target, media.digest(), media.media_type())?
        {
            return Ok(existing);
        }

        let tmp_path = self.write_temp_file(&shard_dir, &hex, media.bytes())?;
        // Use hard_link (atomic create-if-not-exists) so concurrent writers never replace an
        // already-committed inode while another caller verifies its digest and magic bytes.
        match fs::hard_link(&tmp_path, &target) {
            Ok(()) => {
                let _ = fs::remove_file(&tmp_path);
                Ok(StoredObject {
                    digest: media.digest(),
                    media_type: media.media_type(),
                    byte_len: media.byte_len() as u64,
                    deduplicated: false,
                })
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&tmp_path);
                self.check_existing_target(&target, media.digest(), media.media_type())?
                    .ok_or_else(|| {
                        Error::Storage("media object disappeared during commit".to_string())
                    })
            }
            Err(_) => {
                let _ = fs::remove_file(&tmp_path);
                Err(Error::Storage("failed to commit media object".to_string()))
            }
        }
    }

    fn get(
        &self,
        key: &SigningKey,
        store: u64,
        token: &RetrievalToken,
        expected_scope: &RetrievalScope,
        now_sec: i64,
    ) -> Result<Option<ValidatedMedia>, Error> {
        let digest = token.verify(key, store, expected_scope, now_sec)?;
        let Some((path, lstat_meta)) = self.inspect_existing_object(digest)? else {
            return Ok(None);
        };
        let bytes = self.read_bounded_same_inode(&path, &lstat_meta)?;
        let actual_digest = MediaDigest::from_bytes(&bytes);
        if actual_digest != digest {
            return Err(Error::InvalidDigest);
        }
        let media_type = sniff_media_type(&bytes).ok_or(Error::UnsupportedMediaType)?;
        if !self.policy.allowed_types.contains(&media_type) {
            return Err(Error::UnsupportedMediaType);
        }
        let filename = format!("{}.{}", digest.to_hex(), media_type.extension());
        Ok(Some(ValidatedMedia::from_verified_bytes(
            digest, media_type, filename, bytes,
        )))
    }

    fn exists(&self, digest: MediaDigest) -> Result<bool, Error> {
        Ok(self.inspect_existing_object(digest)?.is_some())
    }

    fn delete(&self, digest: MediaDigest) -> Result<bool, Error> {
        let Some((path, _)) = self.inspect_existing_object(digest)? else {
            return Ok(false);
        };
        fs::remove_file(&path)
            .map_err(|_| Error::Storage("failed to delete media object".to_string()))?;
        Ok(true)
    }
}

#[cfg(unix)]
fn same_inode(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_inode(_a: &fs::Metadata, _b: &fs::Metadata) -> bool {
    true
}
