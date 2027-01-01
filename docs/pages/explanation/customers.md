# How customer accounts work

Robin wants to order for a workshop. Your shop has to know who Robin is, what Robin has told you and whether Robin may order yet. WooCommerce handles all three with WordPress users and the My account page. Core splits them.

The [reviewed Storefront](../reference/storefront.md#reviewed-version) takes guest pickup orders. The planned [optional account preview](../reference/storefront/routes.md#upcoming-account-preview) aims to add sign-in without requiring it for checkout. Test with fictional buyers and a local inbox, not a mail provider. If email codes alone allow sign-in, anyone who can read that inbox can sign in. Never use real customer data.

When someone registers after guest checkout, create a new customer and account. Do not claim the guest receipt or match a counter customer by email. Only later signed-in orders should use that account. Keep disposable demo identities separate from persistent shops.

## Who does what

| Need | Provided by |
| --- | --- |
| Registration form, sign-in, sessions, passwords and resets | Your application |
| Profile values, saved billing and shipping addresses, tier, approval and blocking | [`baskrel-customer-accounts-postgres`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-customer-accounts-postgres/src/store.rs) |
| Marketing choice | [Marketing consent](../how-to/operations/preferences.md) |
| Buying for a company | [Company membership](../how-to/operations/companies.md) |
| Assistant access to a basket | [Customer delegation](../how-to/operations/buyer-agents.md) |

Core stores no passwords. You prove who someone is and map that person to an account ID and a customer ID.

## Standing and revision

An account is exempt from approval, pending, approved, disapproved or unknown. It can also be blocked, whatever its status. Every standing, tier, block or profile change raises the account revision. Bind the revision to the session and check it before protected work. A blocked customer's old session then fails. Saving or deleting a customer's billing or shipping address locks the account row to serialize default switching without advancing `accounts.revision`, so active login sessions remain valid; each saved address tracks its own optimistic revision. See [account states](../reference/operations/account-states.md).

## Profiles and saved addresses

A profile is a set of text fields that you define, such as a display name or phone number. Saved billing and shipping addresses live separately in `baskrel-customer-accounts-postgres` (`baskrel_customer_accounts.addresses`) using `baskrel_values::PostalAddress`, with at most one default billing address and one default shipping address per account. Editing or deleting a saved address only changes `baskrel_customer_accounts.addresses` and never mutates snapshots saved on orders via `baskrel_orders_postgres::save_order_contact`.

Different buyers can share `OrderMeta.customer_id`, for example through a coupon. The `list_orders` filter is for commercial reporting, not authorization. For [personal order lookup](../how-to/operations/accounts.md#find-a-personal-order), enable `buyers`, record the buyer with `accept_for_buyer` and use `buyer_order` with a server-authenticated `BuyerSession`. Core verifies the account and its link to the customer on each lookup. Your application still supplies the account pages and guest tracking. The reviewed Storefront has no customer accounts, saved addresses or account order history.

Editing a profile or saved address does not change [marketing consent](../how-to/operations/preferences.md#change-the-recipient-address).

## From the WooCommerce My account page

| My account area | In a Core shop |
| --- | --- |
| Dashboard, account details, log out | Your pages |
| Orders and order again | Core’s `buyer_order` checks access to one personal purchase by ID or number. Your application handles sign-in, history pages and ordering again. |
| Addresses | [Saved billing and shipping addresses](../how-to/operations/accounts.md#save-billing-and-shipping-addresses) in `baskrel-customer-accounts-postgres` (`save_address`, `load_address`, `list_addresses`, `default_address`, `delete_address`); your pages render the address book and copy chosen addresses onto orders via `baskrel_orders_postgres::save_order_contact` at checkout |
| Payment methods | Your payment provider |
| Downloads | Not supported |
| Guest orders linked after email confirmation | Not supported |

Next, [require approval before a customer can order](../how-to/operations/accounts.md).
