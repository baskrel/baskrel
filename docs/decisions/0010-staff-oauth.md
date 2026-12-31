# Decision 010 · OAuth for one active staff profile

[Decision 013](0013-staff-mcp-policy.md) adds owner-selected approval tiers to the authenticated gateway. Legacy confirmation keeps its independent review.

[Staff gateway integration guide](../../crates/baskrel-staff-postgres/README.md)

## First supported client

Target a pre-registered confidential client capable of protecting a random client secret. Use authorization code flow, S256 PKCE, an exact HTTPS callback, issuer identification and an explicit resource at both endpoints. The only OAuth scope is `staff`. Store permissions come from the current assigned identity. The transport accepts the stateless JSON subset of [MCP 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http). Verify the selected client against this combination before adoption. Public clients, dynamic registration, legacy initialization and streaming are outside this release.

## Authority and rotation

The [authorization request](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization) is tied to a separate server-side browser flow and passkey verification. Credentials are opaque and PostgreSQL stores their digests. One family belongs to one session. A code lasts at most one minute and a bearer at most five minutes. A refresh replaces both credentials. Reuse of a spent refresh by its authenticated client revokes the family. Restart authorization if delivery is uncertain. See [RFC 9700](https://www.rfc-editor.org/rfc/rfc9700.html#section-4.14).

Always resolve the original store, epoch, person, client, profile and live session. The client binding identifies the recipient of the grant. Possession of a bearer is sufficient to present it. No device-bound proof accompanies an ordinary request. Keep credentials out of the model, URLs and logs. Use stable, never-recycled internal client identifiers and retire old grants on client decommissioning.

The trusted website obtains fresh proof before switching. Success replaces the session and issues a new code atomically, preserves the original session deadline and invalidates old approvals and tokens. Sign-out and recovery invalidate credentials through live session resolution. Shared PC handover requires a clean conversation under the next person's own sign-in.

## Request handling

Tool visibility and arguments are checked before loading business records. Recheck time after acquiring locks. Only an authorized read reaches the projection callback. The MCP verifier has no constructible proof. Protected work can only create a proposal for [independent review](0009-durable-passkeys.md). Keep profile selection and approval off the MCP endpoint.

The [integration tests](../../crates/baskrel-staff-postgres/tests/http.rs) use in-process HTTP requests, isolated PostgreSQL and software passkeys. Deployment, trusted browser pages, real device testing, production traffic controls and client compatibility remain application work.

## Gateway hardening

The gateway requires the registered callback explicitly on both legs of the code flow. This keeps a single contract for [code redemption](https://www.rfc-editor.org/rfc/rfc6749.html#section-4.1.3). For a well-formed code request with authenticated client and validated resource, an absent, empty or mismatched callback consumes the matching code. A rejected request cannot select another client’s grant. Code and refresh replay revoke the family. Commit the denial and its private audit event before returning the generic error. See the [callback cases](../../crates/baskrel-staff-postgres/tests/http/callback.rs) and [revocation migration](../../crates/baskrel-oauth-postgres/README.md#restricted-revocation-audit).

Each [profile switch](https://www.rfc-editor.org/rfc/rfc9700.html#section-2.1.1) requires fresh client state and a new transaction-specific PKCE challenge. Bind the current session and intended destination to the prompt. The trusted site resolves the flow and verifies CSRF protection and consent before forwarding bounded assertion bytes. The gateway spends the matching reference before decoding, so malformed input or interruption after claim requires a new ceremony. Discard outstanding browser flows during upgrade. Keep authorization, grant and passkey material out of logs.
