# When one person has several roles

Lee shops for personal supplies, buys packaging for a workshop and sometimes covers the shop’s returns desk. On Friday, Lee leaves the workshop. Their personal shopping account should still work. They should lose access to the workshop’s prices immediately. Their next shift at the returns desk is a separate decision.

In a Core integration, these relationships have independent lifetimes. The application establishes who Lee is and maps that identity to records in the right store. A matching email address alone cannot establish which business Lee represents.

## What each relationship means

| Example record | Question it answers |
| --- | --- |
| Account 11, customer 101 | Can this customer sign in and act under the account’s current standing? |
| Buyer 101, membership 71 in company 7 | Which purchases can Lee make for the workshop, and for how long? |
| A grant for a particular shopping assistant | Which private records did Lee agree to share with this client in this buying context? |
| Staff session with the returns profile | Which staff actions can Lee propose or perform during this session? |
| Confirmation of a specific return | Which version of the proposed action did Lee review? |

The numbers are illustrative. For company history and counter checkout, the membership person ID must match the store’s customer ID. Account and staff IDs remain separate. A company manager’s approval admits a buyer to a company. Customer consent gives a client limited access to selected information. A staff confirmation authorizes the terms of a particular operation. Each decision has a different subject and purpose.

## Why an assistant loses access mid-conversation

At 09:00 Lee allows an assistant to read the workshop basket. At 09:04 the manager revokes membership 71. Even with time left on the grant, a new read must fail when the store checks current membership. A browser handoff prepared before 09:04 still requires a fresh check of the selection and permissions.

The [customer delegation adapter](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-customer-postgres/src/lib.rs) can close open grants for just company 7 and membership 71 with `revoke_membership_grants`. Lee’s personal grant lies outside that selection. The assistant may retain information already returned. Rejoining under a new membership requires a new decision about sharing company information.

## Why suspension needs a wider check

A blocked account’s revision lets the store reject an old login through `verify_session_revision`. Other accounts for the same customer keep their own standing and grants. [Full suspension](../how-to/operations/company-approval.md#remove-access) requires the store to prevent new enrollment, block every linked account, revoke each account’s delegations and revoke the buyer’s memberships. Coordinating those writes prevents another worker from relying on a partially applied suspension.

An invitation waiting for approval can survive this change. The manager reviewing it may still have a valid login and permission to admit buyers. The **invited buyer’s** account standing is the additional fact that determines whether admission can proceed. Checking only the manager would miss the suspension.

## What survives a staff sign-out

At the end of Lee’s shift, signing out closes that staff session and its pending proposals. A [private preview](../how-to/operations/previews.md) bound to the old session becomes unavailable. Other staff sessions have their own lifetimes. After independent recovery authorization, the persistent access layer’s `revoke_sessions` can close the person’s sessions across clients and profiles while preserving assignments. Removing an assignment changes which profiles Lee can use in the future.

A return already committed remains part of the order history. Its confirmation explains why the store acted at the time. A later request to inspect the receipt needs current authority, even from the original reviewer. This distinction lets a store withdraw access without losing the history needed to reconcile a payment.

See [what an agent can authorize](permissions.md) for the checks on individual commands, [buyer delegation](../how-to/operations/buyer-agents.md) for the consent flow and [staff access](../how-to/operations/staff-access.md) for profile changes. [How customer accounts work](customers.md) covers standing and sign-in.
