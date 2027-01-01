# Approve and revoke company membership

Use this procedure for a private invitation or a buyer’s confidential request. Neither grants access until an independent human approves it. This is a custom Core workflow. The starter Storefront has no invitation or membership review page. Your application supplies the review page, operator authorization, account checks and proof verifier. The [company adapter](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-companies-postgres/src/store.rs) persists the result.

## Establish the first manager

Create the [company record](companies.md) first. Use `READ COMMITTED` for mutations. Supply positive IDs fitting PostgreSQL `bigint`, trusted timestamps and a nonempty permission list.

1. Verify the operator’s authority in your application. The operator must be a different person from the proposed manager.
2. Where customer accounts are installed, map the **target buyer** to their account and call `enforce_login_standing` in the same transaction before taking company locks. Repeat this step for every approval, even when a manager submits it. The company adapter cannot infer the account mapping.
3. Call `bootstrap_initial_manager` with an unused membership ID, a unique evidence ID, a validity period and `ManageMembers`. Save the human decision behind the evidence ID. Check that the new manager can act once the validity period begins.

Include `ManageMembers` explicitly. The bootstrap input accepts a list of permissions. Omitting this one can leave the company without a manager. Bootstrap requires **no prior memberships**, including revoked ones. Before retiring the last manager, arrange an approved successor.

## Invite a purchaser

1. In store 3, call `create_request` for company 7 and buyer person 101 with request ID 71, `Channel::PrivateInvite` and only `Permission::Buy`. For a buyer-initiated request use `ConfidentialRequest`. Set a future request expiry separately from membership validity. A decision due before noon can grant access starting tomorrow.
2. Use `load_request` and `load_company_snapshot` for a private review. Confirm the stored request is still `Pending`. Build the domain `Proposal` from its stored fields, including the store and buyer person ID, and pass that proposal to `Request::new`. Show the exact buyer, company, channel, request ID, expiry, validity and permissions. Use the stored permission order. The adapter sorts by permission name and removes duplicates.
3. Have a current manager other than buyer 101 review the proposal. Use the snapshot’s `with_directory` and `Request::review` to obtain the `Challenge`. Bind the human decision to the full proposal, actor, manager membership ID and revision, and company revision. Retain the challenge and decision privately.
4. In the approval transaction, recheck the target account first. Call `approve_request` with request ID 71, the reviewed request and company revisions, the authenticated manager’s person ID, a verifier and current time. The adapter rebuilds the challenge under locks. Implement `HumanVerifier::consume` to verify a fresh matching decision once and return a unique positive evidence ID. A session or a client flag cannot serve as proof.
5. Commit. Request 71 moves from `Pending` at revision 1 to `Approved` at revision 2 and creates membership 71 at revision 1. Use the membership revision for any later membership edit. The two records share an ID and have independent revisions. Once active, verify that `authorize` permits buying and denies both managing members and viewing invoices. [Check current terms](companies.md#record-the-agreement) before offering company prices.

Step 1 looks like this in Rust with the PostgreSQL adapter. `now_ms` is your trusted clock.

```rust
use baskrel_companies::{Channel, Period, Permission};
use baskrel_companies_postgres::{CreateRequestInput, Error, StoredRequest, create_request};
use sqlx::{Postgres, Transaction};

/// Invite buyer 101 to purchase for company 7. This grants no access yet.
pub async fn invite(
    tx: &mut Transaction<'_, Postgres>,
    operator: u64,
    now_ms: i64,
) -> Result<StoredRequest, Error> {
    let input = CreateRequestInput {
        request_id: 71,
        company_id: 7,
        buyer_person: 101,
        channel: Channel::PrivateInvite,
        validity: Period { from_ms: now_ms, until_ms: None },
        expires_ms: now_ms + 86_400_000,
        permissions: vec![Permission::Buy],
    };
    create_request(tx, 3, input, operator, now_ms).await
}
```

## Resolve a failed approval

Use `list_requests_for_company` and `list_memberships_for_buyer` privately. After a lost response, look for an approved request and matching membership before collecting another decision.

- **Stale review.** On `Conflict`, reload both revisions. If a decision is still needed, show the current proposal and collect fresh evidence. A revoked manager or reused evidence also prevents approval.
- **Deadline passed.** At the request expiry instant approval fails, even if the record still says `Pending`. Cancel obsolete pending requests with `cancel_request` and the expected revision. Create a fresh request with a new ID. A cancelled ID stays used.
- **Overlapping membership.** Check future memberships too. Choose disjoint periods, or authorize a change to the existing membership. Periods can meet at an exclusive end. An end must be later than the start and still in the future when granting access.

To change an unrevoked membership, authorize the change in the host and call `update_membership` with its expected revision, the complete replacement permissions and validity period. Check the new revision and require a fresh purchase review. A revoked membership needs a new request with a new ID. Retain a private record of who authorized edits and revocations. The stored membership’s approval evidence still describes the original grant.

## Remove access

**One company.** Authorize the removal. If [buyer assistants](buyer-agents.md) are enabled, call `revoke_membership_grants` for the exact store, company and membership before `revoke_membership` in the same transaction. Supply the current membership revision. Verify that the old company purchase fails checkout and that personal access is unaffected. Cancel obsolete invitations separately.

**Full suspension.** Prevent enrollment and reactivation for this customer in the host while suspended. Serialize that decision with enrollment. Blocking one account does not block the others. In one `READ COMMITTED` transaction:

1. Page through `list_accounts_by_customer` and call `block_account` for each unblocked account in ascending account ID order. Do not block an already blocked or erased account again.
2. With delegation installed, call `revoke_account_grants` for every linked account, including blocked ones. For a single active account the account adapter’s `customer` feature provides `block_account_and_revoke_delegations` to combine these two steps.
3. Call `revoke_all_for_buyer` with the mapped **person ID**. Keep the lock order of accounts, grants, companies and memberships. Roll back the entire operation on error.

A repeat `revoke_membership` on an already revoked membership returns `Conflict`. Reload the record to confirm the first removal. `revoke_all_for_buyer` returns only the memberships changed by this call, including future ones that had no revocation time.

Revoking memberships leaves pending requests in place. The target account check prevents a later approval while blocked. Unblocking the account does not recreate revoked memberships or grants.

## Verify the two failure paths

Run the [disposable database tests](../postgres.md) from Core.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh --all-features -p baskrel-companies-postgres -p baskrel-customer-accounts-postgres
```

The suites cover self-approval, stale revisions, combined suspension and revocation concurrent with approval. In your integration, block the buyer while a manager has an invitation open, then attempt approval. The account check must stop the operation before a new membership is issued.
