# How products and stock fit together

A shop sells a box of twelve truffles and loose truffles from the same tray. That one sentence touches a product, two variants, a selling unit and a stock balance. Core keeps these apart, and your application joins them.

This describes a custom Core integration. The starter Storefront has a flat list of simple products [read from a CSV](../reference/storefront/csv.md).

## The pieces

| Piece | What it holds | What it leaves to you |
| --- | --- | --- |
| Product | Title, slug, short and long descriptions, purchase note, publication status and tax class | Page layout and when to show the purchase note |
| Variant | SKU, description, price, sale price, shipping class, selling unit and order limits | Where to offer the SKU |
| Variant choices | Rules matching size, colour or other attributes to a variant | The selector shoppers use |
| Term | A category, tag, brand or other grouping with a parent, position, description and thumbnail ID | Browsing pages and image access |
| Gallery | Ordered photo IDs, alternative text and an optional variant for each photo | Image addresses and resizing |
| Option group | Extra choices with fees and customer files, for a product or a category | Stock for those extras |
| Bundle | A fixed price for a box the buyer fills from other variants | The picker |
| Stock balance | Units of one variant at one location | Which variants share a balance |

A product is what you show. A variant is what you sell. A balance is what you can run out of. A shopper can buy only when the product is `Published` and the variant is `Active`. Core stores the two separately, and neither one says anything about stock.

The product description can explain what’s inside a truffle. The variant description can say how many come in a box. Your application chooses which text goes on the listing and where buyers see the purchase note after checkout. Saving the note alone sends no message.

## Why one SKU can need two receipt lines

For [product 41](../how-to/products/variants.md#match-a-size-to-a-variant), red S and red M share a stock balance. A picker needs the sizes even though inventory only needs the combined count. The cart keeps two lines and checkout can place one hold. The receipt keeps the original sizes so a [return](../how-to/selling/returns.md#return-the-medium-shirt) can credit just the medium.

Red XL belongs to a separate SKU. Its exact assignment takes precedence over the shared SKU, even with none left. That’s why [search](../how-to/products/search.md#choose-what-one-result-means) can list XL as an offered size while excluding it from an in-stock search for red.

## Where stock comes in

The catalogue and the inventory are separate libraries. The inventory knows a location number and a variant number. It never reads a product title or a price.

The variant's `pieces_per_unit` converts an order into pieces: two boxes of twelve make 24. Whether those 24 come out of the loose truffle tray is your decision. If staff prepack boxes, give the boxes their own balance.

From each balance Core works out what a sales channel can sell:

```text
available = on hand - held - quarantined   (never below zero, and zero if the channel is blocked)
```

A cart or a search result holds nothing. A [reservation](../how-to/products/reservations.md) does. See [why two channels see different stock](stock.md).

## Pick the right shape

| You want to sell | Use | Why |
| --- | --- | --- |
| One item with one price | A product with one variant | Price and SKU live on the variant |
| Sizes or formats with their own price or stock | [Several variants](../how-to/products/variants.md) | Each has its own SKU and limits |
| An extra such as a printed sleeve | [An option group](../how-to/products/options.md) | It adds a fee to a line and takes no stock |
| A box the buyer fills | [A bundle](../how-to/products/bundles.md) | Each pick takes stock from its own variant |
| A box that always holds the same twelve | A variant with `pieces_per_unit` of 12 | No picker needed |

## Copies go out of date

The search index, recommendations, feeds and page metadata are copies you build from these records. Saving a product updates none of them. Send each change on yourself, and check [freshness](../how-to/products/freshness.md) before promising stock.

## If you come from WooCommerce

A simple product becomes a product with one variant. A variable product becomes a product with several variants. [Saved choices](../how-to/products/variants.md#match-a-size-to-a-variant) connect a selection such as medium blue to a SKU. The row that matches the most specified attributes wins regardless of row order. Editing its price leaves that mapping intact. Categories, tags and brands are all terms. "Manage stock" becomes balances at locations, and backorders become separate [obligations](../how-to/products/backorders.md) instead of a negative count. The [feature table](../reference/woocommerce.md) lists what has no counterpart.

Ready to try it? [Publish a product](../how-to/products/publish.md). Something already wrong? [Start from the symptom](../how-to/products/troubleshoot.md).
