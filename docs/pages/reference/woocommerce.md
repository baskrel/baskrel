# WooCommerce features in Baskrel

Look up a WooCommerce feature to see what replaces it and who provides it.

- **Starter** works in a new [Storefront project](../how-to/storefront/start.md).
- **Core** is a Rust library. Your application adds the screens, routes and permissions. See [how to integrate Core](../how-to/integrate.md).
- **Not included** means Baskrel has no feature for it. Keep your current service or build your own. A **Tracked** link opens the GitHub issue for that gap.

To move an existing shop, [plan the migration](../how-to/storefront/migrate.md).

## Products and stock

| WooCommerce | Baskrel | Provided by |
| --- | --- | --- |
| Simple products | [CSV import](../how-to/import.md) or [saved products](../how-to/products/publish.md) | Starter, Core |
| Variable products | [Variants](../how-to/products/variants.md). For the starter, list each variation as its own simple product. | Core |
| Categories and tags | One [browsing category](storefront/csv.md) per item in the starter, or [ordered subcategories and multiple terms per product](../how-to/products/categories.md) | Starter, Core |
| Brands | [Brand hierarchies, descriptions and thumbnails](../how-to/discovery/brands.md) | Core |
| Product add-ons | [Paid options and artwork](../how-to/products/options.md) | Core |
| Bundles | [Fixed-price bundles](../how-to/products/bundles.md) | Core |
| Mix and Match | [Sell and reconcile a Grouped Product](../how-to/products/grouped.md). For a listing of independent products use ordinary lines instead. | Core |
| Upsells and cross-sells | [Recommendations](../how-to/products/recommendations.md) | Core |
| Galleries | [Gallery and cover photos](../how-to/products/gallery.md) | Core |
| Bulk editing | [Bulk price changes](../how-to/products/bulk.md) | Core |
| Staff product list | [Browse products, categories and variants and check stock through MCP](../how-to/products/staff-tools.md#check-variants-and-stock) | Core |
| Stock management | [Counts](../how-to/products/counts.md) and [reservations](../how-to/products/reservations.md) | Core |
| Backorders | [Backorder claims](../how-to/products/backorders.md) | Core |
| Product search and filters | Name and SKU search in the starter, or [product cards or distinct variants with filtered counts](../how-to/products/search.md#choose-what-one-result-means) | Starter, Core |
| Reviews | None. [Tracked](https://github.com/baskrel/baskrel/issues/14) | Not included |
| Downloadable products | None. [Tracked](https://github.com/baskrel/baskrel/issues/15) | Not included |
| Subscriptions | None. WooCommerce sells this as an extension. | Not included |
| Cost of goods sold | [Record variant costs and compare retained goods with net merchandise](../how-to/operations/reports.md#check-what-goods-cost-when-sold). Original and corrected simple lines, plus [accepted assortment costs and return identity](../how-to/operations/reports.md#what-did-this-assortment-cost); your application supplies the controls. | Core |
| Product descriptions and purchase notes | The starter reads a short description from its CSV. Core [saves short and long product descriptions, a purchase note and a description per variant](../how-to/products/publish.md#save-a-draft). | Starter, Core |
| Attributes and variation choices | [Match a size or colour to a variant](../how-to/products/variants.md#match-a-size-to-a-variant) using shared or local values, defaults and the most specific match. [Manage assignments through staff MCP](prompts.md#manage-product-variations) and [keep sizes on separate lines through checkout and returns](../how-to/selling/checkout.md#try-two-sizes-on-one-stock-balance). | Core |
| Weight and dimensions | [Record product and variant measurements](products/catalogue.md#weight-and-dimensions) and [print a weight](../how-to/products/publish.md#record-the-weight-of-one-box) | Core |
| GTIN and barcode | [Store and look up product and variant codes](products/catalogue.md#barcodes) | Core |
| Scheduled sale prices | None. [Tracked](https://github.com/baskrel/baskrel/issues/28) | Not included |
| Featured products | None. [Tracked](https://github.com/baskrel/baskrel/issues/26) | Not included |
| On-sale product lists | None. [Tracked](https://github.com/baskrel/baskrel/issues/82) | Not included |
| Automatic related products | None. [Tracked](https://github.com/baskrel/baskrel/issues/30) | Not included |
| Sorting by popularity | None. [Tracked](https://github.com/baskrel/baskrel/issues/27) | Not included |
| Grouped products | Core can manage revisioned definitions through staff tools, [quote prices, discounts and allocations](../how-to/selling/pricing.md#inspect-a-grouped-price), [reserve kits and loose items together](../how-to/selling/checkout.md#reserve-a-kit-and-loose-goods-together) with current host terms and [reload grouped order history](../how-to/selling/grouped-history.md). Custom registers can [settle and return a kit](../how-to/selling/grouped-pos.md) with separate refund approval. Custom web integrations can [credit verified kits, units and components](../how-to/selling/grouped-returns.md). Storefront does not import grouped products or support grouped checkout. | Core (partial) |
| External products | None. Link out from your storefront templates. | Not included |
| Low-stock alerts | [Thresholds and queued alerts](../how-to/products/counts.md#set-a-low-stock-threshold). The application delivers staff notices. | Core |
| Back-in-stock notices | None. Not planned for Core. | Not included |
| Product CSV export | None. [Tracked](https://github.com/baskrel/baskrel-storefront/issues/9) | Not included |

## Prices, tax and delivery

| WooCommerce | Baskrel | Provided by |
| --- | --- | --- |
| Coupons | [Limited-use coupons](../how-to/selling/coupons.md) and [coupon list with usage and expiry](../how-to/selling/coupons.md#list-coupons-and-check-expiry) | Core |
| Gift cards | [Stored value](../how-to/selling/gift-cards.md) | Core |
| Quantity discounts | [Quantity prices](../how-to/selling/pricing.md) | Core |
| Tax rates and classes | [List, import and export dated rates by class](../how-to/selling/tax.md#list-and-transfer-schedules) in Core CSV format. You supply the rates and can remove future schedules. | Core |
| Itemized taxes | [Show each saved tax code and amount](../how-to/selling/tax.md#show-each-tax-on-an-order) on totals, [invoices](../how-to/operations/invoices.md) and [receipts](../how-to/operations/receipts.md). Your store maps the rows to its layout. | Core |
| Shipping zones | [Zones by country, region and postal code](../how-to/selling/shipping-zones.md) with [versioned PostgreSQL settings](../how-to/selling/shipping-zones.md#save-shipping-settings-in-postgresql) | Core |
| Flat rate and free shipping | [Delivery rates](../how-to/selling/shipping-rates.md) and [saved free shipping exclusions](../how-to/selling/shipping-rates.md#quote-from-saved-settings) | Core |
| Local pickup | [Pickup checkout](../tutorials/pickup.md) in the starter, or [pickup rates](../how-to/selling/shipping-rates.md) | Starter, Core |
| Live carrier rates and labels | None. Your application connects to the carrier. | Not included |
| Tax-inclusive prices | The [tax calculation](selling/tax-calculation.md#price-modes) accepts them. Carts and orders do not. [Tracked](https://github.com/baskrel/baskrel/issues/37) | Core |
| Several coupons on one order | One coupon per order. [Tracked](https://github.com/baskrel/baskrel/issues/63) | Not included |
| Free-shipping coupons | None. [Tracked](https://github.com/baskrel/baskrel/issues/45) | Not included |
| Fees by item or shipping class | Your application computes the fee. [Tracked](https://github.com/baskrel/baskrel/issues/44) | Not included |
| Zone for everywhere else | None. [Tracked](https://github.com/baskrel/baskrel/issues/43) | Not included |
| Shipment tracking | [Record partial shipments, carrier and tracking numbers and queue a notice](../how-to/selling/fulfilment.md#record-a-parcel-and-queue-one-notice) | Core |

## Checkout, orders and payments

| WooCommerce | Baskrel | Provided by |
| --- | --- | --- |
| Cart | A browser cart in the starter, or [saved account carts](../how-to/selling/carts.md) | Starter, Core |
| Checkout | A demo pickup checkout, or [checkout shared by several workers](../how-to/selling/checkout.md) | Starter, Core |
| Payment gateways | A [gateway interface](../how-to/selling/gateway.md) and a [Moneris adapter for Canada](../how-to/selling/moneris.md). There’s no Stripe or PayPal adapter. | Core |
| Order statuses | [Separate status, balance and fulfilment](../explanation/order-status.md) | Core |
| Guest order tracking | [Expiring link for one purchase](transactions.md#guest-tracking), not a public number and email lookup | Core |
| Order notes | [Staff and customer notes](../how-to/selling/notes.md) | Core |
| Editing an order | [Quantity changes and substitutions](../how-to/selling/edits.md) | Core |
| Refunds | [Partial refunds](../how-to/selling/refunds.md) | Core |
| Point of sale | [Split-payment sales](../how-to/selling/pos.md) and [register close](../how-to/selling/register-close.md) | Core |
| Invoices and packing slips | [PDF invoices](../how-to/operations/invoices.md) and [packing slips](../how-to/operations/packing-slips.md) | Core |
| Bank transfer, cheque and cash on delivery | [Define the method and its instructions, limit it by delivery choice, list the orders waiting and record the receipt](../how-to/selling/payments.md#take-a-bank-transfer-or-cheque). Your store shows the choice at checkout. | Core |
| Order list and search | [Store-scoped order and counter-sale listing, filtering, number search and keyset pagination](selling/order-actions.md#loading-and-listing-orders) | Core |
| Order contact and delivery details | [Per-order contact details, billing/shipping address snapshots and confirmed staff edit history](selling/order-actions.md#contact-details-and-addresses) | Core |
| Payment link for an order | None. [Tracked](https://github.com/baskrel/baskrel/issues/52) | Not included |
| Refund of any amount | Refunds follow a return, reduction or charge credit by design. | Not included |
| Automatic cancellation of unpaid orders | [Cancel unpaid orders after a timeout](../how-to/selling/cancellations.md#cancel-unpaid-orders-after-a-timeout). Your store schedules the checks. | Core |
| Order withdrawal requests | None. [Tracked](https://github.com/baskrel/baskrel/issues/56) | Not included |

## Customers, staff and marketing

| WooCommerce | Baskrel | Provided by |
| --- | --- | --- |
| Customer accounts | [Account approval and profiles](../how-to/operations/accounts.md). You supply customer sign-in. | Core |
| In-store purchases | [Cashier selection](../how-to/selling/pos.md#choose-a-personal-buyer) requires no sign-in by the shopper at the register. Completed personal sales appear in personal lookup. A settled [company sale](../how-to/selling/pos.md#sell-to-a-company) requires the exact active membership in the buyer’s own history. Active members with `ViewCompanyOrders` can review it through `session.company_orders` for that active company even after the buyer leaves. | Core |
| Customer order history | [Personal history](../how-to/operations/accounts.md#show-personal-purchase-history) uses `list_buyer_orders` for search and pagination and `buyer_order` for one purchase with a verified `BuyerSession`. [Company history](../how-to/operations/accounts.md#choose-a-company) checks the buyer’s current membership. Different buyers can share `OrderMeta.customer_id`, so `list_orders` is a commercial filter, not authorization. Active orders and searchable history are proposed for the [PostgreSQL account preview](storefront/routes.md#upcoming-account-preview), not available in the reviewed starter. | Core / Store |
| Billing and shipping addresses | [Saved customer billing and shipping addresses](../how-to/operations/accounts.md#save-billing-and-shipping-addresses) in `baskrel-customer-accounts-postgres` (at most one default per account and kind) and [per-order contact details and billing/shipping snapshots](selling/order-actions.md#contact-details-and-addresses) in `baskrel-orders-postgres`. Your application renders address book screens and copies chosen addresses onto orders at checkout. | Core |
| B2B accounts | [Company baskets and membership](../how-to/operations/companies.md) | Core |
| Staff approval settings | [Set Routine, Ask or Passkey for one action](../how-to/operations/staff-mcp.md#choose-the-approval-for-an-action). Refunds and security changes always need Passkey. | Core |
| Order administration | [Scoped order reads, cancellations, credits and payments](operations/staff-tools.md#orders-and-payments) and [order email](../how-to/operations/mail.md) | Core |
| Staff roles | [Staff permissions](../how-to/operations/staff-access.md) | Core |
| Staff passwords | [Passkeys](../how-to/operations/passkeys.md) | Core |
| Order emails | [Mail queue](../how-to/operations/mail.md). [You write each message](../explanation/email.md) and supply the mail provider. [Ready-made order emails](https://github.com/baskrel/baskrel/issues/70) are tracked. | Core |
| Abandoned-cart reminders | [Scheduled reminders](../how-to/operations/marketing.md) | Core |
| Product feeds | [CSV, XML and JSON:API exports](../how-to/operations/feeds.md) | Core |
| Tracking tags | [Google Tag Manager and Meta Pixel](../how-to/operations/analytics.md#add-google-tag-manager-or-meta-pixel), after consent. You supply the banner. | Core |
| Tax reports | [Reconcile historical tax by rate, code and place](../how-to/operations/reports.md#reconcile-tax-by-rate-and-place), including shipping, fees and credits. The store records the jurisdiction with each quote. | Core |
| Analytics reports | [Compare historical and current product categories](../how-to/operations/reports.md#compare-past-and-current-categories) with saved line evidence. [Reconcile sales, credits and receipts for one order](../how-to/operations/reports.md#reconcile-one-order). [Run saved reports, export CSV and schedule digests](../how-to/operations/reports.md). [Filter revenue and orders and export CSV](../how-to/operations/reports.md#reconcile-revenue-and-orders). Your application supplies the interface. | Core |
| Analytics date comparison | [Compare trading periods](../how-to/operations/reports.md#compare-trading-periods) against the preceding period, prior year or custom dates. Inspect contributing orders for each interval. | Core |
| Order attribution | Core’s `OrderMeta` and `list_orders` store and filter an optional sales `channel`; marketing source, medium and campaign attribution are not included. [Tracked](https://github.com/baskrel/baskrel/issues/80) | Not included |

## Site and development

| WooCommerce | Baskrel | Provided by |
| --- | --- | --- |
| Theme files | [HTML and CSS templates](../how-to/theme.md) | Starter |
| Content blocks and store notice | [Page blocks and banners](../how-to/operations/templates.md) | Core |
| Store address, currency and selling countries | [Set each one where it is used](../how-to/operations/store-details.md). Staff can edit the address. Delivery countries and their currency are saved with the shipping settings. | Core |
| Settings screens | The [`baskrel.toml` file](storefront/project.md) | Starter |
| WordPress dashboard | None. Staff can use [tools through an assistant](../how-to/operations/staff-mcp.md), or you can build screens. | Core |
| Action and filter hooks | [A Rust rule in your own shop](../how-to/storefront/custom.md) | Starter, Core |
| REST API | Two [read-only routes](storefront.md#read-only-endpoints). Staff use the separate [authenticated MCP gateway](operations/mcp.md). Your application adds custom HTTP routes. | Starter, Core |
| Webhooks | None. [Tracked](https://github.com/baskrel/baskrel/issues/17) | Not included |
| Coming-soon page | None. Handle maintenance gates in your host or reverse proxy. | Not included |
| Translations | None. [Tracked](https://github.com/baskrel/baskrel/issues/92) | Not included |
| Scheduled actions | [Schedules, fenced leases, `run_due_once`, failure ledger and optional staff MCP tools](../how-to/operations/scheduled-work.md) via `baskrel-jobs` and `baskrel-jobs-postgres`. Your application supplies the outer timer; the starter Storefront runs none. | Core |
| Personal data export and erasure | [Per-adapter export, erasure and retention sweeps and optional `baskrel-privacy-postgres` coordinator](../how-to/operations/profile-retention.md#export-erase-and-retain-personal-data-across-adapters) across accounts, orders, forms, marketing and mail, preserving immutable accounting records and reporting retained items. Your application verifies requester identity and schedules sweeps. | Core |
| System status report | `baskrel doctor` checks the starter’s tools, catalogue and checkout. A Core shop has no report. [Tracked](https://github.com/baskrel/baskrel/issues/89) | Not included |
| Permalinks and redirects | [Redirect rules](../how-to/discovery/redirects.md) | Core |
| SEO plugins | [Page metadata](../how-to/discovery/product-pages.md) and [sitemaps](../how-to/discovery/sitemaps.md) | Core |
| Plugin updates | [Upgrade every Core crate together](../how-to/upgrade.md) | Core |

The [full list of tracked gaps](https://github.com/baskrel/baskrel/issues?q=is%3Aissue+is%3Aopen+label%3Aenhancement) also covers staff tools, reports and smaller settings.

These tables compare features by purpose. They don’t mean an import carries the data across. The starter imports products from a CSV and leaves orders, customers and settings behind.
