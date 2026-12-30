# Run a read-only catalogue

Choose headless mode to inspect products and stock from a local client without running the shop’s HTML pages. It exposes two GET routes. A separate application must implement any cart, authentication or order API.

## Ask your assistant

This needs the [read-only stock connector](stock-agent.md), running against your local shop. It works in headless mode. It reads one SKU at a time.

```text
Check the live stock for woo-beanie and show the on-hand, online and walk-in counts.
```

## Start the service

For a new sample project, run these commands outside an existing shop.

```sh
baskrel new api-shop --demo --headless
cd api-shop
baskrel doctor --json
baskrel dev --json
```

For an existing shop, check [storage](../storage.md) before stopping it. Set `headless = true` in `baskrel.toml`, then restart the native preview or recreate the [Compose service](start.md#keep-a-local-shop-with-compose). The printed URL ends in `/products.json`. The standalone container demo always serves the browser shop.

## Test the client contract

Use a second terminal after startup.

```sh
curl -fsS http://127.0.0.1:4317/products.json
curl -fsS --get --data-urlencode 'sku=woo-beanie' http://127.0.0.1:4317/stock
curl -sS -o /dev/null -w '%{http_code}\n' http://127.0.0.1:4317/cart
```

The first request returns an array. On a fresh sample expect 18 items. The second returns one [stock object](../../reference/storefront.md#stock-object). The cart request returns 404. If using an empty project, expect an empty array and skip the product lookup until you import items.

Use `online` for pickup quantity and format `unit_price_cents` for display, for example `1800` as $18.00. A missing SKU, timeout or refused request leaves availability unknown. Keep that separate from a valid response with zero online units.

## Restore the browser shop

Stop the preview, set `headless = false` and start it again. Visit the printed root URL. Keep the catalogue bytes unchanged if you need the same PostgreSQL order history. Do not expose the loopback server as a public API. See [deployment](../deployment.md) for the application work involved.
