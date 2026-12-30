# Let two shoppers try for the last units

You’ll see when the starter commits stock and how a shopper recovers after another order changes availability. Use two separate browser profiles and a terminal. Stop your previous preview with Ctrl+C.

## Start with known counts

Start a [fresh Podman or Docker demo](../how-to/storefront/start.md#try-the-woocommerce-demo-with-podman-or-docker) or run the following command from a [native Storefront project](pickup.md#create-a-fresh-store). Both use the embedded sample in memory.

```sh
cargo +stable run --locked -- import-demo
```

Wait for the printed local URL. Open it in a normal window and a private window. Call them Alex and Jo. In a separate tab open `http://127.0.0.1:4317/stock?sku=woo-beanie`. Look for three on hand, two online and one reserved for walk-ins.

## Fill both carts

1. In Alex’s window open the plain **Beanie** at `/products/woo-beanie`. Set **Quantity** to **2** and select **Add to cart**. Check the $36.00 total and open Checkout.
2. In Jo’s window check that **Cart** shows zero. If it shows two, the windows share a session. Open a separate browser profile for Jo. Add **1** of the same beanie.
3. Open Checkout for Jo. Leave both checkout pages open. Refresh the stock tab.

The two carts together request three online units. The shop still shows two online. Neither shopper has placed an order.

## Give Jo the first order

In Jo’s window select **Afternoon** and **Place demo order**. Check the receipt for one beanie at $18.00. Reload the stock tab. The counts are now **2 on hand, 1 online, 1 walk-in**.

Return to Alex’s checkout without refreshing it. Select **Place demo order**. Look for “There’s less stock available. Review your cart and try again.” Reload the stock tab to see that the failed order consumed nothing.

## Finish with the available quantity

In Alex’s window select **Review cart**. Alex still has two beanies in the cart, but the shop can supply only one. Choose **Update to 1**. Check that the total is $18.00, open Checkout and confirm. The receipt number differs from Jo’s.

Refresh the stock tab. It now shows **1 on hand, 0 online, 1 walk-in**. Select **Continue shopping** on the receipt and open **Beanie** again. It shows **Sold out** even though the shop still has one for walk-ins. Stop the demo with Ctrl+C.

The [starter checkout](../reference/storefront/routes.md) checks the entire cart again just before saving. A store that promises stock earlier can instead [hold a reservation](../how-to/products/reservations.md).
