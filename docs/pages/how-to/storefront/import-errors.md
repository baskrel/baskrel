# Diagnose a failed or incomplete import

Work from the shop root with the source export outside the project. Keep the selected catalogue in place while you investigate.

```sh
baskrel import woocommerce /absolute/path/to/products.csv --dry-run --json
```

Read the exit code first. On failure inspect `error`. On success compare `rows`, `products`, `skipped`, `parents`, `variations`, `sale_prices` and `simulated_stock` with your expectations.

## Repair the first rejected row

| Symptom | Check | Repair |
| --- | --- | --- |
| Misplaced or unterminated quote | Inspect the physical line and the preceding field. Quoted descriptions can cross line boundaries. | Export again with doubled interior quotes. Check the next private product stayed on its own row. |
| Missing field or unequal lengths | Compare the header and the number of cells. A comma in an unquoted name creates an extra cell. | Use the [minimal CSV](../../reference/storefront/csv.md#a-minimal-file) as the column contract. |
| Duplicate SKU | Compare accepted rows without regard to case. `Cap-1` and `cap-1` collide. | Resolve identity in the source system. Keep the SKU used by existing integrations. |
| Expected one top-level category | Find a comma or `>` in Categories. | Choose a single display category and preserve the full hierarchy separately. |
| Invalid price or stock | Inspect raw text, including symbols, separators and decimals. | Enter whole counts and a plain decimal price such as `18.00` for $18.00. Establish a real count before offering the product. |
| Only simple products supported | Check if you edited the official sample or exported variable parents. | [Map purchasable SKUs](migrate.md) or restore the byte-identical sample. |

Correct a working copy and repeat until the entire file passes. A row number identifies a record with the header counted first. A physical line number may differ after a multiline description.

## Find missing products after a successful check

A `Published` value of `-1` or `0` means the item was withheld. A public item with `hidden`, `catalog` or `search` visibility is skipped too. Check why before changing visibility. A hidden product may be confidential. A visible product with `In stock?` set to `0` remains listed but cannot be ordered.

If no rows were skipped, check the selected `catalogue` in `baskrel.toml`. A dry run leaves it alone. Stop and restart the correct project after selecting the import. Clear the browser’s search and category filters.

## Handle a previous import

A different file at `local/products.csv` blocks replacement even after switching to the demo. Preserve it. Use `baskrel new trial-two --import /absolute/path/to/new.csv` in a fresh parent directory. Compare both shops one at a time. Never overwrite the original file to bypass this check. [Saved orders](../storage.md) follow the exact file contents.
