# Storefront CLI and HTTP

The `baskrel` command belongs to [Baskrel Storefront](https://github.com/baskrel/baskrel-storefront). The [Podman and Docker instructions](../how-to/storefront/start.md) run the same shop without a host CLI. The standalone image serves the sample in memory. Compose uses the project settings and a PostgreSQL volume. A store built directly on Core defines its own routes.

## Reviewed version

This reference covers [Storefront `14d0cdca`](https://github.com/baskrel/baskrel-storefront/tree/14d0cdca3d2410244bca402a3636b121f2af8047). See its [agent guide](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/AGENTS.md), [project generator](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/cli/src/project.rs), [Compose service](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/compose.yaml) and [stock connector](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/mcp/README.md). Generated shops receive [their own instructions](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/cli/shop-AGENTS.md).

The setup guide installs the current CLI. To reproduce this version, use a separate installation directory.

```sh
cargo +stable install --locked --root ./reviewed-cli --git https://github.com/baskrel/baskrel-storefront.git --rev 14d0cdca3d2410244bca402a3636b121f2af8047 baskrel
./reviewed-cli/bin/baskrel --help
```

## Project commands

Run `baskrel new` from the parent directory. All other commands require a project root containing regular files named `Cargo.toml` and `baskrel.toml`.

| Command | Effect |
| --- | --- |
| `baskrel new NAME` | Creates and verifies a new Git project with an empty catalogue. An existing directory is refused. |
| `baskrel new NAME --demo` | Starts with 18 pickup items from the bundled WooCommerce sample. |
| `baskrel new NAME --import PATH` | Validates and copies a local product CSV into the new shop. |
| `baskrel doctor` | Reports tools, catalogue, storage and the result of a disposable checkout check when stock permits. |
| `baskrel check --core DIR REVISION` | Runs the [store check](../how-to/development/store-check.md) from a trusted Core checkout, comparing the shop’s pinned Core revision with the candidate using synthetic stores. |
| `baskrel dev` | Serves the project on loopback until stopped. Restart after changing Rust code, configuration or catalogue selection. |
| `baskrel import woocommerce PATH --dry-run` | Reports the import result without changing the selected catalogue or stock. |
| `baskrel import woocommerce PATH` | Selects a validated copy at `local/products.csv`. A different existing file is preserved and the import fails. |
| `baskrel import demo` | Selects the bundled sample and preserves previous files and order history. |

`NAME` starts with an ASCII letter or digit. Later characters may also be hyphens or underscores. The `new` options `--empty` (default), `--demo` and `--import PATH` are mutually exclusive. Each works with `--headless`, which omits the browser pages.

The `check` command forwards the Core script’s output and exit code. Pass extra cases with `--cases DIR` and accepted changes with `--expected FILE`.

The global flag `--non-interactive` suppresses prompts. `--json` also enables that mode and writes machine-readable results to stdout except for `check`, which preserves the script output. A CLI error returns a failing exit status with `ok: false` and an `error` message in JSON mode. The dev server keeps running after reporting readiness.

## Read-only endpoints

The base URL is `http://127.0.0.1:4317`. A different `Host` or mismatched `Origin` returns HTTP 403. Both routes are available in headless and browser modes.

| Request | Response |
| --- | --- |
| `GET /products.json` | Array of stock objects, one per item. An empty catalogue returns `[]`. |
| `GET /stock?sku=woo-beanie` | One stock object. Missing `sku` returns 400. An unknown SKU returns 404. |

## Stock object

A fresh sample catalogue contains 18 items. This excerpt shows the beanie before checkout. The full response also includes `currency`, the shop’s three-letter currency code.

```json
{
  "sku": "woo-beanie",
  "product": "Beanie",
  "unit_price_cents": 1800,
  "on_hand": 3,
  "online": 2,
  "walk_ins": 1
}
```

`unit_price_cents` is an integer in cents. Here, `1800` means $18.00. The three counts are whole items. `on_hand` is the current count, `walk_ins` is the quantity held at the counter and `online` is the quantity offered for pickup. A product marked out of stock can have a positive count and zero online availability.

See the [route definitions](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/web.rs) and [stock calculation](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/src/shop.rs).
