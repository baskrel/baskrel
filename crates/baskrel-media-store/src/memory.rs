//! In-memory deterministic content-addressed media store for tests and disposable demos.

use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::token::{RetrievalScope, RetrievalToken, SigningKey};
use crate::validate::{MediaDigest, MediaType, ValidatedMedia};
use crate::{Error, MediaStore, StoredObject};

#[derive(Debug, Clone)]
struct StoredEntry {
    media_type: MediaType,
    filename: String,
    bytes: Vec<u8>,
}

/// Deterministic `BTreeMap`-backed [`MediaStore`] guarded by a [`Mutex`].
#[derive(Debug, Default)]
pub struct MemoryMediaStore {
    objects: Mutex<BTreeMap<MediaDigest, StoredEntry>>,
}

impl MemoryMediaStore {
    /// Create an empty in-memory media store.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock_objects(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, BTreeMap<MediaDigest, StoredEntry>>, Error> {
        self.objects
            .lock()
            .map_err(|_| Error::Storage("media store lock poisoned".to_string()))
    }
}

impl MediaStore for MemoryMediaStore {
    fn put(&self, media: &ValidatedMedia) -> Result<StoredObject, Error> {
        let mut map = self.lock_objects()?;
        let digest = media.digest();
        if let Some(existing) = map.get(&digest) {
            return Ok(StoredObject {
                digest,
                media_type: existing.media_type,
                byte_len: existing.bytes.len() as u64,
                deduplicated: true,
            });
        }
        let byte_len = media.byte_len() as u64;
        map.insert(
            digest,
            StoredEntry {
                media_type: media.media_type(),
                filename: media.filename().to_string(),
                bytes: media.bytes().to_vec(),
            },
        );
        Ok(StoredObject {
            digest,
            media_type: media.media_type(),
            byte_len,
            deduplicated: false,
        })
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
        let map = self.lock_objects()?;
        Ok(map.get(&digest).map(|entry| {
            ValidatedMedia::from_verified_bytes(
                digest,
                entry.media_type,
                entry.filename.clone(),
                entry.bytes.clone(),
            )
        }))
    }

    fn exists(&self, digest: MediaDigest) -> Result<bool, Error> {
        Ok(self.lock_objects()?.contains_key(&digest))
    }

    fn delete(&self, digest: MediaDigest) -> Result<bool, Error> {
        Ok(self.lock_objects()?.remove(&digest).is_some())
    }
}
