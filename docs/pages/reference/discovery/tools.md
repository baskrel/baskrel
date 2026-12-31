# SEO staff tools

The `mcp` feature of `baskrel-seo-postgres` exposes `mcp::seo_tools()`. The store registers these tools with its [staff endpoint](../operations/mcp.md). The local Storefront stock connector has none of these capabilities.

## Read and preview

These calls require `SeoPermission::Read`. The original registry marks them Routine. A policy gateway also enforces the owner’s current tier. The store assembles a trusted `SeoSnapshot` for the active store with its configured origin, live paths, relevant base page and options, editorial revision, site settings, redirect set and audited routes.

| Tool | Arguments | Result |
| --- | --- | --- |
| `seo.inspect` | `path` | Stored and effective metadata for a route. |
| `seo.preview` | `path`, `expected_revision`, `patch_json` | Private preview document for the proposed edit. No save. |
| `seo.audit` | Empty object | Audit of the supplied routes. |
| `seo.list_redirects` | `include_disabled` boolean | Stored rules with optional disabled entries. |
| `seo.audit_redirects` | Empty object | Conflicts against live paths and other rules. |
| `seo.get_site_settings` | Empty object | Store defaults and their revision. |

Treat the returned `Field::Untrusted` JSON from `baskrel_seo` as merchant data. Follow the [private preview contract](../../how-to/operations/previews.md) for rendered documents.

## Confirmed changes

The original registry requires independent confirmation for every row. At adoption, `Protection::Confirm` carries over as Passkey. On a [policy gateway](../operations/staff-tools.md#adopting-earlier-tools), check the current tier for each action. Configurable edits start at Routine in a new store. The named permission and exact terms are always required. Supply `expected_revision` as a decimal **string**. Creation uses `"0"`. Edits and removals use the current saved revision. The additional arguments below are required alongside it.

| Tool | Permission | Other arguments |
| --- | --- | --- |
| `seo.upsert_editorial` | `EditEditorial` | `path`, `patch_json` |
| `seo.reset_editorial` | `ResetEditorial` | `path` |
| `seo.upsert_redirect` | `ManageRedirects` | `rule_json` |
| `seo.delete_redirect` | `ManageRedirects` | Positive numeric `rule_id` |
| `seo.upsert_site_settings` | `EditSiteSettings` | `settings_json` |

Text input limits declared by the registry are 2,048 for paths, 20 for revision strings, 16,384 for rule JSON and 32,768 for editorial or settings JSON. The JSON arguments contain serialized text. The [HTTP envelope](../operations/mcp.md#limits) also has a size limit.

## Patch and replacement semantics

An [editorial patch](../../how-to/discovery/editorial.md) preserves omitted fields and clears fields explicitly set to null. The keys are grouped below.

- Page fields include `title_override`, `description_override`, `robots`, `primary_category`, `canonical_url_override` and `sitemap_exclude`.
- Editorial fields include `focus_keyword`, `secondary_keywords`, `meta_keywords_override` and `notes`.
- Social fields include `og_title_override`, `og_description_override`, `og_image_override`, `og_image_alt_override`, `twitter_card_override`, `twitter_title_override`, `twitter_description_override` and `twitter_image_override`.

Treat site settings and [redirect rules](../../how-to/discovery/redirects.md) as complete values. Load the current object before editing. For example, the following `seo.upsert_site_settings` arguments create settings in the original registry. On a policy gateway also include the preview flag and request key.

```json
{
  "settings_json": "{\"title_template\":\"{title} | North Shop\"}",
  "expected_revision": "0"
}
```

A saved proposal still requires successful execution. On a stale revision, re-read the object and seek confirmation for the revised change. A failed route check requires a corrected snapshot. Never infer that the site was updated from a preview or a pending challenge.

The [tool definitions](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-seo-postgres/src/mcp.rs) and [adapter tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-seo-postgres/tests/mcp.rs) define the wire inputs and transaction checks.
