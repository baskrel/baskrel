# Connect a local shopping assistant to live stock

Use the Storefront connector when the assistant needs the current count of one SKU. The separate [guide server](../guide.md) answers documentation questions. The [staff endpoint](../operations/staff-mcp.md) requires its own authenticated integration.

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

Ask “Use get_stock for woo-beanie and woo-tshirt. How many can I order online, and which units are being held at the counter?” Check that the answer uses only `online` for pickup availability. Complete a [demo pickup](../../tutorials/pickup.md) and ask again.

## Diagnose an unavailable result

The [connector](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/mcp/assistant.mjs) accepts only the optional `sku` argument and defaults to `woo-beanie`. It rejects redirects, times out after three seconds and checks the returned SKU, currency, count types and the sum of online and walk-in units against on-hand stock.

Check the exact URL and SKU using curl first. If HTTP works, rerun the probe from the store’s own `mcp` directory. If the probe works but the client fails, check which project path the client registered. Stop the preview before running `node --test` in that directory. The tests need the same port.
