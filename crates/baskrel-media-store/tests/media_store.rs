use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use baskrel_media_store::{
    Error, LocalMediaStore, MediaDigest, MediaStore, MediaType, MemoryMediaStore, RetrievalScope,
    RetrievalToken, SigningKey, UploadPolicy, validate_upload,
};

static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "baskrel-media-store-{prefix}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn all_types_policy(max_bytes: usize) -> UploadPolicy {
    UploadPolicy {
        max_bytes,
        allowed_types: vec![
            MediaType::Png,
            MediaType::Jpeg,
            MediaType::Webp,
            MediaType::Gif,
            MediaType::Pdf,
        ],
    }
}

fn png_bytes() -> Vec<u8> {
    vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4]
}

fn jpeg_bytes() -> Vec<u8> {
    vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, b'J', b'F', b'I', b'F']
}

fn webp_bytes() -> Vec<u8> {
    let mut b = b"RIFF\x24\x00\x00\x00WEBPVP8 ".to_vec();
    b.extend_from_slice(&[0; 4]);
    b
}

fn gif_bytes() -> Vec<u8> {
    b"GIF89a\x01\x00\x01\x00\x00\x00\x00;".to_vec()
}

fn pdf_bytes() -> Vec<u8> {
    b"%PDF-1.7\n%synthetic\n%%EOF\n".to_vec()
}

fn signing_key(seed: u8) -> SigningKey {
    SigningKey::new(vec![seed; 32]).expect("32-byte signing key")
}

#[test]
fn detects_supported_magic_bytes_ignoring_extension() {
    let policy = all_types_policy(1024);

    let cases = [
        (png_bytes(), "photo.jpg", MediaType::Png, "image/png", "png"),
        (
            jpeg_bytes(),
            "photo.png",
            MediaType::Jpeg,
            "image/jpeg",
            "jpg",
        ),
        (
            webp_bytes(),
            "photo.pdf",
            MediaType::Webp,
            "image/webp",
            "webp",
        ),
        (gif_bytes(), "photo.bin", MediaType::Gif, "image/gif", "gif"),
        (
            pdf_bytes(),
            "invoice.gif",
            MediaType::Pdf,
            "application/pdf",
            "pdf",
        ),
    ];

    for (bytes, filename, expected_type, expected_mime, expected_ext) in cases {
        let expected_digest = MediaDigest::from_bytes(&bytes);
        let expected_len = bytes.len();
        let validated = validate_upload(&policy, filename, Some(expected_mime), bytes.clone())
            .expect("valid upload");
        assert_eq!(validated.media_type(), expected_type);
        assert_eq!(validated.media_type().mime_str(), expected_mime);
        assert_eq!(validated.media_type().extension(), expected_ext);
        assert_eq!(validated.digest(), expected_digest);
        assert_eq!(validated.byte_len(), expected_len);
        assert_eq!(validated.bytes(), bytes.as_slice());
        assert_eq!(validated.filename(), filename);
    }
}

#[test]
fn validated_media_debug_redacts_filename() {
    let policy = all_types_policy(1024);
    let bytes = png_bytes();
    let validated = validate_upload(
        &policy,
        "secret-client-invoice.png",
        Some("image/png"),
        bytes.clone(),
    )
    .expect("valid upload");
    let rendered = format!("{validated:?}");
    assert!(
        !rendered.contains("secret-client-invoice.png"),
        "filename leaked in {rendered}"
    );
    assert!(rendered.contains(&format!("{:?}", validated.digest())));
    assert!(rendered.contains("Png"));
    assert!(rendered.contains(&bytes.len().to_string()));
}

#[test]
fn accepts_gif87a_magic_bytes_and_mime_parameters() {
    let policy = all_types_policy(1024);
    let bytes = b"GIF87a\x01\x00\x01\x00;".to_vec();
    let validated = validate_upload(
        &policy,
        "anim.gif",
        Some("IMAGE/GIF; charset=binary"),
        bytes,
    )
    .expect("valid GIF87a");
    assert_eq!(validated.media_type(), MediaType::Gif);
}

#[test]
fn rejects_html_svg_and_arbitrary_bytes() {
    let policy = all_types_policy(1024);
    let rejected = [
        b"<html><script>alert(1)</script></html>".to_vec(),
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".to_vec(),
        b"<?xml version=\"1.0\"?><svg></svg>".to_vec(),
        b"RIFF\x10\x00\x00\x00WAVEfmt ".to_vec(),
        b"\x89PNG\x0D\x0A".to_vec(),
        vec![0x00, 0x01, 0x02, 0x03],
    ];

    for payload in rejected {
        assert_eq!(
            validate_upload(&policy, "upload.png", None, payload),
            Err(Error::UnsupportedMediaType)
        );
    }
}

#[test]
fn rejects_disallowed_type_under_policy() {
    let policy = UploadPolicy {
        max_bytes: 1024,
        allowed_types: vec![MediaType::Png],
    };
    assert_eq!(
        validate_upload(&policy, "doc.pdf", Some("application/pdf"), pdf_bytes()),
        Err(Error::UnsupportedMediaType)
    );
}

#[test]
fn rejects_mime_mismatch_when_client_claims_wrong_type() {
    let policy = all_types_policy(1024);
    assert_eq!(
        validate_upload(&policy, "fake.png", Some("image/png"), jpeg_bytes()),
        Err(Error::MimeMismatch)
    );
    assert_eq!(
        validate_upload(&policy, "fake.png", Some(""), png_bytes()),
        Err(Error::MimeMismatch)
    );
    assert_eq!(
        validate_upload(&policy, "fake.jpg", Some("image/jpg"), jpeg_bytes()),
        Err(Error::MimeMismatch)
    );
}

#[test]
fn rejects_invalid_policy_empty_and_oversized_uploads() {
    assert_eq!(
        validate_upload(
            &UploadPolicy {
                max_bytes: 0,
                allowed_types: vec![MediaType::Png],
            },
            "a.png",
            None,
            png_bytes()
        ),
        Err(Error::InvalidPolicy)
    );
    assert_eq!(
        validate_upload(
            &UploadPolicy {
                max_bytes: 1024,
                allowed_types: vec![],
            },
            "a.png",
            None,
            png_bytes()
        ),
        Err(Error::InvalidPolicy)
    );

    let policy = all_types_policy(12);
    assert_eq!(
        validate_upload(&policy, "empty.png", None, vec![]),
        Err(Error::Empty)
    );

    let mut oversized = png_bytes();
    oversized.push(0x99);
    assert_eq!(oversized.len(), 13);
    assert_eq!(
        validate_upload(&policy, "big.png", None, oversized),
        Err(Error::TooLarge)
    );
}

#[test]
fn rejects_unsafe_display_filenames() {
    let policy = all_types_policy(1024);
    let bad_names = [
        "",
        "   ",
        ".",
        "..",
        "../escape.png",
        "nested/file.png",
        "nested\\file.png",
        "bad\0name.png",
        "bad\nname.png",
        "bad\rname.png",
        "foo..bar.png",
        " leading.png",
        "trailing.png ",
    ];

    for name in bad_names {
        assert_eq!(
            validate_upload(&policy, name, Some("image/png"), png_bytes()),
            Err(Error::InvalidFilename),
            "expected InvalidFilename for {name:?}"
        );
    }
}

#[test]
fn digest_hex_roundtrip_and_strict_lowercase_validation() {
    let digest = MediaDigest::from_bytes(&png_bytes());
    let hex_str = digest.to_hex();
    assert_eq!(hex_str.len(), 64);
    assert_eq!(MediaDigest::from_hex(&hex_str).unwrap(), digest);
    assert_eq!(
        MediaDigest::from_hex(&hex_str.to_ascii_uppercase()),
        Err(Error::InvalidDigest)
    );
    assert_eq!(MediaDigest::from_hex("abcd"), Err(Error::InvalidDigest));
    assert_eq!(
        MediaDigest::from_hex(&"z".repeat(64)),
        Err(Error::InvalidDigest)
    );
}

#[test]
fn signing_key_requires_32_bytes_and_debug_is_redacted() {
    assert_eq!(
        SigningKey::new(vec![0u8; 31]).err(),
        Some(Error::InvalidPolicy)
    );
    let secret = b"0123456789abcdef0123456789abcdef".to_vec();
    let key = SigningKey::new(secret).expect("valid key");
    let key_debug = format!("{key:?}");
    assert!(!key_debug.contains("0123456789abcdef"));
    assert!(key_debug.contains("redacted"));

    let digest = MediaDigest::from_bytes(&png_bytes());
    let token = RetrievalToken::issue(
        &key,
        42,
        digest,
        RetrievalScope::OrderAttachment { order_id: 99 },
        1_700_000_600,
    );
    let token_debug = format!("{token:?}");
    assert!(!token_debug.contains(&digest.to_hex()));
    assert!(!token_debug.contains("99"));
    assert!(!token_debug.contains("1700000600"));
    assert!(token_debug.contains("redacted"));
}

#[test]
fn memory_store_deduplicates_and_enforces_token_checks() {
    let store = MemoryMediaStore::new();
    let policy = all_types_policy(1024);
    let media = validate_upload(&policy, "art.png", Some("image/png"), png_bytes()).unwrap();
    let key = signing_key(0x5A);
    let wrong_key = signing_key(0xA5);
    let scope = RetrievalScope::OrderAttachment { order_id: 7 };

    let first = store.put(&media).unwrap();
    assert!(!first.deduplicated);
    assert_eq!(first.digest, media.digest());
    assert_eq!(first.media_type, MediaType::Png);
    assert_eq!(first.byte_len, media.byte_len() as u64);

    let second = store.put(&media).unwrap();
    assert!(second.deduplicated);
    assert_eq!(second.digest, media.digest());
    assert!(store.exists(media.digest()).unwrap());

    let token = RetrievalToken::issue(&key, 10, media.digest(), scope, 1_000);
    let fetched = store
        .get(&key, 10, &token, &scope, 999)
        .unwrap()
        .expect("object exists");
    assert_eq!(fetched.bytes(), png_bytes().as_slice());
    let expected_filename = format!("{}.png", media.digest().to_hex());
    assert_eq!(fetched.filename(), expected_filename);
    assert_ne!(fetched.filename(), "art.png");

    // Uploader B deduplicating uploader A's bytes never learns uploader A's filename.
    let uploader_a = validate_upload(
        &policy,
        "secret-client-invoice.png",
        Some("image/png"),
        png_bytes(),
    )
    .unwrap();
    let uploader_b =
        validate_upload(&policy, "generic.png", Some("image/png"), png_bytes()).unwrap();
    store.delete(media.digest()).unwrap();
    assert!(!store.put(&uploader_a).unwrap().deduplicated);
    assert!(store.put(&uploader_b).unwrap().deduplicated);
    let fetched_b = store
        .get(&key, 10, &token, &scope, 999)
        .unwrap()
        .expect("object exists");
    assert_eq!(fetched_b.filename(), expected_filename);
    assert!(!fetched_b.filename().contains("secret-client-invoice"));

    // Debug output omits filenames and raw payload bytes.
    let store_debug = format!("{store:?}");
    assert!(store_debug.contains("object_count"));
    assert!(!store_debug.contains("secret-client-invoice"));
    assert!(!store_debug.contains("generic.png"));
    assert!(!store_debug.contains("137")); // 0x89 PNG magic byte in decimal debug output

    // Exact expiry boundary is expired.
    assert_eq!(
        store.get(&key, 10, &token, &scope, 1_000),
        Err(Error::ExpiredToken)
    );
    assert_eq!(
        store.get(&key, 10, &token, &scope, 1_001),
        Err(Error::ExpiredToken)
    );
    // Wrong signing key fails closed.
    assert_eq!(
        store.get(&wrong_key, 10, &token, &scope, 999),
        Err(Error::InvalidToken)
    );
    // Wrong store fails closed.
    assert_eq!(
        store.get(&key, 11, &token, &scope, 999),
        Err(Error::InvalidToken)
    );
    // Wrong scope fails closed (both catalog vs order and order id mismatch).
    assert_eq!(
        store.get(&key, 10, &token, &RetrievalScope::CatalogPublic, 999),
        Err(Error::ScopeMismatch)
    );
    assert_eq!(
        store.get(
            &key,
            10,
            &token,
            &RetrievalScope::OrderAttachment { order_id: 8 },
            999
        ),
        Err(Error::ScopeMismatch)
    );
    // Forged/tampered encoded token fails closed.
    let encoded = token.encode();
    let mut tampered = encoded.into_bytes();
    let last = tampered.len() - 1;
    tampered[last] = if tampered[last] == b'0' { b'1' } else { b'0' };
    let tampered_token = RetrievalToken::decode(std::str::from_utf8(&tampered).unwrap()).unwrap();
    assert_eq!(
        store.get(&key, 10, &tampered_token, &scope, 999),
        Err(Error::InvalidToken)
    );

    // Delete removes object; subsequent valid token lookup returns None.
    assert!(store.delete(media.digest()).unwrap());
    assert!(!store.delete(media.digest()).unwrap());
    assert!(!store.exists(media.digest()).unwrap());
    assert_eq!(store.get(&key, 10, &token, &scope, 999).unwrap(), None);
}

#[test]
fn local_store_persists_content_addressed_layout_and_verifies_integrity() {
    let dir = TempDir::new("local-ok");
    let policy = all_types_policy(1024);
    let store = LocalMediaStore::new(dir.path().clone(), policy.clone()).unwrap();
    let media = validate_upload(&policy, "doc.pdf", Some("application/pdf"), pdf_bytes()).unwrap();
    let hex = media.digest().to_hex();
    let key = signing_key(0x33);

    let first = store.put(&media).unwrap();
    assert!(!first.deduplicated);
    let expected_path = dir.path().join("sha256").join(&hex[..2]).join(&hex);
    assert!(expected_path.is_file());

    let second = store.put(&media).unwrap();
    assert!(second.deduplicated);
    assert!(store.exists(media.digest()).unwrap());

    let token = RetrievalToken::issue(&key, 1, media.digest(), RetrievalScope::CatalogPublic, 500);
    let got = store
        .get(&key, 1, &token, &RetrievalScope::CatalogPublic, 499)
        .unwrap()
        .expect("stored pdf");
    assert_eq!(got.bytes(), pdf_bytes().as_slice());
    assert_eq!(got.media_type(), MediaType::Pdf);
    assert_eq!(got.digest(), media.digest());

    // Tampered file on disk must fail digest check on both get and deduplicating put without leaking root path.
    fs::write(&expected_path, png_bytes()).unwrap();
    let store_debug = format!("{store:?}");
    assert!(!store_debug.contains(&dir.path().display().to_string()));
    let err = store.put(&media).unwrap_err();
    assert_eq!(err, Error::InvalidDigest);
    assert!(!err.to_string().contains(&dir.path().display().to_string()));
    let err = store
        .get(&key, 1, &token, &RetrievalScope::CatalogPublic, 499)
        .unwrap_err();
    assert_eq!(err, Error::InvalidDigest);
    assert!(!err.to_string().contains(&dir.path().display().to_string()));

    // Empty corrupted file on disk must also fail put with InvalidDigest.
    fs::write(&expected_path, b"").unwrap();
    assert_eq!(store.put(&media).unwrap_err(), Error::InvalidDigest);

    assert!(store.delete(media.digest()).unwrap());
    assert!(!store.delete(media.digest()).unwrap());
    assert!(!store.exists(media.digest()).unwrap());
}

#[test]
fn local_store_enforces_policy_on_put() {
    let dir = TempDir::new("local-policy");
    let wide = all_types_policy(1024);
    let size_limited = LocalMediaStore::new(
        dir.path().join("size"),
        UploadPolicy {
            max_bytes: 10,
            allowed_types: vec![MediaType::Png],
        },
    )
    .unwrap();
    let type_limited = LocalMediaStore::new(
        dir.path().join("type"),
        UploadPolicy {
            max_bytes: 1024,
            allowed_types: vec![MediaType::Png],
        },
    )
    .unwrap();
    let png = validate_upload(&wide, "big.png", None, png_bytes()).unwrap();
    let pdf = validate_upload(&wide, "doc.pdf", None, pdf_bytes()).unwrap();
    assert_eq!(size_limited.put(&png), Err(Error::TooLarge));
    assert_eq!(type_limited.put(&pdf), Err(Error::UnsupportedMediaType));
}

#[cfg(unix)]
#[test]
fn local_store_rejects_symlinks_and_never_leaks_root_path() {
    let root_dir = TempDir::new("symlink-root");
    let outside_dir = TempDir::new("symlink-outside");
    let root_str = root_dir.path().display().to_string();
    let policy = all_types_policy(1024);
    let media = validate_upload(&policy, "art.png", Some("image/png"), png_bytes()).unwrap();
    let hex = media.digest().to_hex();
    let key = signing_key(0x77);
    let token = RetrievalToken::issue(&key, 1, media.digest(), RetrievalScope::CatalogPublic, 500);

    // 1. Symlinked target file.
    let store = LocalMediaStore::new(root_dir.path().clone(), policy.clone()).unwrap();
    let shard = root_dir.path().join("sha256").join(&hex[..2]);
    fs::create_dir_all(&shard).unwrap();
    let outside_file = outside_dir.path().join("secret.png");
    fs::write(&outside_file, png_bytes()).unwrap();
    symlink(&outside_file, shard.join(&hex)).unwrap();

    for err in [
        store.put(&media).unwrap_err(),
        store
            .get(&key, 1, &token, &RetrievalScope::CatalogPublic, 100)
            .unwrap_err(),
        store.exists(media.digest()).unwrap_err(),
        store.delete(media.digest()).unwrap_err(),
    ] {
        assert_eq!(err, Error::InvalidPath);
        assert!(!err.to_string().contains(&root_str));
    }

    // 2. Symlinked parent directory (`sha256/<hh>`).
    fs::remove_dir_all(&shard).unwrap();
    symlink(outside_dir.path(), &shard).unwrap();
    let err = store.put(&media).unwrap_err();
    assert_eq!(err, Error::InvalidPath);
    assert!(!err.to_string().contains(&root_str));

    // 3. Symlinked `root` directory itself.
    let link_root = outside_dir.path().join("linked-root");
    symlink(root_dir.path(), &link_root).unwrap();
    let err = LocalMediaStore::new(link_root.clone(), policy).unwrap_err();
    assert_eq!(err, Error::InvalidPath);
    assert!(!err.to_string().contains(&link_root.display().to_string()));
}

#[test]
fn local_store_handles_concurrent_put_on_fresh_root() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let policy = all_types_policy(1024);
    let media =
        Arc::new(validate_upload(&policy, "art.png", Some("image/png"), png_bytes()).unwrap());
    let thread_count = 8;

    for round in 0..32 {
        let dir = TempDir::new(&format!("concurrent-{round}"));
        let store = Arc::new(LocalMediaStore::new(dir.path().clone(), policy.clone()).unwrap());
        let barrier = Arc::new(Barrier::new(thread_count));
        let handles: Vec<_> = (0..thread_count)
            .map(|_| {
                let store = Arc::clone(&store);
                let media = Arc::clone(&media);
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    store.put(&media)
                })
            })
            .collect();

        let mut stored_count = 0usize;
        for handle in handles {
            let result = handle
                .join()
                .expect("thread finished")
                .expect("put succeeded");
            assert_eq!(result.digest, media.digest());
            if !result.deduplicated {
                stored_count += 1;
            }
        }
        assert!(stored_count >= 1);
        assert!(store.exists(media.digest()).unwrap());
    }
}
