# Require approval before a customer can order

A trade buyer applies at checkout. Save the application, stop the order and let them return after review. This is a custom Core integration using `baskrel-customer-accounts-postgres`. The starter Storefront has no account review screen. Your application verifies identity, manages sessions and decides who can review accounts.

## Ask your assistant

These need the [staff tools](staff-mcp.md) with the [account tools](../../reference/operations/staff-tools.md#customer-accounts) registered by your store.

```text
List up to 20 customer accounts that are waiting for approval.
```

```text
Show me account 11, its tier, approval status and whether it is blocked.
```

```text
Prepare approval of account 11 with reason trade_verified for me to confirm.
```

The tools cover review, tier changes and blocking. They can't create an account or edit its profile. New to the model? Read [how customer accounts work](../../explanation/customers.md).

## Create the tier and fields

Run the adapter’s `migrate` on a dedicated migration connection. Use [Core transactions](../../reference/transactions.md) at `READ COMMITTED` for definition changes. Supply a trusted store, actor and timestamp.

1. Call `upsert_tier_def` with `tier_key = "trade"`, `approval_required = true` and `active = true`. Create an active `retail` tier with approval disabled if you offer immediate retail access. Choose the tier on the server so an applicant cannot bypass review.
2. Call `upsert_profile_field_def` for `display_name` with `required = true`, `active = true` and `max_len = 64`. To collect a phone number optionally, define `phone` with `required = false`, `active = true` and a suitable maximum such as 32.
3. Pass `None` for each initial expected revision. Keep the returned definition revisions for later edits. Required fields apply across the store, including retail signup. Enforce any extra trade-only requirements in your application.

## Decide who can see and edit a field

`active` controls which fields Core accepts. Loading an account returns its stored profile, even if a definition has since been disabled. Make a separate allowlist for each view and each write. For example, show a reviewer the display name and tier, hide the phone number, and let the signed-in owner change the phone number. Leave both fields out of a basket-only assistant’s response.

For a partial edit, load the current profile server-side, authorize the changed keys and merge them with the active values to keep. If the record contains an inactive value whose removal has not been approved, stop and [review its retention](profile-retention.md#preserve-unrelated-changes) first. Pass the **complete** map and reviewed account revision to `update_profile`. Omitting `phone` removes its value. Sending a disabled key fails validation. Plan how to retain or remove old data before disabling a field. On a revision conflict, reload and let the editor reconcile the changes.

A successful phone edit advances the account revision. A session carrying the previous revision now fails `verify_session_revision` with `Conflict`. Have the buyer sign in again before accepting another protected action.

To stop collecting a value across the store, [retire a profile field](profile-retention.md). For a shopping assistant, [connect customer OAuth](customer-oauth.md) and check the account revision on every delegated read.

## Stop the order at signup

Reserve stable IDs and a request key for this application. For the trade tier above, construct this input in your Rust checkout handler.

```rust
use baskrel_customer_accounts_postgres::RegistrationInput;

let signup = RegistrationInput {
    account_id: 11,
    customer_id: 101,
    request_key: "signup-11".into(),
    tier_key: "trade".into(),
    profile: [("display_name".into(), "River Workshop".into())].into(),
};
```

Call `checkout_signup_and_guard` on a connection **outside any active transaction**. Pass local order acceptance as its callback. The helper commits registration first.

- For account 11, expect `ApprovalRequired(Pending)` and zero callback calls. Show the applicant a receipt for the application. Keep the basket available without reserving stock or taking payment.
- For an eligible buyer, the helper verifies the account revision in a second transaction and calls the callback there. Give the order its own stable command ID. A failed callback rolls back that transaction and leaves the account in place.
- For enrolment away from checkout, use `register_account` inside your own transaction. Commit the receipt’s account and check standing separately before granting access.

If the response is lost, retry registration with the **original input**. Replacing `trade` with `retail` under the same key gives `Conflict`. Reconcile the existing account and any order receipt before trying to accept an order again.

**A registration replay can run the order callback again.** For example, approve account 11 and submit the same signup twice. With unchanged standing, the helper calls the callback both times. The registration key prevents a second account. Inside the callback, use the original order command ID and verify the matching [order receipt](../../reference/transactions.md#acceptance-and-revisions) before repeating any work.

## Review and resume

1. Use `list_accounts` with `Some(ApprovalStatus::Pending)`, `Some(false)`, no initial cursor and a limit of 50. Open account 11 with `load_account`. Check the identity and trade evidence privately.
2. Have an authorized reviewer call `set_approval_status` with the displayed account revision, `ApprovalStatus::Approved` and a reason code such as `Some("trade_verified")`. Choose `Disapproved` if the application fails review. On `Conflict`, reload and review again. A profile change since the review began can invalidate the displayed revision.
3. Check `list_account_events`. With no intervening edit, expect `Registered` at revision 1 and `ApprovalChanged` at revision 2. A separate block still prevents access.
4. After authentication, call `enforce_login_standing` and bind the returned revision to the session. Call `verify_session_revision` in the transaction accepting protected work. On a stale session, require a fresh login and standing check.
5. Requote the basket. Set [subtotal rounding](../../reference/selling/tax-calculation.md) explicitly for new quotes. If company prices apply, [check membership and terms](companies.md) before quoting.

## Verify the blocked path

From a Core checkout with [PostgreSQL server tools](../postgres.md), run the disposable tests.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-customer-accounts-postgres --all-features --test accounts
```

The [signup test](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-customer-accounts-postgres/tests/accounts.rs) checks both pending registration and a failed order callback. For earlier failures, compare the input and connection state with [field limits and account errors](../../reference/operations/account-states.md).
