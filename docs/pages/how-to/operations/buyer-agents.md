# Let a shopping assistant read a private basket

Give a customer’s chosen assistant temporary read access to one buying context. This custom Core integration requires a confidential client, a private consent page, tools and record filters. The public stock tool does not supply private basket access. Keep order acceptance and payment under separate human control.

## Where is my latest order?

Enable `assistant` on `baskrel-orders-postgres`. It enables `buyers`, but not `payments`. Enable `payments` separately when using `DelegatedHistory::detail` on orders with payment history: detail replays the order through `load`. Run the orders, account and delegation migrations, plus the company migrations for work purchases. Use `Server::customer_history(issuer, resource, clients)` and the [customer code flow](customer-oauth.md) with a dedicated registration. An ordinary customer server cannot grant history, even if it already uses the same scope names.

1. Show the account, client and selected context. Ask separately for `orders.read` (my purchases here) or `company.orders.read` (all purchases for this company). Verify current membership and, for all buyers, `ViewCompanyOrders`. Issue and exchange one scope per grant as below. List and revoke grants independently, even after membership loss.
2. Construct `DelegatedHistory::new(store, &server, token)` with the trusted store. Use a fresh transaction for every operation, including `discover` before advertising tools. Roll back errors and commit before returning results. Keep tokens, searches and results private.
3. Call `list` with `BuyerQuery { limit: 1, ..Default::default() }` and no cursor. Do not filter to open orders. For search, set `search` to the number or recorded product name. Keep continuations server-side. If the page is empty, report no matching purchases in this context. Otherwise, take the first item and pass `PurchaseRef::Id(first.order_id)` to `status`. Report lifecycle, balance and recorded pickup or shipment progress separately. Use `detail` for the receipt and changes. Treat foreign and missing purchases alike. Never infer collection from payment.

These tools cannot place, change or pay for orders. Disconnect the grant and check that discovery and reads fail while a separately approved context still works.

## Choose a narrow scope

1. Configure `baskrel_oauth::Server::customer` with a separate issuer, resource and client registration from staff. Register the exact HTTPS callback and a nonempty allowlist of unique customer scope names. Reserve `staff` for staff access.
2. Define a scope such as `cart.read` in your application. Require code flow with S256 PKCE, state and the exact resource. Validate the request with `Server::authorize`. A scope name alone provides no basket lookup or ownership check.
3. Derive the `Subject` from the authenticated customer. Supply positive account and customer IDs and the current account revision. Leave both company and membership absent for personal purchases. For [company purchases](companies.md), include both verified IDs.
4. Show the client, exact account, selected basket and requested permissions privately. Grant only the subset the buyer approves. Supply approved scope names once each, sorted and separated by single spaces.

For example, account 11, customer 101, revision 2 selects Workshop 7 under membership 71. The host uses customer 101 as [buyer person 101 in store 3](companies.md#partition-the-baskets). The subject's revision is the **account** revision. Membership 71 has its own revision and permissions, which the host checks separately. Granting `cart.read` should expose only that basket. Test a request for the same customer’s personal basket, another Workshop buyer’s basket and an invoice. Deny all three.

## Issue and exchange the grant

Run `baskrel_customer_postgres::migrate` with a migration pool. Create an `Authority` for the store and customer server. The delegation `Subject` uses `i64` identifiers. Use checked conversions for the account and company adapters’ `u64` identifiers and require positive values. Bind the request to a fresh private browser flow with CSRF protection. Keep codes, tokens, links and query strings out of logs.

1. Verify a fresh human signature over `Authority::consent`. The digest binds the request, registration, subject and selected permissions. It cannot establish human consent by itself. Recheck the subject, record one-use evidence and call `issue` with a positive proof ID unique within the store. Release the code only after commit.
2. In a fresh exchange transaction, stores using [customer accounts](accounts.md) call `peek_code_subject` on the original token request. If no subject matches, deny the request. If it returns a subject, call `verify_session_revision` for that account and revision before `exchange`. This locks the account before the grant. A peek can match an expired or already redeemed code. It gives no authority to issue a token.
3. **Commit an `exchange` result of `Ok(None)`** and deny the request. This preserves revocations for reused codes or bad proof. On an error, roll back. If the account check failed, deny access. Never retry a spent code.
4. On success, compare `issued.grant.subject()` with the original subject. Verify current registration, account and company eligibility. Roll back on a mismatch. Commit a verified exchange before releasing the token.

Stores with their own account model can call `exchange` and `lock` directly and must still verify the live subject against their own records.

A code issued at 10:00 expires at 10:01. If exchanged at 10:00:30, the grant still expires at 10:15. Both deadlines are exclusive. The customer flow has no refresh grant. Start fresh consent when access expires or a response containing a token is lost.

## Filter each read and hand back checkout

For every protected request, including tool discovery, start a fresh transaction.

1. In an account-backed store, call `peek_token_subject`, then `verify_session_revision` and then `lock`. Reject missing results or a locked subject different from the peek. A browser session and an assistant token each need their own checks.
2. Require `Delegation::allows` for the exact permission. Compare the verified account’s customer ID with the subject. For company baskets, call `lock_company_snapshot` after locking the grant. Use `with_directory` with the current time to recheck the purchase and compare the resulting membership ID with the grant. Reject a replacement membership even if the same buyer rejoined the same company. Filter by the complete basket scope even when the caller supplies a single record ID.
3. Check expiry again after waits. Commit before releasing data. Never reuse a cached grant decision.

For a browser review, call `handoff` after authorizing the exact selection. Supply an allowed scope, positive selection revision, trusted 32-byte digest and a lifetime from 1 millisecond through 10 minutes. Grant expiry can shorten it. Release the private key after commit.

On an explicit browser action, verify the signed-in account revision first and call `claim_handoff` with the key and exact scope. It locks the handoff row for update and then uses `lock_grant` to take a shared grant lock without waiting. See the [browser review steps](customer-oauth.md#return-a-selection-for-human-review). Compare the subject, membership, selection revision and digest with trusted records. Call `Handoff::live` after lock waits. Commit a valid claim once, then have the human review a fresh quote. A handoff never places the order.

| Problem | Recovery |
| --- | --- |
| No claim returned | Check scope, expiry, previous consumption and revocation privately. Request a new handoff only under a live grant. |
| Wrong browser account or changed selection | Roll back the claim. A rollback preserves the key while the grant and key remain valid. Require the right account and a fresh review of any changed selection. |
| Grant lock reports SQLSTATE `55P03` | A competing writer holds the grant. Roll back the entire transaction and recheck authorization from the beginning. |

This function runs steps 1 and 2 for a personal basket. Company baskets also need the membership check, and every caller still has to filter records and commit.

```rust
use baskrel_customer_accounts_postgres::verify_session_revision;
use baskrel_customer_postgres::{Authority, Delegation};
use sqlx::{Postgres, Transaction};

/// Returns the grant only if this request may read the basket right now.
pub async fn basket_grant(
    tx: &mut Transaction<'_, Postgres>,
    authority: &Authority<'_>,
    token: &str,
) -> Result<Option<Delegation>, String> {
    let debug = |error| format!("{error:?}");
    let Some(subject) = authority.peek_token_subject(tx, token).await.map_err(debug)? else {
        return Ok(None);
    };
    // Lock the account before the grant.
    let account = subject.account.try_into().map_err(|_| "bad account ID")?;
    let revision = subject.revision.try_into().map_err(|_| "bad revision")?;
    let verified = verify_session_revision(tx, 3, account, revision)
        .await
        .map_err(|error| format!("{error:?}"))?;
    // A company grant must not open the personal basket.
    let personal = subject.company.is_none()
        && subject.membership.is_none()
        && i64::try_from(verified.customer_id) == Ok(subject.customer);
    let grant = authority.lock(tx, token).await.map_err(debug)?;
    Ok(grant.filter(|g| personal && g.subject() == subject && g.allows("cart.read")))
}
```

## Disconnect and retest

Use `active` on an authenticated customer page to list live grants for the account, customer and revision across contexts, including outstanding codes. An empty list after a profile edit can mean that remaining grants belong to the previous revision. Derive the owner from the session and call `revoke` with the selected grant ID. Allow withdrawal even after membership loss. A committed revocation blocks subsequent reads and leaves unrelated grants usable. It cannot retract records already released.

For a wider withdrawal, use `revoke_account_grants` for a store, account and customer or `revoke_membership_grants` for one store, company and membership in a `READ COMMITTED` transaction. Both helpers return the number of newly revoked rows. This can include expired grants because the helpers select every matching unrevoked row, across account revisions. Repeating the same operation with no intervening grants returns zero. See [full suspension](company-approval.md#remove-access) for the lock order.

Run the [disposable tests](../postgres.md) from Core.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-customer-postgres --test delegation
```

The [delegation suite](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-customer-postgres/tests/delegation.rs) checks scope, revocation across workers, code reuse and single-use handoff. Exercise your own record filters separately with the four basket and invoice requests above.
