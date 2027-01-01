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

The original six tools handle review, tier assignment and blocking. Their legacy Confirm actions carry over as Passkey on adoption. In a new policy, applying an existing rule is configurable. Defining a tier changes access rules and always needs Passkey. Saved addresses use separate operations. Read [how customer accounts work](../../explanation/customers.md).

## Link another verified account

Can a customer shop at the counter before signing up? Yes. For the [counter directory](../selling/pos.md#choose-a-personal-buyer), use `create_customer` with a new ID, name and one contact. If your application keeps its own directory, call `record_customer(tx, store, customer_id)` instead. This records only the ID. Neither operation creates an account.

1. Verify the shopper’s right to this specific customer record. For a counter customer, verify the contact and require independent receipt evidence or staff help. Never rely on a matching email or phone alone.
2. Call `register_verified_account` with the same arguments as `register_account`. Use a fresh account ID and registration key for each additional account. Retry with the same operation and inputs. Ordinary registration, checkout signup and `accounts.register` create new customers only.
3. Check `verify_session_revision` for the signed-in account. Blocking one account with `block_account_and_revoke_delegations` leaves the others and their grants intact. Do not revoke customer-wide company memberships for an account-only block.

For a phone-only buyer, send an SMS challenge only on request during online enrollment. Bind it to the browser and exact destination. Have authorized staff verify the buyer independently, for example against private receipt evidence. Give the buyer a short-lived, single-use approval separately from the SMS. Bind it to the store, customer and contact. Recheck that directory entry during registration. Never let the browser choose a customer ID.

Offer a passkey. Don’t let someone with a reassigned number bypass the independent check through login or recovery. Use the authenticated `BuyerSession` with `buyer_order` to retrieve a completed sale. Don’t scan purchases by contact or transfer guest receipts.

Before applying accounts migration `0004_customers.sql` in the 0.45.0 minor upgrade, back up the database and review store joins and foreign keys that rely on one account per customer. The migration preserves existing links. Older binaries reject this migration. Restore the backup to roll back.

## Change one profile field

Ask “Can I change the name on account 10 without changing the phone?” Enable the [profile tools](../../reference/operations/staff-tools.md#account-profiles-and-order-mail) alongside the original registry. Use `accounts.register` for a verified customer and active tier. Keep registration retries tied to the original key.

1. Read the current revision. With `UpdateProfile` and access to the name field, preview `accounts.update_profile`. The example host also requires `Lookup` for disclosure.
2. Send only changed keys. At revision 1, use `{"account_id":"10","expected_revision":"1","profile_json":"{\"name\":\"Kim\"}","preview":true,"request_key":""}`.
3. Check the permitted values. For an actual change, set `preview` false, use a fresh key and follow the owner’s tier. With Ask, a matching yes advances the revision to 2. Hidden phone data survives the merge.

Stop on a stale revision, inaccessible field, erased account or retained inactive value. [Review retention](profile-retention.md) before retiring data. Preview `accounts.define_field` or `accounts.define_tier` separately. Changing definitions does not rewrite existing profiles or assign a new tier.

## Create the tier and fields

Run the adapter’s `migrate` on a dedicated migration connection. Use [Core transactions](../../reference/transactions.md) at `READ COMMITTED` for definition changes. Supply a trusted store, actor and timestamp.

1. Call `upsert_tier_def` with `tier_key = "trade"`, `approval_required = true` and `active = true`. Create an active `retail` tier with approval disabled if you offer immediate retail access. Choose the tier on the server so an applicant cannot bypass review.
2. Call `upsert_profile_field_def` for `display_name` with `required = true`, `active = true` and `max_len = 64`. To collect a phone number optionally, define `phone` with `required = false`, `active = true` and a suitable maximum such as 32.
3. Pass `None` for each initial expected revision. Keep the returned definition revisions for later edits. Required fields apply across the store, including retail signup. Enforce any extra trade-only requirements in your application.

## Decide who can see and edit a field

`active` controls which fields Core accepts. Loading an account returns its stored profile, even if a definition has since been disabled. Make a separate allowlist for each view and each write. For example, show a reviewer the display name and tier, hide the phone number, and let the signed-in owner change the phone number. Leave both fields out of a basket-only assistant’s response.

When calling the underlying Rust API directly for a partial edit, load the current profile server-side, authorize the changed keys and merge them with the active values to keep. If the record contains an inactive value whose removal has not been approved, stop and [review its retention](profile-retention.md#preserve-unrelated-changes) first. Pass the **complete** map and reviewed account revision to `update_profile`. Omitting `phone` removes its value. Sending a disabled key fails validation. Plan how to retain or remove old data before disabling a field. On a revision conflict, reload and let the editor reconcile the changes.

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

If the response is lost, retry registration with the **original input**. Replacing `trade` with `retail` under the same key gives `Conflict`. Once an account has been privacy-erased (`erased_at_ms` set and `request_fingerprint` zeroed), retrying `register_account` under its request key returns `Invalid`. Reconcile the existing account and any order receipt before trying to accept an order again.

**A registration replay can run the order callback again.** For example, approve account 11 and submit the same signup twice. With unchanged standing, the helper calls the callback both times. The registration key prevents a second account. Inside the callback, use the original order command ID and verify the matching [order receipt](../../reference/transactions.md#acceptance-and-revisions) before repeating any work.

## Review and resume

1. Use `list_accounts` with `Some(ApprovalStatus::Pending)`, `Some(false)`, no initial cursor and a limit of 50. Open account 11 with `load_account`. Check the identity and trade evidence privately.
2. Have an authorized reviewer call `set_approval_status` with the displayed account revision, `ApprovalStatus::Approved` and a reason code such as `Some("trade_verified")`. Choose `Disapproved` if the application fails review. On `Conflict`, reload and review again. A profile change since the review began can invalidate the displayed revision.
3. Check `list_account_events`. With no intervening edit, expect `Registered` at revision 1 and `ApprovalChanged` at revision 2. A separate block still prevents access.
4. After authentication, call `enforce_login_standing` and bind the returned revision to the session. Call `verify_session_revision` in the transaction accepting protected work. On a stale session, require a fresh login and standing check.
5. Requote the basket. Set [subtotal rounding](../../reference/selling/tax-calculation.md) explicitly for new quotes. If company prices apply, [check membership and terms](companies.md) before quoting.

## Save billing and shipping addresses

Store reusable billing and shipping addresses for an existing account in `baskrel_customer_accounts.addresses`. Run `save_address` and `delete_address` inside a `READ COMMITTED` transaction with a trusted `store`, `account_id`, `actor` and positive `now_ms`.

- Supply `AddressInput` with a positive store-unique `address_id`, `AddressKind::Billing` or `AddressKind::Shipping`, an optional `label` (1–64 bytes after trimming, no control characters), `is_default` and a `baskrel_values::PostalAddress` (`line1`, `city` and a two-ASCII-letter `country` normalized uppercase are required; optional fields reject blank text, control characters and overlong values with `Error::Invalid`).
- Pass `expected_revision = None` to create an address at revision 1 (`Error::Conflict` if `(store, address_id)` already exists). Pass `Some(revision)` to update an address owned by `(store, account_id)` and increment its revision (`Error::Missing` if absent or owned by another account, `Error::Conflict` on a stale revision, `Error::Invalid` if `now_ms` predates `created_at_ms`).
- Each account can have at most one default `Billing` address and one default `Shipping` address (enforced by a partial unique index). Saving with `is_default = true` locks `(store, account_id)` in `accounts` `FOR UPDATE`, checks for an already-committed duplicate `(store, address_id)` before clearing other defaults, and clears `is_default` on any displaced default of the same kind while incrementing its `revision`, advancing `updated_at_ms` (`GREATEST(updated_at_ms, now_ms)`) and recording `updated_by`. Any stale update or delete against the displaced address’s old revision therefore returns `Error::Conflict`. Always roll back the transaction if `save_address` returns an error: two concurrent creates on different accounts in the same store using the same `address_id` lock only their own account row, so the losing transaction can pass the initial duplicate check, clear its account’s prior default and then return `Error::Conflict` at `INSERT`, which only rollback undoes. Neither `save_address` nor `delete_address` changes `accounts.revision`, so active login sessions remain valid.
- Call `delete_address(tx, store, account_id, address_id, expected_revision, actor, now_ms)` to delete an address after checking its ownership, revision and timestamp. Deleting a default address leaves that kind with no default and does not promote another saved address.

**What is the default delivery address for this customer?** Call `default_address(tx, store, account_id, AddressKind::Shipping)` for the authenticated store and account. It returns `Ok(Some(StoredAddress))` when a default delivery address is marked, or `Ok(None)` when none is set. Use `default_address(tx, store, account_id, AddressKind::Billing)` for the default billing address, `load_address(tx, store, account_id, address_id)` for one saved address and `list_addresses(tx, store, account_id, kind)` (ordered `is_default DESC, address_id ASC`, with `None` for both kinds or `Some(AddressKind::...)` for one kind) to render the customer's address book.

```rust
use baskrel_customer_accounts_postgres::{
    AddressInput, AddressKind, default_address, save_address,
};
use baskrel_values::PostalAddress;

let shipping = AddressInput {
    address_id: 201,
    kind: AddressKind::Shipping,
    label: Some("Workshop".into()),
    is_default: true,
    address: PostalAddress {
        recipient_name: Some("Robin River".into()),
        company: Some("River Workshop".into()),
        line1: "100 Main St".into(),
        line2: None,
        city: "Montreal".into(),
        region: Some("QC".into()),
        postal_code: Some("H2X 1Y4".into()),
        country: "ca".into(),
        phone: Some("+1-514-555-0101".into()),
    },
};

let saved = save_address(tx, store, 11, &shipping, None, actor, now_ms).await?;
let default_delivery = default_address(tx, store, 11, AddressKind::Shipping).await?;
```

At checkout, copy the selected `StoredAddress.address` (`PostalAddress`) into an `OrderContact` and persist it with [`baskrel_orders_postgres::save_order_contact`](../selling/manual-order.md) (or your own snapshot table if you do not use `order_contacts`). Later edits or deletions of saved customer addresses only change `baskrel_customer_accounts.addresses` and never mutate snapshots stored on accepted orders. Both `AddressInput` and `StoredAddress` redact `label` and `address` in `Debug` output.

## Find a personal order

**Can a customer look up an order by number from a second verified account?** Yes, if both accounts identify the customer who currently holds the personal assignment in that store and `pending_counter` is false. Partial and aborted counter sales grant no access. After a transfer to another personal customer, the replacement customer's verified accounts gain access and the original buyer loses it. A company assignment gives neither buyer personal access. Erasure removes access.

Enable `buyers` on `baskrel-orders-postgres`. Migrate accounts and [orders](../../reference/transactions.md#acceptance-and-revisions) first. The server authenticates the shopper and builds `BuyerSession { store, account, revision }` from trusted session data. Never accept these fields from a lookup form.

1. In a read-committed transaction call `accept_for_buyer(tx, id, &meta, &order, &lines, &labels, session, None)` for personal checkout. Keep the commercial `OrderMeta.customer_id` and audit actor unchanged. For a company purchase, verify the session revision first, use the verified customer ID as the membership person ID and pass `Some(purchase)` from [company checkout](companies.md) in that transaction. If your directory uses different person IDs, map them to customer IDs before recording memberships. Core rejects a different buyer or a purchase that no longer matches the locked membership and terms at database time, even on retry. Review changed terms again before checkout.
2. Lock the account before company records and the order, then reserve stock. Propagate every error. Keep the original identity, choices and labels on retries. A second verified account can read a personal order but cannot replay the first account’s checkout.
3. For each lookup start a fresh read-committed transaction and call `buyer_order(tx, session, PurchaseRef::Number("A12"))` or use `PurchaseRef::Id(820)`. Both acceptance and lookup lock the account and check current standing and revision. Return the `BuyerOrder` only after commit. Show the same not-found response for every `Ok(None)`. Never fall back to staff lookup.

Guest, legacy, company and coupon-only orders stay out of personal lookup. Registering the original guest email does not claim a purchase. Use [guest tracking](../../reference/transactions.md#guest-tracking) separately. Personal lookup alone grants no assistant access; a separately consented [delegated history](buyer-agents.md#where-is-my-latest-order) can allow an assistant to read purchases. Review [buyer export and erasure](profile-retention.md#export-erase-and-retain-personal-data-across-adapters) before enabling this feature.

## Choose a company

**Where is my latest order for work?** Start with personal shopping. Offer a separate choice for each active membership. Use the store's customer ID as the company person ID. Run `baskrel_companies_postgres::migrate` before enabling company selection. Grant the server access to lock companies and memberships for shared reads.

Pass `session.company(company_id, membership_id)` instead of `session` to `list_buyer_orders`, `buyer_order`, `buyer_status` and `buyer_detail`. Each operation checks the account, company standing and exact live membership. It shows only this buyer's purchases under that membership. Rejoining does not restore old orders. Expired pricing terms stop checkout, not history.

Partition carts by membership. Discard cursors and invalidate old checkout forms on every switch. After locking the account, call `baskrel_companies_postgres::current_purchase` with the verified customer and company. Compare the whole result with the reviewed purchase, reprice and recalculate tax before payment. Pass the matching purchase to `accept_for_buyer` in that transaction. Never silently substitute personal pricing.

## Correct the buyer on an order

1. Under the store’s staff authority lock, check the order and the current assignment in `purchase_buyers`. Skip pending assignments: `correct_buyer` returns `Stale` when `pending_counter` is true. Verify the new customer independently. For a company, verify that the company and membership belong to that store and customer. Core takes these mappings from your server, not a browser or an email match.
2. Require `BuyerPermission::Correct` and confirmation through `baskrel-access`. Bind `BuyerCorrection` to the store, order, positive command ID, expected **assignment** revision (starts at zero), target customer, `company` (`None` for personal or `Some((company_id, membership_id))`) and `CorrectionReason::WrongCustomer` or `WrongContext`. Recheck scope and eligibility at execution.
3. In the same read-committed transaction, call `correct_buyer(tx, permit, now_ms)`. Revoke any links your application issued for that order before committing. Propagate errors. `true` means the assignment revision advanced by one. An exact retry by the same person with fresh confirmation returns `false` while the destination assignment is retained. Erasing that assignment or reusing the command ID with different terms makes the retry return `Conflict`. A stale revision, missing assignment or erased assignment rejects new corrections with `Stale`.

After commit, new lookups check the replacement assignment. A correction changes neither the commercial customer nor charges, stock, payments or reports. Make financial adjustments separately. Never authorize from an old contact, export or audit record. Core cannot recall an in-flight response, a downloaded receipt or an application cache. Bind application links to the live assignment revision and require a non-erased assignment with `pending_counter = false` on every use. The order adapter does not manage external links.

## Show personal purchase history

**Where is my latest order?** For the [proposed Storefront account preview](../../reference/storefront/routes.md#upcoming-account-preview), test that **My account → Orders** with filters cleared starts with the latest personal purchase, even if it is no longer open. Check search by number or purchased name and filters for status, channel and date. Signing up after checkout must not add earlier guest purchases.

To test [purchase details #150](https://github.com/baskrel/baskrel/issues/150), select the order number with the keyboard. Compare the original items with the current total. Read **Lifecycle**, **Balance** and **Fulfilment** separately. A completed order can still show a refund due after a return. Check **Timeline** for recorded changes, shipment quantities, tracking numbers and messages for the buyer. Don’t infer pickup or delivery from a payment. Use **Back to orders** to return to the list. Sign out, then check that reopening the detail URL reveals no purchase.

In addition to the permissions for single-order lookup, grant the trusted history reader `SELECT` on `baskrel_orders.purchase_labels`. Every page references this table, even without a search term.

For a custom store, start a fresh read-committed transaction with the authenticated session above. Call `list_buyer_orders(tx, session, &BuyerQuery::default(), None)` and commit before showing the first item. Show its number, channel, acceptance date, currency, gross total and lifecycle status. If the list is empty, say “No matching purchases.” An open order is not necessarily unpaid or ready for pickup.

To find an older purchase, set `search` to part of the order number or the product name recorded at purchase. Combine this with a channel, date range or status. Keep `next_cursor` on the server for the next request. Start over when the shopper changes filters or accounts. Recheck the session on every page and never substitute a staff search. See the [personal query contract](../../reference/selling/order-actions.md#personal-purchase-history).

## Verify the blocked path

From a Core checkout with [PostgreSQL server tools](../postgres.md), run the disposable tests.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-customer-accounts-postgres --all-features --test accounts
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-customer-accounts-postgres --all-features --test addresses
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --features buyers --test orders buyers
```

The [signup test](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-customer-accounts-postgres/tests/accounts.rs) checks both pending registration and a failed order callback, and the [addresses test](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-customer-accounts-postgres/tests/addresses.rs) checks saved billing and shipping addresses, default switching, revision conflicts and that a cloned `PostalAddress` snapshot stays unchanged after editing or deleting the saved record. For earlier failures, compare the input and connection state with [field limits and account errors](../../reference/operations/account-states.md).
