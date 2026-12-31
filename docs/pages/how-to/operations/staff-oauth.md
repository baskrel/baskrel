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

## Check the registration in code

`Server` rejects a bad registration or authorization request before your pages see it. This program uses a fictional secret. Generate a fresh random one for each real client.

```rust
use baskrel_oauth::{Client, Server};
use sha2::{Digest, Sha256};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Fictional. Generate 32 random bytes per real client and keep them out of source.
    let secret = "A".repeat(43);
    let server = Server::new(
        "https://staff.example.com",
        "https://shop.example.com/staff/mcp",
        [Client {
            id: 12,
            name: "warehouse_console".into(),
            redirect: "https://client.example.com/callback".into(),
            secret_hash: Sha256::digest(secret).into(),
        }],
    )
    .map_err(|e| format!("{e:?}"))?;

    let request = http::Request::get(
        "/authorize?response_type=code&client_id=warehouse_console\
         &redirect_uri=https://client.example.com/callback&scope=staff&state=one-use-value\
         &code_challenge_method=S256&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM\
         &resource=https://shop.example.com/staff/mcp",
    )
    .body(Vec::new())?;
    let authorization = server.authorize(&request).map_err(|e| format!("{e:?}"))?;
    println!("show consent for {}", authorization.client_id());

    let plain = http::Request::get("/authorize?response_type=token").body(Vec::new())?;
    println!("bad request refused: {}", server.authorize(&plain).is_err());
    Ok(())
}
```

With `baskrel-oauth`, `http` and `sha2` as dependencies it prints the following.

```text
show consent for warehouse_console
bad request refused: true
```

This only checks the request. It does not sign anyone in or issue a token.

## Connect browser and token routes

1. Serve `GET /.well-known/oauth-authorization-server` at the issuer. The protected resource has a [separate metadata route](../../reference/operations/mcp.md).
2. Pass `GET /authorize` to `Server::authorize`. Require code flow, state, S256 PKCE, the registered callback and exact resource. An invalid request stays on a local error page.
3. Bind the approved parameters, intended person and profile to a fresh server-side browser flow. Show the registered client and resource. Require [passkey sign-in](passkeys.md) and explicit consent. Protect the page against framing and cross-site submissions.
4. Use `approve_login` to complete the gateway flow. On refusal, discard it and use `deny`. Pass the original assertion bytes after enforcing a 64 KiB limit. Never log the assertion, callback query or authorization response.
5. Send `POST /token` to the gateway’s `token` handler. Require client authentication and URL-encoded form data. Redeem the code with the same redirect and resource. Release credentials only after the database commit.

## Check a protected call

Use the same `staff` scope and one active profile for every registered module. Send the bearer on discovery, calls, form replies and result lookups. On an adopted store route them through `Gateway::mcp_with_policy`. Advertise [form support](../../reference/operations/mcp.md#answer-an-ask-prompt) on each Ask request. A token or OAuth consent cannot approve a business operation.

Switch profiles and verify an earlier prompt and result reference fail. Refresh the tool list. Keep request keys, prompt state and passkey handoffs out of OAuth URLs and logs.

## Refresh and disconnect

A staff code expires within one minute. Access lasts at most five minutes. Both are bounded by the original session. Serialize refreshes per client session and replace both credentials together. If the response is uncertain, restart authorization. A repeated spent credential can revoke the family.

For direct use of `baskrel-oauth-postgres`, commit `Ok(None)` denials under the access lock to preserve replay revocations. Propagate storage failures. Schedule `prune` under the same authority. After sign-out, verify the client cannot discover or call tools with old credentials.

```sh
cargo +stable test --locked -p baskrel-oauth --test flows
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-oauth-postgres --test oauth
```

The [credential tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-oauth-postgres/tests/oauth.rs) include expiry, refresh races and callback matching.
