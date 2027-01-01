# Customer account states and field limits

`baskrel-customer-accounts-postgres` stores customer profiles and standing. The host owns credentials, session expiry and field visibility. These states apply to a custom Core integration. The [reviewed Storefront](../storefront.md#reviewed-version) does not provide account enrolment. For the [planned account preview](../storefront/routes.md#upcoming-account-preview), check `verify_session_revision` on protected requests. Advance the revision on recovery. A fresh sign-in cannot override a block. [Company memberships](../../how-to/operations/companies.md) and [customer delegations](../../how-to/operations/buyer-agents.md) have separate checks.

## Standing

| `ApprovalStatus` | Unblocked sign-in | Unblocked `register_for_checkout` |
| --- | --- | --- |
| `Exempt` | Permitted | `Permitted` |
| `Pending` | Denied | `PendingApproval` |
| `Approved` | Permitted | `Permitted` |
| `Disapproved` | Denied | `ApprovalRequired(Disapproved)` |
| `Unknown` | Denied | `ApprovalRequired(Unknown)` |

`CustomerAccount::is_permitted_to_sign_in` and `is_permitted_for_checkout` evaluate the same snapshot; both return `false` when `blocked` is `true` or `erased_at_ms` is `Some`. `enforce_login_standing` checks a shared-locked account. A block takes precedence over approval status. `verify_session_revision` checks the revision first, so a stale session can get `Conflict` even when the account is now blocked.

`register_for_checkout` commits registration before evaluating standing. `checkout_signup_and_guard` converts `PendingApproval` to `ApprovalRequired(Pending)`. Only `Permitted` proceeds to a second transaction and a fresh revision and standing check before order acceptance. The helper can call the order callback again on a matching [registration replay](../../how-to/operations/accounts.md#stop-the-order-at-signup).

## Changes to approval

| Operation | Result |
| --- | --- |
| `register_account` | New account at revision 1. An active tier requiring review gives `Pending`, otherwise an active tier gives `Exempt`. |
| `set_approval_status` | From any state, the target must differ and be `Pending`, `Approved` or `Disapproved`. |
| `assign_tier` | Requires a different active tier. Only `Exempt` moving to a tier requiring review changes status, to `Pending`. |
| `upsert_tier_def` | Changes the definition only. Existing accounts keep their status. Retroactive review requires explicit transitions. |
| `block_account` / `unblock_account` | Set or clear the block independently of status. Unblocking clears the block reason. Neither restores an earlier revision. |
| `update_profile` | Replaces the entire profile and advances the account revision, even for identical values. Approval status is unchanged. |
| `erase_account_personal_data` / `erase_inactive_accounts_older_than` | Deletes saved addresses, clears `profile_json` to `{}`, overwrites `request_fingerprint` with `[0u8; 32]`, sets `blocked = true`, `blocked_reason_code = "personal_data_erased"` and `erased_at_ms`, increments `revision` and appends `PersonalDataErased`. `erase_inactive_accounts_older_than` skips accounts with any saved address updated at or after `cutoff_ms`. Idempotent if already erased. |

Once an account has `erased_at_ms = Some(...)`, it cannot be resurrected: `register_account` replays, `update_profile`, `set_approval_status`, `assign_tier`, `block_account`, `unblock_account`, `save_address` and `delete_address` all return `Error::Invalid`, and MCP mutation tool preparation rejects erased accounts with `InvalidArguments`.

For example, moving a disapproved trade buyer to retail leaves them disapproved. Unblocking that buyer still leaves sign-in denied. With the `customer` feature, `block_account_and_revoke_delegations` returns the blocked account and revoked grant count. [Full suspension](../../how-to/operations/company-approval.md#remove-access) must cover all linked accounts, grants and company memberships.

## Registration and profile input

| Input | Accepted values |
| --- | --- |
| Store, account, customer, actor, expected revision | Positive integers fitting PostgreSQL `bigint`. Account ID and registration key are unique within the store. Several accounts can link to one customer. |
| Account timestamps | Positive milliseconds. Account edits cannot predate account creation. |
| Tier, field and reason keys | 1–64 ASCII bytes. Start with a lowercase letter or digit. Remaining characters may also include `.`, `_` and `-`. |
| Registration request key | 1–128 bytes. No leading or trailing whitespace or control characters. |
| Field `max_len` | 1–16,384 Unicode scalar values. Values cannot contain control characters or exceed the configured length. |
| Profile | String keys and values. Only active keys are accepted. Every active required field must be present and nonempty after trimming. Optional values may be empty. |

`ProfileFieldDefInput` has `field_key`, `active`, `required` and `max_len`. There is no per-tier or per-view visibility setting. Account and registration debug output omits profile values. Load and list results contain the full profile.

The registration fingerprint covers the operation, store, account ID, customer ID, request key, tier key and all submitted profile pairs. A matching retry on an active account returns the **current account** with `replayed = true` before checking current tier and field definitions. Switching between `register_account` and `register_verified_account` with the same key returns `Conflict`, even with identical inputs. Changing any other fingerprint input under that key also gives `Conflict`. Once an account has been erased (`erased_at_ms.is_some()`), `request_fingerprint` is cleared to `[0u8; 32]` and replaying either operation under its request key returns `Error::Invalid`.

## Directory and staff access

`load_account` looks up one account within a store. `load_account_by_customer` returns `None` for no account and `Conflict` for several. Use `list_accounts_by_customer` to page through all linked profiles, including blocked and erased accounts. For privacy export or erasure, pass the specific account ID. A customer ID alone returns `Invalid` if ambiguous.

`list_accounts` accepts optional approval and blocked filters. `Some(false)` selects only unblocked rows, `Some(true)` only blocked rows and `None` both. Both lists sort by ascending account ID, strictly after the supplied ID. The limit is 1–500.

In the original `mcp` registry, `Lookup` and `ListDirectory` require routine access. `SetApproval`, `AssignTier`, `BlockAccount` and `UnblockAccount` require confirmation tied to the expected revision. The host authorizes direct adapter calls and filters returned records. See [staff tools](../../how-to/operations/staff-mcp.md).

At adoption, previous confirmations carry over as Passkey. The owner can set tiers for standing changes, including assigning an existing tier. Defining a tier changes access rules and always requires Passkey. The [profile tools](staff-tools.md#account-profiles-and-order-mail) also support registration and scoped partial edits. They use text IDs. The table below describes the original six tools.

| MCP tool | Inputs |
| --- | --- |
| `accounts.lookup` | Positive `account_id` |
| `accounts.list` | Lowercase `status` or an empty string for all states, Boolean `blocked_only` and `limit` from 1 through 500. No cursor. |
| `accounts.set_approval` | Account ID, expected revision, `status` of `pending`, `approved` or `disapproved` and `reason_code` |
| `accounts.assign_tier` | Account ID, expected revision and `tier_key` |
| `accounts.block` | Account ID, expected revision and `reason_code` |
| `accounts.unblock` | Account ID and expected revision |

For these six tools, supply `account_id` as a number and `expected_revision` as a positive decimal string. For a tool that takes `reason_code`, use an empty string to omit the reason. The [tool definitions](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-customer-accounts-postgres/src/mcp.rs) prepare commands. The host executes the approved operation against current records. A stale expected revision or repeated block or unblock fails tool preparation with `InvalidArguments`. Direct writes report `Conflict` for these cases.

## Errors

| Result | Cause and recovery |
| --- | --- |
| `Invalid` | Check keys, timestamps, active definitions, required fields, transition target, or whether the account has been permanently erased (`erased_at_ms.is_some()`). |
| `Missing` | A required record is absent. Verify the store and identifier privately. |
| `Conflict` | Check for a stale revision, duplicate registration, changed retry input or repeated block or unblock. Reload before deciding again. |
| `Isolation` | Use `READ COMMITTED` for writes and standing checks. |
| `ActiveTransaction` | Start either checkout signup helper on a connection outside a transaction. |
| `Blocked` or `ApprovalRequired(status)` | Deny access and review current standing. |
| `Storage` or feature-gated `Customer` | Propagate the failure and roll back the affected transaction. Check committed registration separately. |

## History

`list_account_events` returns events in ascending ID order. Event kinds are `Registered`, `ApprovalChanged`, `TierChanged`, `ProfileUpdated`, `Blocked`, `Unblocked` and `PersonalDataErased`. Each event carries the account, revision, actor and timestamp. A tier event includes old and new approval statuses only if the assignment changed standing.

[Type definitions](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-customer-accounts-postgres/src/types.rs) · [Account operations](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-customer-accounts-postgres/src/store.rs) · [Require approval](../../how-to/operations/accounts.md)
