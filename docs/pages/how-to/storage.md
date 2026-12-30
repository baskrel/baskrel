# Check stock after a restart

Use this check when an order appears to have disappeared or when you need to know whether a demo can resume tomorrow. Start in the project root.

## Ask your assistant

With the read-only [stock connector](https://github.com/baskrel/baskrel-storefront/blob/main/mcp/README.md) connected to your running local shop, you can compare counts without the terminal.

```text
How many woo-beanie are on hand, how many can I sell online and how many are held for walk-ins?
```

## Identify the running store

For [Compose](storefront/start.md#keep-a-local-shop-with-compose), restart with the same engine and Compose project name. The order history lives in the `orders` volume. Starting a native preview opens separate storage. The standalone container demo always resets on exit.

For native development, run `baskrel dev --json` if the store is stopped. Read the `database` field in the startup result. Wait for your own process to announce the URL before opening it. If the port is busy, [resolve the conflict](startup.md) first.

| Mode | After a restart |
| --- | --- |
| `postgresql` | Storefront replays saved orders for the selected CSV to restore stock and continue order numbering. |
| `memory` | Stock starts from the catalogue again. Stopping the process discards in-memory orders. |

Both modes end carts and browser sessions. If you need the details of an in-memory order, record them before stopping.

## Compare the same SKU

In a second terminal, substitute a SKU from your selected catalogue.

```sh
curl -fsS 'http://127.0.0.1:4317/stock?sku=woo-beanie'
```

Record `on_hand`, `online` and `walk_ins`. In the [fresh sample after one pickup](../tutorials/pickup.md) these are **2, 1 and 1**. Stop the foreground preview with Ctrl+C or use the [Compose stop command](storefront/start.md#keep-a-local-shop-with-compose). Restart the same way from the same project and repeat the request. A fresh memory session shows **3, 2 and 1**.

Use the running endpoint for the comparison. The checkout probe in `baskrel doctor` works from the source catalogue on a disposable copy.

## Find a missing history

Check the project path and the `catalogue` selection in `baskrel.toml`. The [order journal](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/database.rs) uses a digest of the exact CSV bytes. Even a line-ending change can select another history while leaving the SKUs unchanged.

Preserve the current project. For Compose, check that the service uses the original `orders` volume. For a native database, [restore a separate copy](backup.md) with the original CSV and its matching `local/pgdata`. Check the counts there before accepting any more orders.
