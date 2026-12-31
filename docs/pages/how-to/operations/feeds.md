# Export a public product feed

Use `baskrel_feeds::catalog_feed` in a custom integration to export CSV, XML or JSON:API. The starter Storefront’s `/products.json` returns stock data in its own schema. Your integration selects the audience, runs the schedule, transfers files and records destination acceptance.

## Export through the staff gateway

Ask “Export the permitted catalogue as CSV for the web channel.” With the `feeds` feature on `baskrel-staff-postgres`, call [`feeds.export_catalogue`](../../reference/operations/staff-tools.md#reporting-and-exports) with `{"format":"csv","offset":"0","limit":50}`. Use `next` for subsequent offsets. The other formats are `xml` and `json_api`.

Check export, browse, product, price and stock permissions and the assigned records, location and channel. Stop if any required price is hidden. Keep the result private until approved for its destination. The tool does not publish it. For a stock check alone use `inventory.availability` with the location ID as text, offset and limit. It requires availability and stock access.

## Prepare one public snapshot

1. Restrict export access to the store’s authorized job or operator. Select [published products](../products/publish.md) and visible selling units for this destination. Remove private terms. Resolve guest prices and online availability together.
2. Assign one stable, unique ID per offer. Use 1 to 128 UTF-8 bytes without whitespace, controls, U+FFFE or U+FFFF. Use the same rules for the feed ID.
3. Supply a nonblank title of up to 256 bytes and a description of up to 4,096 bytes. An empty description is valid. Check product and optional image URLs as a guest. Remove private parameters and temporary credentials.

For a reproducible test, use these `FeedItem` values with the fictional currency code `TST`. In a real export, use the offer’s currency and scale and replace the example URLs with public store links.

| Field | Example |
| --- | --- |
| `id`, `title` | `woo-beanie`, `Beanie` |
| `description` | `Ribbed knit hat` |
| `url` | `https://shop.example/products/woo-beanie` |
| `image_url` | `https://shop.example/images/beanie.png` |
| `price_minor`, `currency`, `currency_scale` | `1800`, `TST`, `2` |
| `availability` | `FeedAvailability::InStock` |

Expect `format_exact_price` to return `18.00 TST`. If the final unit is reserved for walk-ins, send `OutOfStock` online. Set `Preorder` only if the store offers it. Check that the store’s HTTPS URLs resolve publicly without a signed-in session.

## Generate and inspect the file

Call `generate_feed` with the chosen `FeedFormat` and snapshot. Expect items ordered by ID, regardless of input order. Check the first offer against the destination’s format.

| Format | Expected output for the beanie |
| --- | --- |
| `Csv` | Header followed by quoted cells. Check that the price ends with the same code as the currency column and availability is `in_stock`. A missing image is an empty cell. |
| `Xml` | A `feed` containing `item` elements. Product URL becomes `link`. An absent image omits `image_link`. Ampersands become `&amp;` in the file. |
| `JsonApi` | A `data` array with type `catalog_item`, resource ID and `attributes` including formatted price, minor units, currency and scale. A missing image is `null`. |

Preserve CSV escaping. Core doubles embedded quotes and prefixes formula-like cells with an apostrophe. For example, `=hat` and `'=hat` can produce the same exported ID. Choose distinct, stable public IDs before publishing.

Add `baskrel-feeds` to a new project to check one offer.

```rust
use baskrel_feeds::Error;
use baskrel_feeds::catalog_feed::{
    FeedAvailability, FeedFormat, FeedItem, FeedSchedule, FeedScheduler,
};

fn main() -> Result<(), Error> {
    let items = [FeedItem {
        id: "woo-beanie".into(),
        title: "Beanie".into(),
        description: "Ribbed knit hat".into(),
        url: "https://shop.example/products/woo-beanie".into(),
        image_url: None,
        price_minor: 1_800,
        currency: "TST".into(),
        currency_scale: 2,
        availability: FeedAvailability::InStock,
    }];
    let scheduler = FeedScheduler::new(FeedSchedule {
        feed_id: "online-shop".into(),
        format: FeedFormat::Csv,
        interval_ms: 3_600_000,
        anchor_ms: 0,
    })?;
    // 10:14 on the first day of the Unix epoch.
    let (start, end) = scheduler.due_window(36_840_000)?.expect("a finished hour");
    let (job, csv) = scheduler.build_job(&items, start, end)?;
    print!("{csv}");
    println!("{start} to {end}, {} item", job.item_count);
    Ok(())
}
```

`cargo run` prints the CSV file and the window it covers, `32400000 to 36000000`.

## Schedule repeat exports

1. Create `FeedScheduler` with `FeedScheduler::new` and a `FeedSchedule`. Set `feed_id` to `online-shop`, `format` to `Csv`, `interval_ms` to 3,600,000 and `anchor_ms` to 0 for hourly UTC windows. The interval must be positive and fit a signed 64-bit integer. Anchor and current time must be nonnegative.
2. Call `due_window` with the current time in milliseconds. Before the first interval ends expect `Ok(None)`. At 10:14 UTC, expect the interval from 09:00 inclusive to 10:00 exclusive. Repeating the poll at 10:20 returns the same window. Only the latest complete window is returned. Compare it with your last accepted period to detect gaps.
3. Pass those bounds and the snapshot to `build_job`. This method checks that the start is nonnegative and the end is later. It does not check schedule alignment or filter products by date. Save the returned job and generated text together. `Completed` means generation succeeded.
4. Transfer the saved bytes and record the destination receipt. Confirm the imported count, price and availability. For an uncertain response, check destination history before retrying. Use the same bytes for a retry. The job ID depends on feed ID, format and period bounds. A changed snapshot can have the same job ID but a different `payload_digest`. Resolve that discrepancy before replacing anything.

## Recover a rejected export

If generation succeeded but the destination timed out or imported only some offers, [reconcile the export receipt](export-recovery.md) before resending.

Keep the last accepted file available until the replacement passes checks. Investigate unexpected empty snapshots before uploading them. Core permits an empty batch.

| Error | What to check |
| --- | --- |
| `DuplicateItem` | Repeated IDs or a collision after CSV escaping. |
| `InvalidField` | Identifier, title or description limits. Require nonnegative minor units, three uppercase ASCII currency letters and a scale from 0 to 4. |
| `InvalidUrl` | Each supplied URL needs HTTPS and a host, within 2,048 bytes. Remove user information, fragments, whitespace, controls and backslashes. |
| `InvalidFormat` | Check for forbidden XML characters in text, even for CSV or JSON. |
| `InvalidSchedule` | Check the feed ID, milliseconds, anchor and period bounds. |
| `LimitExceeded` | At most 50,000 items and 16 MiB of generated output per file. If the destination accepts partitions, use stable groups with distinct feed IDs. |

Run the [export tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-feeds/tests/feeds.rs) locally in Core to check escaping, collisions, limits and repeatable jobs without uploading a file.

```sh
cargo +stable test --locked -p baskrel-feeds --test feeds
```
