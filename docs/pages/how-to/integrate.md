# Integrate Core into a Rust store

Use this guide to add catalogue availability to an existing Rust application. If you have no application yet, start with [your first Rust app](../tutorials/rust-app.md). If the store already pins Core, use that same revision or [upgrade the existing dependencies together](upgrade.md).

## Pin the catalogue crate

Pick the smallest set of [crates for your workflow](../reference/crates.md). Product display can use `baskrel-catalog` on its own, even if another system manages stock.

For example, the following dependency uses the commit for [v0.44.0](https://github.com/baskrel/baskrel/tree/v0.44.0), which requires Rust 1.101 or newer. Add the line under your store’s existing `[dependencies]` heading in `Cargo.toml`.

```toml
baskrel-catalog = { git = "https://github.com/baskrel/baskrel.git", rev = "6d394cfef7931199990e864eaaa8e14f0d8ed193" }
```

From the store directory, resolve the dependency and check which packages use it.

```sh
cargo +stable check
cargo +stable tree --locked -i baskrel-catalog
```

Expect the tree to show the store depending on `baskrel-catalog` from the selected Git revision. If Cargo reports multiple versions, check workspace dependencies and the lockfile for mixed revisions or paths.

## Connect the product response

Map your inventory source to a `StockStatus`. Derive any channel restriction from trusted store policy. For example, this function takes a store decision to limit an item to pickup and applies it to the delivery offer.

```rust
use baskrel_catalog::{Availability, StockStatus};

pub fn delivery_status(observed: StockStatus, pickup_only: bool) -> StockStatus {
    Availability {
        stock: observed,
        restriction: pickup_only.then_some("pickup only"),
    }
    .effective_status()
}
```

Return the resulting status in the delivery listing. Keep the original observation and reason available to authorized staff. If the inventory lookup fails, withhold the offer until you can verify availability.

## Know what you still build

Core gives you Rust functions and database adapters. Your application supplies these.

| You need | What Baskrel has | You build |
| --- | --- | --- |
| Web pages and checkout | The starter Storefront demo | Your live pages |
| An HTTP API for other systems | Two [read-only routes](../reference/storefront.md#read-only-endpoints) in the starter, and [staff MCP](operations/staff-mcp.md) | Any other routes and their keys |
| Notices to other systems when an order changes | No webhooks | Your own queue and sender |
| Store address, currency and countries | [A place for each](operations/store-details.md), an editable store address and saved shipping settings | The currency choice and any settings screen |
| Timed jobs | Functions to call | [The timer](operations/scheduled-work.md) |

## Verify the store’s policy

Exercise the listing with an item in stock. Expect `OutOfStock` for pickup-only delivery and `InStock` when delivery is permitted. An unrestricted `OnBackorder` observation should remain `OnBackorder`. Check that the public response contains no staff reason.

Run the store tests and inspect the manifest and lockfile changes before committing both files.

```sh
cargo +stable test --locked
git diff -- Cargo.toml Cargo.lock
```

A catalogue decision reserves nothing. At checkout, check eligibility again and secure the quantity before accepting the order. See [stock by channel](../explanation/stock.md) and [transaction boundaries](../reference/transactions.md).
