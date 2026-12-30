# Import a WooCommerce catalogue

For [Compose without a native CLI](storefront/start.md#keep-a-local-shop-with-compose), follow the catalogue selection steps there. The standalone container demo always serves the bundled sample.

Run the following CLI commands from the Storefront project containing `baskrel.toml`. Keep the original export outside the repository. This import selects products for pickup. Orders, customers and plugin settings stay in the old store.

## Ask your assistant

This needs [guide search](guide.md). It explains the rules. It cannot read your file or run the import.

```text
Search the Baskrel guide for how to import a WooCommerce CSV. What must each of my products have?
```

## Check the file

Compare your header with [the sample for custom imports](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/tests/legacy.csv). Keep the short description column even if some descriptions are empty.

- Use published, visible simple products. Give each a unique URL-safe SKU and one flat category.
- Set the stock flag, whole stock count and regular price. Enter `18.00` for $18.00. Leave sale prices empty.
- Disable backorders and individual purchase limits. Separate variable products for manual review. One visible product of another type rejects the whole file.
- Drafts, private products and products hidden from the catalogue or search are skipped.

The bundled demonstration gets special handling for variations, sale prices and simulated stock. Even a small edit makes it a custom file.

## Preview the batch

Replace the path with your own absolute filename. To practise, set `csv=tests/legacy.csv` instead.

```sh
csv="/path/to/products.csv"
baskrel import woocommerce "$csv" --dry-run --json
```

Check the exit status, product count and skipped rows. Compare the count with the number of SKUs you intend to sell. If validation fails, correct a copy and preview again. An invalid row can reject the whole batch. [Look up the error message](storefront/import-errors.md#look-up-the-error-message).

## Select and verify

Stop the preview with Ctrl+C. Keep a [backup](backup.md) of any project with saved orders.

```sh
baskrel import woocommerce "$csv"
baskrel doctor --json
baskrel dev
```

After your server prints its URL, check a known SKU in a second terminal. The practice file includes a travel mug priced at $18.00 (1,800 cents).

```sh
curl -fsS 'http://127.0.0.1:4317/stock?sku=mug'
```

The CLI preserves a different existing `local/products.csv`. If it refuses the import, create a separate project from the parent directory with `baskrel new comparison --import /absolute/path/to/products.csv`. Replacing the file by hand can hide the [history tied to the original CSV](storage.md).

To return to the sample, stop the server, run `baskrel import demo` and restart. This keeps the imported file and saved orders.
