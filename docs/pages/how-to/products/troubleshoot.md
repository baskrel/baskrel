# Fix a problem with a product or its stock

Start with what the shopper or staff member sees. This guide is for a store built with Core and PostgreSQL. For the starter shop, [find a missing product](../storefront/find-product.md).

## Ask your assistant

The first two prompts need [staff tools](../operations/staff-mcp.md) that your host has registered. The last needs the [read-only stock connector](../storefront/stock-agent.md) of the starter shop. Staff can [check variants and stock](staff-tools.md#check-variants-and-stock) with separate grants. Check the search entry in your application.

```text
Show me product 41 with its status, slug, tax class and revision.
```

```text
Prepare to publish product 41, keeping its title, slug, descriptions, purchase note and tax class, and show me the change before saving.
```

```text
How many woo-beanie are on hand, how many can be ordered online and how many are held for walk-ins?
```

## Find your symptom

| What you see | Go to |
| --- | --- |
| A product doesn't appear in the shop | [Hidden product](#a-product-doesnt-appear) |
| The shelf has stock but the website says it's gone | [Unavailable stock](#stock-on-the-shelf-shows-as-unavailable) |
| Reserving stock returns an error | [Reservation errors](#a-reservation-fails) |
| A stock count is refused | [Refused counts](#a-count-is-refused) |
| Saving a product, price or category fails | [Save errors](#a-save-fails) |
| A valid-looking quantity is refused | [Quantities](#a-quantity-is-refused) |
| Search misses a product or shows an old price | [Search](#search-is-missing-or-out-of-date) |
| The wrong photo shows | [Photos](#the-wrong-photo-shows) |
| An extra, bundle or upload is refused | [Options, bundles and uploads](#an-option-bundle-or-upload-is-refused) |

## A product doesn't appear

Check these in order.

1. `load_product` returns `Some` product and its `status` is `ProductStatus::Published`.
2. `list_variants_for_product(tx, store, id, false, false)` returns at least one variant. That lists only `Active` ones.
3. Your category, brand or channel rule includes it. Core doesn't apply these for you.
4. Your listing, search index or cache has been refreshed since the edit.

Publishing a product doesn't activate its variants. Hiding it doesn't hide them either, so check the parent on every direct SKU link.

## Stock on the shelf shows as unavailable

Read `availability` for the channel and the exact location and variant. Then [account for every unit](availability.md#account-for-every-box).

| Finding | Meaning |
| --- | --- |
| No entry for the key | No balance exists. [Load an opening count](counts.md). |
| `blocked` is true | The channel is switched off for this item. |
| `held` covers the stock | Live holds or allocated backorders claim it. |
| `quarantined` covers the stock | Returned or missing units await review. |
| `available` is positive | Look at your own channel rules and the variant's minimum. |

## A reservation fails

Core returns `baskrel_inventory_postgres::Error`. Roll back the whole transaction on any of these.

| Error | What happened | What to do |
| --- | --- | --- |
| `Inventory(Shortage)` | Not enough free stock for at least one line. Nothing was held. | Offer fewer, or [take a backorder](backorders.md). |
| `ChannelBlocked` | The channel is blocked for one of the items. | Check who blocked it and why. |
| `KeyConflict` | The key was used with another channel, deadline, location, item or quantity. | Look up the first request before using a new key. |
| `Isolation` | The transaction isn't read committed. | Use the transaction helper. |
| `Database(RowNotFound)` | A location and variant has no balance. | [Load it](counts.md), after checking the IDs. |

A helper that turns these into replies keeps the unknown cases from looking like a shortage.

```rust
use baskrel_inventory_postgres::Error;

fn reply(error: &Error) -> &'static str {
    match error {
        Error::Inventory(baskrel_inventory::Error::Shortage) => "Not enough stock.",
        Error::ChannelBlocked => "Not on sale here at the moment.",
        _ => "We couldn't check stock. Please ask a member of staff.",
    }
}
```

## A count is refused

| Error from `correct` | What to do |
| --- | --- |
| `Stale` | Stock moved since you counted. Recount, then submit the new expected value. |
| `Inventory(Shortage)` | The new count is below held and quarantined units. Resolve those first. |
| `KeyConflict` | The correction key was already used with other figures or another reason. |

See [load opening stock and correct a count](counts.md).

## A save fails

| Catalogue error | Likely cause |
| --- | --- |
| `Conflict` | A stale revision, or the slug, SKU or term already exists. Hidden and archived records count. |
| `Missing` | Wrong store or ID, or the parent product isn't there. |
| `Invalid` | A blank or overlong field, stray spaces, or a zero ID. See [text limits](../../reference/products/catalogue.md#text-limits). |
| `Catalog(InvalidPrice)` | A negative price, or a sale price that isn't below the regular price. |

A staff tool reports most refusals as `InvalidArguments`. It also [rejects free offers and archived records](../../reference/products/catalogue.md#staff-mcp-tools).

## A quantity is refused

`InvalidQuantity` means the count breaks the variant's minimum, maximum or step, or uses another unit name. Quantities are in thousandths, so two boxes are `2000`. See [choose an increment](variants.md#choose-an-increment).

## Search is missing or out of date

The index is a copy. Core never updates it when you edit the catalogue. [Diagnose the missing result](search.md#diagnose-a-missing-result), then [rebuild generic search documents](reindex.md) or [stage a rebuild for `SearchPool::catalogue`](../../reference/products/search.md#rebuild-during-catalogue-traffic) if needed. Price sorting without a currency returns `Error::Invalid(baskrel_search::Error::InvalidFacet)`.

## The wrong photo shows

The first photo in the gallery is the cover. A variant can be linked to one photo only, and assigning it again moves the link. [Check the gallery order and links](gallery.md).

## An option, bundle or upload is refused

The common errors are explained with their fixes in [options](options.md#check-missing-and-repeated-uploads), [bundles](bundles.md#handle-an-invalid-order-or-return) and [uploads](uploads.md#retrieve-through-the-right-route).

## If you still can't explain it

Note the store, product, variant and location IDs, each revision, the exact error and the time. For stock, add the `availability` reading. Leave out customer files and tokens. To report a fault in Core, reproduce it with fictional data and [open an issue](https://github.com/baskrel/baskrel/issues).
