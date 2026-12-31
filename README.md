# Baskrel Core

[![CI](https://github.com/baskrel/baskrel/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/baskrel/baskrel/actions/workflows/ci.yml)
[![Coverage](https://img.shields.io/endpoint?url=https://raw.githubusercontent.com/baskrel/baskrel/badges/coverage.json)](https://github.com/baskrel/baskrel/actions/workflows/ci.yml)
[![Latest release tag](https://img.shields.io/github/v/tag/baskrel/baskrel?sort=semver&label=release)](https://github.com/baskrel/baskrel/tags)
[![Minimum Rust version](https://img.shields.io/badge/rust-1.101%2B-orange)](Cargo.toml)
[![MIT license](https://img.shields.io/github/license/baskrel/baskrel)](LICENSE)
[![Documentation](https://github.com/baskrel/baskrel/actions/workflows/pages.yml/badge.svg?branch=main)](https://baskrel.github.io/baskrel/)

**Self-hosted Rust commerce. No `/wp-admin`. No passwords. Built for AI agents to customize, operate, and shop.**

> [baskrel.com](https://baskrel.com) · [Baskrel Storefront](https://github.com/baskrel/baskrel-storefront) · [Documentation](https://baskrel.github.io/baskrel/) · [Getting Started](docs/getting-started.md) · MIT License

Baskrel replaces WordPress plugin chains, `/wp-login.php` password risk, and PHP hook roulette with [MIT-licensed Rust crates](docs/pages/reference/crates.md) and optional PostgreSQL adapters. Choose the crates you need at build time, theme in plain HTML/CSS/SVG, and let your AI coding agent write custom rules verified by `cargo test`.

## Documentation

[Browse the documentation](https://baskrel.github.io/baskrel/) · [Rust API by workflow](https://baskrel.github.io/baskrel/reference/crates/) · [Read the Markdown](docs/pages/index.md)

- **Tutorials** · [Place a pickup order](https://baskrel.github.io/baskrel/tutorials/pickup/) · [Build a Rust app](https://baskrel.github.io/baskrel/tutorials/rust-app/) · [Quote a cart](https://baskrel.github.io/baskrel/tutorials/quote/)
- **Storefront guides** · [Move from WooCommerce](https://baskrel.github.io/baskrel/how-to/storefront/migrate/) · [Back up a local shop](https://baskrel.github.io/baskrel/how-to/backup/) · [Prepare for deployment](https://baskrel.github.io/baskrel/how-to/deployment/)
- **Core guides** · [Integrate the crates](https://baskrel.github.io/baskrel/how-to/integrate/) · [Reserve stock](https://baskrel.github.io/baskrel/how-to/products/reservations/) · [Prevent duplicate orders](https://baskrel.github.io/baskrel/how-to/selling/checkout/)
- **Reference** · [Storefront commands](https://baskrel.github.io/baskrel/reference/storefront/) · [CSV fields](https://baskrel.github.io/baskrel/reference/storefront/csv/) · [Cargo features](https://baskrel.github.io/baskrel/reference/features/)
- **Explanation** · [Stock across channels](https://baskrel.github.io/baskrel/explanation/stock/) · [Subtotal rounding](https://baskrel.github.io/baskrel/explanation/money/) · [Payment recovery](https://baskrel.github.io/baskrel/explanation/recovery/)

## Why WooCommerce developers switch

| Pain in WooCommerce | How Baskrel solves it | Where to inspect |
| --- | --- | --- |
| Heavy `/wp-admin` dashboard & screen training | No WordPress-style CRUD admin. Staff query stock, preview 80mm receipts, and propose actions over MCP. | [baskrel-mcp](crates/baskrel-mcp), [baskrel-template-mcp](crates/baskrel-template-mcp) |
| `/wp-login.php` brute force & shared REST keys | Zero password code in Core. Staff use passkeys only (WebAuthn) with transaction-bound confirmation. | [baskrel-passkeys](crates/baskrel-passkeys), [baskrel-access](crates/baskrel-access) |
| `woocommerce_product_get_price` hook priority roulette | Pinned crates in `Cargo.toml` and unit-tested Rust rules verified before deploy. | [Cargo.toml](Cargo.toml), [baskrel-pricing](crates/baskrel-pricing) |
| Floating-point & tax rounding drift across plugins | Scaled-integer money, weight, and tax arithmetic built into Core. | [baskrel-values](crates/baskrel-values), [baskrel-tax](crates/baskrel-tax) |
| Split POS / ERP stock hooks & partial failures | One PostgreSQL transaction contract enforcing channel blocks and all-or-none rollback. | [baskrel-inventory-postgres](crates/baskrel-inventory-postgres) |
| Rigid PHP theme hierarchy | Live-reload `templates/catalogue.html`, `assets/shop.css`, and SVG—or `--headless`. | [Baskrel Storefront](https://github.com/baskrel/baskrel-storefront) |

## Try a local store

[Run the WooCommerce demo with Podman or Docker](docs/getting-started.md#try-the-woocommerce-demo-with-podman-or-docker) or [keep a shop with Compose](docs/getting-started.md#keep-a-local-shop-with-compose). Both build locally without a host Rust installation.

### Use the native CLI

With Git and [stable Rust](https://rustup.rs/), [create an empty shop](docs/pages/how-to/storefront/start.md#check-your-tools-for-native-development).

```sh
cargo +stable install --locked --git https://github.com/baskrel/baskrel-storefront.git baskrel
baskrel new my-store
cd my-store
baskrel dev
```

Add `--demo` to `baskrel new my-store` to [place a sample pickup order](docs/pages/tutorials/pickup.md), or [preview a WooCommerce CSV](docs/pages/tutorials/import.md) before importing your products. Existing projects keep their selected catalogue.

For an agent-led setup, follow the [local verification steps](docs/getting-started.md#create-a-local-storefront-with-your-coding-agent), including an optional read-only stock check.

## Four pillars

### 1. No `/wp-admin` — pure MCP store operations

Connect a pre-registered confidential client using S256 PKCE and [stateless MCP 2026-07-28](crates/baskrel-mcp-http/README.md). Staff use one assigned profile to check stock, inspect orders, review shipping changes and run reports. The store chooses which [tools](docs/pages/reference/operations/staff-tools.md) to register.

An owner can set each configurable action to Routine, Ask in a compatible client, or Passkey on the trusted store site. Refunds always need a separate passkey. See [connect staff tools](docs/pages/how-to/operations/staff-mcp.md), the [approval decision](docs/decisions/0013-staff-mcp-policy.md) and the [PostgreSQL example](crates/baskrel-staff-postgres/examples/staff.rs). The Storefront stock demo and read-only documentation guide are separate connections.

### 2. Post-password auth — WebAuthn passkeys only for staff

Baskrel Core ships zero password code. [`baskrel-passkeys`](crates/baskrel-passkeys/README.md) enforces account-first WebAuthn with required user verification on a canonical HTTPS origin for staff, while your store application owns customer identity. A login assertion cannot approve a refund or directory change: [`baskrel-access`](crates/baskrel-access) ([Decision 007](docs/decisions/0007-staff-access.md)) binds each confirmation to the exact `Operation` value (including your store's order ID, amount, currency, and locked revision), and [`baskrel-passkeys-postgres`](crates/baskrel-passkeys-postgres/README.md) keeps ceremonies single-use across workers ([Decision 009](docs/decisions/0009-durable-passkeys.md)).

### 3. Built for AI coding agents to customize

You do not need to write Rust by hand to style or extend a store. Edit `templates/catalogue.html` or `assets/shop.css` with live reload (cart preserved), and let Claude Code, Cursor, or Codex use `AGENTS.md` and `baskrel doctor --json --non-interactive` to write custom pricing, compatibility, or fulfillment rules against Core's typed crates. Every rule compiles and runs under `cargo test` before release.

### 4. Built for AI shopping agents — safely

Expose read-only product search, compatibility checks, and deterministic quotes over MCP so a buyer's assistant can assemble a bundle without hallucinating totals. For private account or B2B company terms, [`baskrel-oauth`](crates/baskrel-oauth/README.md) and [`baskrel-customer-postgres`](crates/baskrel-customer-postgres) issue 15-minute, S256 PKCE grants with no refresh tokens and instant row-locked revocation ([Decision 011](docs/decisions/0011-customer-delegation.md)). Checkout hands off to a short-lived browser link so payment details never enter the chat.

## Run a stock decision without a database

Install Git and [rustup](https://rustup.rs/). Clone the repository, or skip the first two lines if you are already in the workspace root.

```sh
git clone https://github.com/baskrel/baskrel.git
cd baskrel
rustup toolchain install stable --profile minimal
cargo +stable run --locked -p baskrel-catalog --example channel_availability
```

A shop keeps its last travel mug for walk-ins. With one mug left, the online offer shows `OutOfStock` and the register shows `InStock`. Sell it and both channels show `OutOfStock`. Restock two and both show `InStock`. The [example](crates/baskrel-catalog/examples/channel_availability.rs) keeps the original observation and staff explanation separate from the shopper's answer.

**[Build a small application](docs/getting-started.md)** · [Explore example workflows](docs/guide/public/overview.md) · [Run the checks](#verify-changes) · [Contribute](CONTRIBUTING.md)

## Choose components

| Store workflow | Where to start | What the store supplies |
| --- | --- | --- |
| Product display | [Catalogue](crates/baskrel-catalog), [catalogue PostgreSQL](crates/baskrel-catalog-postgres), [search](crates/baskrel-search), [search PostgreSQL](crates/baskrel-search-postgres), [media store](crates/baskrel-media-store), [observation freshness](crates/baskrel-decision) | Imports, visibility, media storage, search dictionaries, optional search extensions and stock ownership |
| Public page metadata | [Storefront SEO](crates/baskrel-seo), [SEO PostgreSQL](crates/baskrel-seo-postgres) | Stable URLs, approved copy, guest prices, structured data, redirects, editorial overrides, site settings, visibility and optional specialist MCP tools |
| Quotes | [Values](crates/baskrel-values), [pricing](crates/baskrel-pricing), [coupons](crates/baskrel-coupons), [coupons PostgreSQL](crates/baskrel-coupons-postgres), [tax](crates/baskrel-tax), [shipping](crates/baskrel-shipping), [shipping PostgreSQL](crates/baskrel-shipping-postgres), [cart](crates/baskrel-cart) | Eligible offers, zones, taxes, shipping and promotions |
| Order acceptance and corrections | [Inventory](crates/baskrel-inventory), [orders](crates/baskrel-orders), [PostgreSQL adapters](docs/decisions/0002-postgres.md) | Transaction boundaries, payment provider and reconciliation |
| Point of sale | [Point of sale](crates/baskrel-pos), [POS PostgreSQL](crates/baskrel-pos-postgres) | Devices, staff shifts, tender catalogs, coupon/gift-card adapters, and Z-close archival/reconciliation |
| Customer and staff access | [Company membership](crates/baskrel-companies), [companies PostgreSQL](crates/baskrel-companies-postgres), [customer accounts PostgreSQL](crates/baskrel-customer-accounts-postgres), [passkeys](crates/baskrel-passkeys), [oauth](crates/baskrel-oauth), [MCP](crates/baskrel-mcp) | Identity verification, grants, tools and browser flows |
| Forms, marketing and feeds | [Forms](crates/baskrel-forms), [forms PostgreSQL](crates/baskrel-forms-postgres), [marketing](crates/baskrel-marketing), [marketing PostgreSQL](crates/baskrel-marketing-postgres), [feeds & analytics](crates/baskrel-feeds), [rate limiting](crates/baskrel-rate-limit) | Abuse guards, consent capture, mail/coupon adapters, feed targets, client IP extraction and lifecycle schedules |
| Storefront content | [Template MCP](crates/baskrel-template-mcp), [templates PostgreSQL](crates/baskrel-templates-postgres) | Safe preview hosts, page block slots, notice schedules and authorization |
| Documents and reporting | [Invoices](crates/baskrel-invoices), [receipts](crates/baskrel-receipts), [email](crates/baskrel-emails), [mail](crates/baskrel-mail), [mail outbox](crates/baskrel-mail-postgres), [reports](crates/baskrel-reports) | Templates, delivery, datasets and close procedures |

The [workspace manifest](Cargo.toml) and [lockfile](Cargo.lock) identify this source version. Registry publishing is disabled. For a Git dependency, use the repository you have reviewed, pin every selected crate to the same full revision and commit your application's lockfile. The [local path example](docs/getting-started.md) works without a remote or release tag. Before updating, read [Update Baskrel](docs/guide/public/update-baskrel.md).

## Honest scope

- **Included in Baskrel Core:** MIT-licensed domain and PostgreSQL crates, scaled-integer arithmetic, B2B company partitioning, WebAuthn staff passkeys, OAuth 2.0 + S256 PKCE (RFC 9700), PDF/thermal receipt renderers, and the stateless JSON subset of MCP 2026-07-28.
- **Supplied by your store application:** Trusted browser pages (passkey sign-in, profile switch, preview viewer, transaction approvals, customer OAuth consent), payment provider integration, shipping carrier rates, tax jurisdiction rules, TLS/hosting, and migration of custom plugins or order history.

## Verify changes

For catalogue work, run `cargo +stable test --locked -p baskrel-catalog --all-targets`. For [CI](.github/workflows/ci.yml) parity, install Python 3.9+, Bash and PostgreSQL 15+ server tools. Run as a non-root user. The database script uses a fresh cluster on a private Unix socket and removes it on exit. Make `initdb` and `pg_ctl` available on PATH or via `pg_config --bindir`.

```sh
rustup component add --toolchain stable clippy rustfmt
python3 -I -B scripts/test_check_release.py
python3 -I -B scripts/check-release.py --base origin/main
python3 -I -B tools/guide-mcp/test_guide.py
python3 -I -B tools/guide-mcp/guide.py --export-public > /dev/null
python3 -I -B tools/guide-mcp/guide.py --internal < /dev/null
cargo +stable fmt --all -- --check
cargo +stable clippy --workspace --all-targets --locked -- -D warnings
cargo +stable clippy --locked --lib -p baskrel-values -p baskrel-pricing -p baskrel-tax \
  -p baskrel-cart -p baskrel-coupons -p baskrel-orders -- -D clippy::float_arithmetic -D clippy::float_cmp
cargo +stable test --workspace --locked
cargo +stable test --locked -p baskrel-catalog --example channel_availability
cargo +stable test --locked -p baskrel-mcp --all-features
cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh --workspace --all-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features
```

Before upgrading a store, compare your current revision with the new one: `scripts/check-store.sh OLD NEW`. See the [store check](tools/store-check/README.md).

## License

Baskrel Core is available under the [MIT License](https://github.com/baskrel/baskrel/blob/main/LICENSE). Dependencies retain their own licenses.
