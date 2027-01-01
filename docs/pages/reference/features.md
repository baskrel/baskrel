# Optional Cargo features

The [Rust API directory](crates.md) is built with every feature enabled. In an application, Cargo combines features requested by dependencies for a given version. A symbol can be present in the manual and absent from your build. These are the feature flags declared by the Core packages. Names below omit the `baskrel-` prefix.

## Orders and customer history

| Package | Feature | What it connects |
| --- | --- | --- |
| `orders-postgres` | `inventory` | [Reviewed reservations](../how-to/selling/checkout.md#try-two-sizes-on-one-stock-balance) with `reserve_reviewed` and `load_promises`, stock-aware edits, cancellation and returns. |
| `orders-postgres` | `payments` | Authorization, capture and reconciliation through the payment ledger. Keep this enabled for orders that carry payment history. |
| `orders-postgres` | `buyers` | Authenticated checkout with `accept_for_buyer`, [personal order lookup](../how-to/operations/accounts.md#find-a-personal-order) with `buyer_order`, [searchable, paginated history](selling/order-actions.md#personal-purchase-history) with `list_buyer_orders`, [status and receipt](../explanation/order-status.md#what-can-the-buyer-check) with `buyer_status` and `buyer_detail`, and [confirmed staff corrections](../how-to/operations/accounts.md#correct-the-buyer-on-an-order) with `correct_buyer`. Run the orders and customer accounts migrations. For [company checkout and history](../how-to/operations/accounts.md#choose-a-company), also run `baskrel_companies_postgres::migrate` and allow both readers and checkout workers to take shared locks on companies and memberships. Company checkout rechecks the purchase even on retries. |
| `orders-postgres` | `assistant` | Enables `buyers`, `baskrel-customer-postgres` and `baskrel-oauth`. Use `DelegatedHistory` for [read-only assistant access](../how-to/operations/buyer-agents.md#where-is-my-latest-order). Run the buyer and delegation migrations. Require fresh consent through `Server::customer_history` for each context and scope. |
| `customer-accounts-postgres` | `customer` | Customer delegation integration for account changes. |

`accept_selected`, `apply_selected` and `line_history` need none of the optional orders features. The host supplies trusted catalogue selections. [Catalogue search](products/search.md#browse-the-public-catalogue) uses the search crates without a Cargo feature switch.

The `inventory` and `payments` features are independent. Enabling a feature does not install database tables. Run the relevant adapters’ migrations on a dedicated connection before enabling the workflow.

## Staff, passkeys and tools

| Package | Feature | Scope |
| --- | --- | --- |
| `access` | `persistence` | State transfer between the access domain and a durable store. |
| `passkeys` | `persistence` | Serialization of ceremony state for trusted persistence. Treat stored state as sensitive and single-use. |
| `passkeys` | `local-development` | Local development origin support. Keep production on the canonical HTTPS origin. |
| `mcp` | `uploads` | Optional upload handling and random identifier generation. |
| `catalog-postgres`, `coupons-postgres`, `customer-accounts-postgres`, `inventory-postgres` | `mcp` | [Staff tool](operations/staff-tools.md) adapters for that package. Each package needs its own opt-in. |
| `seo-postgres` | `mcp` | SEO inspection, preview, audits and edits under the [active policy](discovery/tools.md). |
| `orders-postgres` | `mcp` | [Order and payment tools](operations/staff-tools.md#orders-and-payments). Add `inventory` for stock, `payments` for payment history and actions, and both for cancellation and completion. |
| `tax-postgres`, `shipping-postgres` | `mcp` | [Isolated tax schedules and per-store shipping settings](operations/staff-tools.md#tax-and-shipping). |
| `mail-postgres` | `mcp` | [Order delivery and invoice trigger tools](operations/staff-tools.md#account-profiles-and-order-mail). |
| `reports-postgres` | `mcp` | [Saved reports, exports and schedules](operations/staff-tools.md#reporting-and-exports). Add `mail` for guarded delivery. |
| `staff-postgres` | `inventory`, `feeds`, `register` | Enable stock availability, catalogue feeds and register reconciliation independently. |
| `jobs-postgres` | `mcp` | [Staff tool](operations/staff-tools.md#background-jobs) adapter for background job inspection, operations, and schedule management (off by default). |

Compiling a tool leaves registration, permissions and execution to the application. A feature flag never grants access to a staff member.

## Shipping settings

The `serde` feature on `values` adds serialization for `Money`, `PostalAddress` and `ContactDetails`. On `shipping`, `serde` enables that feature and adds serialization for zones, postal patterns and service rates. Adding `shipping-postgres` to [save shipping settings](../how-to/selling/shipping-zones.md#save-shipping-settings-in-postgresql) enables both automatically.

## Privacy and retention

| Package | Feature | Integration |
| --- | --- | --- |
| `privacy-postgres` | `accounts` | Export, erasure and inactive-account retention sweeps through `baskrel-customer-accounts-postgres`. |
| `privacy-postgres` | `orders` | Export, accounting-safe erasure and retention sweeps through `baskrel-orders-postgres`. |
| `privacy-postgres` | `forms` | Export, erasure and retention sweeps through `baskrel-forms-postgres`. |
| `privacy-postgres` | `marketing` | Export, erasure and retention sweeps through `baskrel-marketing-postgres`. |
| `privacy-postgres` | `mail` | Export, terminal-mail erasure and retention sweeps through `baskrel-mail-postgres`. |

Each `privacy-postgres` feature is independent and off by default, so stores compile only the adapters they use.

## Delivery and promotions

| Package | Feature | Integration |
| --- | --- | --- |
| `forms-postgres` | `mail` | Inquiry forwarding through the mail outbox. |
| `gift-cards-postgres` | `mail` | Claim-link delivery. |
| `marketing-postgres` | `mail` | Queue campaign messages. |
| `marketing-postgres` | `coupons` | Issue campaign coupons with the coupon adapter. |
| `reports-postgres` | `mail` | Queue scheduled digest delivery. |

The adapters enqueue work. The store still needs a worker and a transport to deliver mail.

## Inspect a build

From the consuming workspace, use the actual package in the command below. Cargo lists the dependants and the features they enable. An absent package produces a package-selection error.

```sh
cargo +stable tree --locked -e features -i baskrel-orders-postgres
```

For an existing dependency, add `features = ["payments", "inventory"]` inside its manifest entry while keeping its source and full revision. Run `cargo +stable check`, inspect the lockfile change and repeat the tree command. Compare the [orders feature combinations](../how-to/postgres.md) in a disposable database before shipping.
