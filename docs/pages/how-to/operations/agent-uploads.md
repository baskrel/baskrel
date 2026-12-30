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

## Try the handoff in memory

This program plays the trusted client and the storage step. It saves nothing to disk. Its check on individual records always passes and its verifier is for practice only.

```rust
use baskrel_access::{
    Access, Actor, Challenge, Operation, Permission, Profile, Protection, Verifier,
};
use baskrel_mcp::Staff;
use baskrel_mcp::upload::Upload;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Grant {
    View,
}

impl Permission for Grant {
    fn protection(self) -> Protection {
        match self {
            Self::View => Protection::Routine,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Command {
    View { order: u64 },
}

impl Operation for Command {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        match self {
            Self::View { .. } => Grant::View,
        }
    }
    fn target(&self) -> u64 {
        match self {
            Self::View { order } => *order,
        }
    }
    // A real store checks the person's assignment to this record here.
    fn in_scope(&self, _: Actor, _: &BTreeSet<Grant>) -> bool {
        true
    }
}

/// For this demonstration only. A real store verifies a passkey.
struct DemoVerifier;
impl Verifier for DemoVerifier {
    type Proof = Challenge;
    fn verify(&self, challenge: Challenge, proof: &Challenge) -> bool {
        challenge == *proof
    }
}

const PHOTOS: Upload<Command> = Upload {
    name: "photos.upload",
    description: "Stage a product photo for review",
    permission: Grant::View,
    max_bytes: 5_000_000,
    command: |order| Command::View { order },
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut access = Access::bootstrap(1, 1, [Grant::View], 9, DemoVerifier);
    let owner = Actor {
        store: 1,
        person: 1,
        profile: Profile::Admin,
        client: 11,
    };
    let session = access
        .sign_in(owner, 10, 100)
        .map_err(|e| format!("{e:?}"))?;

    // The trusted client reads the file the person chose.
    let file = PHOTOS
        .attach(session, 42, 10, 25, &b"fictional image bytes"[..])
        .map_err(|e| format!("{e:?}"))?;
    // The assistant only ever sees the attachment ID.
    let arguments = format!(r#"{{"target":42,"attachment":"{}"}}"#, file.id());
    let mut slot = Some(file);

    let staff = Staff {
        access: Some(&mut access),
        session,
        now_ms: 24,
        expires_ms: 30,
    };
    let reply = PHOTOS
        .stage(
            staff,
            &arguments,
            &mut slot,
            async |_actor, _target, bytes| {
                println!("saving {} bytes, unpublished", bytes.len());
                Ok(7)
            },
        )
        .await
        .map_err(|e| format!("{e:?}"))?;
    println!("{}", reply.result()["structuredContent"]);
    println!("slot empty: {}", slot.is_none());
    Ok(())
}
```

With `baskrel-access`, `baskrel-mcp` with the `uploads` feature and `tokio` with the `macros` and `rt` features as dependencies it prints the following.

```text
saving 21 bytes, unpublished
{"asset":7}
slot empty: true
```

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
