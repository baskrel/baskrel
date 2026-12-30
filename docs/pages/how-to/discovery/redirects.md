# Move a product URL without breaking old links

Use the Core redirect engine in your routing layer or the [registered SEO tools](../../reference/discovery/tools.md). Start with the old path, intended final destination and an inventory of live routes. The starter CSV importer creates no redirect rules.

## Ask your assistant

This needs [staff tools](../operations/staff-mcp.md), with the [SEO tools](../../reference/discovery/tools.md) registered by your application. The starter has none.

```text
List every redirect rule, including disabled ones, and check them for conflicts.
```

```text
Prepare a permanent redirect from /old-bag to /products/canvas-tote for my review.
```

## Choose the outcome

| Situation | Status | Target |
| --- | ---: | --- |
| A tote moved permanently | 301 | `/products/canvas-tote` |
| A temporary campaign is using another page | 302 | The live campaign URL |
| A discontinued item has no replacement | 410 | None. Omit the target. |

Verify that the destination is public and final. Remove the old path from the live route set only when the old page is actually retired. Avoid sending every discontinued product to the homepage.

## Check the matching rule

The engine tries exact paths first, then the longest matching prefix, then regular expressions. Ties within a class use lower numeric priority, then lower ID. A prefix matches literal starting characters. Include the trailing slash in `/old/` if `/older` must remain untouched.

A prefix uses the configured destination unchanged. To keep a suffix, use a reviewed bounded expression such as `^/legacy/(.*)$` with `/archive/$1`. Check real input examples. Captures cannot construct the host. Prefer an exact match when moving one page.

## Test a rule in code

Add a path dependency on `baskrel-seo`. Nothing is saved or served.

```rust
use baskrel_seo::redirects::{CompiledRedirectSet, RedirectKind, RedirectRule, RedirectStatus};

fn main() -> Result<(), baskrel_seo::Error> {
    let rules = CompiledRedirectSet::new(&[RedirectRule {
        id: 99,
        pattern: "/old-bag".into(),
        kind: RedirectKind::Exact,
        status: RedirectStatus::MovedPermanently,
        target: Some("/products/canvas-tote".into()),
        priority: 0,
        enabled: true,
    }])?;
    let hit = rules.resolve("/old-bag")?.expect("the old path matches");
    println!("{} {:?}", hit.status.code(), hit.location);
    println!("{:?}", rules.resolve("/old-bags")?);
    Ok(())
}
```

It prints `301 Some("/products/canvas-tote")`, then `None` for the neighbouring path.

## Publish a single redirect

Inspect existing rules using `seo.list_redirects` with `include_disabled` true. Audit the graph before making changes. This example creates one new rule with `seo.upsert_redirect`.

```json
{
  "expected_revision": "0",
  "rule_json": "{\"id\":99,\"pattern\":\"/old-bag\",\"kind\":\"exact\",\"status\":301,\"target\":\"/products/canvas-tote\",\"priority\":0,\"enabled\":true}"
}
```

Use a store-assigned ID and the existing revision for an edit. Confirm the exact change. A live-path collision, duplicate pattern, loop or chain can invalidate the proposal during preparation or execution. Reload the graph after a conflict.

## Test both paths

Run `seo.audit_redirects` and check the old URL on a staging host without following redirects. Expect one 301 with the intended Location and a successful page at the destination. Try a neighbouring URL that should remain unaffected. A 410 response has no Location. For regex rules, test each expected destination yourself. The static audit cannot trace all substitutions.

Update catalogue links, canonical metadata and [sitemaps](sitemaps.md) to use the final URL. If the mapping is wrong, correct the rule with its current revision or use `seo.delete_redirect` after review. Removing a server rule cannot recall responses already cached by clients.

Core checks for matching and precedence run with `cargo +stable test --locked -p baskrel-seo --test redirects_and_index`.
