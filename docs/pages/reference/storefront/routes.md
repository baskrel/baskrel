# Storefront routes and responses

The [native server](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/main.rs) listens on `127.0.0.1:4317`. The [container setup](../../how-to/storefront/start.md) listens on all interfaces inside the container and publishes the port on host loopback only. The [router](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/web.rs) requires the exact Host `127.0.0.1:4317` in both cases. A supplied Origin must be `http://127.0.0.1:4317`. A mismatch returns 403. Use the printed address, including the port.

## Public reads

| Method and path | Successful result | Limits |
| --- | --- | --- |
| `GET /products.json` | Array of [stock objects](../storefront.md#stock-object). | Includes sold-out listings. No paging or category parameter is required. |
| `GET /stock?sku=…` | One stock object. | Missing argument gives 400. Unknown or wrong-case SKU gives 404. |

These are the only application routes in headless mode. The browser version adds the routes below. Treat them as HTML navigation and form actions.

## Browser views

| GET route | Purpose |
| --- | --- |
| `/` | Catalogue, optionally filtered by `q` and `category`. Both conditions apply. |
| `/products/{sku}` | Detail for an exact SKU. Unknown product returns 404. |
| `/cart` | Browser cart with a current availability check. |
| `/checkout` | Review and pickup choice. An empty cart redirects to `/cart`. |
| `/orders/{number}` | Current session’s latest receipt only. Other order numbers are unavailable. |
| `/assets/{file}` | Registered artwork or CSS. Development also serves `reload.js`. |
| `/__dev/revision` | Development-only revision for live reload. |

## Form submissions

Browser forms carry the current revision. A valid cart update changes the revision. Edits with an old revision fail so an earlier tab cannot replace newer choices.

| POST route | Fields | Success |
| --- | --- | --- |
| `/cart/add` | `sku`, positive `quantity`, `revision` | Increase quantity and redirect to the cart. |
| `/cart/update` | `sku`, absolute `quantity`, `revision` | Replace quantity or remove at zero. Redirect to the cart. |
| `/checkout` | `revision`, `pickup` of `morning` or `afternoon` | Save the quote, reduce stock, clear the cart and redirect to the numbered receipt. |

Redirects use 303. In the same active session an exact replay of the latest confirmation returns the same receipt. A different pickup window with an old revision conflicts. The cart cookie is scoped to `/`, HTTP-only and SameSite Strict. Its session data lives in the process. Restarting ends access to the old browser receipt even when stock persists.

### Upcoming Core checkout

The [reviewed version](../storefront.md#reviewed-version) uses the browser session alone. A separate account-preview source revision adds buyer matching in its [checkout handlers and middleware](https://github.com/baskrel/baskrel-storefront/blob/650397786fe5f8d54e9930b426986fb4e908d2f2/src/web.rs), [session receipt](https://github.com/baskrel/baskrel-storefront/blob/650397786fe5f8d54e9930b426986fb4e908d2f2/src/session.rs) and [receipt rendering](https://github.com/baskrel/baskrel-storefront/blob/650397786fe5f8d54e9930b426986fb4e908d2f2/src/pages.rs). It matches the buyer on `POST /checkout` retries and `GET /orders/{number}`. A guest receipt requires a guest request. A signed-in receipt requires the same store, account and account revision in a trusted `BuyerSession` request extension supplied by server middleware, not form fields. A buyer mismatch returns 409 on replay after request validation and 404 on receipt lookup. For example, a guest replay of a signed-in PostgreSQL checkout without an email fails validation with 400 instead. An exact replay also matches the original revision, pickup, normalized guest email and tracking choice.

Only [PostgreSQL-backed checkout](https://github.com/baskrel/baskrel-storefront/blob/650397786fe5f8d54e9930b426986fb4e908d2f2/src/database/acceptance.rs) verifies the supplied account and revision with Core when accepting a new order. Verification failure returns 503 rather than accepting a guest order. Memory previews remain disposable. Headless mode adds no checkout or receipt routes. This separate source revision does not change the reviewed starter baseline.

[Guest tracking #148](https://github.com/baskrel/baskrel/issues/148) is separate from session receipts. The reviewed starter has no tracking routes. The separate revision registers [guest routes](https://github.com/baskrel/baskrel-storefront/blob/650397786fe5f8d54e9930b426986fb4e908d2f2/src/web/guest.rs) in non-headless routers, including ordinary previews; without a delivery extension the tracking handlers return 404. The native `account-shop` supplies a fictional delivery double by default. When adding [Core guest tracking](../transactions.md#guest-tracking), submit the private code in a POST body, not a URL path or query. Only a successful verification at the original mailbox can replace the link. A request with an order number and email must never return order details. Never record private links or request bodies.

## Application errors

| Status | Meaning |
| --- | --- |
| 400 | Invalid quantity or arithmetic overflow. |
| 404 | Unknown item, unavailable receipt or absent route. |
| 409 | Stale session or revision, insufficient stock or empty cart on confirmation. |
| 503 | Failure while recording the order. |
| 500 during live editing | A registered template could not load or render. |

Malformed requests can also fail during framework parsing before a shop action runs. See [cart recovery](../../how-to/storefront/cart.md) and [startup problems](../../how-to/startup.md).

## Upcoming account preview

The separate revision implements [history #149](https://github.com/baskrel/baskrel/issues/149) in its PostgreSQL `account-shop` preview. Its [`GET /account` overview and `GET /account/orders`](https://github.com/baskrel/baskrel-storefront/blob/650397786fe5f8d54e9930b426986fb4e908d2f2/src/web/accounts/history.rs) show active orders and a paged purchase list, with search by number or product name and filters by date, status and channel. The disposable `account-demo` has no durable history. See [personal purchase history](../../how-to/operations/accounts.md#show-personal-purchase-history).

The account routes are **not** in the [reviewed version](../storefront.md#reviewed-version). In the separate revision, ordinary previews do not enable account routes, while headless shops omit both account and guest routes.

The separate revision implements [purchase details #150](https://github.com/baskrel/baskrel/issues/150) at [`GET /account/orders/{id}`](https://github.com/baskrel/baskrel-storefront/blob/650397786fe5f8d54e9930b426986fb4e908d2f2/src/web/accounts/purchase.rs) in `account-shop`. The link text shows the purchase number. The ID selects a record, not a buyer. It calls [buyer_detail](../../explanation/order-status.md#what-can-the-buyer-check) with the verified context: personal by default or the [selected company membership](../../how-to/operations/accounts.md#choose-a-company) when company shopping is enabled. Missing and inaccessible purchases return 404, including after sign-out or a switch to a different context. Responses use `Cache-Control: no-store`. This route is separate from the latest checkout receipt at `/orders/{number}`.

[The customer history plan](https://github.com/baskrel/baskrel/issues/66) calls for optional My account navigation and order history. [Account preview #145](https://github.com/baskrel/baskrel/issues/145) covers registration, email verification, passkey enrolment, sign-in, recovery, profile and sign-out. Guest checkout must remain available. Signing up after checkout must not transfer earlier guest orders. See [customer identity](../../explanation/customers.md) and [planned template changes](templates.md#upcoming-account-preview). Use the reviewed routes above until a new Storefront revision is published.
