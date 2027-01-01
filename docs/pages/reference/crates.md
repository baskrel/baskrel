# Crates by workflow

Use **API** to open the generated Rust reference for a library. Follow a type to see its fields, methods and implementations. Use the search box inside Rustdoc to find a symbol across crates, for example `Availability` or `calculate_exact`. The reference includes optional features. Check the [feature matrix](features.md) before using a gated item.

Package names open the source in the [Core workspace](https://github.com/baskrel/baskrel/blob/main/Cargo.toml). The tables omit the common `baskrel-` prefix. For example, **catalog** is the Cargo package `baskrel-catalog` and the Rust import `baskrel_catalog`.

## Catalogue and discovery

| Package | Responsibility |
| --- | --- |
| [catalog](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-catalog) · [API](../api/baskrel_catalog/) | Channel availability, offer prices, order bounds, bundles, options and galleries. |
| [catalog-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-catalog-postgres) · [API](../api/baskrel_catalog_postgres/) | Products, variants, taxonomy, options, bundles and attachment records. |
| [decision](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-decision) · [API](../api/baskrel_decision/) | Observation timestamps, freshness checks and decision evidence. |
| [search](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-search) · [API](../api/baskrel_search/) | Search documents, normalization, trigrams and facets. |
| [search-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-search-postgres) · [API](../api/baskrel_search_postgres/) | PostgreSQL full-text and trigram search. |
| [media-store](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-media-store) · [API](../api/baskrel_media_store/) | Content validation, storage by digest and S3 request and response handling. |
| [seo](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-seo) · [API](../api/baskrel_seo/) | Public metadata from the guest view selected by the store. |
| [seo-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-seo-postgres) · [API](../api/baskrel_seo_postgres/) | Redirect rules and editorial metadata overrides. |
| [feeds](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-feeds) · [API](../api/baskrel_feeds/) | Catalogue exports, and analytics events and tracking tags subject to consent. |

## Prices and carts

| Package | Responsibility |
| --- | --- |
| [values](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-values) · [API](../api/baskrel_values/) | [Money, quantities, rounding, addresses and contacts](values.md). |
| [pricing](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-pricing) · [API](../api/baskrel_pricing/) | Unit prices by quantity and discounts by qualifying spend. |
| [coupons](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-coupons) · [API](../api/baskrel_coupons/) | Coupon eligibility, discounts and gift card allocation rules. |
| [coupons-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-coupons-postgres) · [API](../api/baskrel_coupons_postgres/) | Saved rules, tier schedules and atomic usage reservations. |
| [gift-cards-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-gift-cards-postgres) · [API](../api/baskrel_gift_cards_postgres/) | Stored balances, order allocations and refunds. |
| [shipping](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-shipping) · [API](../api/baskrel_shipping/) | Zone matching, delivery offers, pickup and free shipping eligibility. |
| [shipping-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-shipping-postgres) · [API](../api/baskrel_shipping_postgres/) | Save and reload zones, rates, pickup location IDs and excluded classes by store. |
| [tax](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-tax) · [API](../api/baskrel_tax/) | Ordered rates, discount allocation, tax components and credits. |
| [tax-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-tax-postgres) · [API](../api/baskrel_tax_postgres/) | Dated tax schedule lookup, listing, CSV transfer and future schedule removal. |
| [cart](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-cart) · [API](../api/baskrel_cart/) | Tax-exclusive cart inputs, promotions and settled quote totals. |
| [carts-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-carts-postgres) · [API](../api/baskrel_carts_postgres/) | Revisioned selections that the store reprices on use. |
| [checkout-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-checkout-postgres) · [API](../api/baskrel_checkout_postgres/) | Private checkout snapshots and [atomic mixed web checkout](../how-to/selling/checkout.md#reserve-a-kit-and-loose-goods-together). |

## Stock, orders and payments

| Package | Responsibility |
| --- | --- |
| [postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-postgres) · [API](../api/baskrel_postgres/) | [Transaction helper](transactions.md) for a single local command. |
| [inventory](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-inventory) · [API](../api/baskrel_inventory/) | Stock demand, balance coverage and reservation rules. |
| [inventory-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-inventory-postgres) · [API](../api/baskrel_inventory_postgres/) | Opening balances, corrections, channel blocks and locked reservations. |
| [orders](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-orders) · [API](../api/baskrel_orders/) | Accepted quote, corrections, payment actions and balance history. |
| [orders-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-orders-postgres) · [API](../api/baskrel_orders_postgres/) | Order acceptance, command receipts, replay and optional stock and payment integration. |
| [order-workflow](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-order-workflow) · [API](../api/baskrel_order_workflow/) | Operational stages and transitions tracked separately from the order. |
| [payments](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-payments) · [API](../api/baskrel_payments/) | Authorization rules and gateway contracts. |
| [payments-moneris](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-payments-moneris) · [API](../api/baskrel_payments_moneris/) | Canadian Moneris XML and Hosted Tokenization codecs. The store handles network I/O. |
| [payments-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-payments-postgres) · [API](../api/baskrel_payments_postgres/) | Payment attempts, confirmed allocations and recovery queries. |
| [pos](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-pos) · [API](../api/baskrel_pos/) | Register sessions, basket quotes and split tenders. |
| [pos-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-pos-postgres) · [API](../api/baskrel_pos_postgres/) | Register transactions, payment and stock changes, and end-of-shift evidence. |

## Customers and companies

| Package | Responsibility |
| --- | --- |
| [customer-accounts-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-customer-accounts-postgres) · [API](../api/baskrel_customer_accounts_postgres/) | Account approval, tier assignments and profile fields. |
| [customer-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-customer-postgres) · [API](../api/baskrel_customer_postgres/) | Short-lived customer delegations and checks against the current account. |
| [companies](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-companies) · [API](../api/baskrel_companies/) | Buyer choices and approvals for company purchases. |
| [companies-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-companies-postgres) · [API](../api/baskrel_companies_postgres/) | Company records, membership and purchasing terms. |
| [privacy-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-privacy-postgres) · [API](../api/baskrel_privacy_postgres/) | Coordinated personal data export, idempotent erasure audit and retention sweeps across opted-in adapters. |
| [rate-limit](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-rate-limit) · [API](../api/baskrel_rate_limit/) | In-memory sliding windows keyed by IP prefix, session or both. |

## Staff and agents

| Package | Responsibility |
| --- | --- |
| [access](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-access) · [API](../api/baskrel_access/) | Staff sessions, grants and approvals bound to an operation. |
| [access-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-access-postgres) · [API](../api/baskrel_access_postgres/) | Serialized staff actions and durable authorization records. |
| [passkeys](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-passkeys) · [API](../api/baskrel_passkeys/) | Account-first WebAuthn ceremonies. |
| [passkeys-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-passkeys-postgres) · [API](../api/baskrel_passkeys_postgres/) | Single-use ceremony state shared by workers. |
| [oauth](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-oauth) · [API](../api/baskrel_oauth/) | Confidential OAuth clients and grants for one staff or customer resource. |
| [oauth-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-oauth-postgres) · [API](../api/baskrel_oauth_postgres/) | Staff OAuth credentials under the store authority lock. |
| [staff-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-staff-postgres) · [API](../api/baskrel_staff_postgres/) | Integration points for the sign-in site and staff MCP resource. |
| [mcp](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-mcp) · [API](../api/baskrel_mcp/) | Staff tool registry, authorization and tool results. |
| [mcp-http](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-mcp-http) · [API](../api/baskrel_mcp_http/) | Stateless HTTP transport for the staff endpoint. |
| [template-mcp](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-template-mcp) · [API](../api/baskrel_template_mcp/) | Typed tools for editing templates and previewing changes. |
| [previews](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-previews) · [API](../api/baskrel_previews/) | Temporary previews with session and lifetime checks. |
| [previews-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-previews-postgres) · [API](../api/baskrel_previews_postgres/) | Private preview storage across workers. |
| [templates-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-templates-postgres) · [API](../api/baskrel_templates_postgres/) | Published template revisions for invoices, receipts and email. |

## Forms and communication

| Package | Responsibility |
| --- | --- |
| [forms](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-forms) · [API](../api/baskrel_forms/) | Inquiry validation, abuse checks and triage transitions. |
| [forms-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-forms-postgres) · [API](../api/baskrel_forms_postgres/) | Inquiry records and optional mail forwarding. |
| [emails](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-emails) · [API](../api/baskrel_emails/) | Message composition from event data and a trusted layout. |
| [mail](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-mail) · [API](../api/baskrel_mail/) | Transport, attachments and delivery policy contracts. |
| [mail-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-mail-postgres) · [API](../api/baskrel_mail_postgres/) | Transactional outbox, invoice dispatch and delivery worker. |
| [marketing](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-marketing) · [API](../api/baskrel_marketing/) | Consent rules and lifecycle trigger evaluation. |
| [marketing-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-marketing-postgres) · [API](../api/baskrel_marketing_postgres/) | Consent ledger, trigger runs and optional mail or coupon integration. |

## Documents and reports

| Package | Responsibility |
| --- | --- |
| [invoices](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-invoices) · [API](../api/baskrel_invoices/) | [PDF invoices](examples.md) from settled amounts in cents. |
| [receipts](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-receipts) · [API](../api/baskrel_receipts/) | Thermal layouts, issued snapshots and copy rendering. |
| [sequences-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-sequences-postgres) · [API](../api/baskrel_sequences_postgres/) | Transactional numbering for issued documents. |
| [evidence-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-evidence-postgres) · [API](../api/baskrel_evidence_postgres/) | Append-only financial evidence. |
| [reports](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-reports) · [API](../api/baskrel_reports/) | Report definitions over a single dataset at a fixed level of detail. |
| [reports-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-reports-postgres) · [API](../api/baskrel_reports_postgres/) | Published report definitions with append-only history. |

## Operations

| Package | Responsibility |
| --- | --- |
| [jobs](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-jobs) · [API](../api/baskrel_jobs/) | Schedule specs, identifier validation, exponential retry policies and outcome sanitization. |
| [jobs-postgres](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-jobs-postgres) · [API](../api/baskrel_jobs_postgres/) | Schema `baskrel_jobs`, DST-safe timezone math, default seeding, revisioned schedule CRUD, lazy expired-lease cleanup on `schedule_once` updates, `resume_schedule` and `delete_schedule`, lease-fenced `worker` primitives (`reclaim_expired_leases`, `claim_due_jobs`, `extend_lease`, `finish_run`), claim-one `runner::run_due_once` (the host supplies the timer, and `run_due_once` invokes registered handlers one at a time up to the configured limit, capped at 100), keyset-paginated reads (`queries::list_schedules`, `queries::list_failures`, `queries::list_runs`), and bounded terminal run retention (`queries::purge_old_runs`, deleting up to `limit` rows and returning the deleted count without a cursor or 200-row page cap), plus optional `mcp` staff tools. |
