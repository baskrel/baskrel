# Catalogue fields and write results

The [catalogue PostgreSQL adapter](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-catalog-postgres/src/products.rs) scopes records to a store. Each product, variant and taxonomy term has a separate revision. A product save cannot establish the current price revision of its variants.

## Product, variant and term identities

| Input | Identity within the store | Other unique key | Public selection |
| --- | --- | --- | --- |
| `ProductInput` | `product_id` | `slug` | `ProductStatus::Published` |
| `VariantInput` | `variant_id` | `sku` | `VariantStatus::Active` |
| `TaxonomyTermInput` | `term_id` | Pair of `taxonomy` and `slug` | Store policy |

Record IDs are positive `i64` values. Store and editor IDs are positive `u64` values that fit signed 64-bit storage. Write timestamps are positive `i64` milliseconds. The application authenticates the editor. The starter Storefront uses a separate [CSV reader](../../how-to/import.md) with its own SKU, category and price checks.

## Text limits

Limits are UTF-8 **bytes**. A visible character can occupy multiple bytes. All fields below reject control characters and leading or trailing whitespace. Descriptions and purchase notes accept an empty string. The other fields require nonempty text.

| Field | Maximum bytes |
| --- | ---: |
| Product or term `description` | 8,192 |
| Product `short_description` | 512 |
| Product `purchase_note` | 2,048 |
| Variant `description` | 4,096 |
| Product `title`, term `label` | 256 |
| Product or term `slug`, variant `sku`, barcode | 128 |
| `tax_class`, `shipping_class`, `selling_unit`, `taxonomy` | 64 |

Supply product and variant descriptions and product purchase notes as `String` values on each product or variant upsert. An empty string leaves the field blank on creation or clears it on update. Both load and list operations return the saved strings on `StoredProduct` and `StoredVariant`.

The adapter’s text checks do not establish URL safety. Applications define canonical slugs, case handling and redirects.

## Weight and dimensions

`StoredProduct.measurements` and `StoredVariant.measurements` hold independent `Measurements` values. Each field is an `Option<i64>`. Use whole grams for `weight_g` and whole millimetres for `length_mm`, `width_mm` and `height_mm`. Zero is valid. New and migrated records start with four `None` values. Variants do not inherit product measurements.

Call `set_measurements(tx, store, target, measurements, expected_revision, actor, now_ms)` in a read-committed transaction with `CatalogTarget::Product(id)` or `CatalogTarget::Variant(id)`. Pass the current revision as a positive `u64`. The write replaces all four values, records the editor and time and returns the next revision of that record. Copy any values you want to keep. Passing `None` for a field clears it. A negative value gives `Invalid`, a stale revision gives `Conflict` and an absent record in this store gives `Missing`.

Ordinary product and variant upserts preserve measurements. The supplied staff tools have no measurement editor. To answer “Which products have no weight recorded?”, filter `list_products(tx, store, true, true)` for `product.measurements.weight_g.is_none()`. This includes hidden and archived products. Check SKUs separately with `list_variants_for_product`. See [how to record a box weight](../../how-to/products/publish.md#record-the-weight-of-one-box).

## Barcodes

Use `baskrel_catalog_postgres` to answer “Which product has this barcode?” Pass the exact text, including leading zeros. The adapter checks the [text limits](#text-limits). Your application verifies the format and check digit for a GTIN, UPC, EAN or ISBN.

1. Call `assign_barcode(tx, store, BarcodeTarget::Variant(1), "0012345678905")` after saving variant 1. Use `BarcodeTarget::Product(id)` for a code shared by a product family. Each target can have one barcode. An existing code anywhere in that store or an occupied target gives `Conflict`, even on a repeat. An unknown target gives `Missing`.
2. Call `lookup_barcode(tx, store, "0012345678905")` to get `Some(BarcodeTarget::Variant(1))`. An unassigned code gives `None`. Check product and variant status separately [before selling](../../how-to/selling/pos.md#scan-park-or-resume). Lookup includes hidden and archived records.
3. Read the optional code with `load_barcode(tx, store, target)` when preparing a feed or checking a previous write. To correct the code, call `remove_barcode(tx, store, target, old_code)`. Only assign the replacement if removal returned `true`. Roll back both steps if assignment fails.

These link writes require a read-committed transaction and leave the SKU and catalogue revisions unchanged. The application authorizes and audits each change.

## Variant pricing and quantity

| Field | Type and accepted range |
| --- | --- |
| `currency` | Three bytes. The store supplies a verified currency code and scale. |
| `regular_price_minor` | Nonnegative signed 64-bit minor units per selling unit. |
| `sale_price_minor` | Optional nonnegative minor units strictly below regular. Zero is a valid sale on a positive price. |
| `pieces_per_unit` | Positive integer conversion factor. |
| `step_thousandths` | Positive order increment in thousandths of the selling unit. |
| `min_thousandths` | Positive multiple of the step. |
| `max_thousandths` | Optional step multiple at least as large as the minimum. |

These ranges apply to the direct Rust adapter. The [staff tool](#staff-mcp-tools) has stricter limits on free offers. With other fields valid, the two paths handle these prices in minor units as follows.

| Regular | Sale | Direct `upsert_variant` | Staff `catalog.upsert_variant` |
| ---: | ---: | --- | --- |
| 0 | Absent | Effective price 0, `on_sale()` returns `Ok(false)` | `InvalidArguments` |
| 1800 | 0 | Effective price 0, `on_sale()` returns `Ok(true)` | `InvalidArguments` |
| 0 | 0 | `Catalog(InvalidPrice)` | `InvalidArguments` |

See [value types](../values.md), [a worked box conversion](../../how-to/products/variants.md) and [bulk price changes](../../how-to/products/bulk.md).

## Variant choices

`baskrel_catalog_postgres::upsert_variant_choices(tx, store, &choices, expected_revision, actor, now_ms)` replaces a product’s complete `VariantChoices` in a read-committed transaction. It returns `StoredVariantChoices` with a revision independent of the product and variant revisions. Use `None` to create and `Some(current_revision)` to edit. `load_variant_choices(tx, store, product_id)` returns `Ok(None)` when that store has no saved definition for the product.

A saved definition restricts the product to its assigned variants. An empty assignment list leaves no selectable offer. With zero attributes, at most one variant can own the empty selection. Reject duplicate keys before converting external input into maps.

| Part | Contract |
| --- | --- |
| `attributes` | Up to 64 ordered attributes with unique keys matching `^[a-z0-9][a-z0-9._-]{0,63}$`. Each has 1–128 distinct, nonempty values in display order. Each value allows up to 128 UTF-8 bytes without controls or surrounding whitespace. An optional default must be a listed value. |
| `Attribute.global` | When true, each key and value must match a taxonomy and slug in the same store at save time. The definition keeps a snapshot. Save it again with the new names after renaming terms. When false, the product defines its own values. |
| `variants` | Each row maps a variant of this product in this store to a set of attribute values. An omitted key accepts any listed value. The matching row with the most specified keys wins. A repeated variant ID or two overlapping rows with the same number of specified keys give `Conflict`, even when a more specific row covers the tie. |

For repeated lookups without SQL, call `baskrel_catalog::choices::Prepared::new(product_id, &attributes, &variants)` once per revision. For overlapping rows of equal specificity, it returns `ChoiceError::Ambiguous { first, second, witness }`. The first two fields identify the variants. The witness is a complete selection that matches both.

Preparation accepts at most 4,096 assignments per product. It allows 1,000,000 pair checks, 16,384 live groups and 4 MiB of compact JSON group data, including intermediate groups. Exact assignments use a keyed duplicate check. If `Prepared::new` returns `ChoiceError::TooComplex`, simplify the assignments or reduce wildcard exceptions. The PostgreSQL adapter returns `TooComplex` for an over-limit definition on verified load, save, resolution or raw facet lookup. A failed replacement leaves the saved revision unchanged.

`prepared.product_id()` identifies the product. Each `Group` in `prepared.groups(variant_id)` maps keys to sets of values. Every combination within one group belongs to this variant. Unknown variants and variants completely covered by stronger rows have no groups. A single unqualified offer with no attributes has one empty group.

`prepared.preview(&partial)` returns reachable values by variant for the supplied keys without applying defaults. It returns an empty map for a valid selection with no matches and `ChoiceError::Invalid` for unknown keys or values. For example, if 4102 claims red XL and 4101 accepts everything else, a red preview returns S and M for 4101 and XL for 4102. An unrestricted preview combines values across groups, so use the groups themselves for joint filters. Neither operation checks stock or visibility.

Call `prepared.resolve(&selection, true)` for a new selection. It fills missing defaults and returns the winning variant ID and complete selection together. Use `false` to recheck a stored selection without applying today's defaults. `ChoiceError::MissingKeys` lists the keys still needed. `NoMatch` means a valid, complete selection has no matching row. Unknown keys and unlisted values give `Invalid`.

`stored.choices.resolve(&selection)` accepts a `BTreeMap<String, String>`. It fills omitted keys from defaults. Unknown keys, unlisted values and missing selections without defaults give `Invalid`. A valid selection returns `Ok(Some(variant_id))` or `Ok(None)` if no row matches. Check publication, variant status and availability separately. If the winner is unavailable, keep that selection unavailable.

`stored.choices.attributes_for(variant_id)` returns a `BTreeMap<String, BTreeSet<String>>` on success. It expands omitted keys to all their values, even those claimed by more specific rows. See [search filters](../../how-to/products/search.md#choose-what-one-result-means).

### Review existing definitions

Catalogue migration `0008_choice_review.sql` leaves existing definitions unchecked. Until a revision is verified or replaced, both `load_variant_choices` and `load_for_sale` return `ReviewRequired`. Keep those products out of sales and indexes. A pure `Prepared` value cannot establish database readiness.

1. With authorized repair access, call `inspect_choices(tx, store, product_id)`. This read returns a `ChoiceReview` with the original `stored` record and its `issues`. No definition gives `Missing`. Already verified revisions have no upgrade issues.
2. For unchecked rows, `Prepared::review_legacy` checks the definition and reports an example of a tie or an earlier, less specific match. Both `Ambiguous` and `EarlierOverlap` include two variant IDs and a complete selection. Review even overlaps hidden by a third row. Inspection also identifies missing variants and global terms. Simplify over-limit definitions before checking references.
3. When the list is empty, call `verify_choices(tx, store, product_id, review.stored.revision)` in a read-committed transaction. It locks the product. A changed choice revision gives `Conflict`. For a still-unverified revision, it rechecks the definition and its references. If a referenced variant or taxonomy term is then missing, verification gives `ReviewRequired`. On either error, roll back and inspect again. Successful verification preserves the revision. Verifying an already verified revision succeeds without checking current references. A later term rename leaves the verified snapshot intact.
4. For flagged rows, review the winning SKU, price, tax and stock. Fix any errors and submit the complete definition with `upsert_variant_choices` and the inspected revision. A successful save verifies the new revision.

### Read offers for a sale

For cart lines, call `baskrel_catalog_postgres::review_items(tx, store, &items)` in a read-committed transaction. Supply the whole proposed basket of `baskrel_cart::selections::Item` values. Include saved lines and incoming additions with distinct IDs before combining identical selections with `Items::put`. Review checks positive selling increments per line and applies the minimum and maximum to each variant’s combined quantity. Duplicate line IDs give `Invalid`.

Each `ReviewedItem` contains the line, current product and variant, and keys in the display order of `prepared.attributes()`. Results keep input order, line IDs, quantities and complete values. Review updates the returned selection revision to the checked revision. It never fills missing defaults. A plain line has `selection: None`. A configured line with no attributes still needs `Some` with an empty map.

- `ReviewRequired` covers a missing or changed selection, a different parent or winning variant, and a zero or future choice revision. Ask the shopper to select again when the saved values no longer apply.
- `Unavailable` means the winning variant is inactive or the product is unpublished. Never fall back to another variant.
- Check channel, eligibility, prices, taxes and available stock in the same transaction before accepting a new sale. Return changed terms for review.

For a lower-level read, call `load_for_sale(tx, store, &variant_ids)` once for the whole basket in a read-committed transaction. It returns one `SaleProduct` per parent in ID order. Each contains the product, the distinct requested variants and `choices`. A missing variant fails the batch with `Missing`. If a variant changes parent while the sale waits for a lock, `load_for_sale` returns `Conflict`. Roll back and retry the entire sale read in a fresh transaction. A known product without a definition has `None`. For `Some((revision, prepared))`, recheck stored selections with defaults disabled and require the same winner. Check publication, variant status, channel, price and stock separately.

Sales share product locks until the transaction ends. Product, variant, measurement and choice edits can wait. Edit several products in ascending ID order. Keep transactions short and release locks before waiting for a customer or payment provider. For these locks PostgreSQL requires `SELECT` on the product identity and `UPDATE` on at least one product column. Grant this only to trusted roles.

## Read filters

`list_products` returns published rows in ascending product ID order. `list_products_page` applies the same visibility flags before limiting results to 1–500 rows. Pass `None` to start and `Some(last_id)` to continue after that product. `list_variants_for_product` returns active variants in ascending variant ID order. Both accept `include_hidden` and `include_archived` independently. Each flag adds the corresponding status. Variant filtering is independent of parent status.

`load_product` and `load_variant` return an optional record regardless of status. `list_product_terms` returns only direct assignments, sorted by taxonomy and slug. An empty term list alone cannot establish whether the product exists.

## Classify a sale

For [historical reports](../operations/reporting.md#product-classification), map the sold variant to its parent in the same store. Choose the primary from direct `category` assignments or leave it unassigned. The catalogue does not infer it from term order, ancestors or brands. Save this mapping with each new order line. Later title, SKU and term edits affect only explicit current comparisons.

## Taxonomy terms

`StoredTaxonomyTerm.details` holds `TermDetails`. New and migrated terms have no parent, position zero, an empty description and no thumbnail. Ordinary `upsert_taxonomy_term` writes preserve these details. A term with a parent or children cannot change taxonomy.

| Operation | Contract |
| --- | --- |
| `list_taxonomy_terms(tx, store)` | All terms, including unused ones, sorted by taxonomy, parent ID (roots first), position and slug. |
| `list_term_products(tx, store, term_id, include_descendants)` | Published products in ascending ID order, each once. Pass `true` to include all descendants. The host checks channel visibility and availability. |
| `set_term_details(tx, store, term_id, &details, expected_revision, actor, now_ms)` | Replaces all four fields and returns the updated term with its next revision, editor and timestamp. |
| `delete_taxonomy_term(tx, store, term_id, expected_revision)` | Deletes an unassigned term with no children or category option groups. A missing or in-use term or a stale revision gives `Conflict`. Retire the ID permanently. |

Both writes require read-committed isolation and the current term revision as a positive `u64`. The host authorizes and audits changes. Deletion checks category option groups visible when the statement starts. The host must serialize category retirement with option group edits and verify each new scope. A `parent_id` must identify another term in this store and taxonomy. Cycles give `Invalid`. Use a nonnegative `i32` for `position` and follow the [text limits](#text-limits) for `description`. The host verifies that the store may use the specified image. Both `parent_id` and `thumbnail_id` are optional positive `i64` values.

## Product links

| Operation | Contract |
| --- | --- |
| `assign_product_term` | Links one product and term in the same store. Repeating the pair succeeds without creating a second assignment. |
| `remove_product_term` | Returns `true` only when it removed a link. The term survives. |
| `replace_upsells` | Replaces the whole ordered list for one source. Empty clears the list. Self-links and duplicate targets give `Invalid`. Missing products give `Missing`. |
| `load_upsell_links` | Returns target product IDs by position, including hidden and archived products. |
| `select_visible_upsells` | Retains published targets in position order up to the supplied limit. A zero limit gives an empty list. Source status, active variants and stock are outside this check. |

These link writes require read-committed isolation. They take no expected revision and leave product revisions unchanged. The host handles edit permissions and records who made the changes. See [category maintenance](../../how-to/products/categories.md) and [recommendation eligibility](../../how-to/products/recommendations.md).

## Revision and error behaviour

Product, variant and term upserts require a read-committed transaction. `expected_revision = None` inserts revision 1. `Some(n)` updates a matching row to revision `n + 1`. Both `n` and its successor must fit a positive signed 64-bit integer, even though the API accepts `u64`. Stored results expose the revision, editor and timestamp. The upserts replace all fields in their respective input types.

| Outcome | Meaning for these writes |
| --- | --- |
| `Conflict` | Duplicate identity or unique key, stale revision, or a variant update with a different parent. Even with a current revision and unique slug, `upsert_taxonomy_term` rejects a taxonomy change while a parent or children remain. Detach the term and move its children before retrying. See [term deletion](#taxonomy-terms) for other conflicts. |
| `Missing` | A requested update has no row, or a required parent is absent in the store and taxonomy. |
| `Invalid` | An ID, text field, timestamp or revision failed adapter validation. |
| `Catalog`, `Quantity` | Nested domain error, including invalid price or order limits. |
| `Isolation` | The transaction has the wrong isolation level. |
| `Storage` | An underlying database operation failed. |

The error enum is non-exhaustive. Unrecognized failures must stop the write. After a lost commit response, compare persisted state with the intended change before submitting another edit. For step-by-step use see [Publish a product](../../how-to/products/publish.md).

## Staff MCP tools

The adapter’s optional `mcp` feature defines [staff tools](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-catalog-postgres/src/mcp.rs). All tools require a matching permission in the authenticated store. The table gives the original schemas and legacy tiers. **Confirm** carries over as Passkey at adoption. Configurable actions in a new policy start at Routine. Check [the active schema](../operations/staff-tools.md#adopting-earlier-tools) before sending an edit.

In the policy example the three lists all take 1–50 rows. Send `after_product_id`, `after_variant_id` or `after_category_id` as empty text initially and then the last ID in `catalog_json`. Variant listing also needs `product_id`. Product archive adds `preview` and `request_key` and requires `Read` as well as `ArchiveProduct`.

Each write takes an additional `expected_revision` text argument. The empty string requests creation on upserts. Existing records require the current positive decimal revision as text. The [outer argument parser](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mcp/src/input.rs) accepts integer IDs from 1 through 9,007,199,254,740,991. Each declared argument is required exactly once. Fields ending in `_json` carry JSON encoded as a string.

| Text argument | Maximum characters |
| --- | ---: |
| `expected_revision`, `fee_minor` | 20 |
| `edit_json` | 4,096 |
| `variant_json` | 16,384 |
| `bundle_json`, `group_json`, `choices_json`, `definition_json` | 32,768 |

The decoded fields must also pass their own validation, including the UTF-8 byte limits above. In `variant_json`, supply `description` as a string and `currency` as an array of three byte values. Use lowercase `active` or `hidden` for routine variant writes and `published` or `hidden` for routine product writes.

| Tool | Arguments apart from revision | Protection |
| --- | --- | --- |
| `catalog.list_products` | `after_product_id` (empty or decimal text), `limit` (1–500) | Routine |
| `catalog.list_variants` | `product_id` | Routine |
| `catalog.get_variant` | `variant_id` | Routine |
| `catalog.list_categories` | none | Routine |
| `catalog.get_product` | `product_id` | Routine |
| `catalog.get_variant_choices` | `product_id` | Routine |
| `catalog.get_grouped` | `parent_variant_id` | Routine |
| `catalog.replace_grouped` | `definition_json` | Confirm |
| `catalog.pause_grouped` | `parent_variant_id` | Confirm |
| `catalog.replace_variant_choices` | `product_id`, `choices_json` | Confirm |
| `catalog.upsert_product` | `product_id`, `slug`, `title`, `description`, `short_description`, `purchase_note`, `status`, `tax_class` | Routine |
| `catalog.archive_product` | `product_id` | Confirm |
| `catalog.upsert_variant` | `variant_json` | Routine |
| `catalog.archive_variant` | `variant_id` | Confirm |
| `catalog.edit_gallery` | `product_id`, `edit_json` | Routine |
| `catalog.upsert_bundle` | `bundle_json`, `active` | Routine |
| `catalog.deactivate_bundle` | `parent_variant_id` | Confirm |
| `catalog.upsert_option_group` | `group_json`, `active` | Routine |
| `catalog.deactivate_option_group` | `group_id` | Confirm |
| `catalog.upsert_fee_override` | `product_id`, `group_id`, `choice_id`, `fee_minor` | Routine |

The `Read` grant permits `catalog.get_variant_choices` for an authorized product and all its assigned variants and fields. It returns `product_id`, `revision` and two untrusted strings. `choices_json` holds the definition and `groups_json` holds winning groups by variant ID. Each allows **32,768 characters**. A missing, unverified, restricted or oversized result gives `Unavailable` with no partial data. Route larger definitions through authorized Rust access. See [staff prompts](../prompts.md#manage-product-variations).

`catalog.get_grouped` returns a scoped definition, revision and active flag. Replacement takes a complete `definition_json`; an empty revision creates and a positive revision replaces. Pause requires a positive revision. Both mutations need Read as well as their mutation grant, and the gateway needs a request key and preview flag. See [grouped staff operations](../../how-to/products/bundles.md#manage-a-grouped-offering-through-staff-mcp).

[Choice replacement](../../how-to/products/staff-tools.md#review-a-choice-change) uses the revision of the [variant choices](#variant-choices). Supply an empty revision only for the first definition. The entire JSON object contains two arrays, `attributes` and `variants`. Duplicate keys, unknown fields and ambiguous assignments fail before approval.

On both creation and update, `catalog.upsert_variant` rejects a submitted zero regular or sale price with `InvalidArguments`, even when editing only the SKU of a free offer. To end a sale on a positive regular price, set `sale_price_minor` to `null` inside `variant_json`. The [direct adapter](#variant-pricing-and-quantity) uses `None` for the same change.

Routine bundle upserts also reject a zero fixed price. A fee override accepts a nonnegative decimal string, including `"0"`.

Routine upserts cannot archive products or variants, edit archived records, deactivate active bundles or option groups, or reactivate inactive ones. An option group edit also rejects a change of scope, removal of an existing choice or making a required group optional.

See [catalogue tool calls and denials](../../how-to/products/staff-tools.md) for worked requests.

## Private variant costs

Use [standard costs](../operations/reporting.md#variant-costs) for a variant’s cost per selling unit. A change affects future sales only. Cost is separate from regular and sale prices, variant browse results, feeds and public search.
