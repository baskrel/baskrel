# Store a product photo or private order file

Use `baskrel-media-store` in a **custom Core integration** to validate and store uploaded bytes. Keep product images public only after approval and make customer artwork available only to authorized order readers. The **starter Storefront** serves [registered illustrations](../theme.md). Its local SVGs are outside the upload policy.

## Choose an upload policy

Set a request limit at the upload endpoint before buffering the body. Set a positive `max_bytes` and a nonempty `allowed_types` list in `UploadPolicy`. A catalogue might allow PNG, JPEG and WebP up to 2 MiB. A printing option could accept only PDF. Core recognizes PNG, JPEG, WebP, GIF and PDF signatures. SVG and HTML uploads fail even when renamed.

Here is a complete function for the image policy. The caller authorizes the upload and passes an already bounded byte vector and an initialized memory or local backend. For durable [cleanup tracking](media-cleanup.md#trace-one-file), record the validated digest and storage location between validation and `put`.

```rust
use baskrel_media_store::{
    Error, MediaStore, MediaType, StoredObject, UploadPolicy, validate_upload,
};

pub fn save_photo(
    store: &impl MediaStore,
    name: &str,
    mime: Option<&str>,
    bytes: Vec<u8>,
) -> Result<StoredObject, Error> {
    let policy = UploadPolicy {
        max_bytes: 2 * 1024 * 1024,
        allowed_types: vec![MediaType::Png, MediaType::Jpeg, MediaType::Webp],
    };
    let photo = validate_upload(&policy, name, mime, bytes)?;
    store.put(&photo)
}
```

Use a nonempty display filename such as `box-open.jpg`. Filenames must fit 255 bytes, with no leading or trailing whitespace, path separators, control characters or `..`. A lone dot is invalid. The validator strips MIME parameters, trims the type and compares it case-insensitively against the signature. It does not fully decode the file. Keep stored bytes private until they pass your content inspection, image decoding and approval rules.

## Connect the stored object

1. Choose `MemoryMediaStore` for transient tests or `LocalMediaStore` for a managed directory. Give only the trusted service account write access to the local root and its subdirectories. The local backend applies its own limits on both writes and reads. Check existing files before tightening the policy.
2. Save the returned digest, media type and byte length in the application’s record. Repeated identical bytes can return `deduplicated = true`. Keep separate ownership and approval records. If you approve the same bytes for the public gallery, anyone with public access can see that content even if the order link stays private.
3. For a product photo, assign a photo ID and include it in the [gallery allowlist](gallery.md) only after review. For a private upload, associate it with the authorized customer and [order option](options.md).
4. If the database write fails, track the unlinked object. [Check for shared references before cleanup](media-cleanup.md). Both `exists` and `delete` take just the digest. Restrict them to trusted code.

Keep the display name separately if the order needs it. A memory or local read gives the file a name derived from its digest and detected extension. For example, the same approved JPEG saved under two names has one digest and a single generated name ending in `.jpg`.

### Use S3-compatible storage

The `S3Codec` builds requests and parses responses. Your host handles transport and authorization. After validation, use `build_put` and `parse_put` and retain the validated digest, type and length. For a read, check the same access and token binding as below before sending `build_get`. Pass the approved digest to `parse_get`. A successful response must match that digest. A 404 returns `Ok(None)`. Keep requests and stored bytes private.

## Retrieve through the right route

1. Authorize the requester for the store and record. Look up the approved digest in the gallery mapping or the order’s saved line attachments. A matching digest alone says nothing about ownership.
2. Use `RetrievalToken::issue` with a server-held `SigningKey` of at least 32 bytes, store, digest, scope and expiry in **seconds**. Choose `RetrievalScope::CatalogPublic` only for approved public media and `OrderAttachment { order_id }` for a private file. Keep tokens and private file names out of public logs.
3. On retrieval, recheck access. Derive the expected scope from the authorized route. `RetrievalToken::decode` only parses the token. The application must compare the digest returned by `verify` with the requested record. Only on a match call `MediaStore::get` with the key, store, token, expected scope and trusted current second. An order scope alone cannot distinguish two lines on that order.

For example, issue a link for order 910 expiring at second 1,200. With the correct store and key, a request at 1,199 for order 910 can read the stored file. The same token for order 911 fails with `ScopeMismatch`. At 1,200 the original route gets `ExpiredToken`.

| Result | What to do |
| --- | --- |
| `InvalidPolicy`, `Empty` or `TooLarge` on upload | Check the policy, then ask for a nonempty file within the limit. A local backend also checks its own policy on write. |
| `InvalidFilename` | Ask for a short display name with no path. Count UTF-8 bytes for the 255-byte limit. |
| `UnsupportedMediaType` or `MimeMismatch` | Check the detected type against the policy and the declared MIME type. Ask for a new export in an accepted format if necessary. Renaming the file leaves its signature unchanged. |
| `InvalidToken`, `ScopeMismatch` or `ExpiredToken` | Withhold the file. Recheck access and the saved binding before issuing a new link. Never retry private artwork under public scope. |
| `Ok(None)` on retrieval or `InvalidDigest` | Check the recorded digest and storage location. Restore verified bytes from a trusted copy before resuming delivery. |

## Verify the boundary

Upload the same approved file twice and compare digests. Try a PDF under the image-only policy and a valid JPEG declared as PNG. Expect `UnsupportedMediaType` and `MimeMismatch` respectively. Check that an order-scoped retrieval fails for a different order.

```sh
cargo +stable test --locked -p baskrel-media-store --test media_store
```

The [media tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-media-store/tests/media_store.rs) exercise storage and retrieval with synthetic inputs.
