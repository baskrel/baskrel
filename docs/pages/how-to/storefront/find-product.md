# Find a product missing from the shop

Use the open browser shop and the read-only stock endpoint to separate a filter problem from an import or stock problem. Wait for the [preview](start.md) to report its URL.

A new CLI project starts empty. If `/products.json` returns `[]`, [select a catalogue](../import.md) before testing the filters. The examples use the [WooCommerce demo](start.md#try-the-woocommerce-demo-with-podman-or-docker).

## Ask your assistant

This needs the [read-only stock connector](stock-agent.md), running against your local shop. It reads one SKU at a time.

```text
Look up stock for woo-beanie and tell me if it can be bought online.
```

## Clear both filters

On the catalogue page choose **All** and clear the search field. Selecting another category can preserve the current query. The starter combines the two conditions. It trims the search term and looks for a case-insensitive substring of the product name or SKU. Categories must match exactly. Descriptions and brand names are outside this search.

On the fresh demo, **Accessories** shows five products. Search for `HOODIE` there and the list is empty. Change the search to `beanie` to see two products.

![Accessories filtered to the plain and logo beanies](../../images/filter.png)

Open the item and check the SKU in the address. The plain beanie uses `/products/woo-beanie`.

## Compare the live list with the source

```sh
curl -fsS http://127.0.0.1:4317/products.json
curl -fsS 'http://127.0.0.1:4317/stock?sku=woo-beanie'
```

Use the exact case from the first response. Search can match a mixed-case query while a direct lookup with the wrong SKU case returns 404.

| Observation | Next check |
| --- | --- |
| Missing from both responses | Confirm the working directory, selected CSV and restart. Compare [skipped records](import-errors.md). |
| Present in JSON, no browser catalogue | Check `headless` in `baskrel.toml` and [route availability](../../reference/storefront/routes.md). |
| Visible and sold out with positive `on_hand` | Check the stock flag and walk-in reserve. Compare `online` with `on_hand`. |
| Online count positive but no add button | Check the quantity already in this cart. The item can show **View cart** when all online units are already in it. |
| Image is a generic mark | A custom SKU needs [registered artwork](../theme.md#replace-artwork). Remote image URLs are not downloaded. |

If the same query must match synonyms, alternate spellings or facets, plan a [Core search integration](../products/search.md). The starter filter runs on the loaded list.
