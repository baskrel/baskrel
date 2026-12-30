# WooCommerce CSV field reference

[Baskrel Storefront](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/catalogue.rs) reads a comma-separated UTF-8 file. These rules apply to a **custom** export. The [bundled sample](#the-bundled-sample) takes a separate path.

## A minimal file

```csv
Type,SKU,Name,Published,Visibility in catalog,Short description,In stock?,Stock,Regular price,Categories
simple,mug-12,Travel mug,1,visible,"Steel, 350 mL",1,3,18.50,Drinkware
simple,cap-1,Field cap,1,visible,,0,4,26,Apparel
```

The file creates two listings. The mug has three online units at $18.50 each. The cap has four physical units and zero online because its stock flag is off. An empty description is valid. Preserve its column.

## Required columns

Column order can vary. Preserve spelling and case. Surround values containing commas with double quotes. To put a literal quote in a quoted value, double it. The reader trims whitespace and accepts an initial UTF-8 byte order mark.

| Header | Value for a visible custom product |
| --- | --- |
| `Type` | Exactly `simple`. |
| `SKU` | 1–64 ASCII letters, digits, underscores or hyphens. Start with a letter or digit. Uniqueness is case-insensitive among imported rows. Lookups use the original spelling. |
| `Name` | Nonempty display name. |
| `Published` | `1` for public. See the skip rules below. |
| `Visibility in catalog` | `visible` for both listings and search. |
| `Short description` | Text for the item page. May be empty. |
| `In stock?` | `0` blocks sales, `1` permits them if the quantity is positive. |
| `Stock` | ASCII decimal digits, 0 through 4,294,967,295. No sign or fractional part. |
| `Regular price` | $0 through $21,474,836.47. Use digits and at most two fractional digits after a period. `18`, `18.5` and `18.50` work. `.50`, `18.`, `$18` and `18.505` fail. |
| `Categories` | One nonempty flat category. Commas and `>` are rejected even inside a quoted field. |

## Optional and unmapped columns

| Column | Effect |
| --- | --- |
| `Sale price` | Omit or leave empty. Even `0` is a supplied sale price and is rejected. |
| `Backorders allowed?`, `Sold individually?` | Omit, leave empty or set to `0`. |
| `Parent`, `Attribute 1 name`, `Attribute 1 value(s)` and the corresponding second pair | Used for the pinned sample. They do not create custom variants. |
| Brands, images, tags, permalink, long description, tax class, shipping class, weight, currency and plugin fields | No destination in the starter product model. A successful preview does not prove these values were transferred. |

## Skips and errors

After parsing the row, the importer checks publication and visibility before offer rules. A skipped draft can still contain an invalid offer that will fail once it becomes public.

| Published | Visibility | Result |
| --- | --- | --- |
| `-1` or `0` | Any | Draft or private. Skipped. |
| `1` | `hidden`, `catalog`, `search` | Skipped. The shop lists accepted items in both places. |
| `1` | `visible` | Validate the offer. |
| Other combinations | | Invalid flag or visibility. Batch rejected. |

A malformed quote, inconsistent field count, missing required field, invalid visible offer or duplicate accepted SKU stops the import. A header alone fails. A nonempty batch can still produce zero listings through skips. Check the product count before selecting it.

## The bundled sample

Only bytes identical to the embedded WooCommerce fixture activate its adapter. The 25 rows contribute 11 simple products and seven variations. Two parent rows supply categories. One hidden product, two downloads, a group and an external item are skipped. Five sale prices apply. The importer uses the last category segment, assigns three units per eligible item and reserves one `woo-beanie` for walk-ins.

Editing a line ending or adding a byte order mark to the fixture can disable that path. A custom file containing the same SKU receives no automatic reserve. See [prepare an export](../../how-to/storefront/migrate.md) and [diagnose a rejected batch](../../how-to/storefront/import-errors.md).
