# Which file changes which part of the shop

You want to change how the shop looks. In WooCommerce you would open the Site Editor and pick a template. Baskrel has no editor screen. The answer depends on which kind of shop you run.

- The **starter Storefront** draws its pages from HTML and CSS files in your project. You edit the files.
- A **custom Core shop** draws its own pages. Core supplies data and a few typed pieces, such as banners and search metadata.

An assistant can change the typed pieces through staff tools that your application registers. It cannot edit the starter's theme files through MCP.

## The starter's files

| What a shopper sees | File | Guide |
| --- | --- | --- |
| Header, footer, page title, cart count | [`templates/base.html`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/templates/base.html) | [Theme](../how-to/theme.md) |
| Home page, categories, search, product cards | [`templates/catalogue.html`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/templates/catalogue.html) | [Catalogue page](../how-to/storefront/catalogue-page.md) |
| One product | [`templates/product.html`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/templates/product.html) | [Product page](../how-to/storefront/product-page.md) |
| Cart | [`templates/cart.html`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/templates/cart.html) | [Cart and checkout](../how-to/storefront/checkout-page.md) |
| Review before ordering | [`templates/checkout.html`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/templates/checkout.html) | [Cart and checkout](../how-to/storefront/checkout-page.md) |
| Order lines on checkout and confirmation | [`templates/summary.html`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/templates/summary.html) | [Cart and checkout](../how-to/storefront/checkout-page.md) |
| Order confirmation | [`templates/receipt.html`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/templates/receipt.html) | [Cart and checkout](../how-to/storefront/checkout-page.md) |
| Error page for cart, checkout and unavailable products | [`templates/problem.html`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/templates/problem.html) | [Theme](../how-to/theme.md) |
| Colours, spacing, narrow screens | [`assets/shop.css`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/assets/shop.css) | [Theme](../how-to/theme.md) |

The [template variables](../reference/storefront/templates.md) list the data each file receives. A template can only show what the Rust code passes to it. To show something else, such as related products, change [`src/pages.rs`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/pages.rs) too.

## Where WooCommerce ideas land

| WooCommerce | In Baskrel |
| --- | --- |
| Block theme and global styles | `assets/shop.css` in the starter |
| Templates and template parts | The files above. `summary.html` is a shared part. |
| Patterns and content blocks | A [page block](../how-to/operations/templates.md) in a custom shop |
| Store notice | A scheduled [banner](../how-to/operations/templates.md) in a custom shop, or a line in `base.html` |
| Shortcodes | No equivalent. Your template or route calls Rust. |
| Widgets | Parts of your own templates |
| Coming soon page | Not supported |
| SEO plugin settings | [SEO staff tools](../reference/discovery/tools.md) in a custom shop |

## Why the split exists

Prices, stock and permissions must be right whichever theme you use. Core keeps those decisions in Rust and leaves page layout to your application. A template edit can therefore change what a shopper reads, but not what the server accepts. A disabled button helps the shopper. The checkout still checks stock itself.

The starter is a local demo of that arrangement. It does not use Core's banners, gallery, search filters or SEO output. Add them in your application if you need them. See [what replaces each WooCommerce feature](../reference/woocommerce.md).
