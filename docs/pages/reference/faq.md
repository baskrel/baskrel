# Frequently asked questions

Short answers about what Baskrel does today. "Starter" means a [Storefront project](../how-to/storefront/start.md). "Core" means the Rust libraries your application builds on.

## The project

### What does Baskrel cost?

Core is [MIT licensed](https://github.com/baskrel/baskrel/blob/main/LICENSE). Hosting, a payment provider, mail delivery and your AI assistant are separate services with their own prices.

### Is it a hosted service?

No. You run it yourself. The starter runs on your own computer.

### Is there an admin dashboard?

No. Staff work through an AI assistant over the Model Context Protocol (MCP), using tools your application registers. You can also build your own screens. See [staff tools](../how-to/operations/staff-mcp.md).

### Do I need an AI subscription?

No, not for the shop or the libraries. You need an MCP client only to work by conversation.

### Can I install the crates from crates.io?

No. Registry publishing is disabled. [Pin a Git revision](../how-to/integrate.md).

### Where do I get help?

See [get help and report a problem](../how-to/help.md).

## The starter shop

### Can it take real orders?

No. It is a local preview. Checkout takes no payment and no real pickup happens. See [the five steps to a real shop](../how-to/storefront/launch.md).

### Which currency does it use?

CAD. The importer reads prices as CAD and does not convert them.

### Do I need PostgreSQL?

No. Without PostgreSQL server tools a new shop runs in memory and orders reset on restart. With them, orders persist. See [local storage](../how-to/storage.md).

### Does it need JavaScript in the browser?

No. Live reload during development uses a script. Shopping and checkout do not.

### Is it available in other languages?

Not as a setting. The pages are written in English. You can edit the text in `templates/`, but some messages live in Rust source and there is no translation or right-to-left support. Core's PDF invoices also refuse characters outside the Western European set with `UnsupportedCharacter`.

## Moving a shop

### Can I import my WooCommerce products?

Simple, published, visible products with one category, yes. Variable products, sale prices and several categories are rejected in your own files. See the [CSV rules](storefront/csv.md).

### Why does the sample import variations when my file cannot?

The importer has a special path for the bundled sample alone. A file that differs by one byte follows the normal rules.

### Can I bring orders, customers or reviews?

No. The starter imports products only. Keep the old shop's records. Baskrel has no product reviews.

### Can I import from Shopify, Wix or Etsy?

Not directly. You can [rewrite an export into the supported columns](../how-to/storefront/migrate.md#move-from-shopify-wix-or-etsy).

### Can I add products by importing a second file?

Not into the same shop. The starter keeps the first imported copy and refuses a different one. Create a new project for the new file. Its order history starts fresh.

## Selling with Core

### Which payment providers are supported?

Core has a gateway interface and a [Moneris adapter for Canada](../how-to/selling/moneris.md). It has no Stripe or PayPal adapter.

### Where do card details go?

The starter never asks for them. With the Moneris adapter, the card fields sit in Moneris's hosted frame and your shop receives a temporary token. Your payment provider and adviser decide what card security rules apply to you.

### Does it calculate tax and shipping for my country?

Core calculates with the rates and zones you supply. It does not look up tax rules or carrier prices.

### Can I sell variations, bundles or gift cards?

Core has [variants](../how-to/products/variants.md), [bundles](../how-to/products/bundles.md) and [gift cards](../how-to/selling/gift-cards.md). The starter does not use them.

For a feature-by-feature list, see [WooCommerce features in Baskrel](woocommerce.md).
