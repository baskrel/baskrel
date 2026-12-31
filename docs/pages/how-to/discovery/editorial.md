# Preview and approve a search result

Use this in a store that has registered the [SEO staff tools](../../reference/discovery/tools.md). A specialist can preview a title and social card with read access. Publishing requires edit permission. Legacy confirmation carries over as Passkey at adoption. Check the owner’s current tier before submitting a change.

## Ask your assistant

This needs [staff tools](../operations/staff-mcp.md), with the [SEO tools](../../reference/discovery/tools.md) registered by your application. The starter has none.

```text
Show the current title and description for /products/canvas-tote and our site title template.
```

```text
Preview the title "Canvas Tote with Inside Pocket | North Shop" for /products/canvas-tote.
```

```text
Prepare that title change for /products/canvas-tote for my review. Do not apply it until I confirm.
```

## Inspect the current route

Call `seo.inspect` with `{"path":"/products/canvas-tote"}`. Record the stored revision, current overrides and effective title. Check `seo.get_site_settings` too. If the template is `{title} | North Shop` and the product title is “Canvas Tote”, the default becomes “Canvas Tote | North Shop”. A supplied title override replaces the whole result.

If the page is missing or the canonical path differs, fix the route snapshot first. Do not create a second override under a guessed URL.

## Preview one change

For a path without an override use revision `"0"`. For an existing one substitute the returned revision as a string. The following is the argument object for `seo.preview`. The patch is a serialized JSON string.

```json
{
  "path": "/products/canvas-tote",
  "expected_revision": "0",
  "patch_json": "{\"title_override\":\"Canvas Tote with Inside Pocket | North Shop\",\"focus_keyword\":\"canvas tote\",\"og_title_override\":\"Our everyday Canvas Tote\"}"
}
```

Open the private preview using the store’s viewer. Check the title length, description, public price, social image, alt text and structured data types. Confirm that the pocket exists on this product. Focus keywords are audit inputs. They do not automatically populate the public meta keywords tag.

## Publish or undo

Submit the reviewed arguments to `seo.upsert_editorial`. Check the store, route, revision and changed values before submitting. For Passkey, verify them again on the trusted site. After approval and successful execution, inspect again and compare the rendered guest page with the preview.

If another editor saved first, reload the current revision, merge intended fields and preview again. Never replay the old approval against a new revision.

- To keep a field, omit its key from the patch.
- To revert only the custom title, send `{"title_override":null}` inside `patch_json` with the current revision. Check that the site template now applies.
- To remove the whole override, review all fields before using `seo.reset_editorial`. It requires a separate permission.

If the public title is correct but a shared link still differs, check the Open Graph and X-specific fields first. Compare the actual rendered tags before investigating downstream caching. See [social metadata](../../reference/discovery/schema.md#social-cards).
