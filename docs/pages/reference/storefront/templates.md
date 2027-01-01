# Browser template variables

The [Storefront renderer](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/pages.rs) uses MiniJinja HTML templates. This is the local pickup theme. The Core document and content tools have their own template contracts.

## Shared context

| Name | Meaning |
| --- | --- |
| `shop_name` | The configured display name. |
| `revision` | Current cart revision. Keep the hidden field in every cart and checkout form. |
| `cart.lines` | Lines ordered by SKU. Each exposes `sku`, `name`, `quantity`, `online`, `subtotal_cents`. |
| `cart.units` | Sum of quantities across lines. |
| `cart.available` | Every requested quantity fits current online availability. Check for a nonempty cart separately. |
| `cart.total_cents` | Sum of line subtotals in cents. |

## Views

| File | Additional data |
| --- | --- |
| `base.html` | Common layout and blocks used by child templates. |
| `catalogue.html` | Filtered `products`, sorted unique `categories`, `search.q` and `search.category`. |
| `product.html` | One `item` plus the separate `description` from Short description. |
| `cart.html` | Shared cart and revision. |
| `checkout.html` | Shared cart and revision. The form submits one pickup window. |
| `receipt.html` | `order.number`, `order.pickup`, `order.quote`. Use the saved quote because the live cart has already cleared. |
| `summary.html` | Included with a local `quote` from either the current cart or receipt. |
| `problem.html` | Application error response with a message placeholder. The error handler uses an embedded file. Restart for changes to this response. |

Each catalogue product and detail item contains the [stock fields](../storefront.md#stock-object), `category` and `remaining`. The latter is the online count less the current cart quantity, floored at zero. Use `item.product` on a listing and `line.name` in a cart.

## Filters and forms

Templates can use MiniJinja’s built-in filters, such as `sort`, `selectattr` and `title`, plus `cad` and `art`. The [content security policy](../../how-to/theme.md#know-what-the-server-blocks) blocks inline styles and scripts. See recipes for the [catalogue](../../how-to/storefront/catalogue-page.md), [product](../../how-to/storefront/product-page.md) and [cart and checkout](../../how-to/storefront/checkout-page.md) pages.

- The `cad` price filter, used in [`catalogue.html`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/templates/catalogue.html) formats cents as a price. For example, `1850` displays as `$18.50`. Reuse that expression to show the price without an extra currency label.
- `{{ item.sku | art }}` returns an illustration filename. Prefix it with `/assets/` in an image source.
- `{{ search.q | urlencode }}` preserves a query in URL parameters. Keep ordinary HTML escaping for customer-visible text.

Keep the [form field names and methods](routes.md#form-submissions) intact. A visible disabled button helps a shopper, but the server makes the final stock decision. See [edit the theme](../../how-to/theme.md).

## Upcoming account preview

The [reviewed starter](../storefront.md#reviewed-version) does not include account history or guest tracking controls. A separate Storefront source revision implements them in `account-shop`; its [`account.html`](https://github.com/baskrel/baskrel-storefront/blob/650397786fe5f8d54e9930b426986fb4e908d2f2/templates/account.html) provides the history navigation and filters.

When adapting [personal history](routes.md#upcoming-account-preview), show the order navigation only for signed-in shoppers with history enabled. Preserve the labels for the search, dates, status and channel. Check that the number, date, channel, status and total remain visible on narrow screens.

For the separate revision's [purchase detail view](../../how-to/operations/accounts.md#show-personal-purchase-history), link the purchase number from the overview and full list. In [`purchase.html`](https://github.com/baskrel/baskrel-storefront/blob/650397786fe5f8d54e9930b426986fb4e908d2f2/templates/purchase.html), keep the original quote separate from current totals and show only recorded events in the timeline. Escape historical labels, choices, tracking numbers and customer-visible notes as text. Check keyboard navigation and mobile layouts in embedded and live themes.

For [guest tracking #148](https://github.com/baskrel/baskrel/issues/148), ask for an email address and make the private link optional. Never populate these fields from an earlier receipt. The reviewed starter has no guest contact or tracking controls.

The [optional account routes](routes.md#upcoming-account-preview) are not in the [reviewed version](../storefront.md#reviewed-version). [Customer history #66](https://github.com/baskrel/baskrel/issues/66) calls for My account navigation. [Account preview #145](https://github.com/baskrel/baskrel/issues/145) calls for registration after guest checkout and testing both embedded and live themes. Offer registration on the guest receipt when accounts are enabled. Neither a template field nor a submitted customer ID proves identity. The application must derive the buyer from the session.
