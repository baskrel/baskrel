# Publish sitemaps and crawler instructions

Build the URL list from the store’s final guest routes after [editorial changes](editorial.md). Keep staging, drafts, private prices and duplicate filter combinations outside the public list. Your application serves the files produced by Core.

## Ask your assistant

This needs [staff tools](../operations/staff-mcp.md), with the [SEO tools](../../reference/discovery/tools.md) registered by your application. The starter has none. The tools change what a page says about sitemaps. Your application still builds and serves the files.

```text
Prepare a change that leaves /products/canvas-tote out of the sitemap, for my review.
```

```text
Show our store-wide search settings, including the robots rules.
```

## Select canonical routes

For each route compare its visible path, effective canonical, robots policy and `sitemap_exclude`. Omit disabled, redirected and non-indexable pages. A listing under a different canonical should contribute the final public URL once. Use a meaningful modification date from published content. Omit an unknown date.

For translated pages, include only published language alternatives. If you add `PaginationLinks` to a collection, use the real previous and next URLs on the same origin. Leave the missing neighbour empty at each end.

## Generate an index

Use `sitemap` for a small set of plain URLs, `sitemap_index` for dated entries or `rich_sitemap_index` for images and language alternates. In a Rust test using `baskrel-seo`, force a tiny shard size to exercise the split.

```rust
#[test]
fn two_catalogue_files() {
    use baskrel_seo::{SitemapEntry, sitemap_index};
    let entries = ["cap", "mug", "tote"].map(|slug| SitemapEntry {
        url: format!("https://shop.example/products/{slug}"),
        lastmod: Some("2026-06-02".into()),
    });
    let index = sitemap_index(&entries, "https://shop.example/maps/", "products", 2).unwrap();
    assert_eq!(index.shards.len(), 2);
    assert_eq!(index.shards[0].filename, "products-0001.xml");
    assert_eq!(index.shards[1].entry_count, 1);
}
```

The URL prefix ends in a slash and has no query. Dates use a real calendar day in `YYYY-MM-DD`. The maximum shard size is 50,000 URLs and 50 MiB of XML. Use smaller batches when pages carry many alternates or images. Write each shard’s `xml` at its returned URL. Verify all files before making `index_xml` public. Keep earlier files reachable while older indexes can still be served.

## Serve the right policy for each host

Build `RobotsTxt` from `RobotsRule` values and the public index URL. Validate and render it at `/robots.txt`. For staging use `RobotsTxt::disallow_all()` and the `STAGING_X_ROBOTS_TAG` response header value. Keep staging access controlled independently. Crawler instructions cannot protect customer information.

Check the output on each host and sample the first and last shard. A preview policy left on the public host can hide the catalogue. Run [a route audit](audit.md) and `cargo +stable test --locked -p baskrel-seo --test crawl_and_rich_sitemaps`.
