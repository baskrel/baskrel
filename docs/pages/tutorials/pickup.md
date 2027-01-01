# Place your first pickup order

You’ll order one beanie from the WooCommerce sample and watch the online stock change. The sample shop keeps a beanie for walk-ins. You’ll check that it’s still there after checkout.

For the shortest route, [start the standalone Podman or Docker demo](../how-to/storefront/start.md#try-the-woocommerce-demo-with-podman-or-docker), then [check the starting stock](#check-the-starting-stock).

For a native store, use Git, [stable Rust via rustup](https://rustup.rs/) and a browser. The first build downloads dependencies. You can leave your own catalogue and payment credentials out of this exercise.

## Create a fresh store

Open a terminal outside any existing store or Core checkout. Install the Storefront command-line tool if you haven’t already.

```sh
cargo +stable install --locked --git https://github.com/baskrel/baskrel-storefront.git baskrel
```

Choose a directory where `my-store` doesn’t exist. The `--demo` option selects the sample. Omitting it creates an empty shop. Run each command only after the previous one succeeds.

```sh
baskrel new my-store --demo
cd my-store
baskrel doctor --json
```

Look for `"products":18` and `"checkout":"passed"`. The check uses a disposable copy of the WooCommerce sample, so the first sale is still yours. Note the `database` value for later.

## Start the preview

```sh
baskrel dev
```

Keep this terminal open. Wait for **your process** to print `http://127.0.0.1:4317/` and open that address in your browser. If the port is busy, stop here and [troubleshoot startup](../how-to/startup.md). Another service may own the address.

## Check the starting stock

Open a second tab and paste this address into the address bar.

```text
http://127.0.0.1:4317/stock?sku=woo-beanie
```

Find `on_hand`, `online` and `walk_ins`. The shop has three beanies. Two are available online and one is set aside for the counter.

## Add one beanie

1. In the shop tab, select **Accessories**.
2. Search for `beanie` in Accessories. Find **Beanie**. Choose the plain one, with product URL ending in `/products/woo-beanie`.
3. Select **Add to cart** once. Check that the quantity is one.
4. Refresh the stock tab. You should still see two online. Adding an item to this cart leaves it available to other shoppers.

![Cart with one Beanie, quantity controls and a $18.00 total](../images/cart.png)

## Confirm the order

Return to the cart, select **Checkout**, choose **Afternoon** and verify the total.

The [reviewed starter](../reference/storefront.md#reviewed-version) and memory demos skip email. If you’re testing a PostgreSQL preview of the [guest checkout plan](https://github.com/baskrel/baskrel/issues/66), email is required even when tracking is unavailable. Use a fictional address such as `guest@example.test` for this exercise.

![Checkout with the Afternoon window selected](../images/pickup.png)

Select **Place demo order**. Look for **Order confirmed** and your pickup window. The shop simulates pickup and takes no payment.

![A confirmed demo order with one Beanie and afternoon pickup](../images/receipt.png)

Refresh the stock tab again. Compare the three stages.

| Stage | `on_hand` | `online` | `walk_ins` |
| --- | ---: | ---: | ---: |
| Fresh demo | 3 | 2 | 1 |
| One in the cart | 3 | 2 | 1 |
| Order confirmed | 2 | 1 | 1 |

The order used one online unit. The counter still has its beanie.

## Stop the preview

Press **Ctrl+C** in the terminal running the store. The standalone container demo and native memory mode reset on exit. With PostgreSQL, the order and stock survive a restart with the same catalogue and database. See [how local storage works](../how-to/storage.md) before repeating the exercise.

To explore further, [change the shop’s theme](../how-to/theme.md), [run a stock decision in Core](stock-decision.md) or [plan the path to a real shop](../how-to/storefront/launch.md).
