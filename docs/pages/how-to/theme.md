# Customize the catalogue theme

Use a [project with products](storefront/start.md) and `headless = false` in `baskrel.toml`. Start [Compose](storefront/start.md#keep-a-local-shop-with-compose) or run `baskrel dev` for live edits. The disposable container demo uses embedded files. Open the printed URL and add an item to the cart so you can check that the preview keeps it.

## Change the banner

In `templates/catalogue.html`, replace the text inside the banner’s `<h1>` with your shop headline. Keep the template blocks and the `{{ shop_name }}` expression. Save and check the refreshed page. If JavaScript is off, refresh manually.

For a store-wide name change, edit `name` in `baskrel.toml` and restart after finishing your cart check.

## Adjust the colours

In `assets/shop.css`, edit the existing properties in `:root`. For a navy accent on white, use these values.

```css
--ink: #15243a;
--green: #184579;
--paper: #ffffff;
```

Check links, keyboard focus, buttons and the narrow layout. Reopen the cart and compare its quantity and price. A theme refresh should preserve both.

## Replace artwork

Edit a registered SVG under `assets/`. For a new filename, check the [asset registry](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/assets.rs) and [product mapping](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/product_art.rs). Register the file and map the SKU, then restart the native preview or rebuild with Compose for Rust changes. The server only serves registered assets.

If a template fails, use the filename in the preview error to correct the markup and save again. With Rust installed, run `cargo +stable test --locked --workspace` before committing the theme.
