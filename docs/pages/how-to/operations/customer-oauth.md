# Connect an assistant to customer OAuth

Let a customer approve a shopping assistant in their browser, then return to the shop to review a basket. The first visit grants limited read access. The second lets the customer check a specific selection before deciding whether to order.

This requires a custom Core integration. Your store hosts the HTTPS routes, signs customers in, verifies consent and checks ownership. `baskrel-oauth` validates requests and builds HTTP responses. `baskrel-customer-postgres` stores grants and one-use handoffs. The starter Storefront does not host these routes.

The scope names in this basket example do not enable [purchase history](buyer-agents.md#where-is-my-latest-order). That requires a dedicated registration and fresh consent.

## Register a confidential client

Run `baskrel_customer_postgres::migrate` with a migration pool. Create a dedicated `Server::customer` and pass it to `Authority::new` with the store ID. Use a separate issuer, resource and client credentials from [staff OAuth](staff-oauth.md).

| Setting | Example |
| --- | --- |
| Issuer origin | `https://accounts.example.com` |
| Resource | `https://shop.example.com/customer/mcp` |
| Permanent numeric client ID | `12` |
| Public client name | `basket_assistant` |
| Exact callback | `https://assistant.example.com/return` |
| Store-defined permissions | `cart.read`, `orders.read` |

Use `basket_assistant` as the public `client_id`. Keep `12` as the internal identifier. The grant store requires a positive ID fitting PostgreSQL `bigint`. Never reuse a registration ID. Give each registration a unique name of 1–128 ASCII letters, digits, hyphens or underscores. Use an HTTPS issuer origin without a trailing slash and an exact HTTPS resource without a query. Keep each configured URL within 2,048 visible ASCII bytes and omit credentials and fragments. If the callback includes query parameters, reserve `code`, `iss`, `state`, `error`, `error_description` and `error_uri` for the response. Follow the [registration contract](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-oauth/README.md#registration) for the secret hash. Keep the secret in the client service.

Configure at least one customer permission. Each must be a unique, nonempty token of visible ASCII characters excluding spaces, double quotes and backslashes. The exact name `staff` is reserved. Separate tokens with one space in the authorization request.

Serve `Server::metadata` at `GET /.well-known/oauth-authorization-server`. Check that the response advertises the configured scopes, `authorization_code`, `client_secret_basic` and `S256`. The customer flow has no refresh grant.

In Rust the registration from the table is a `Server::customer`. Load the secret hash from your configuration.

```rust
use baskrel_oauth::{Client, Error, Server};

pub fn customer_server(secret_hash: [u8; 32]) -> Result<Server, Error> {
    Server::customer(
        "https://accounts.example.com",
        "https://shop.example.com/customer/mcp",
        [Client {
            id: 12,
            name: "basket_assistant".into(),
            redirect: "https://assistant.example.com/return".into(),
            secret_hash,
        }],
        &["cart.read", "orders.read"],
    )
}
```

## Take the buyer through consent

1. Have the client start a fresh flow with state and an S256 PKCE challenge. Keep the verifier with the client service. Send the browser to `GET /authorize` with `response_type=code`, `client_id`, `redirect_uri`, `resource`, `scope`, `state`, `code_challenge_method=S256` and `code_challenge`. Encode the query values once.
2. Pass the original request to `Server::authorize`. Show invalid requests locally. For a valid request, keep the validated parameters server-side and bind `Authorization::binding()` to a random, one-use browser flow with CSRF protection. Keep query strings, credentials and private links out of logs.
3. Authenticate the customer. Show the registered client, requested permissions and exact personal or [company context](companies.md). For example, a buyer selects Workshop 7 and approves only basket access. If the client requested `orders.read cart.read`, `Authorization::scope()` displays `cart.read orders.read`. The approved subset is `cart.read`.
4. On refusal, discard the flow and call `Server::deny` with the validated authorization. Expect a 303 redirect to the registered callback with `error=access_denied`, the original `state` and `iss`. Leave the grant unissued.
5. On approval, recheck `Server::accepts`, the current subject and their membership. Verify a fresh human signature over `Authority::consent` for the selected subject and subset. Record the evidence and call `issue` with a unique positive proof ID in the same transaction. **Commit before calling `Server::approve`.** The 303 callback carries the code, state and issuer.

The client should verify the returned state and issuer against the original flow before acting on the result. If the customer changed accounts, the registration changed or the flow expired, start a new review. Rotating the client secret also changes the registration binding. Existing grants fail the new registration check. If you suspect compromise, disable the registration and revoke outstanding grants.

## Exchange the code on the server

Have the confidential client send `POST /token` with HTTP Basic authentication and an `application/x-www-form-urlencoded` body. Use `grant_type=authorization_code`, the code, original verifier as `code_verifier`, exact `redirect_uri` and exact `resource`. Omit `scope`. The approved code determines the permissions.

Pass the original HTTP request into the [account-first exchange](buyer-agents.md#issue-and-exchange-the-grant). On stores using the accounts adapter, call `peek_code_subject`, verify the account revision, then call `exchange`. Confirm that the locked subject matches the original subject and remains eligible in the selected context.

| Result | Response |
| --- | --- |
| Verified `Ok(Some(issued))` | Commit, then call `server.customer_tokens(&issued.token, issued.expires_in, issued.grant.scope())`. Handle the returned `Result`. A successful response is HTTP 200 with a bearer, remaining whole seconds and only `cart.read` in this example. |
| `exchange` returns `Ok(None)` | Commit the denial to preserve any revocation. Return `invalid_grant` and start fresh consent. |
| Protocol error | Roll back. Use `Server::error_response` for the OAuth error. Invalid client authentication produces HTTP 401 with the customer realm. |
| Account mismatch, ineligible membership or storage failure | Roll back and withhold credentials. Check standing and the failed transaction before starting again. |

An otherwise valid, authenticated exchange with a missing, empty or different callback can produce `Grant::RejectCode`. Follow the same account-first exchange path so the denial takes effect. A lost token response also requires a new flow. Reusing a redeemed code can revoke the access it issued.

## Diagnose a rejected request

Check the request shape in a synthetic test. Avoid capturing customer URLs or authorization headers.

| Result | Check |
| --- | --- |
| `invalid_request` | Pass a path and query to the HTTP adapter. If present, the single Host header must match the issuer authority. Keep the authorization query and token form each within 8,192 ASCII bytes and 16 fields. Remove unknown keys and duplicate names. Use a nonempty state of up to 1,024 visible ASCII bytes. |
| `invalid_target` | Compare the decoded resource with the configured value at both endpoints, including the path and any trailing slash. |
| `invalid_scope` | Request explicit, unique, allowlisted customer permissions at authorization. Omit the scope field entirely at exchange. |
| `invalid_client` | Verify the public name and current secret in the confidential service. Check for exactly one Basic authorization header. |
| `invalid_grant` | Start a fresh flow. Use a verifier of 43–128 ASCII letters, digits or characters from `-._~` and send its S256 challenge at authorization. Redeem the code once before expiry. |

## Return a selection for human review

At 10:00 the shop calls `issue` after the buyer approves. Deadlines run from the database clock at issuance. At 10:00:30 the client exchanges the code within its 60-second window. At 10:12 the buyer asks to review basket revision 27. Even a five-minute handoff expires at 10:15 because the grant ends then.

1. [Authorize the delegated read](buyer-agents.md#filter-each-read-and-hand-back-checkout) for the exact basket and `cart.read`. Supply `Authority::handoff` with the locked grant, scope, revision 27, a trusted 32-byte digest of that selection and a lifetime from 1 millisecond through 600 seconds. Commit before delivering the private key through your application.
2. Let the browser open a landing page without consuming the key or revealing the basket. Require sign-in and an explicit action to continue. A preview or page reload should never call `claim_handoff`.
3. Start a transaction for that action. With customer accounts, verify the signed-in session revision first. Call `claim_handoff` with the private key and exact scope. Compare the returned grant subject with the signed-in account, customer, revision and selected company and membership. Verify current permissions and compare the locked basket with the selection revision and digest.
4. Call `Handoff::live` in the claim transaction after waiting for locks. This checks only the time window. Your application must still verify the buyer and selection in step 3. If the deadline passed, the buyer differs or the basket changed to revision 28, roll back. Ask for a fresh selection after a change. If a concurrent grant update produces SQLSTATE `55P03`, roll back the whole transaction and restart the checks.
5. **Commit consumes a successful claim.** Present the verified basket and a fresh quote for human review after commit. For new quotes, set [`RoundAt::Subtotal`](../../reference/selling/tax-calculation.md) explicitly. Use the store’s normal [checkout](../selling/checkout.md) for a separate order decision. Check the human session and [current company terms](companies.md#reject-an-out-of-date-review) again in the order transaction. A buyer who declines the order has still used the handoff.

Open the same review in two test browsers with the same eligible buyer. Only one committed claim should succeed. A rolled-back claim leaves the key available until expiry or revocation. If the key expires while the grant remains live, authorize the selection again and issue a new handoff. If the grant expires, restart consent.

## Verify the integration

Run the [OAuth flows](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-oauth/tests/flows.rs) and [delegation tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-customer-postgres/tests/delegation.rs) from Core using [disposable PostgreSQL](../postgres.md).

```sh
cargo +stable test --locked -p baskrel-oauth --test flows
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-customer-postgres --test delegation
```

In your own test shop, confirm that the basket-only grant cannot open order history. [Disconnect the assistant](buyer-agents.md#disconnect-and-retest) and check that a previously issued, unclaimed review key no longer opens the basket.
