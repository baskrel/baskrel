# Stage a staff attachment through MCP

A merchandiser selects an image for product 42 and asks an assistant to stage it for review. The staff client reads the selected stream. The assistant receives only a temporary attachment ID. This requires a custom [staff integration](staff-mcp.md) with the `baskrel-mcp` feature `uploads`. The pickup demo has no file chooser for this workflow.

## Bind the file to the interaction

1. Define an `Upload<C>` with a unique tool name such as `photos.upload`, a description, a routine staging permission, a byte cap and a command constructor. The command must return the same permission and target. Enforce the operator’s assignment in its scope check.
2. Include `upload.discovery()` in the tools supplied to `Registry::list`. Route calls for this name to `Upload::stage` explicitly. The discovery tool alone returns `Unavailable` through generic dispatch.
3. Resolve the staff session and product in the trusted client. With a bounded stream and trusted times in milliseconds, call `upload.attach(session, 42, issued_ms, expires_ms, stream)`. With issuance at 10 and expiry at 25, staging is valid at 24 and fails at 25. Choose a practical lifetime for the live store.
4. Keep the returned file in a host-owned `Option<Attachment>` for that interaction. Give the assistant `file.id()`. Discard the slot on cancellation, sign-out or expiry. A restart loses the slot.

## Stage the asset

Send just these two tool arguments. Replace the illustrative 64-character value with the issued ID. Keep file paths, URLs, filenames and encoded bytes out of tool arguments.

```json
{
  "target": 42,
  "attachment": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
}
```

Pass the original argument JSON, authenticated staff context, mutable slot and storage callback to `stage`. Hold the current authority lock through staging. The callback receives the actor, target and bytes. Apply [media validation](../products/uploads.md) with trusted file metadata and save the unpublished asset and audit record in one database transaction. Return an asset ID between 1 and 9,007,199,254,740,991. The same range applies to the target.

If the callback returns 7, the reply’s `structuredContent` is `{"asset":7}`. Release the reply after commit. Use a **separate protected operation** to publish the image in a [gallery](../products/gallery.md) or associate a private attachment with a customer.

## Keep local files private

For `LocalMediaStore::new(root, policy)`, give only the trusted service account write access to the root, `sha256` directory and shards. Keep them outside the public web root. The backend rejects symlinks but depends on those directory permissions during concurrent reads and deletes.

`put` writes a temporary file and commits it with a hard link. Confirm the filesystem supports this operation. A database rollback can leave an unlinked object. Check references to its digest before cleanup, since several assets may share the bytes. Use authorized, scoped `get` calls for retrieval. If the bytes no longer match the digest, restore a verified copy before serving the file.

## Recover a failed handoff

| Symptom | What to check |
| --- | --- |
| Selection fails immediately | Check that the input is nonempty, the deadline follows issuance and the size fits the cap. The reader consumes at most the cap plus one byte. |
| Storage callback never runs | Check live permissions, session, target, tool name, time and exact ID. A mismatch leaves the slot untouched. Discard expired or abandoned slots. |
| Storage starts but the tool reports `Unavailable` | The slot has already been consumed. Reconcile the unpublished asset and audit first. If staging failed, ask the operator to select the file again. |
| A second call fails after success | Use the returned asset ID. An attachment is single-use. |

```sh
cargo +stable test --locked -p baskrel-mcp --features uploads --test tools uploads::
cargo +stable test --locked -p baskrel-media-store --test media_store
```

The [attachment tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mcp/tests/tools.rs) use a six-byte synthetic stream to exercise the protocol. The [storage tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-media-store/tests/media_store.rs) cover file integrity, symlinks and concurrent writes.
