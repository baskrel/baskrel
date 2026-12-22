# Staff uploads from a trusted attachment

Enable the optional `uploads` feature of `baskrel-mcp` to stage a staff-selected file, such as a product photo. The store owns validation, storage and publication.

## Integration

1. Configure one `upload::Upload<C>` per purpose, with a unique tool name, routine permission, size bound and application command factory. List `discovery()` through the staff registry. Apply any additional application scope filters. The generic registry intentionally cannot dispatch uploads without the host's attachment.
2. The trusted client adapter authenticates the active staff identity, verifies target access and takes a file explicitly selected for this operation. Call `attach` with its already-open finite stream, staff session, target, server time and deadline. Keep the returned `Attachment` in an isolated `Option` owned by that interaction. Supply only its random ID to the model. Never let a tool choose a local file, directory, remote URL, bucket or object key.
3. Dispatch the named tool using `stage` with the original raw arguments, current authority and a mutable reference to that slot. The two required arguments are `target` (positive integer) and `attachment` (64 hex characters). Authorize the routine command under current grants. The callback receives the authorized actor, target and exact bytes. Only it can stage a file. Return a positive, JSON-safe asset ID after application validation. A failed storage attempt also consumes the file. Keep asset metadata and audit changes in one transaction.
4. Release the slot on cancellation, sign-out, expiration and teardown. Bound the number of in-flight slots and set I/O deadlines in the host. The attachment is process-local. For a remote service, the authenticated adapter must carry the selected bytes over a separate protected connection. A reference alone cannot transfer them across processes or machines. Staging confers no public visibility or permission to publish.

## Optional offline verification with Codex

The [stdio example](examples/codex-upload.rs) takes a synthetic PNG from a trusted local file. An [MCP tool call](https://modelcontextprotocol.io/specification/2025-11-25/server/tools) sends a temporary attachment reference and the target. Treat tool metadata as untrusted. A screenshot in the conversation does not give the server access to the original file.

Run the [offline probe](../../scripts/check-codex-upload.py) from the workspace root with a trusted Codex executable that supports the app-server calls in the script. Set `CODEX_BIN` to its absolute path. This example uses the executable bundled with ChatGPT for macOS.

```sh
cargo build --locked -p baskrel-mcp --features uploads --example codex-upload
CODEX_BIN=/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex
python3 scripts/check-codex-upload.py --codex "$CODEX_BIN" --server "${CARGO_TARGET_DIR:-target}/debug/examples/codex-upload"
```

The probe uses an isolated home, supplies a synthetic PNG separately at process launch, injects that same image into the thread, checks the wire arguments, verifies exact bytes through the Rust callback and exercises replay denial. It uses no model turn, user configuration or store data. The sample server accepts only the fixture. It exercises MCP 2025-06-18 over stdio, independently of Core's stricter HTTP transport. The test covers direct dispatch. It does not establish automatic desktop file forwarding or preservation of the original source file when pasting an image. Use a trusted original stream for print work.
