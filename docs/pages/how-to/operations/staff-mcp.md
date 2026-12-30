# Connect a staff assistant to order tools

Use this procedure for authenticated staff operations over the Model Context Protocol (MCP). The sample Storefront stock connector reads public stock. [Guide search](../guide.md) reads documentation. Neither one authorizes order access.

## Check the client before building the integration

Confirm support for the [staff HTTP contract](../../reference/operations/mcp.md). The client must keep credentials confidential, support pre-registration and S256 PKCE, and use stateless JSON requests. A client that requires the legacy initialization handshake cannot use this endpoint as supplied.

For the exact browser and token routes, [configure staff OAuth](staff-oauth.md). For templates, accounts and coupons, check the [bundled staff tools](../../reference/operations/staff-tools.md) before defining a new command.

## Register two store tools

Start with the [order fixture](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mcp/tests/tools.rs). These names are examples the store registers.

| Staff request | Example tool | What can happen |
| --- | --- | --- |
| “Show my assigned order 42.” | `orders.view` | Return permitted fields under a routine grant. |
| “Refund that order.” | `orders.refund` | Save a proposal under a confirmation grant. No money moves. |

Build a `Registry` from fixed definitions. In each `prepare` callback, turn validated input and a read-only snapshot into a typed command. Derive store, actor, ownership, prices and revision from trusted data. Check scope again in `Operation::in_scope`. Use `Field::Restricted` for fields such as internal costs and `Field::Untrusted` for customer notes. Apply the same filtering to text and structured results.

## Wire the gateway

1. Migrate `baskrel-access-postgres`, `baskrel-passkeys-postgres` and `baskrel-oauth-postgres`. Provision [staff profiles](staff-access.md) and [passkeys](passkeys.md).
2. Build `Gateway<C>` per store. Configure one HTTPS issuer matching the passkey site, the exact MCP resource and permitted browser origins. Register the confidential client with one callback.
3. On the trusted website validate the authorization request with `oauth().authorize`. Show the client, resource and profile. Bind the flow to the browser and call `start_login`. After consent pass the original assertion bytes to `approve_login`. Keep the session and actor server-side. Return only the redirect.
4. Route token requests to `token` and protected resource metadata and tool calls to `mcp`. Use idle connections. Authenticate each discovery and call. For protected operations store the approval binding in the transaction and return the proposed status after commit.

For a tool that accepts a selected file, use the [single-use attachment workflow](agent-uploads.md). It requires a trusted client and a separate staging handler.

## Check a denial and an approval

```sh
cargo +stable test --locked -p baskrel-mcp --all-features --test tools
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-staff-postgres --test http
```

Sign in with a support profile. Verify the refund tool is absent and direct invocation is denied. Switch to a returns profile and repeat. Expect `approval_required` and an unchanged payment balance. Complete confirmation separately. If discovery changes but the old client still works, verify rotation and live authority checks before enabling staff traffic.
