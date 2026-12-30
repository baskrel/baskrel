# Customize the shop theme

Use a [project with products](storefront/start.md) and `headless = false` in `baskrel.toml`. Start [Compose](storefront/start.md#keep-a-local-shop-with-compose) or run `baskrel dev` for live edits. The disposable container demo uses embedded files. Open the printed URL and add an item to the cart so you can check that the preview keeps it.

See [which file changes which part](../explanation/design.md). For one page, use the [catalogue](storefront/catalogue-page.md), [product](storefront/product-page.md) or [cart and checkout](storefront/checkout-page.md) recipes.

## Change the banner

In `templates/catalogue.html`, replace the text inside the banner’s `<h1>` with your shop headline. Keep the template blocks and the `{{ shop_name }}` expression. Save and check the refreshed page. If JavaScript is off, refresh manually.

For a store-wide name change, edit `name` in `baskrel.toml` and restart after finishing your cart check.

## Adjust the colours

In `assets/shop.css`, edit the existing properties in `:root`. For a navy accent on white, use these values.

```css
--ink: #15243a;
--green: #184579;
--paper: #ffffff;
```

Check links, keyboard focus, buttons and the narrow layout. Reopen the cart and compare its quantity and price. A theme refresh should preserve both.

## Change the header and footer

Both live in `templates/base.html` and appear on every page except the error page. To show the cart total beside the count, edit the cart link.

```jinja
Cart <span>{{ cart.units }}</span> {{ cart.total_cents | cad }}
```

For a small mini cart without JavaScript, add this inside the header’s `<div class="wrap row">`.

```jinja
{% if cart.units %}
<details>
  <summary>In your cart</summary>
  <ul>{% for line in cart.lines %}<li>{{ line.quantity }} × {{ line.name }}, {{ line.subtotal_cents | cad }}</li>{% endfor %}</ul>
  <a href="/cart">View cart</a>
</details>
{% endif %}
```

It opens in place and pushes the header taller. Check it on a narrow screen. The footer text, `Local demo · Prices in CAD · Pickup only`, is plain text in the same file.

## Add a store notice

Add this line above `<main>` in `base.html`.

```html
<aside class="wrap notice" aria-label="Store notice">Pickup only. The counter closes at 4 pm on Friday.</aside>
```

Style it in `shop.css`, for example `.notice { padding-block: .6rem; font-weight: 650 }`. It stays until you remove it and shoppers cannot dismiss it. For scheduled notices in a custom shop, [publish a banner](operations/templates.md).

## Know what the server blocks

The starter sends a strict content security policy. Inline `style` attributes, web fonts and images from other sites do not load. Your own scripts do not load either, except that `baskrel dev` allows scripts from the shop itself for live reload. Put styles in `shop.css`. The font is the system font.

Only files registered in [the asset handler](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/assets.rs) are served under `/assets/`, and it reads them as text and labels them CSS or SVG. `baskrel dev` also serves its own reload script there. The policy already allows a PNG from your own shop, but the handler must first learn to serve binary files with the `image/png` type. A web font needs the same handler change with its own type, and a `font-src 'self'` rule in [the policy](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/web.rs).

To change the logo, replace `assets/mark.svg`. It is also the browser icon and the fallback product picture.

The error page, `templates/problem.html`, covers cart and checkout problems and unavailable products. It is built into the program. Restart the preview after editing it, or rebuild the container.

## Replace artwork

Edit a registered SVG under `assets/`. For a new filename, check the [asset registry](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/assets.rs) and [product mapping](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/product_art.rs). Register the file and map the SKU, then restart the native preview or rebuild with Compose for Rust changes. The server only serves registered assets.

If a template fails, use the filename in the preview error to correct the markup and save again. With Rust installed, run `cargo +stable test --locked --workspace` before committing the theme.
