# Change the cart, checkout and confirmation pages

Use these recipes on a [starter project](start.md). Each page is a separate file.

| Page | File | Data |
| --- | --- | --- |
| `/cart` | [`templates/cart.html`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/templates/cart.html) | `cart`, `revision` |
| `/checkout` | [`templates/checkout.html`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/templates/checkout.html) | `cart`, `revision` |
| `/orders/{number}` | [`templates/receipt.html`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/templates/receipt.html) | `order.number`, `order.pickup`, `order.quote` |
| Order lines on the last two | [`templates/summary.html`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/templates/summary.html) | `quote` |

The [reviewed starter](../../reference/storefront.md#reviewed-version) takes no payment and asks for no name, email or address. The [guest checkout plan](https://github.com/baskrel/baskrel/issues/66) requires email for online guests. For a PostgreSQL preview that implements this plan, enter a fictional email such as `guest@example.test` even when tracking is unavailable. The proposed memory demo should still work without email.

If you add [guest tracking](../../reference/transactions.md#guest-tracking) to your own theme, keep the required guest email input separate from the optional tracking control. For example, show an unchecked checkbox only if delivery is enabled. Test checkout without opting in and confirm that you still receive an immediate receipt.

## Change the empty cart message

In `cart.html`, edit the text in the `{% else %}` branch of the line loop. Keep the link back to the shop.

## Show pickup hours

In `checkout.html`, change the words after each radio button.

```html
<label><input type="radio" name="pickup" value="morning" required checked> Morning, 9 to 12</label>
<label><input type="radio" name="pickup" value="afternoon"> Afternoon, 1 to 5</label>
```

Keep the values `morning` and `afternoon`. The server rejects any other value. A third window needs changes to [`src/session.rs`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/session.rs), [`src/web.rs`](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/web.rs) and a new database migration, because the order table accepts only those two.

## Ask the shopper to confirm terms

Add this line before the **Place demo order** button.

```html
<label><input type="checkbox" required> I have read the pickup terms.</label>
```

The browser blocks the order until the box is ticked. The server does **not** check or record it. Do not rely on it as proof of agreement. Other fields you add to the form are also ignored and not saved.

## Add confirmation instructions

In `receipt.html`, add this before the `Local inventory updated` paragraph.

```jinja
<p>{{ "Collect from the front counter before noon." if order.pickup == "morning" else "Collect from the side door after 1 pm." }}</p>
```

Use `order.quote` for amounts. Checkout empties the cart, but a shopper can add items and then return to this page. Don't use the cart here.

## Keep the forms working

Keep every `method`, `action`, field name and the hidden `revision`. See [form submissions](../../reference/storefront/routes.md#form-submissions). The forms work without JavaScript, so buttons submit and load a new page. In development, `baskrel dev` adds one script, `/assets/reload.js`, to refresh the page after you save a file.

## Check your change

Add an item, change its quantity, remove it, then place an order for each pickup window. See [cart problems](cart.md) for the messages a shopper can get. For customer details, payment or delivery, build a checkout on [Core](../selling/checkout.md).
