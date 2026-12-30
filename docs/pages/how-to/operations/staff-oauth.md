# Configure staff OAuth for an MCP client

Use a separate confidential client registration for each approved staff integration. The application hosts the HTTPS routes, staff consent page and client configuration. [Customer agents](buyer-agents.md) use a separate issuer, resource and credentials.

## Register the client

Agree on the following values with the client operator. These are illustrative addresses.

| Setting | Example |
| --- | --- |
| Issuer and passkey origin | `https://staff.example.com` |
| Protected resource | `https://shop.example.com/staff/mcp` |
| Registered callback | `https://client.example.com/callback` |
| Client ID | `warehouse_console` |
| Scope | `staff` |

Use one permanent numeric registration ID and an exact HTTPS callback. The public client ID is 1–128 ASCII letters, digits, hyphens or underscores. Keep confidential credentials in the client service and the expected secret hash in protected server configuration. Follow the [OAuth registration contract](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-oauth/README.md). Never place client secrets in a public browser bundle.

Run migrations for access, passkeys and OAuth storage. Configure the [gateway](staff-mcp.md) from trusted routing data. Use the same issuer and resource for both authorization and tool transport.

## Connect browser and token routes

1. Serve `GET /.well-known/oauth-authorization-server` at the issuer. The protected resource has a [separate metadata route](../../reference/operations/mcp.md).
2. Pass `GET /authorize` to `Server::authorize`. Require code flow, state, S256 PKCE, the registered callback and exact resource. An invalid request stays on a local error page.
3. Bind the approved parameters, intended person and profile to a fresh server-side browser flow. Show the registered client and resource. Require [passkey sign-in](passkeys.md) and explicit consent. Protect the page against framing and cross-site submissions.
4. Use `approve_login` to complete the gateway flow. On refusal, discard it and use `deny`. Pass the original assertion bytes after enforcing a 64 KiB limit. Never log the assertion, callback query or authorization response.
5. Send `POST /token` to the gateway’s `token` handler. Require client authentication and URL-encoded form data. Redeem the code with the same redirect and resource. Release credentials only after the database commit.

## Refresh and disconnect

A staff code expires within one minute. Access lasts at most five minutes. Both are bounded by the original session. Serialize refreshes per client session and replace both credentials together. If the response is uncertain, restart authorization. A repeated spent credential can revoke the family.

For direct use of `baskrel-oauth-postgres`, commit `Ok(None)` denials under the access lock to preserve replay revocations. Propagate storage failures. Schedule `prune` under the same authority. After sign-out, verify the client cannot discover or call tools with old credentials.

```sh
cargo +stable test --locked -p baskrel-oauth --test flows
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-oauth-postgres --test oauth
```

The [credential tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-oauth-postgres/tests/oauth.rs) include expiry, refresh races and callback matching.
