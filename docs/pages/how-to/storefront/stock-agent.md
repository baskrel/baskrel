# Connect a local shopping assistant to live stock

Use the Storefront connector when the assistant needs the current count of one SKU. The separate [guide server](../guide.md) answers documentation questions. The [staff endpoint](../operations/staff-mcp.md) requires its own authenticated integration.

## Ask your assistant

This needs the read-only stock connector. [Register it](#register-the-connector) first and keep the shop running. It looks up one SKU per call and cannot change anything.

```text
How many woo-beanie can I order online, and how many are held at the counter?
```

```text
Check woo-beanie and woo-tshirt. Which one has more units available for pickup, and what does each cost?
```

```text
I have just placed an order for a beanie. Check woo-beanie again and tell me what changed.
```

## Compare the two responses

For the example SKUs, start the [container demo or a native sample project](start.md). A new empty project has no stock to query. Wait for your own process to announce its URL. In a second terminal use Node.js 22+ and npm from the same project.

```sh
curl -fsS 'http://127.0.0.1:4317/stock?sku=woo-beanie'
cd mcp
npm ci --ignore-scripts --no-audit --no-fund
node check.mjs
node check.mjs woo-tshirt
```

The probe discovers the tool and calls it over standard input and output. A fresh sample has two beanies online and three T-shirts online. Both cost 1,800 cents each. Compare all the returned fields for the beanie with HTTP. For custom data, pass an exact SKU from `/products.json` to `node check.mjs`.

## Register the connector

In the local MCP client, add a project-scoped stdio server called `baskrel-stock`. Set the executable to `node` and the single argument to the absolute path of `mcp/assistant.mjs` in your store. Start a new client session.

[Ask a stock question](#ask-your-assistant). Check that the client calls `get_stock` and uses only `online` for pickup availability. Complete a [demo pickup](../../tutorials/pickup.md) and ask again.

## Diagnose an unavailable result

The [connector](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/mcp/assistant.mjs) accepts only the optional `sku` argument and defaults to `woo-beanie`. It rejects redirects, times out after three seconds and checks the returned SKU, currency, count types and the sum of online and walk-in units against on-hand stock.

| Message | Where it comes from | Check |
| --- | --- | --- |
| `Stock unavailable. Check the local store and SKU.` | The connector | The shop is running on port 4317 and the SKU exists with that spelling. |
| `Stock check failed. Check the SKU and make sure the local shop is running on port 4317.` | `node check.mjs` | The same, then run it from the shop's own `mcp` directory. |

Check the exact URL and SKU using curl first. If HTTP works, rerun the probe from the store’s own `mcp` directory. If the probe works but the client fails, check which project path the client registered. Stop the preview before running `node --test` in that directory. The tests need the same port.
