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

These routes are proposed in [#145](https://github.com/baskrel/baskrel/issues/145), **not** in the [reviewed version](../storefront.md#reviewed-version). Ordinary previews and headless shops keep their existing routes.

[The customer history plan](https://github.com/baskrel/baskrel/issues/66) calls for optional My account navigation and order history. [Account preview #145](https://github.com/baskrel/baskrel/issues/145) covers registration, email verification, passkey enrolment, sign-in, recovery, profile and sign-out. Guest checkout must remain available. Signing up after checkout must not transfer earlier guest orders. See [customer identity](../../explanation/customers.md) and [planned template changes](templates.md#upcoming-account-preview). Use the reviewed routes above until a new Storefront revision is published.
