# From a checkout to a store application

## Try the WooCommerce demo with Podman or Docker

Start in a fresh directory or skip the clone if you already have a Storefront checkout. The first build downloads Rust and the dependencies inside the container. You only need Git and your container engine on the host.

```sh
git clone https://github.com/baskrel/baskrel-storefront.git
cd baskrel-storefront
```

Choose one engine. With **Podman** run

```sh
podman build -t baskrel-storefront .
podman run --rm -p 127.0.0.1:4317:4317 baskrel-storefront
```

With **Docker** run

```sh
docker build -t baskrel-storefront .
docker run --rm -p 127.0.0.1:4317:4317 baskrel-storefront
```

Wait for the preview to start, then open [the shop](http://127.0.0.1:4317/). [Try ordering a beanie](pages/tutorials/pickup.md#check-the-starting-stock) from the 18 sample items. The standalone image always serves its embedded demo, even when built from an empty project. No payment is taken. Ctrl+C stops the demo and discards its orders and stock changes.

## Keep a local shop with Compose

For live theme edits and persistent orders, use [the Compose setup guide](pages/how-to/storefront/start.md#keep-a-local-shop-with-compose). It covers Podman and Docker, choosing a catalogue in `baskrel.toml` and restarting safely. Compose uses its own PostgreSQL volume. A native preview opens separate storage.

## Create a local storefront with your coding agent

Give your agent the [Baskrel Storefront instructions](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/AGENTS.md). Start in a fresh directory outside Core with Git and [stable Rust via rustup](https://rustup.rs/). Review the source and get permission before installing the CLI. Skip the first command if it is already installed. Inside an existing store, start with `baskrel doctor --json`.

```sh
cargo +stable install --locked --git https://github.com/baskrel/baskrel-storefront.git baskrel
baskrel new my-store --demo
cd my-store
baskrel doctor --json
baskrel dev
```

Use `baskrel new my-store` without `--demo` for an empty shop. Expect `products=0` and `checkout=no_stock`. To start from an export, use `baskrel new my-store --import /path/to/products.csv`. Existing projects keep their selected catalogue.

`baskrel new` creates a Git repository with an editable Rust storefront, cart and pickup checkout. `baskrel doctor` checks the source catalogue and exercises checkout on a disposable copy when stock is available. For a fresh demo, expect `products=18` and `checkout=passed`. For automation use `--json` and `--non-interactive` on each Baskrel command and check exit codes. Keep `baskrel dev` running in a separate terminal.

Wait for your process to report its URL. If port 4317 is busy, stop setup without contacting the other service. Check the live demo from a second terminal. For your own catalogue, substitute an available SKU. An empty shop returns `[]` from `/products.json` and has no SKU to check.

```sh
curl --fail --silent --show-error http://127.0.0.1:4317/products.json
curl --fail --silent --show-error 'http://127.0.0.1:4317/stock?sku=woo-beanie'
```

The [official sample](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/fixtures/README.md) has 25 rows. A fresh demo catalogue has **18 pickup items** including seven variations. Two parent rows supply categories and five other rows are excluded. The sample has no counts or currency, so the demo assigns three units per SKU and interprets prices as CAD and displays them with a $ prefix. For `woo-beanie`, expect `on_hand=3`, `online=2` and `walk_ins=1`. Report the URL, project folder, storage mode, count, stock and any skipped checks. Preserve existing stores and report their actual values.

### Check the optional read-only MCP tool

In a second terminal at the generated storefront root, use Node.js 22+ and npm. No model or client registration is needed.

```sh
cd mcp
npm ci --ignore-scripts --no-audit --no-fund
node check.mjs
node check.mjs woo-tshirt
```

Compare `get_stock` with the HTTP response for each SKU. The default is `woo-beanie`. A fresh `woo-tshirt` has three units, all online. If Node.js or npm is unavailable, report the HTTP results and mark MCP as unverified.

If asked to test checkout, add one beanie, choose a pickup window and confirm a demo order. Repeat the first check. Two units remain, one online and one for walk-ins. See the [connector guide](https://github.com/baskrel/baskrel-storefront/blob/14d0cdca3d2410244bca402a3636b121f2af8047/mcp/README.md) before registering any client. [Authenticated staff tools](../crates/baskrel-mcp/README.md) require a separate integration.

Ctrl+C stops the server. On Unix with PostgreSQL server tools available together, the private local database restores stock and order numbers for the same CSV on restart. New projects without those tools run in memory and reset on restart. Carts and browser sessions end in either mode. For a disposable sample, stop your preview and run `cargo +stable run --locked -- import-demo` from the project root.

### Try a local WooCommerce export

Run `baskrel import woocommerce PATH --dry-run --json` from the project root and review skipped rows or errors. Try `tests/legacy.csv` as a simple example. Custom files need visible, published simple products with unique SKUs, a single flat category, whole stock counts and regular CAD prices without a currency symbol. Only the exact official sample receives variation handling, sale prices and simulated counts. Keep merchant exports out of Git. To select a validated copy, omit `--dry-run` and restart the dev server. `baskrel import demo` selects the original sample again and preserves saved history.

## Make a stock decision in your own Rust project

Start at the root of a Baskrel Core checkout with [stable Rust installed through rustup](https://rustup.rs/). The commands below use a POSIX shell and a new temporary directory. Cargo reads the catalogue library directly from the checkout. You can use the same path dependency in an existing application.

```sh
core="$PWD"
demo="$(mktemp -d)"
cargo +stable new --vcs none "$demo/mug-shop"
cd "$demo/mug-shop"
cargo +stable add --path "$core/crates/baskrel-catalog"
```

Replace the generated `src/main.rs` with this program.

```rust
use baskrel_catalog::{Availability, StockStatus};

fn main() {
    let offer = Availability {
        stock: StockStatus::InStock,
        restriction: Some("last unit kept for walk-ins"),
    };
    assert_eq!(offer.stock, StockStatus::InStock);
    assert_eq!(offer.effective_status(), StockStatus::OutOfStock);
    println!("Online availability — {:?}", offer.effective_status());
}
```

Run `cargo +stable run --locked`. You should see `Online availability — OutOfStock`. To model a restock, change the restriction to `None::<&str>` and the second assertion to expect `StockStatus::InStock`. The source observation stays unchanged.

Return to the workspace with `cd "$core"`. Run `cargo +stable test --locked -p baskrel-catalog --all-targets` to see how stock restrictions, gallery edits and recommendations behave. If Cargo cannot resolve a workspace dependency on the first run, check access to the crates.io index, even when the selected crate has no external dependencies.

## Generate a document with synthetic data

The [invoice example](../crates/baskrel-invoices/examples/invoice.rs) renders a PDF to standard output. Run this from the Core root. Open the resulting file locally and check the two items, the credit and the $18.00 total.

```sh
invoice_dir="$(mktemp -d)"
cargo +stable run --locked -p baskrel-invoices --example invoice > "$invoice_dir/invoice.pdf"
echo "$invoice_dir/invoice.pdf"
```

The invoice renderer uses CAD cents. Check [units and rounding](decisions/0001-scaled-integers.md) before connecting a price source. For an executable example of tax on a fractional amount, run `cargo +stable test --locked -p baskrel-tax --test measured`.

## Decide what to connect next

1. **Read stock.** Map your stock feed to a current observation. Return the effective status to shoppers. Keep staff explanations behind your authorization checks.
2. **Quote.** Choose the selling unit, quantity, offer and destination. Calculate discounts and taxes from the same inputs. An expired quote needs a fresh calculation.
3. **Reserve.** Recheck stock and terms under lock. If two buyers request the last unit, only one can reserve it. Follow the [PostgreSQL decision](decisions/0002-postgres.md). With the [server tools installed](../README.md#verify-changes), run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-inventory-postgres` against a disposable database.
4. **Take payment.** Persist the attempt before sending it to the provider. If the connection drops, reconcile the original attempt before retrying. See [payment recovery](decisions/0003-payment-recovery.md) and [refund recovery](decisions/0004-refund-recovery.md).
5. **Expose a staff tool.** Start with a read-only stock lookup. Authenticate the staff member, check the selected profile on every call and test denied access. Follow the [MCP store contract](../crates/baskrel-mcp/README.md). A staff session, an MCP client and store-specific tools are separate from the [documentation server](../tools/guide-mcp/README.md).
