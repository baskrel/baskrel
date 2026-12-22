# PostgreSQL staff gateway

The gateway combines [staff OAuth](../../docs/decisions/0010-staff-oauth.md), passkey consent and protected MCP requests. The [executable workflow](tests/http.rs) uses a software authenticator and disposable PostgreSQL.

## Host contract

Run `baskrel_access_postgres::migrate`, `baskrel_passkeys_postgres::migrate` and `baskrel_oauth_postgres::migrate`. Provision a verified first administrator and enroll passkeys independently. Build a `Gateway<C>` per store with the store's closed operation type, an [OAuth server](../baskrel-oauth), exact browser origin allowlist and trusted clock. The issuer is also the passkey website origin.

Use TLS and a trusted routing table. Reject ambiguous hosts, proxy metadata and message framing before buffering. Bound request and response sizes, rates and concurrent database use. Preserve duplicate headers. Use an idle PostgreSQL connection for each entry point and propagate errors. Keep requests, query strings, authorization responses and raw database errors out of logs.

## Trusted browser only

1. Serve issuer metadata through `oauth().metadata`. Pass the original authorization GET to `oauth().authorize`. Show the registered client, requested resource and intended profile. Restrict login and enrollment attempts. Do not reveal account existence.
2. Bind that exact request to a fresh random server-side flow. Use a private, short-lived browser session with CSRF protection, prevent framing and rotate the session on authentication. Resolve the person and profile in trusted code. Never deserialize `Browser`, `Current`, `Selection` or `SwitchPrompt` from client data.
3. Use `start_login` to get WebAuthn options. After explicit consent, pass the assertion to `approve_login` with a finite session deadline. Keep the resulting session key and actor server-side. Return only the redirect. On refusal discard the flow and call `oauth().deny`.
4. Show assigned choices with `profiles`. To switch, require a fresh authorization request with new state and PKCE from the same client. Call `start_switch` and then `approve_switch` after independent user verification. Replace the current server session, discard old client credentials and fetch a new tool list. Sign out before handover and clear previous conversations and browser state.

### One-use passkey submissions

Pass the original WebAuthn assertion JSON as `&[u8]` to `approve_login` and `approve_switch`. Remove any JSON extractor from these routes. Authenticate the flow and check CSRF independently of the assertion body. Resolve and retire its server-side reference once. Limit the incoming body to 64 KiB before buffering. Never log the assertion. If receipt fails or the host rejects the body, discard the flow and require a fresh ceremony.

The gateway commits the matching reference claim before checking size or decoding JSON. A malformed assertion, interrupted verification or failed transaction cannot restore a committed claim. On any failure or uncertain outcome abandon the flow, including when a claim might never have committed. A different browser binding cannot spend the reference. Switches additionally bind the source session and destination profile. Restart outstanding switch ceremonies on deployment.

## HTTP client

Pass token POSTs to `token`. Route the protected resource metadata and MCP endpoint through `mcp` using the [HTTP rules](../baskrel-mcp-http). Keep the snapshot loader read-only. Use only the validated name, typed arguments and authenticated actor to lock relevant records. Check scope in `Operation::in_scope` and project minimal fields through the authorized read handler. The protected path persists a pending proposal. Its callback stores the independent confirmation binding in the supplied transaction. It must never execute the proposed command or send a network request.

Schedule [credential cleanup](../baskrel-oauth-postgres) under the same authority lock. Audit pre-authentication failures, consent, issuance, rotation, revocation and application outcomes separately using sanitized references. Before exposing any endpoint, verify the real client, browser flow, independent recovery and approval website.

Run `scripts/check-postgres.sh -p baskrel-staff-postgres` with disposable storage.
