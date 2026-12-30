# Retire a customer profile field

Suppose your shop no longer needs a phone number for pickup. You want to stop collecting it, remove saved numbers and keep each customer’s display name. In `baskrel-customer-accounts-postgres`, **disabling a field leaves its existing values in place**. Your application controls who can see the values and when to remove them.

This is a Core integration for a store with [customer accounts](accounts.md). The starter Storefront has no profile administration screen.

## Decide what to change

| Goal | Action |
| --- | --- |
| Hide the number from a reviewer | Omit `phone` from the reviewer’s response. Keep the field active if customers still use it. |
| Remove one customer’s optional number | Authorize the edit, load that customer’s profile and save it without `phone`. Leave the store definition alone. |
| Stop collecting numbers for everyone | Update all forms and writers, disable the definition, then remove existing values from the accounts you reviewed. |

`load_account`, `load_account_by_customer` and `list_accounts` return full profiles. Select the fields for each audience **before** sending a response to a browser, export or tool. Apply the same rule to registration receipts, including replays. Permit edits separately. Saving only the fields visible to a reviewer could silently remove other optional values.

Test both directions with a fictional reviewer. Show the display name, omit the number from the response and reject attempts to edit the hidden number. Verify that a permitted name edit still preserves the number while the field is active. The account adapter validates keys and values. Your application decides who may read or write them.

## Stop collection

1. Find every use of `phone` in signup, checkout, imports, profile edits and downstream jobs. Remove the field from forms and reject new submissions of that key. If it was required, coordinate the definition change with those writers so new registrations can still succeed.
2. Identify any values your store must keep separately before proceeding. The next successful profile save must omit all inactive fields. Pause conflicting edits during the change if you need time to review those values. Keep the settings and revisions returned by definition writes in your store’s configuration records. The adapter has no public field definition lookup.
3. In a [READ COMMITTED transaction](../../reference/transactions.md), call `upsert_profile_field_def` with the current **definition** revision. For a previously optional field at revision 1, use `Some(1)` and the following input. Supply the store, an authorized actor and the current timestamp in milliseconds.

```rust
use baskrel_customer_accounts_postgres::ProfileFieldDefInput;

let field = ProfileFieldDefInput {
    field_key: "phone".into(),
    required: false,
    max_len: 32,
    active: false,
};
```

Commit the returned definition at revision 2. If the change fails, keep the cleanup paused until the stored definition and the input accepted by every writer agree. An existing account at revision 1 still has revision 1. Disabling the field alone leaves sessions at that revision unchanged. A new registration or profile update that includes `phone` now fails with `Invalid`, even when the submitted value is empty.

## Remove the stored values

Start with a disposable account. For example, register retail account 11 with required `display_name` set to `River Workshop` and optional `phone` set to `555-0199` before disabling the field. Confirm that both keys are still present on the server after the definition change.

1. Call `list_accounts(tx, store, None, None, None, 100)` to include every approval state and both blocked and unblocked accounts. For each subsequent page use `Some(last_account_id)` as the cursor. Stop on an empty page. Each page is a separate read. A newly created account with an ID below the cursor will only appear if you scan that range again.
2. For each affected account, open a short transaction and load its latest profile. Skip accounts that already lack the key. Otherwise remove `phone` from a copy of the full map. Check that each remaining key is active and all required values are present. Set aside unexpected fields for review.
3. Call `update_profile` with the **account** revision you just read, the complete replacement map, actor and timestamp. Commit before recording progress. Keep counts and a private list of unresolved account IDs. Leave profile values out of the progress log.
4. For account 11, expect `{"display_name":"River Workshop"}` at revision 2. Check `list_account_events` for `ProfileUpdated`. The event identifies the change, actor and revision without storing the previous phone number.
5. Check that `verify_session_revision` with revision 1 returns `Conflict`. Ask the customer to sign in again. A [delegated read](buyer-agents.md) tied to the old revision must also fail the account check.

## Preserve unrelated changes

Run these two checks before processing the rest of the directory.

| Test account | Expected result | Safe action |
| --- | --- | --- |
| Account 12 has both `phone` and a previously disabled `old_code`. | Removing only `phone` leaves an inactive key, so the replacement fails with `Invalid`. Removing both would lose the code. | Skip the entire write and flag account 12. Decide separately whether to retain the code elsewhere or authorize removal of both fields. Never strip every inactive key automatically. |
| Account 13 was listed at revision 1. An editor saved the name “River Studio” at revision 2 before retirement. | A write using revision 1 fails with `Conflict`. | Roll back, load revision 2 and remove only `phone` from that map. After a successful write, verify “River Studio” at revision 3. |

## Recover and verify

| Result | What to do |
| --- | --- |
| Definition `Conflict` | Roll back. Reconcile the last committed settings and revision with the authorized configuration owner before resubmitting. Avoid guessing a revision. |
| `Invalid` on save | Check for another disabled key, a newly required field or a stricter [field limit](../../reference/operations/account-states.md). Record the unresolved ID before continuing and revisit it before declaring the cleanup complete. |
| Lost response after a save | Reload the account. If the key is absent, skip the write. A repeat save with a fresh revision would advance the revision again. |
| Original signup retried | An exact replay returns the current account with `replayed = true`. It leaves the removed number absent. Changing the original input under the same request key gives `Conflict`. |

Run a second pass from the first page, including previously skipped records. Report any unresolved accounts separately. A completed pass should find no `phone` keys. Check the store’s own caches, exports, backups and restore procedure separately. A profile update preserves the account, registration fingerprint and event history. Keep contact details out of request keys and reason codes, which are stored separately from the profile. It cannot remove copies from an issued invoice or a separate system. Reactivating a field cannot recover values that have already been removed.

Run the [account suite](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-customer-accounts-postgres/tests/accounts.rs) from Core with [disposable PostgreSQL](../postgres.md). It covers replacement, stale edits, registration replay and session checks.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-customer-accounts-postgres --all-features --test accounts
```
