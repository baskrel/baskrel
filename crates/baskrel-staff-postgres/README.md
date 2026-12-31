# PostgreSQL staff gateway

The gateway combines [staff OAuth](../../docs/decisions/0010-staff-oauth.md), passkey consent and protected MCP requests. The [executable workflow](tests/http.rs) uses a software authenticator and disposable PostgreSQL.

## Host contract

Run `baskrel_access_postgres::migrate`, `baskrel_passkeys_postgres::migrate` and `baskrel_oauth_postgres::migrate`. Apply the migrations of every selected adapter and verify [runtime grants](../../docs/pages/how-to/operations/staff-mcp.md#upgrade-the-adapters) before deploying, including for the legacy gateway. Provision a verified first administrator and enroll passkeys independently. Build a `Gateway<C>` per store with the store's closed operation type, an [OAuth server](../baskrel-oauth), exact browser origin allowlist and trusted clock. The issuer is also the passkey website origin.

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

Pass token POSTs to `token`. For legacy stores route resource metadata and MCP calls through `mcp` using the [HTTP rules](../baskrel-mcp-http). Its proposal callback persists the independent confirmation binding in the supplied transaction. Never execute a proposed command in that callback.

## Use the policy gateway

Follow [store activation](../../docs/pages/how-to/operations/staff-mcp.md) before routing calls through `Gateway::mcp_with_policy`. The [example](examples/staff.rs) uses the `inventory` feature and one store registry. Its `Store::approve` returns the refund dispatch identity only after a successful commit. Use the original pending attempt for recovery if delivery is uncertain. Adapt its [grant mapping](examples/staff/grants.rs) to your store, including custom effects. Implement [`StaffHost`](src/requests.rs) with trusted time, current assignments and a stable server key across workers.

1. In `load`, lock scoped records in domain order and prepare the typed command. Bind all material terms, private payload versions and permitted fields. Restrict private data to expiring host storage. In `reload` and `rebuild`, derive the terms again and reject mismatches. Keep these reads free of business effects.
2. Project previews through `preview`. Return a separate read command from `disclosure` and recover the original preview with `previewed`. Use `read_summary` for safe identifying context without protected values and `summary` for the permitted change. Keep stored text out of instructions. Use the same filtered projection for approved reads in `apply` and `read_result`.
3. Persist the private website handoff from `review` in the transaction. The example’s in-memory handoff needs durable replacement across requests. Authenticate the original reviewer and resolve `Reviewer` server-side. Call `start_approval`, display the message as text and pass the original assertion to `approve` after consent. Apply the same browser, claim and size controls as for login. The separate MCP reference can only retrieve [status or a permitted result](../../docs/pages/reference/operations/mcp.md).
4. Consume the exact permit in `apply`. Propagate errors. For owner operations, map `policy::registry()` and return the wrapped `PolicyCommand` from `policy_command`. Let the gateway apply policy changes. For completed retries, `receipt` rechecks scope and binds the original command under current policy without running the write again. Dispatch external work only after commit.

Schedule [credential cleanup](../baskrel-oauth-postgres) under the same authority lock. Audit pre-authentication failures, consent, issuance, rotation, revocation and application outcomes separately using sanitized references. Before exposing any endpoint, verify the real client, browser flow, independent recovery and approval website.

Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-staff-postgres --all-features --test http` with disposable storage.
