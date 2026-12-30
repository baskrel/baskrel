# Change the catalogue page

Use these recipes on a [starter project](start.md) with `headless = false`. The home page is [`templates/catalogue.html`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/templates/catalogue.html). Run `baskrel dev` or [Compose](start.md#keep-a-local-shop-with-compose) so a save refreshes the page.

The page receives `products` in the order of your CSV, `categories`, and `search.q` and `search.category`. Each product has `sku`, `product`, `category`, `unit_price_cents`, `online` and `remaining`. See [template variables](../../reference/storefront/templates.md).

## Sort by price or name

Change the loop line.

```jinja
{% for item in products|sort(attribute="unit_price_cents") %}
```

Use `attribute="product"` to sort by name. This sets one order for everyone. The starter has no sort menu.

## Hide sold-out products

Filter the loop. You can combine it with sorting.

```jinja
{% for item in products|selectattr("online")|sort(attribute="unit_price_cents") %}
```

The search result count still includes hidden products. Change the `results` line to count the same list.

```jinja
{% if search.q %}<p class="results">{% set shown = products|selectattr("online")|list %}{{ shown | length }} {{ "result" if shown | length == 1 else "results" }} for “{{ search.q }}” &nbsp; <a href="/">Clear filters</a></p>{% endif %}
```

If every product is sold out, the page says the catalogue is empty. With a search or category chosen, it says no products match. Change that message if it can happen in your shop.

## Change the product card

To show a low-stock message, replace the `stock` span.

```jinja
<span class="stock {{ 'empty' if not item.online }}">{{ "Only " ~ item.online ~ " left" if item.online > 0 and item.online <= 2 else item.online ~ " available" }}</span>
```

To show the category above each name, add this line before the card's `<div class="row">`.

```html
<p class="kicker">{{ item.category }}</p>
```

Keep the form and its hidden `sku` and `revision` fields. The button posts to `/cart/add`.

## Change the grid

In `assets/shop.css`, `.grid` sets three columns. At 880px and below, the first `@media` block sets two columns. The 660px block only tightens the spacing and keeps two columns. Edit `repeat(3, minmax(0, 1fr))` for the wide layout and check all three widths. The starter shows every product on one page.

## Filter by price, brand or attribute

The starter filters only by one category and by name or SKU. Its import keeps no brands or attributes. A custom shop can use `baskrel-search`, which filters by category, tag, availability, attribute and price range. A brand is an attribute that your application puts in the search document.

This program checks one product against a filter. Add `baskrel-search` as a [path dependency](../integrate.md).

```rust
use baskrel_search::{Availability, FacetFilter, SearchDocument, Visibility, matches_facets};
use std::collections::{BTreeMap, BTreeSet};

fn main() {
    let set = |value: &str| BTreeSet::from([value.to_owned()]);
    let mug = SearchDocument {
        store: 1,
        doc_id: 1,
        revision: 1,
        sku: Some("mug-12".into()),
        title: "Travel mug".into(),
        body: String::new(),
        visibility: Visibility::Public,
        availability: Availability::InStock,
        price_cents: Some(1_800),
        currency: Some(*b"CAD"),
        categories: set("drinkware"),
        tags: BTreeSet::new(),
        attributes: BTreeMap::from([("brand".into(), set("north-mill"))]),
        updated_at_ms: 1,
    };
    let filter = FacetFilter {
        currency: Some(*b"CAD"),
        max_price_cents: Some(2_000),
        attributes: BTreeMap::from([("brand".into(), set("north-mill"))]),
        availability: BTreeSet::from([Availability::InStock]),
        ..Default::default()
    };
    println!("{}", matches_facets(&mug, &filter));
    let cheaper = FacetFilter { max_price_cents: Some(1_000), ..filter };
    println!("{}", matches_facets(&mug, &cheaper));
}
```

It prints `true` and then `false`. `matches_facets` checks facets only. It does not check visibility, so filter hidden products first. For stored search, sorting and pages, use [product search](../products/search.md). A price filter or price sort needs a currency.

## Check your change

Open the page, choose a category and search for a product. Check a sold-out item and a narrow window. Then run `cargo +stable test --locked --workspace` in the shop. If a test expects the old text or product order, update it on purpose.
