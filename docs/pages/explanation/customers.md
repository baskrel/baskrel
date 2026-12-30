# How customer accounts work

Robin wants to order for a workshop. Your shop has to know who Robin is, what Robin has told you and whether Robin may order yet. WooCommerce handles all three with WordPress users and the My account page. Core splits them.

This applies to a custom Core integration. The starter Storefront takes pickup orders without accounts.

## Who does what

| Need | Provided by |
| --- | --- |
| Registration form, sign-in, sessions, passwords and resets | Your application |
| Profile values, tier, approval and blocking | [`baskrel-customer-accounts-postgres`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-customer-accounts-postgres/src/store.rs) |
| Marketing choice | [Marketing consent](../how-to/operations/preferences.md) |
| Buying for a company | [Company membership](../how-to/operations/companies.md) |
| Assistant access to a basket | [Customer delegation](../how-to/operations/buyer-agents.md) |

Core stores no passwords. You prove who someone is and map that person to an account ID and a customer ID.

## Standing and revision

An account is exempt from approval, pending, approved, disapproved or unknown. It can also be blocked, whatever its status. Every change raises the account revision. Bind the revision to the session and check it before protected work. A blocked customer's old session then fails. See [account states](../reference/operations/account-states.md).

## Profiles

A profile is a set of text fields that you define, such as a display name or phone number. There is no built-in billing or shipping address, and online orders carry no customer ID. So Core can't list "my orders". Your application has to keep its own link from customer to order ID.

Editing a profile address does not change [marketing consent](../how-to/operations/preferences.md#change-the-recipient-address).

## From the WooCommerce My account page

| My account area | In a Core shop |
| --- | --- |
| Dashboard, account details, log out | Your pages |
| Orders and order again | Your application keeps the customer-to-order link |
| Addresses | Profile fields or your own records |
| Payment methods | Your payment provider |
| Downloads | Not supported |
| Guest orders linked after email confirmation | Not supported |

Next, [require approval before a customer can order](../how-to/operations/accounts.md).
