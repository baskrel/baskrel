# Baskrel Core

Rust libraries for building a store with its own buying rules. Choose the crates you need at build time. Start with a stock decision, add a quote, then persist reservations and orders when you have concurrent buyers.

## Try a Rust replacement for your WooCommerce storefront

Give your coding agent the [setup instructions](https://github.com/baskrel/baskrel-storefront/blob/main/AGENTS.md) or run the commands below with Git and [stable Rust via rustup](https://rustup.rs/). Install the CLI once, then create a project outside this workspace.

```sh
cargo +stable install --locked --git https://github.com/baskrel/baskrel-storefront.git baskrel
baskrel new my-store
cd my-store
baskrel doctor --json
baskrel dev
```

Wait for your server to print its URL. A fresh [Baskrel Storefront](https://github.com/baskrel/baskrel-storefront) imports 18 pickup items from the official WooCommerce sample CSV, including seven variations. Expect three beanies on hand, two online and one held for walk-ins. [Verify live stock and try the read-only MCP tool](docs/getting-started.md#create-a-local-storefront-with-your-coding-agent). No store credentials or payment account are required.

Edit `templates/catalogue.html` or `assets/shop.css` in the generated project to see changes in the browser. Change the pickup rules in `src/shop.rs` and restart the server to try them.

Core includes optional PostgreSQL adapters and tools for exposing specific operations to an AI assistant. For a live store, your application supplies the product data, business policies, storefront and payment provider.

## Run your first stock decision

Install Git and [rustup](https://rustup.rs/). Clone the repository, or skip the first two lines if you’re already in the workspace root. Allow access to crates.io on the first run. You need no database, store account or AI subscription.

```sh
git clone https://github.com/baskrel/baskrel.git
cd baskrel
rustup toolchain install stable --profile minimal
cargo +stable run --locked -p baskrel-catalog --example channel_availability
```

A shop keeps its last travel mug for walk-ins. With one mug left, the online offer shows `OutOfStock` and the register shows `InStock`. Sell it and both channels show `OutOfStock`. Restock two and both show `InStock`.

The [example](crates/baskrel-catalog/examples/channel_availability.rs) keeps the original observation and a staff explanation separate from the shopper’s answer. This display rule reserves nothing. Recheck and reserve physical stock when accepting an order.

**[Build a small application](docs/getting-started.md)** · [Explore example workflows](docs/guide/public/overview.md) · [Run the checks](#verify-changes) · [Contribute](CONTRIBUTING.md)

## Choose components

| Store workflow | Where to start | What the store supplies |
| --- | --- | --- |
| Product display | [Catalogue](crates/baskrel-catalog), [observation freshness](crates/baskrel-decision) | Imports, visibility and stock ownership |
| Public page metadata | [Storefront SEO](crates/baskrel-seo) | Stable URLs, approved copy, guest prices and visibility |
| Quotes | [Values](crates/baskrel-values), [pricing](crates/baskrel-pricing), [tax](crates/baskrel-tax), [cart](crates/baskrel-cart) | Eligible offers, taxes, shipping and promotions |
| Order acceptance and corrections | [Inventory](crates/baskrel-inventory), [orders](crates/baskrel-orders), [PostgreSQL adapters](docs/decisions/0002-postgres.md) | Transaction boundaries, payment provider and reconciliation |
| Customer and staff access | [Company membership](crates/baskrel-companies), [passkeys](crates/baskrel-passkeys), [MCP](crates/baskrel-mcp) | Identity verification, grants, tools and browser flows |
| Documents and reporting | [Invoices](crates/baskrel-invoices), [receipts](crates/baskrel-receipts), [email](crates/baskrel-emails), [reports](crates/baskrel-reports) | Templates, delivery, datasets and close procedures |

The [workspace manifest](Cargo.toml) and [lockfile](Cargo.lock) identify this source version. Registry publishing is disabled. For a Git dependency, use the repository you have reviewed, pin every selected crate to the same full revision and commit your application’s lockfile. The [local path example](docs/getting-started.md) works without a remote or release tag.

## Where AI fits

A staff member needs a compatible AI subscription, the store’s MCP connector and a staff profile. Check custom connector support and allowed actions for your plan, region and workspace with [Claude](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp), [ChatGPT](https://help.openai.com/en/articles/12584461-connecting-custom-mcp-servers-in-chatgpt) or [Gemini Enterprise](https://docs.cloud.google.com/gemini-enterprise/client/enterprise/admin/custom-mcp-server).

Start with a read-only question such as “Why is the last mug unavailable online?” Verify identity and permissions at the store for each call. See [staff integration](docs/decisions/0008-staff-integration.md) before exposing changes. The separate [guide server](tools/guide-mcp/README.md) only searches documentation.

## Verify changes

For catalogue work, run `cargo +stable test --locked -p baskrel-catalog --all-targets`. For [CI](.github/workflows/ci.yml) parity, install Python 3.9+, Bash and PostgreSQL 15+ server tools. Run as a non-root user. The database script uses a fresh cluster on a private Unix socket and removes it on exit. Make `initdb` and `pg_ctl` available on PATH or via `pg_config --bindir`.

```sh
rustup component add --toolchain stable clippy rustfmt
python3 -I -B tools/guide-mcp/test_guide.py
python3 -I -B tools/guide-mcp/guide.py --export-public > /dev/null
python3 -I -B tools/guide-mcp/guide.py --internal < /dev/null
cargo +stable fmt --all -- --check
cargo +stable clippy --workspace --all-targets --locked -- -D warnings
cargo +stable test --workspace --locked
cargo +stable test --locked -p baskrel-catalog --example channel_availability
cargo +stable test --locked -p baskrel-mcp --all-features
cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh --workspace --all-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features
```

## License

Baskrel Core is available under the [MIT License](https://github.com/baskrel/baskrel/blob/main/LICENSE). Dependencies retain their own licenses.
