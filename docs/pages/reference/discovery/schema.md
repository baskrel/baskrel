# Public metadata and structured data

The [SEO library](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-seo/src) renders HTML from a store-selected guest view. It does not discover routes, read customer sessions or publish files. [Render a product example](../../how-to/discovery/product-pages.md) to inspect the HTML.

## Head renderers

| Method | Inputs beyond the base `Page` |
| --- | --- |
| `head()` | No additional options. |
| `head_for(merchant)` | Display name of the site. |
| `head_with_robots(merchant, robots)` | Optional merchant name and an explicit robots policy. |
| `head_with_options(&options)` | Social fields, meta keywords, robots, pagination, merchant entity, rich product, collection and FAQ entries. |

A canonical is a normalized absolute HTTPS URL without credentials, fragment, controls or whitespace. The offer, breadcrumb and alternate page URLs share the configured origin. Images may use a separate HTTPS host. A language such as `fr-CA` yields an Open Graph locale of `fr_CA`.

## Product data

| Type | Constraints and representation |
| --- | --- |
| `Offer` | Same-origin URL, nonnegative integer cents, three uppercase ASCII currency letters and Boolean availability. Use for currencies with two decimal places. |
| `RichOffer` | Adds an availability status, optional SKU, validity date, condition, delivery details and return policy. |
| `ShippingDetail` | Destination countries and a rate. Optional handling and transit ranges are in days. Minimum cannot exceed maximum. |
| `ReturnPolicy` | Applicable countries, optional return window, free-return flag and merchant return link. |
| `RichProduct` | Product name, optional identifiers, one brand, description, up to 50 images, optional rating and either direct offers or variants. |
| `ProductVariant` | Name, identifiers, same-origin URL, images, attributes and one offer. A group can specify its ID and variation axes such as size and color. |
| `AggregateRating` | At least one review. The worst rating is at least 1 and lower than the best. The value is in hundredths within those bounds. `485` represents 4.85. |

For two colours at different prices, carry both variant offers. A parent offer alongside a nonempty variant list in the same rich product is rejected. Render only offers a signed-out shopper can actually select. A rating describes published review data. Leave it absent if no such data exists.

## Merchant, collections and FAQ

A `MerchantEntity` uses `Organization`, `LocalBusiness` or `Store`. Its URL shares the page origin. `document_block` returns the name and address as lines for [invoices and packing slips](../../how-to/operations/store-details.md). Up to 20 `same_as` profiles can be supplied. Hours need a nonempty day list and valid opening and closing times with opening earlier than closing. A search target uses the same origin and the `{search_term_string}` placeholder.

A `Collection` describes a listing with up to 500 entries. Do not combine a collection with a product on one page. FAQ output accepts up to 50 question and answer pairs. Limits are 500 characters per question and 4,000 per answer. Keep published answers consistent with the visible page.

## Social cards

`SocialMeta` separates Open Graph and X fields. `TwitterCard` accepts `summary` and `summary_large_image`. Handles are `@` followed by 1–30 ASCII letters, digits or underscores. Social titles are bounded at 512 characters and descriptions at 2,048. An `ImageMeta` has an HTTPS URL, optional alt text up to 512 characters and optional dimensions of 1–16,384 pixels.

A site image fills an empty image choice. A page image or editorial image override can supersede it. The optional meta keywords field allows 500 characters. A focus keyword is separate editorial data. See [preview and approve](../../how-to/discovery/editorial.md).

## Crawler controls

`RobotsDirective` carries index and follow choices, archive, snippet and image-index restrictions and optional preview limits. Render with `as_meta_content` or `as_x_robots_tag` as appropriate. `RobotsTxt` controls crawler paths at the host level. The sitemap and route audit use the final public path and query. See [crawler instructions](../../how-to/discovery/sitemaps.md).

`SafeRegex` limits a redirect pattern to 256 bytes, inputs to 2,048 bytes, states to 256, captures to nine, nesting to 16 and execution to 65,536 steps. Replacement templates support `$0` for the whole match, numbered captures and `$$` for a dollar sign. See [matching order and examples](../../how-to/discovery/redirects.md).
