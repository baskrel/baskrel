# Staff MCP over HTTP

This staff transport maps one HTTP request to a [stateless MCP request](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http) and one JSON reply. It supports protocol 2026-07-28 with `server/discover`, `tools/list` and `tools/call`. Legacy initialization, notifications, SSE streams and subscriptions are outside this adapter.

## Trusted host

1. Configure `Endpoint::new` with the exact HTTPS resource identifier, issuer and allowed HTTPS browser origins. Use the same resource and issuer for [OAuth validation](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization). Resolve store and routing from trusted configuration. Reject ambiguous framing, unknown hosts, cleartext and invalid proxy metadata before building the HTTP request. Preserve separate header values. Apply rate limits and request size limits before buffering.
2. Call `receive`. Send an early response directly, including public [protected resource metadata](https://www.rfc-editor.org/rfc/rfc9728.html). No Origin header is required from a native client. A present Origin must exactly match the allowlist. The adapter accepts only POST at the resource path with no query, JSON content and explicit support for JSON and event streams. It caps bodies at 64 KiB and headers at 96 entries and 16 KiB of names and values.
3. Authenticate `Incoming::token` for each request, including discovery. Under the shared authority lock, verify issuer, audience, scope, client, person, active profile, expiry and revocation. Use `unauthorized` for invalid tokens and `unavailable` if required state cannot be read. Token extraction only checks syntax. Request metadata never identifies the authenticated caller.
4. Use `Incoming::parse` for legacy handlers. It rejects form replies. JSON-RPC IDs may be integers or strings of up to 256 bytes. Metadata and arguments each have a depth limit of 16. Duplicate keys are rejected. The header mirrors must match the body. This registry has no parameter header annotations. The adapter rejects `Mcp-Param-*` and unsupported request fields. Keep audit records for pre-dispatch failures without logging credentials or raw input.
5. Match `Rpc::method`. Use `discover` for [server capabilities](https://modelcontextprotocol.io/specification/2026-07-28/server/discover). For tools, pass the name and unchanged argument object to the [registry](../baskrel-mcp/README.md) under the current transaction. Persist any approval binding on the server. Return only the list result or `Reply::result()` via `success` after commit. Use `error` for sanitized failures. Bound the projected result before serialization. All responses disable caching.

Run `cargo test --locked -p baskrel-mcp-http` for the [isolated binding tests](tests/boundary.rs). The application owns TLS, OAuth issuance, credential checks, business transactions and independent confirmation.

## Ask for one decision

Use `Gateway::mcp_with_policy` or opt in with `Incoming::parse_with_forms`. Before ordinary dispatch check `Rpc::answer()` and route any reply exclusively to its original authorized prompt. A decline must never start a new tool call.

For an owner policy requiring Ask, check `Rpc::supports_form()` on every call. Without support, `Rpc::ask` returns HTTP 400 with `-32021`. Allocate no prompt. Otherwise issue the server-written question with `Rpc::ask(state, message)` after commit. A retry carries the same arguments and a fresh typed `Rpc::id()`. Only acceptance with boolean `proceed` set to true gives an affirmative `Rpc::answer()`.

The [gateway](../baskrel-staff-postgres/README.md) checks the one-use state, binding, deadline and current terms under lock. An unsolicited answer cannot authorize a Routine or legacy call. Passkey evidence stays on the trusted site. See the [wire example](../../docs/pages/reference/operations/mcp.md#answer-an-ask-prompt).
