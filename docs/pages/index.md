# Baskrel documentation

**Baskrel Storefront** gives you a local pickup shop with an optional sample catalogue, a cart and a checkout that takes no payment. **Baskrel Core** provides the Rust libraries to extend that shop or build your own.

[Start here](how-to/storefront/start.md) to choose Podman, Docker or native Rust, or browse the [Rust API by workflow](reference/crates.md).

If you run your shop through an assistant, copy a [ready-made prompt](reference/prompts.md). Coming from WooCommerce, [see what replaces each feature](reference/woocommerce.md).

## Tutorials

**Try the shop.** [Place your first pickup order](tutorials/pickup.md) and watch the online stock fall while one beanie stays available for walk-ins. Then [open a two-product shop from a CSV](tutorials/import.md).

**Try the Rust libraries.** [Compare stock across two sales channels](tutorials/stock-decision.md) and [build an app that pauses backorders](tutorials/rust-app.md). Then [take back a mug and refund it](tutorials/refund.md). These lessons run without a database.

## How-to guides

### Run a Storefront shop

- **Move from WooCommerce.** [See what replaces each feature](reference/woocommerce.md), then [plan the migration](how-to/storefront/migrate.md) and [preview and import your products](how-to/import.md). Orders and customer records stay in the old shop.
- **Check the preview.** [Fix a startup problem](how-to/startup.md), [find a missing product](how-to/storefront/find-product.md) or [resolve a cart error](how-to/storefront/cart.md).
- **Prepare for launch.** [Turn the demo into a real shop](how-to/storefront/launch.md), [edit the theme](how-to/theme.md), [test a local backup and restore](how-to/backup.md) and [review deployment requirements](how-to/deployment.md).

### Products and stock in Core

The Core guides below cover features you [integrate into your application](how-to/integrate.md). The starter shop runs without these extensions.

[Publish a product](how-to/products/publish.md), [preserve brands](how-to/discovery/brands.md) or [add search filters](how-to/products/search.md). To keep the shelf and the online shop in sync, [correct a stock count](how-to/products/counts.md) or [reserve units for an order](how-to/products/reservations.md). If a product looks wrong, [start from the symptom](how-to/products/troubleshoot.md).

### Selling with Core

- **Prices and delivery.** [Offer a coupon](how-to/selling/coupons.md), [change a tax rate](how-to/selling/tax.md) or [set shipping rates](how-to/selling/shipping-rates.md).
- **Checkout and payments.** [Prevent duplicate orders](how-to/selling/checkout.md), [recover a payment after a timeout](how-to/selling/payment-recovery.md) or [take a split payment at the counter](how-to/selling/pos.md).
- **When something goes wrong.** Start from the symptom for [orders and payments](how-to/selling/troubleshoot.md), [tax](how-to/selling/tax-troubleshoot.md), [shipping](how-to/selling/shipping-troubleshoot.md), [email](how-to/operations/mail-troubleshoot.md) or [the counter](how-to/selling/pos-troubleshoot.md).
- **After the sale.** [Track fulfilment](how-to/selling/fulfilment.md), [receive a return](how-to/selling/returns.md) or [refund part of an order](how-to/selling/refunds.md).

### Store operations with Core

- **Accounts and permissions.** [Approve customers](how-to/operations/accounts.md), [separate company and personal baskets](how-to/operations/companies.md) or [connect a staff assistant](how-to/operations/staff-mcp.md).
- **Daily operations.** [Issue an invoice](how-to/operations/invoices.md), [schedule marketing reminders](how-to/operations/marketing.md) or [build a sales report](how-to/operations/reports.md).
- **Maintenance.** [Run background work](how-to/operations/scheduled-work.md), [test PostgreSQL adapters](how-to/postgres.md) or [upgrade a store](how-to/upgrade.md).

## Reference

**Storefront** · [CLI commands](reference/storefront.md) · [WooCommerce CSV fields](reference/storefront/csv.md) · [HTTP routes](reference/storefront/routes.md) · [Template variables](reference/storefront/templates.md)

**Core** · [Cargo features](reference/features.md) · [Value types and scales](reference/values.md) · [Transaction contracts](reference/transactions.md) · [Runnable examples](reference/examples.md) · [PostgreSQL tables](reference/data.md) · [Questions and answers](reference/faq.md) · [Glossary](reference/glossary.md)

## Explanation

Start with how Baskrel handles [products and stock](explanation/products.md), [taxes](explanation/tax.md), [shipping](explanation/shipping.md), [payments](explanation/payments.md), [customer accounts](explanation/customers.md), [email](explanation/email.md), [reports](explanation/reports.md) and [security](explanation/security.md).

- [Why is a paid order still marked open?](explanation/order-status.md)
- [Why does a restart empty the cart but leave fewer mugs on the shelf?](explanation/storefront.md)
- [How can a product sell out online while the counter still has stock?](explanation/stock.md)
- [Why do we recommend subtotal rounding for new stores?](explanation/money.md)
- [What does a payment timeout tell you about the charge?](explanation/recovery.md)
- [What can an agent approve on someone else’s behalf?](explanation/permissions.md)
