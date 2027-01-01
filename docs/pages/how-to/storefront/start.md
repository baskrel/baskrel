# Choose a starter and run it locally

- **Try the shop.** [Run a disposable demo](#try-the-woocommerce-demo-with-podman-or-docker) with the WooCommerce sample and [place a pickup order](../../tutorials/pickup.md#check-the-starting-stock).
- **Keep a project.** Choose [Compose](#keep-a-local-shop-with-compose) for a container with persistent storage or [native Rust](#check-your-tools-for-native-development) to create a new shop with the CLI. New CLI shops start empty unless you select a catalogue.
- **Plan a real shop.** [Go from demo to a real shop in five steps](launch.md). The starter is a local preview and takes no payment.
- **Build with Core.** [Add Core to an existing Rust store](../integrate.md) or [build a small app that pauses backorders](../../tutorials/rust-app.md). You can skip the Storefront setup.

## Plan a personal history test

The reviewed starter has no account history. For the [upcoming account preview](../../reference/storefront/routes.md#upcoming-account-preview), prepare an isolated PostgreSQL shop with a product in stock for pickup. Use fictional data only. Follow the setup instructions in the matching Storefront README, not the guest demo commands below.

Use the printed origin. In two separate browsers, register different shoppers using the local test inbox and place a pickup order as each. Check **My account → Orders**. Each buyer should see only their own [personal purchases](../operations/accounts.md#show-personal-purchase-history), even after restarting and signing back in. Check that a guest can still buy without signing in.

## Ask your assistant

Once a sample shop is running, this needs the [read-only stock connector](stock-agent.md).

```text
Check the stock for woo-beanie. How many can a shopper order online, and how many are held for walk-ins?
```

## Try the WooCommerce demo with Podman or Docker

You need Git and a running container engine. The first build downloads Rust and dependencies inside the container. From a fresh directory, clone Storefront. Skip this step if you already have a checkout.

```sh
git clone https://github.com/baskrel/baskrel-storefront.git
cd baskrel-storefront
```

Choose one engine.

**Podman**

```sh
podman build -t baskrel-storefront .
podman run --rm -p 127.0.0.1:4317:4317 baskrel-storefront
```

**Docker**

```sh
docker build -t baskrel-storefront .
docker run --rm -p 127.0.0.1:4317:4317 baskrel-storefront
```

Wait for your process to print the address, then open [the shop](http://127.0.0.1:4317/). You can [order a beanie](../../tutorials/pickup.md#check-the-starting-stock) from the 18 sample items without payment. Ctrl+C stops the demo and discards its orders and stock changes.

## Keep a local shop with Compose

Start in a generated store or the Storefront clone above. Compose reads `baskrel.toml`. A new CLI store starts empty. The clone selects the demo, so set `catalogue = "empty"` there to start from scratch. Stop any running preview first.

Run `mkdir -p local`. To use a [supported WooCommerce export](../../reference/storefront/csv.md) without installing the CLI, put a private copy at `local/products.csv` and set `catalogue = "local/products.csv"` in `baskrel.toml`. Preserve any existing file. Only the selected catalogue supplies products.

Choose one command. Podman needs a Compose provider such as `podman-compose`.

| Engine | Start | Stop and keep orders |
| --- | --- | --- |
| Podman | `podman compose up --build` | `podman compose down` |
| Docker | `docker compose up --build` | `docker compose down` |

Open [the local shop](http://127.0.0.1:4317/) once it starts. Edit `templates/` and `assets/` on the host for live updates. After changing the catalogue or settings, run the stop command and start again.

Compose keeps PostgreSQL in a project volume separate from native `local/pgdata`. Keep the same project name across restarts. Removing the volume with `down -v` deletes the saved orders and stock changes. This setup is for local development.

## Check your tools for native development

The native CLI requires Git and stable Rust installed through [rustup](https://rustup.rs/). The first build downloads public dependencies. Run these commands in a terminal to check your tools and install the Storefront CLI. Installation leaves existing projects unchanged.

```sh
git --version
rustup toolchain install stable --profile minimal
cargo +stable --version
cargo +stable install --locked --git https://github.com/baskrel/baskrel-storefront.git baskrel
baskrel --version
```

To keep orders across native restarts, install matching PostgreSQL client and server tools together on Unix before creating the project. The preview then starts its own local database without using an existing server. Without those tools, a fresh native shop runs in memory. Only the optional [stock connector](stock-agent.md) needs Node.js and npm.

## Pick one starting point

Run one command from a directory where the new folder does not exist. Existing projects keep their selected catalogue.

| Goal | Command | Initial check |
| --- | --- | --- |
| Explore sample data | `baskrel new demo-shop --demo` | 18 pickup items, including variations. |
| Prepare your own shop | `baskrel new empty-shop` | Zero products. A checkout probe of `no_stock` is expected. |
| Start with an export | `baskrel new my-shop --import /absolute/path/to/products.csv` | Reconcile the imported products with [the source](migrate.md). |
| Build a read-only local client | `baskrel new api-shop --headless` | An empty list at `/products.json` after starting the server. See [headless mode](headless.md). |

Use a single folder name such as `north-shop`. Inside an existing project skip creation.

## Verify before editing

Enter your chosen directory, for example `cd demo-shop`. Run `baskrel doctor --json`. Check for a successful exit, the selected `database`, product count and checkout result. A successful probe uses a disposable cart. Your live stock stays unchanged.

Run `baskrel dev`. Wait for its printed address, then visit that exact address. Keep the terminal open. If startup fails, [diagnose the first error](../startup.md). For a fresh demo, [place a pickup order](../../tutorials/pickup.md#check-the-starting-stock). For an empty project, [select a catalogue](../import.md).

## Work without an installed CLI

From a fresh parent directory, clone the starter once. In an existing checkout, start with the verification command.

```sh
git clone https://github.com/baskrel/baskrel-storefront.git
cd baskrel-storefront
cargo +stable run --locked -- verify
cargo +stable run --locked -- dev
```

For a throwaway run with embedded sample assets, stop the server and use `cargo +stable run --locked -- import-demo`. The process discards orders at exit. Switch back to `dev` for live theme edits.
