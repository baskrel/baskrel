# Clean up unlinked uploads without losing shared files

An upload succeeds, but the database rejects the new gallery revision. Before deleting the uploaded bytes, find out whether another product or order needs them. The same problem arises after replacing a photo or abandoning a [staged upload](../operations/agent-uploads.md).

Use this procedure in a **custom Core integration** with [media storage](uploads.md). The **starter Storefront** uses the [theme workflow](../theme.md) for local illustrations.

## Decide what to retain

Set a retention rule for each kind of file in the application. Record what starts the clock, when to review the file and who can authorize disposal. Core supplies storage operations. The store decides when a file may be removed.

| Example | Decision |
| --- | --- |
| An abandoned upload has passed the store’s review deadline | Confirm the upload was abandoned and no commit is outstanding. Add it to the dry run. |
| The download link for order 910 has expired but the print shop still needs the sleeve artwork | Keep the file private. Recheck access before issuing a new [order-scoped link](uploads.md#retrieve-through-the-right-route). |
| The retention period for order 910 has ended but order 911 still needs the same artwork | Close access for 910 according to store policy. Keep the bytes for 911. |
| A dispute puts disposal on hold | Record the hold and postpone deletion until it is released. Repeat the checks then. |

For private files, preserve the accepted attachment metadata. If your policy permits retiring the bytes, record that decision separately for the specific store, order, line, group and choice. The application needs to distinguish intentional retirement from a missing file. Replaying the order with a different attachment set can [conflict with the original binding](options.md#check-missing-and-repeated-uploads).

## Trace one file

Suppose photos 81 and 94 use the same PNG in two galleries. Both writes to the same storage directory return the same `StoredObject.digest`. The second reports `deduplicated = true`. Removing photo 81 from its gallery leaves photo 94 dependent on those bytes.

1. Identify the storage location and digest from the upload record. Include the local media root or the configured object storage endpoint and bucket. A digest can exist in several locations.
2. Resolve [gallery photo IDs](gallery.md) through your application’s asset mapping. Include unpublished products, replacement photos and files awaiting review. A gallery stores IDs, so a search for the digest in gallery entries alone will miss these uses.
3. Include [order option attachments](options.md). For a known line, call `load_order_line_attachments(tx, store, order_id, line_id)` and compare the returned digests. This checks one line. Use your application’s complete inventory of bindings, including other stores sharing that location, before declaring an object unused.
4. Check pending uploads, outstanding writes and any copies your store has committed to retain. Treat a lost database response as unresolved until you have reloaded the write outcome.

The [MediaStore interface](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-media-store/src/lib.rs) has no reference counter or listing operation. If a source of references is unavailable, keep the bytes and defer the decision.

For files that predate tracking, reconcile an authorized storage inventory with historical application records across all stores using that location. A missing upload record alone proves nothing. Exclude older objects from deletion wherever you cannot establish their ownership, retention status and complete set of uses.

To find orphans after a crash, save the storage location, internal upload ID and `ValidatedMedia::digest()` in a durable application record **before** calling `put`. Keep this record through a rollback of the binding transaction. Mark the upload linked once the binding commits. If the process stops between steps, reconcile the record with storage and committed bindings. Include unlinks in this tracking too. A `deduplicated` flag tells you whether the bytes were already present at write time, never how many references remain.

## Remove the link first

Commit the authorized change to the gallery or application record. Preserve accepted order records. Stop offering the removed link and check current authorization and the saved binding on every retrieval. A signed token can still verify until it expires, even if the application has withdrawn the link.

Test both paths. A request using the removed binding for photo 81 should fail at the application. A request for the approved photo 94 should still return the original PNG. **Keep the bytes** while photo 94 or any other retained record uses them. If private artwork is also publicly visible through a gallery, withdrawing an order link alone leaves the image public. Review all public mappings and cached copies before treating the artwork as private.

## Recheck before deleting

Restrict `exists` and `delete` to trusted maintenance code. Both take only a digest, without a store ID or retrieval token. For local files, confirm the expected storage volume is mounted and only the trusted service account can write to the root and its subdirectories.

For a small deployment, schedule a maintenance window. Pause all writers that can store, restore, bind or place holds on objects in this location, including import jobs. Let in-flight work finish. An online cleanup needs equivalent coordination with every writer from before its `put` through the binding commit. Include jobs that reuse an existing digest without uploading anything. They must check that the bytes still exist under the same lock used for deletion.

1. Review a dry run listing the proposed removals and why each qualifies. Respect your store’s retention window. Age alone cannot establish that an object is unused.
2. With writes paused, repeat the reference and retention checks against committed data. Cancel removal if a new link or hold appeared or a writer’s outcome remains uncertain.
3. For `LocalMediaStore` or `MemoryMediaStore`, call `delete(digest)` once per confirmed orphan. `Ok(true)` means the object was removed. `Ok(false)` means the backend found no object. Check `exists(digest)` returns `Ok(false)` before closing the cleanup record.
4. Record the outcome with the internal asset identifier. Keep filenames, signed links and private contents out of logs. Resume writers after reconciling any uncertain deletions. A new binding must ensure its bytes are present even if the same digest was stored in the past.

The removal itself is short. Everything above it decides whether to run it. `digest` is a confirmed orphan and writers are paused.

```rust
use baskrel_media_store::{Error, MediaDigest, MediaStore};

fn remove_orphan(store: &impl MediaStore, digest: MediaDigest) -> Result<bool, Error> {
    let removed = store.delete(digest)?;
    assert!(!store.exists(digest)?);
    Ok(removed)
}
```

For S3-compatible storage, the host sends the request from `S3Codec::build_delete`. `parse_delete` returns `Ok(true)` on HTTP 200 or 204 and `Ok(false)` on 404. Check the current object with `build_head` and `parse_head`. A 404 means absent, a 200 means present and other statuses give `Error::Http`. Older versions, backups and cached copies require separate provider or store policies.

## Recover from an interrupted cleanup

| Observation | Next action |
| --- | --- |
| The delete request timed out | Keep writes to that object paused until you know whether the request completed. Recheck the current object and references before retrying. A late delete could remove a new upload with identical bytes. |
| The worker stopped after deleting the object but before recording the result | Confirm the storage location and check for new bindings under the maintenance lock. If the object is absent and still unneeded, record the verified absence. If a retained binding appeared, restore the verified copy. |
| A path, storage or HTTP error interrupted verification | Leave the cleanup record open. Check the backend location, permissions and response before retrying. An error cannot establish absence. |
| A retained attachment is missing | Stop the cleanup. Validate the retained copy against its original digest, media type and length before restoring it. Verify a scoped read through the authorized order route. |
| The object exists but a local read returns `InvalidDigest` | Withhold the file. A local `put` rejects a mismatched existing object. Isolate the damaged copy under maintenance controls, restore verified bytes and repeat an authorized `get`. |
| A local read returns `TooLarge` or `UnsupportedMediaType` | Compare the current upload policy with the saved length and type. `exists` alone cannot establish that a file is readable. Keep the object pending review. |

## Verify with disposable files

Run the backend tests from a Core checkout.

```sh
cargo +stable test --locked -p baskrel-media-store --test media_store --test s3_codec
```

The [storage fixtures](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-media-store/tests/media_store.rs) check duplicate uploads, repeated deletion and concurrent writes. The S3 tests use synthetic requests and responses. Test your application’s retention checks separately with an isolated storage directory and synthetic bindings.

1. Store identical test bytes twice and link them to orders 910 and 911. Retire the first link. A request for 910 should fail in the application even with an unexpired token. The same bytes should still open through 911.
2. Retire the remaining link and let the test retention period expire. Include the digest in a dry run. Before the final check, commit a new binding for order 912. Expect cleanup to skip the digest and an authorized read for 912 to succeed.
3. Retire the final test binding, repeat the retention and reference checks and remove the object. Expect `exists` to return `Ok(false)`. Restore the verified test copy and confirm that only a newly authorized binding can retrieve it.
