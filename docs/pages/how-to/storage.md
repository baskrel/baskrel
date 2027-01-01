# Check stock after a restart

Use this check when an order appears to have disappeared or when you need to know whether a demo can resume tomorrow. Start in the project root.

## Ask your assistant

With the read-only [stock connector](https://github.com/baskrel/baskrel-storefront/blob/main/mcp/README.md) connected to your running local shop, you can compare counts without the terminal.

```text
How many woo-beanie are on hand, how many can I sell online and how many are held for walk-ins?
```

The CSV-specific history checks below describe the [reviewed Storefront version](../reference/storefront.md#reviewed-version). For the upcoming Core checkout, [prepare the upgrade](#prepare-the-upcoming-core-checkout) before opening a database.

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

## Prepare the upcoming Core checkout

These steps describe a separate Storefront [account-preview source revision](https://github.com/baskrel/baskrel-storefront/blob/650397786fe5f8d54e9930b426986fb4e908d2f2/src/database.rs), not the reviewed starter version above. That revision opens the journal, runs [migration 002](https://github.com/baskrel/baskrel-storefront/blob/650397786fe5f8d54e9930b426986fb4e908d2f2/migrations/002_store.sql) and then runs the Core account and order migrations.

1. Stop the shop. Back up the entire `local/pgdata` directory or Compose `orders` volume together with the configuration and original CSV. The native [`account-shop` preview](https://github.com/baskrel/baskrel-storefront/blob/650397786fe5f8d54e9930b426986fb4e908d2f2/src/main.rs) uses a separate `local/account-shop/pgdata` cluster; back it up separately to retain its accounts and purchases. Test on separate copies. Get approval before migrating real data.
2. Before the first `dev`, `verify --init` or `account-shop` opening of each cluster, select the exact CSV bytes for the history to keep active. On first adoption, migration 002 stops if legacy orders exist but none match. Other histories stay archived even if you switch back to their CSV. Keep the original CSV fingerprint and number together for each legacy receipt.
3. Opening the durable shop also runs Core’s account and order migrations. Check stock after a restart using the same cluster. Catalogue edits no longer select another history. Use a separate cluster for an unrelated shop. Restore stock from the pickup journal only, never from both the journal and Core orders.

To roll back, stop the shop and preserve later writes separately for reconciliation. Restore each cluster's matching backup to its own location with the previous binary and PostgreSQL major version. Before serving reads, reapply later erasures; for a tracking-enabled shop, [revoke restored guest links and pending verification proofs](https://github.com/baskrel/baskrel-storefront/blob/650397786fe5f8d54e9930b426986fb4e908d2f2/README.md#try-private-guest-tracking). Older binaries can split stock by CSV or save receipts without Core orders. Restoring the backup loses subsequent writes.
