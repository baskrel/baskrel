# Investigate an SEO audit

Use `seo.audit` from the [staff tools](../../reference/discovery/tools.md) or call `audit_routes` with the store’s own `AuditedRoute` records. The audit analyzes the supplied routes. It does not fetch the site. An incomplete snapshot can produce a clean but incomplete report.

## Ask your assistant

This needs [staff tools](../operations/staff-mcp.md), with the [SEO tools](../../reference/discovery/tools.md) registered by your application. The starter has none.

```text
Audit our page titles and descriptions and list the duplicates first.
```

```text
Check our redirect rules for loops, chains and rules that hide a live page.
```

## Check the sample first

Compare `route_count` with the routes included by the store and `indexable_count` with the intended public subset. Include noindex routes in the audit so contradictions can be detected. Supply effective titles, descriptions, focus keywords, canonical URLs, missing-alt counts and actual sitemap membership.

## Triage the findings

| Finding | What to inspect | Example action |
| --- | --- | --- |
| Sitemap contradiction | A listed route is noindex, has an invalid canonical or differs from its canonical path and query. | Remove a filtered view from the sitemap and keep the final category URL. |
| Duplicate title or description | Values are lowercased and ASCII whitespace is collapsed. | Compare the two public products. State a real difference such as size or material. |
| Competing focus keyword | Multiple indexable routes share the normalized keyword. | Decide which page should answer the query. Keep another page if it serves a distinct need. |
| Missing keyword in copy | The normalized phrase occurs in neither title nor description. | Check that the phrase belongs to this product before changing the text. |
| Missing image alternatives | The host counted images without alt coverage. | Review the corresponding images in the template or [gallery](../products/gallery.md). |
| Length issue | Title outside 15–60 characters or description outside 50–160, including missing copy. | Review the preview. These are Core review thresholds, not a guarantee of display length. |

For example, “Canvas Tote” and “ CANVAS   TOTE ” form one duplicate group. Changing an indexable category and a product to use the same focus phrase can create a second finding even if their titles differ.

## Run the audit in code

Add a path dependency on `baskrel-seo`.

```rust
use baskrel_seo::audit::{AuditedRoute, audit_routes};

fn main() {
    let route = |path: &str, title: &str| AuditedRoute {
        path: path.into(),
        canonical: format!("https://shop.example{path}"),
        title: title.into(),
        description: "A sturdy canvas tote with an inside pocket. Pick up at North Shop.".into(),
        indexable: true,
        in_sitemap: true,
        focus_keyword: Some("canvas tote".into()),
        missing_alt_count: 0,
    };
    let report = audit_routes(&[
        route("/products/canvas-tote", "Canvas Tote | North Shop"),
        route("/bags", " CANVAS   TOTE | North Shop"),
    ]);
    println!("duplicate titles: {:?}", report.duplicate_titles[0].paths);
    println!("competing keyword: {}", report.keyword_cannibalization[0].value);
}
```

```text
duplicate titles: ["/bags", "/products/canvas-tote"]
competing keyword: canvas tote
```

## Verify the correction

Preview the smallest [editorial change](editorial.md), confirm it and rebuild the audit input from the saved state. Compare the affected paths, counts and duplicate groups. Rerunning on the original snapshot reproduces the original findings. Use `seo.audit_redirects` separately for [redirect conflicts](redirects.md).

To inspect the checks locally run `cargo +stable test --locked -p baskrel-seo --test audit_and_preview`.
