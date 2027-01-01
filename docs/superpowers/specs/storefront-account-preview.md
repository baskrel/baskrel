# Optional Storefront accounts: review scope

## Personal history preview (#149)

[Build My account and purchase history](https://github.com/baskrel/baskrel/issues/149) extends the account preview, not the published guest starter. Its acceptance criteria are:

> - [ ] Place orders in two independent browser sessions. Each viewer sees only their own history, including after restart. Foreign references behave like missing ones.
> - [ ] Render active orders first on the overview and newest first in history. Show number, date, channel, status and total in desktop lists and mobile cards.
> - [ ] Exercise accessible filters, search, pagination, empty results, stale sessions and private caching. Verify theme support, disabled features and headless behavior.
> - [ ] Keep guest shopping available. Update Storefront setup, customer guides and the WooCommerce feature map.

### Proposed Storefront contract for testing

- `account-shop` uses a separate local PostgreSQL cluster. Start with an in-stock product in a browser project, use the printed origin, and register two fictional buyers through the local inbox. Keep `account-demo` disposable, with profile and passkey flows but no purchase history. Both modes retain guest checkout.
- `GET /account` shows sign-in or a signed-in overview with up to five open orders, Profile and sign-out. In `account-shop`, **Orders** opens `GET /account/orders`. In `account-demo`, the history route should return 404.
- List personal purchases newest first, five per page. Search by purchased name or order number and filter by status, channel and date. Convert inclusive UTC end dates to the next midnight before calling Core’s exclusive upper bound. Keep the continuation on the server and recheck the browser and account for each page.
- Verify that both themes show the same fields on desktop and mobile and that clearing filters restores the latest purchase. Never expose these records through the starter stock connector.

## Sign-in and registration (#145)

Requirements from [Storefront accounts #145](https://github.com/baskrel/baskrel/issues/145), quoted here to distinguish the proposal from the reviewed guest release:

> ## Parent
>
> Let customers see their orders and check status #66
>
> ## What to build
>
> Provide optional Storefront account registration, email verification, passkey enrollment, sign-in, recovery, profile and logout while preserving guest shopping.
>
> ## Acceptance criteria
>
> - [ ] Use synthetic accounts and local delivery doubles. Test a second device, expired or replayed verification, recovery, sign-out and stale sessions.
> - [ ] Derive customer and account from the session. Recheck standing and revision. A blocked account cannot use an old session or access a different buyer.
> - [ ] Shared contact details alone cannot disclose previous purchases. Offer registration after guest checkout without claiming past guest orders.
> - [ ] Test disabled accounts, isolated fictional demo identities, embedded and live themes and headless mode. Document local setup and provider ownership.

Related requirements from [customer history #66](https://github.com/baskrel/baskrel/issues/66):

> ### Storefront and guest tracking
>
> - Add My account navigation, an active-order overview, Orders, Profile, optional Companies and Connected assistants, and sign-out. Use desktop lists and mobile cards with number, date, channel, status and total. Provide accessible empty states, filters, pagination and dedicated details. Reload the selected cart, prices and history together on context changes. Prevent stale tabs and shared caches from exposing prior contexts.
> - Require email for online guest checkout. Preserve the immediate session receipt and offer a private order-specific link. Show purchased items, totals, payment status and fulfilment progress. Omit private contact information, addresses, sensitive references and free-text notes. An order number and email alone cannot reveal details.
> - Default guest links to 30 days, configurable by store. Verify the original destination before recovery. Replacement invalidates previous access; erasure revokes access. Keep links out of logs. Account creation never automatically claims guest orders.
> - Use Core for new durable Storefront orders. Preserve legacy receipt references and stock restoration without duplicate writes or inferred ownership. Keep embedded and live themes, disposable demos, simulated payment notices and headless operation working.
>
