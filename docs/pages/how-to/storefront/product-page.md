# Change the product page

Use these recipes on a [starter project](start.md). The file is [`templates/product.html`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/templates/product.html), at `/products/{sku}`. It receives `item`, the `description` from your CSV's short description (for a sample variation without one, its attributes), and the [shared variables](../../reference/storefront/templates.md).

## Add breadcrumbs

Replace the `← All gear` link.

```html
<nav class="back" aria-label="Breadcrumb">
  <a href="/">All gear</a> /
  <a href="/?category={{ item.category | urlencode }}">{{ item.category }}</a> /
  <span aria-current="page">{{ item.product }}</span>
</nav>
```

These are visible links only. For breadcrumb data that search engines read, see [product metadata](../discovery/product-pages.md).

## Show the SKU

Add this line after `<p>{{ description }}</p>`.

```html
<p class="muted">SKU: {{ item.sku }}</p>
```

Keep the quantity form, including `sku` and `revision`. Its `max` attribute is `item.remaining`, and the server checks stock again.

## Show related products

The template only receives the current product, so this needs a Rust change. In [`src/pages.rs`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/pages.rs), replace the body of the `Page::Product(sku)` arm.

```rust
let product = shop.product(&sku)?;
let related: Vec<_> = shop
    .products()
    .iter()
    .filter(|other| other.category == product.category && other.sku != product.sku)
    .filter(|other| other.stock().online > 0)
    .take(3)
    .map(|other| listing(other, session))
    .collect();
(
    "product.html",
    context! {item => listing(product, session), description => &product.description, related, ..shared},
)
```

Then add this after the closing `</div>` of `detail` in the template.

```jinja
{% if related %}
<h2>More in {{ item.category }}</h2>
<ul>
  {% for other in related %}<li><a href="/products/{{ other.sku }}">{{ other.product }}</a> {{ other.unit_price_cents | cad }}</li>{% endfor %}
</ul>
{% endif %}
```

Restart `baskrel dev` after the Rust change. This picks the first three in-stock items in the same category. To choose upsells and cross-sells by hand, use [recommendations](../products/recommendations.md).

## Photos and options

The starter shows one SVG illustration per SKU. It has no gallery, zoom or variation selector. To change the illustration, [replace artwork](../theme.md#replace-artwork). Each variation in the bundled sample is its own product page. A custom shop can use a [product gallery](../products/gallery.md), [variants](../products/variants.md) and [paid options](../products/options.md).

## Check your change

Open an in-stock product, a sold-out product and one already at its limit in your cart. Run `cargo +stable test --locked --workspace` in the shop.
