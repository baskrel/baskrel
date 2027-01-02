# PostgreSQL schemas and tables

Each PostgreSQL adapter creates its own schema when you run its `migrate` function. You get only the schemas of the adapters you use. This page lists what a current migration run creates, so you can find a record, size a backup or plan database grants.

**Listing a column here does not make it safe to read.** Your store may rely only on the columns in [What can my store rely on?](https://github.com/baskrel/baskrel/blob/main/docs/guide/public/stable-interfaces.md). Everything else can change in any release. Never write to a `baskrel_` schema yourself.

The starter Storefront keeps its own order journal and uses none of these tables as a staff screen.

## Adapters and migrations

| Adapter | Schema | Migration ledger | `migrate` takes |
| --- | --- | --- | --- |
| [`baskrel-access-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-access-postgres/migrations) | `baskrel_access` | `_baskrel_access_migrations` | `&mut PgConnection` |
| [`baskrel-carts-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-carts-postgres/migrations) | `baskrel_carts` | `_baskrel_carts_migrations` | `&PgPool` |
| [`baskrel-catalog-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-catalog-postgres/migrations) | `baskrel_catalog` | `_baskrel_catalog_migrations` | `&mut PgConnection` |
| [`baskrel-checkout-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-checkout-postgres/migrations) | `baskrel_checkout` | `_baskrel_checkout_migrations` | `&mut PgConnection` |
| [`baskrel-companies-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-companies-postgres/migrations) | `baskrel_companies` | `_baskrel_companies_migrations` | `&mut PgConnection` |
| [`baskrel-coupons-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-coupons-postgres/migrations) | `baskrel_coupons` | `_baskrel_coupons_migrations` | `&mut PgConnection` |
| [`baskrel-customer-accounts-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-customer-accounts-postgres/migrations) | `baskrel_customer_accounts` | `_baskrel_customer_accounts_migrations` | `&mut PgConnection` |
| [`baskrel-customer-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-customer-postgres/migrations) | `baskrel_customer` | `_baskrel_customer_migrations` | `&PgPool` |
| [`baskrel-evidence-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-evidence-postgres/migrations) | `baskrel_evidence` | `_baskrel_evidence_migrations` | `&mut PgConnection` |
| [`baskrel-forms-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-forms-postgres/migrations) | `baskrel_forms` | `_baskrel_forms_migrations` | `&mut PgConnection` |
| [`baskrel-gift-cards-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-gift-cards-postgres/migrations) | `baskrel_gift_cards` | `_baskrel_gift_cards_migrations` | `&mut PgConnection` |
| [`baskrel-inventory-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-inventory-postgres/migrations) | `baskrel_inventory` | `_baskrel_inventory_migrations` | `&mut PgConnection` |
| [`baskrel-jobs-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-jobs-postgres/migrations) | `baskrel_jobs` | `_baskrel_jobs_migrations` | `&PgPool` |
| [`baskrel-mail-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-mail-postgres/migrations) | `baskrel_mail` | `_baskrel_mail_migrations` | `&mut PgConnection` |
| [`baskrel-marketing-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-marketing-postgres/migrations) | `baskrel_marketing` | `_baskrel_marketing_migrations` | `&mut PgConnection` |
| [`baskrel-oauth-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-oauth-postgres/migrations) | `baskrel_oauth` | `_baskrel_oauth_migrations` | `&mut PgConnection` |
| [`baskrel-orders-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-orders-postgres/migrations) | `baskrel_orders` | `_baskrel_orders_migrations` | `&mut PgConnection` |
| [`baskrel-passkeys-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-passkeys-postgres/migrations) | `baskrel_passkeys` | `_baskrel_passkeys_migrations` | `&mut PgConnection` |
| [`baskrel-payments-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-payments-postgres/migrations) | `baskrel_payments` | `_baskrel_payments_migrations` | `&mut PgConnection` |
| [`baskrel-pos-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-pos-postgres/migrations) | `baskrel_pos` | `_baskrel_pos_migrations` | `&mut PgConnection` |
| [`baskrel-previews-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-previews-postgres/migrations) | `baskrel_previews` | `_baskrel_previews_migrations` | `&mut PgConnection` |
| [`baskrel-privacy-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-privacy-postgres/migrations) | `baskrel_privacy` | `_baskrel_privacy_migrations` | `&PgPool` |
| [`baskrel-reports-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-reports-postgres/migrations) | `baskrel_reports` | `_baskrel_reports_migrations` | `&mut PgConnection` |
| [`baskrel-search-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-search-postgres/migrations) | `baskrel_search` | `_baskrel_search_migrations` | `&mut PgConnection` |
| [`baskrel-seo-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-seo-postgres/migrations) | `baskrel_seo` | `_baskrel_seo_migrations` | `&mut PgConnection` |
| [`baskrel-sequences-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-sequences-postgres/migrations) | `baskrel_sequences` | `_baskrel_sequences_migrations` | `&mut PgConnection` |
| [`baskrel-shipping-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-shipping-postgres/migrations) | `baskrel_shipping` | `_baskrel_shipping_migrations` | `&mut PgConnection` |
| [`baskrel-tax-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-tax-postgres/migrations) | `baskrel_tax` | `_baskrel_tax_migrations` | `&mut PgConnection` |
| [`baskrel-templates-postgres`](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-templates-postgres/migrations) | `baskrel_templates` | `_baskrel_templates_migrations` | `&mut PgConnection` |

Run migrations on a dedicated connection with the migration owner's account, then run the store's own linking migrations. See [the installation rules](https://github.com/baskrel/baskrel/blob/main/docs/decisions/0002-postgres.md#installation) and [upgrades](../how-to/upgrade.md).

Schema names use underscores, for example `baskrel_gift_cards`. Types, constraints and indexes are in the linked migration files.

## baskrel_access

Created by `baskrel-access-postgres`. Migration 0002 adds [owner policy](../how-to/operations/staff-mcp.md), pending reviews and request receipts. A Routine receipt can have a null challenge. Only independently approved receipts mark `independent` true. Restrict this schema to trusted workers.

| Table | Columns |
| --- | --- |
| `authorities` | `store`, `epoch`, `serial`, `last_ms`, `audit_capacity`, `attempts_per_minute`, `sessions_per_store`, `sessions_per_person`, `pending_per_store`, `pending_per_person`, `policy_digest` |
| `profiles` | `store`, `profile`, `grants` |
| `assignments` | `store`, `person`, `profile` |
| `sessions` | `store`, `serial`, `person`, `profile`, `client`, `expires_ms` |
| `pending` | `store`, `serial`, `session`, `expires_ms`, `kind`, `profile`, `person`, `grants`, `terms` |
| `attempts` | `store`, `person`, `attempts` |
| `receipts` | `store`, `command`, `challenge`, `session`, `at_ms`, `terms`, `independent` |
| `policies` | `store`, `revision`, `owner`, `ask`, `passkey` |
| `policy_audit` | `store`, `revision`, `person`, `client`, `at_ms`, `action`, `old_tier`, `new_tier` |
| `requests` | `store`, `key_digest`, `session`, `person`, `profile`, `client`, `revision`, `fingerprint`, `command`, `expires_ms`, `terms_digest`, `rpc_digests`, `state` |
| `reviews` | `store`, `challenge`, `session`, `revision`, `expires_ms`, `name`, `fingerprint`, `rpc_digest`, `reference`, `reviewer`, `is_write`, `terms_digest`, `mutation`, `staged`, `approved` |
| `audit` | `event`, `store`, `person`, `profile`, `client`, `at_ms`, `stage`, `operation`, `target`, `target_profile`, `challenge`, `outcome` |

## baskrel_carts

Created by `baskrel-carts-postgres`.

| Table | Columns |
| --- | --- |
| `carts` | `id`, `store`, `account`, `customer`, `company`, `membership`, `revision` |
| `lines` | `cart_id`, `variant`, `thousandths`, `line_id`, `position`, `selection` |

## baskrel_catalog

Created by `baskrel-catalog-postgres`. Migration 0008 adds nullable `verified_revision` to `variant_choices`. A null value means the definition needs [review](products/catalogue.md#review-existing-definitions) before sale or indexing.

| Table | Columns |
| --- | --- |
| `products` | `store`, `product_id`, `slug`, `title`, `status`, `tax_class`, `revision`, `updated_by`, `updated_at_ms`, `description`, `short_description`, `purchase_note` |
| `variants` | `store`, `variant_id`, `product_id`, `sku`, `currency`, `regular_price_minor`, `sale_price_minor`, `shipping_class`, `selling_unit`, `step_thousandths`, `pieces_per_unit`, `min_thousandths`, `max_thousandths`, `status`, `revision`, `updated_by`, `updated_at_ms`, `description` |
| `barcodes` | `store`, `code`, `product_id`, `variant_id` |
| `variant_choices` | `store`, `product_id`, `attributes`, `variants`, `revision`, `updated_by`, `updated_at_ms`, `verified_revision` |
| `taxonomy_terms` | `store`, `term_id`, `taxonomy`, `slug`, `label`, `revision`, `updated_by`, `updated_at_ms`, `parent_id`, `position`, `description`, `thumbnail_id` |
| `product_terms` | `store`, `product_id`, `term_id` |
| `product_upsells` | `store`, `product_id`, `target_product_id`, `position` |
| `product_galleries` | `store`, `product_id`, `revision`, `updated_by`, `updated_at_ms` |
| `product_gallery_photos` | `store`, `product_id`, `photo_id`, `position`, `alt`, `variant_id` |
| `bundles` | `store`, `parent_variant_id`, `min_slots`, `max_slots`, `currency`, `fixed_price_minor`, `tax_class`, `active`, `revision`, `updated_by`, `updated_at_ms` |
| `bundle_children` | `store`, `parent_variant_id`, `child_variant_id`, `location_id`, `unit_quantity_thousandths`, `max_per_bundle` |
| `option_groups` | `store`, `group_id`, `scope_kind`, `scope_id`, `name`, `required`, `selection_mode`, `min_choices`, `max_choices`, `active`, `revision`, `updated_by`, `updated_at_ms` |
| `option_choices` | `store`, `group_id`, `choice_id`, `position`, `label`, `default_fee_minor`, `requires_attachment`, `allowed_media_types` |
| `product_option_fee_overrides` | `store`, `product_id`, `group_id`, `choice_id`, `fee_minor`, `revision`, `updated_by`, `updated_at_ms` |
| `order_line_option_bindings` | `store`, `order_id`, `line_id`, `binding_count` |
| `order_line_attachments` | `store`, `order_id`, `line_id`, `group_id`, `choice_id`, `digest`, `media_type`, `byte_len`, `bound_at_ms` |
| `unit_override_audit` | `audit_id`, `store`, `order_id`, `line_id`, `variant_id`, `unit`, `ordered_thousandths`, `pieces_thousandths`, `min_thousandths`, `max_thousandths`, `step_thousandths`, `actor`, `reason`, `at_ms` |

## baskrel_checkout

Created by `baskrel-checkout-postgres`.

| Table | Columns |
| --- | --- |
| `sessions` | `digest`, `namespace`, `revision`, `payload`, `expires_at` |
| `grouped_receipts` | `order_id`, `expires_ms`, `terms_revision` |

## baskrel_companies

Created by `baskrel-companies-postgres`.

| Table | Columns |
| --- | --- |
| `companies` | `store`, `company_id`, `revision`, `standing`, `agreement_id`, `agreement_revision`, `agreement_from_ms`, `agreement_until_ms`, `updated_by`, `updated_at_ms` |
| `requests` | `store`, `request_id`, `company_id`, `buyer_person`, `channel`, `valid_from_ms`, `valid_until_ms`, `expires_ms`, `permissions`, `status`, `revision`, `created_by`, `created_at_ms`, `closed_by`, `closed_at_ms`, `approval_evidence` |
| `approval_evidence` | `store`, `evidence_id`, `kind`, `company_id`, `request_id`, `buyer_person`, `actor_person`, `manager_id`, `manager_revision`, `company_revision`, `challenge_sha256`, `recorded_at_ms` |
| `memberships` | `store`, `membership_id`, `company_id`, `buyer_person`, `revision`, `valid_from_ms`, `valid_until_ms`, `revoked_at_ms`, `permissions`, `approval_actor_person`, `approval_manager_id`, `approval_evidence`, `approval_at_ms` |

## baskrel_coupons

Created by `baskrel-coupons-postgres`.

| Table | Columns |
| --- | --- |
| `rules` | `store`, `coupon_id`, `instance_id`, `code`, `currency`, `benefit_kind`, `usage_limit`, `per_customer_limit`, `expires_at`, `single_use`, `active`, `revision`, `rule_json`, `updated_by`, `updated_at_ms` |
| `usage_reservations` | `store`, `order_id`, `coupon_id`, `customer_id`, `expected_rule_revision`, `state`, `reserve_request_key`, `reserved_at_ms`, `commit_request_key`, `committed_at_ms`, `release_request_key`, `released_at_ms` |
| `tier_schedules` | `store`, `schedule_id`, `company_id`, `currency`, `priority`, `exclude_sale_items`, `tiers_json`, `active`, `revision`, `updated_by`, `updated_at_ms` |

## baskrel_customer_accounts

Created by `baskrel-customer-accounts-postgres`.

| Table | Columns |
| --- | --- |
| `tier_defs` | `store`, `tier_key`, `approval_required`, `active`, `revision`, `updated_by`, `updated_at_ms` |
| `profile_field_defs` | `store`, `field_key`, `required`, `max_len`, `active`, `revision`, `updated_by`, `updated_at_ms` |
| `customers` | `store`, `customer_id` |
| `counter_directory` | `store`, `customer_id`, `display_name`, `contact` (shared lookup key, not a credential), `receipt_print`, `receipt_email` (both null until saved), `updated_ms` |
| `accounts` | `store`, `account_id`, `customer_id`, `request_key`, `request_fingerprint`, `tier_key`, `approval_status`, `blocked`, `blocked_reason_code`, `revision`, `profile_json`, `created_at_ms`, `updated_at_ms`, `updated_by`, `erased_at_ms` |
| `account_events` | `id`, `store`, `account_id`, `revision`, `kind`, `from_status`, `to_status`, `from_tier`, `to_tier`, `reason_code`, `actor`, `at_ms` |
| `addresses` | `store`, `address_id`, `account_id`, `kind`, `label`, `is_default`, `recipient_name`, `company`, `line1`, `line2`, `city`, `region`, `postal_code`, `country`, `phone`, `revision`, `created_at_ms`, `updated_at_ms`, `updated_by` |

## baskrel_customer

Created by `baskrel-customer-postgres`.

| Table | Columns |
| --- | --- |
| `grants` | `id`, `store`, `account`, `customer`, `revision`, `company`, `membership`, `client`, `registration`, `scope`, `proof`, `request_hash`, `code_hash`, `challenge`, `issued_ms`, `code_until_ms`, `expires_ms`, `token_hash`, `redeemed_ms`, `revoked_ms` |
| `handoffs` | `key_hash`, `grant_id`, `scope`, `revision`, `digest`, `issued_ms`, `expires_ms` |

## baskrel_evidence

Created by `baskrel-evidence-postgres`.

| Table | Columns |
| --- | --- |
| `records` | `store_id`, `kind`, `subject`, `event_key`, `actor`, `at_ms`, `facts`, `document`, `checksum` |

## baskrel_forms

Created by `baskrel-forms-postgres`.

| Table | Columns |
| --- | --- |
| `submissions` | `id`, `store`, `idempotency_key`, `kind`, `status`, `revision`, `client_key_digest`, `payload_sha256`, `payload_json`, `assigned_to`, `mail_outbox_id`, `created_at_ms`, `updated_at_ms`, `scrubbed_at_ms` |
| `triage_events` | `id`, `store`, `submission_id`, `from_status`, `to_status`, `revision`, `assigned_to`, `note_code`, `actor`, `occurred_at_ms` |

## baskrel_gift_cards

Created by `baskrel-gift-cards-postgres`.

| Table | Columns |
| --- | --- |
| `cards` | `store`, `id`, `digest`, `currency`, `paid_reference`, `issued`, `issued_at`, `revision`, `issuance_index`, `issued_count`, `tax_exempt`, `post_tax_tender`, `expires_at`, `recipient_claim_ref` |
| `reservations` | `store`, `order_id`, `card_id`, `amount`, `held_at`, `reserve_request_key` |
| `completions` | `store`, `order_id`, `captured`, `finished_at`, `card_revision`, `card_id`, `transition_request_key` |
| `refunds` | `store`, `refund_id`, `order_id`, `amount`, `card_revision`, `refunded_at`, `card_id`, `refund_request_key` |

## baskrel_inventory

Created by `baskrel-inventory-postgres`.

| Table | Columns |
| --- | --- |
| `balances` | `location_id`, `variant_id`, `on_hand`, `blocked_channels` |
| `reservations` | `request_key`, `channel`, `state`, `expires_ms`, `created_ms` |
| `lines` | `request_key`, `location_id`, `variant_id`, `quantity` |
| `movements` | `request_key`, `location_id`, `variant_id`, `kind`, `delta` |
| `adjustments` | `request_key`, `revision`, `command`, `location_id`, `variant_id`, `prior_state`, `kind`, `quantity`, `recorded_ms`, `remaining_after`, `quarantined`, `restock_delta`, `blocks_reversal`, `disposition` |
| `replacements` | `request_key`, `revision`, `location_id`, `variant_id`, `quantity`, `remaining_after` |
| `counts` | `location_id`, `variant_id`, `request_key`, `kind`, `expected`, `on_hand`, `reason`, `recorded_ms` |
| `backorder_channels` | `location_id`, `variant_id`, `channel` |
| `obligations` | `seq`, `request_key`, `location_id`, `variant_id`, `channel`, `requested`, `fulfilled`, `captured`, `cancelled`, `created_ms` |
| `restock_allocations` | `request_key`, `location_id`, `variant_id`, `restock`, `recorded_ms` |
| `obligation_events` | `event_key`, `location_id`, `variant_id`, `obligation_request_key`, `kind`, `quantity`, `recorded_ms` |
| `counter_shortfalls` | `request_key`, `location_id`, `variant_id`, `reason`, `found_delta` |
| `shortfall_counts` | `location_id`, `variant_id`, `request_key`, `expected`, `on_hand`, `reason`, `recorded_ms` |
| `low_stock_thresholds` | `variant_id`, `threshold` |
| `low_stock_alerts` | `id`, `location_id`, `variant_id`, `threshold`, `available` |

Views: `claim_lines`, `stock_history`.

## baskrel_jobs

Created by `baskrel-jobs-postgres` (`0001_jobs.sql`). Also creates sequence `lease_token_seq`. `runs` has no foreign key to `schedules`.

| Table | Columns |
| --- | --- |
| `schedules` | `schedule_id`, `store`, `job_key`, `handler_key`, `target_key`, `schedule_kind`, `every_ms`, `weekday`, `hour`, `minute`, `zone`, `once_at_ms`, `max_attempts`, `base_delay_ms`, `max_delay_ms`, `lease_duration_ms`, `status`, `next_run_at_ms`, `consecutive_failures`, `lease_token`, `lease_worker_id`, `lease_expires_at_ms`, `last_run_id`, `last_run_status`, `last_run_at_ms`, `last_success_at_ms`, `last_error_code`, `last_attention_count`, `last_attention_code`, `revision`, `updated_by`, `created_at_ms`, `updated_at_ms` |
| `runs` | `id`, `store`, `job_key`, `handler_key`, `target_key`, `attempt`, `lease_token`, `worker_id`, `scheduled_at_ms`, `started_at_ms`, `finished_at_ms`, `status`, `processed_count`, `skipped_count`, `attention_count`, `diagnostic_code` |

## baskrel_mail

Created by `baskrel-mail-postgres`. Migration 0004 marks [staff digest messages](operations/reporting.md#staff-digest-authority) for a live check before dispatch.

| Table | Columns |
| --- | --- |
| `outbox` | `id`, `store`, `idempotency_key`, `event_key`, `category`, `sensitivity`, `from_email`, `to_email`, `reply_to`, `consent_subject`, `subject`, `text_body`, `html_body`, `unsubscribe_url`, `subject_sha256`, `body_sha256`, `payload_fingerprint`, `status`, `attempts`, `lease_token`, `lease_expires_at_ms`, `available_at_ms`, `provider_message_id`, `last_error_code`, `scrubbed_at_ms`, `created_at_ms`, `updated_at_ms`, `provider_accepted_at_ms`, `digest_guard` |
| `attachments` | `id`, `outbox_id`, `position`, `filename`, `content_type`, `size_bytes`, `sha256`, `content`, `scrubbed_at_ms` |
| `delivery_audit` | `id`, `store`, `outbox_id`, `attempt`, `event_key`, `category`, `sensitivity`, `outcome`, `recipient`, `subject_sha256`, `body_sha256`, `subject_preview`, `attachment_count`, `attachment_sha256s`, `provider_message_id`, `error_code`, `occurred_at_ms`, `scrubbed_at_ms` |
| `triggers` | `store`, `policy`, `updated_by`, `updated_at_ms` |

## baskrel_marketing

Created by `baskrel-marketing-postgres`.

| Table | Columns |
| --- | --- |
| `consents` | `store`, `consent_subject`, `email`, `status`, `revision`, `source`, `updated_at_ms`, `scrubbed_at_ms` |
| `consent_events` | `id`, `store`, `consent_subject`, `kind`, `email`, `revision`, `source`, `occurred_at_ms`, `scrubbed_at_ms` |
| `triggers` | `id`, `store`, `trigger_key`, `kind`, `consent_subject`, `email`, `status`, `request_fingerprint`, `cart_id`, `converted_order_id`, `converted_at_ms`, `target_year`, `coupon_id`, `coupon_instance_id`, `coupon_actor`, `coupon_code`, `coupon_expires_at`, `mail_outbox_id`, `dispatched_at_ms`, `sent_at_ms`, `created_at_ms`, `updated_at_ms`, `scrubbed_at_ms` |

## baskrel_oauth

Created by `baskrel-oauth-postgres`.

| Table | Columns |
| --- | --- |
| `families` | `code`, `store`, `epoch`, `session_id`, `person`, `profile`, `client`, `issuer`, `resource`, `redirect`, `pkce`, `expires_ms`, `bearer`, `access_end`, `refresh`, `family_ref` |
| `spent` | `digest`, `code` |
| `revocations` | `family_ref`, `store`, `client`, `at_ms`, `reason` |

## baskrel_orders

Created by `baskrel-orders-postgres`. For [purchase history](selling/order-actions.md#recorded-choices), left join `line_choices` to `quote_lines` on `(order_id, revision, line_id)` using the quote’s creation revision. Keep plain and older lines with no match. Each `purchase` holds the selection and ordered display labels. Expanding the labels or joining multiple stock components can multiply report totals. Aggregate back to one record per line before summing money or quantities. `line_promises` records the original revision 0 split. Actual fulfilment needs separate evidence.

| Table | Columns |
| --- | --- |
| `orders` | `order_id`, `currency`, `actor`, `accepted_ms`, `revision`, `store_id`, `customer_id`, `order_number`, `channel`, `summary_revision`, `status`, `updated_ms`, `completed_ms`, `cancelled_ms`, `net_minor`, `tax_minor`, `gross_minor`, `captured_minor`, `refunded_minor`, `net_captured_minor`, `balance_minor`, `has_pending_capture`, `has_pending_refund`, `line_count` |
| `quotes` | `order_id`, `revision`, `line_count`, `component_count`, `rounding`, `coupon`, `tier_minimum`, `basis_points`, `spend_basis`, `spend_scaled`, `merchandise`, `discount`, `shipping`, `fees`, `net`, `tax`, `gross`, `per_line_scaled`, `per_line_settled`, `introduced_in` |
| `line_classifications` | `order_id`, `revision`, `line_id`, `product_id`, `variant_id`, `name`, `sku`, `primary_term`, `categories` |
| `quote_lines` | `order_id`, `revision`, `line_index`, `line_id`, `kind`, `price`, `unit`, `thousandths`, `eligible`, `base_scaled`, `reduction_scaled`, `discount`, `tax_status`, `net`, `tax`, `gross`, `returnable` |
| `quote_components` | `order_id`, `revision`, `line_index`, `component_index`, `rate_id`, `ppm`, `compound`, `amount`, `rate_code` |
| `revisions` | `order_id`, `revision`, `command_id`, `actor`, `recorded_ms`, `kind`, `reason`, `line_id`, `quantity`, `unit`, `net`, `tax`, `gross`, `amount_minor` |
| `substitutions` | `order_id`, `revision`, `request_key`, `stock_revision` |
| `cancellations` | `order_id`, `revision`, `request_key`, `stock_revision`, `expired` |
| `increases` | `order_id`, `revision`, `request_key`, `stock_revision` |
| `promise_claims` | `order_id`, `request_key`, `channel`, `expires_ms` |
| `line_promises` | `order_id`, `revision`, `line_id`, `location_id`, `variant_id`, `immediate`, `deferred`, `obligation` |
| `line_choices` | `order_id`, `revision`, `line_id`, `purchase` |
| `purchase_labels` | `order_id`, `revision`, `line_id`, `name`, `variant` |
| `purchase_buyers` | One assignment per `order_id`, `pending_counter` (no access while true), `revision` starting at zero, nullable `customer_id`, `account_id`, `company_id`, `membership_id`. A null customer marks erasure. The order supplies the store. No legacy backfill. |
| `buyer_corrections` | Restricted previous assignments keyed by order and revision, with command ID, staff actor, reason code and recording time. |
| `guest_tracking` | One opt-in per order. Stores SHA-256 digests and deadlines, never a raw link or a second email. Revocation clears both digests. |
| `buyer_assignments` | Restricted view of past and live assignment identifiers. Revision zero binds acceptance retries. Never grant purchase access from this view. |
| `line_metadata` | `order_id`, `revision`, `line_id`, `description`, `sku`, `label` |
| `line_stock_components` | `order_id`, `revision`, `line_id`, `location_id`, `variant_id`, `quantity_thousandths` |
| `notes` | `order_id`, `note_id`, `visibility`, `actor`, `recorded_ms`, `body`, `scrubbed_at_ms` |
| `returns` | `order_id`, `revision`, `request_key`, `stock_revision`, `disposition` |
| `grouped_sales` | `order_id`, `revision`, `format`, `inputs`, `settlement` |
| `grouped_lines` | `order_id`, `revision`, `line_id` |
| `grouped_returns` | `order_id`, `revision`, `target` |
| `return_components` | `order_id`, `revision`, `request_key`, `location_id`, `variant_id`, `stock_revision`, `command_id`, `quantity_thousandths`, `disposition` |
| `line_bundles` | `order_id`, `revision`, `line_id` |
| `line_bundle_declarations` | `order_id`, `revision` |
| `order_contacts` | `order_id`, `store_id`, `email`, `email_lower`, `name`, `phone`, `billing_json`, `shipping_json`, `revision`, `updated_by`, `updated_at_ms`, `scrubbed_at_ms` |
| `order_contact_revisions` | `order_id`, `revision`, `command_id`, `actor`, `recorded_ms`, `reason`, `email`, `name`, `phone`, `billing_json`, `shipping_json`, `scrubbed_at_ms` |
| `shipments` | `order_id`, `shipment_id`, `order_revision`, `actor`, `shipped_ms`, `carrier`, `tracking_number`, `scrubbed_at_ms` |
| `shipment_items` | `order_id`, `shipment_id`, `line_id`, `unit`, `thousandths` |
| `offline_methods` | `order_id`, `method`, `actor`, `chosen_ms` |
| `payment_references` | `payment_id`, `order_id`, `reference`, `scrubbed_at_ms` |
| `payment_inquiries` | `store_id`, `command_id`, `actor`, `order_id`, `attempt_id`, `kind`, `account`, `currency`, `binding`, `target`, `done` |

Migration 0018 allows one active [payment inquiry](../how-to/selling/payment-recovery.md) per attempt. Keep finished rows for deduplication. An `offline_methods` row shows how the buyer said they would pay. Only the order balance shows whether they did.

## baskrel_passkeys

Created by `baskrel-passkeys-postgres`.

| Table | Columns |
| --- | --- |
| `ceremony_clocks` | `store`, `last_ms` |
| `ceremonies` | `digest`, `store`, `person`, `expires_ms`, `state` |
| `issuance_counts` | `store`, `person`, `minute`, `issued` |
| `accounts` | `store`, `person`, `state` |
| `issued` | `rp`, `digest` |

## baskrel_payments

Created by `baskrel-payments-postgres`.

| Table | Columns |
| --- | --- |
| `events` | `payment_id`, `order_id`, `revision`, `currency`, `amount_minor`, `capture_id`, `refunded_minor` |
| `identities` | `payment_id` |
| `attempts` | `payment_id`, `order_id`, `requested_revision`, `account`, `currency`, `amount_minor`, `resolved_revision`, `occurred_ms`, `provider_reference`, `capture_id` |
| `authorizations` | `authorization_id`, `order_id`, `account`, `currency`, `authorized_minor`, `order_gross_minor`, `order_revision`, `provider_order_id`, `provider_txn_number`, `authorized_ms`, `expires_ms`, `status`, `captured_payment_id`, `captured_minor`, `voided_ms`, `void_provider_txn_number` |
| `authorization_captures` | `payment_id`, `authorization_id` |
| `authorization_operations` | `operation_id`, `kind`, `order_id`, `authorization_id`, `account`, `currency`, `amount_minor`, `order_gross_minor`, `order_revision`, `provider_order_id`, `requested_ms`, `expires_ms`, `status`, `occurred_ms`, `decline_code`, `provider_txn_number`, `inquiry_attempts`, `last_inquired_ms` |
| `attempt_inquiries` | `payment_id`, `requested_ms`, `inquiry_attempts`, `last_inquired_ms` |

## baskrel_pos

Created by `baskrel-pos-postgres`. Migration 0003 adds nullable JSONB columns. `basket_lines.selection` stores a configured line’s complete values, product and revision. For configured basket retries, `sales.basket_terms` stores either coupon inputs (eligible line IDs in order, plain product and variant IDs, categories, sale flags and customer roles) or the manual override target, amount and authorizer. It stays null without a coupon or manual override. Receipt text and override reasons stay out of this column. Restrict access to these fields. Read product choices for the receipt from `baskrel_orders.line_choices`. Through migration 0007, receipt decisions remain in POS, preferences live in the customer directory and buyer assignments live in orders.

| Table | Columns |
| --- | --- |
| `registers` | `store_id`, `register_id`, `location_id`, `code`, `label`, `currency` |
| `sessions` | `store_id`, `session_id`, `register_id`, `currency`, `status`, `revision`, `opened_by`, `opened_at_ms`, `opened_local_day`, `last_at_ms`, `opening_float_minor`, `cash_in_minor`, `cash_out_minor`, `cash_sales_minor`, `cash_refunds_minor`, `closed_by`, `closed_at_ms`, `closed_local_day`, `expected_cash_minor`, `counted_cash_minor`, `variance_minor`, `closing_note`, `open_partial_count`, `request_key` |
| `operator_shifts` | `store_id`, `shift_id`, `register_id`, `session_id`, `operator_person`, `started_at_ms`, `ended_at_ms`, `request_key` |
| `cash_movements` | `store_id`, `movement_id`, `session_id`, `kind`, `amount_minor`, `reason`, `actor`, `at_ms`, `request_key` |
| `baskets` | `store_id`, `basket_id`, `register_id`, `status`, `revision`, `coupon_id`, `manual_override_json`, `customer_id`, `customer_roles` |
| `basket_lines` | `store_id`, `basket_id`, `line_index`, `line_id`, `description`, `quantity_units`, `line_kind`, `product_id`, `variant_id`, `sku`, `label`, `unit_price_minor`, `tax_class`, `categories_json`, `on_sale`, `eligible`, `discountable`, `returnable`, `unit_id`, `selection` |
| `sales` | `store_id`, `order_id`, `register_id`, `opened_session_id`, `completed_session_id`, `basket_id`, `basket_revision`, `customer_id`, `currency`, `state`, `channel`, `stock_reservation_key`, `shortfall_keys_json`, `coupon_id`, `coupon_request_key`, `gift_card_request_key`, `order_gross_minor`, `cash_rounding_delta_minor`, `created_at_ms`, `settled_at_ms`, `request_key`, `complete_request_key`, `abort_request_key`, `basket_terms` |
| `receipt_decisions` | `store_id`, `order_id` (one decision per sale, including no receipt) |
| `sale_legs` | `store_id`, `request_key`, `order_id`, `session_id`, `register_id`, `leg_kind`, `cash_rounding_increment_minor`, `rounding_delta_minor`, `cash_applied_minor`, `cash_collected_minor`, `change_minor`, `tenders_json`, `recorded_at_ms` |
| `return_receipts` | `store_id`, `request_key`, `order_id`, `order_revision`, `final_order_revision`, `order_command_id`, `session_id`, `register_id`, `line_id`, `quantity_thousandths`, `disposition`, `refund_amount_minor`, `refund_allocations_json`, `variance_ids_json`, `variance_reason`, `post_close`, `at_ms` |
| `abort_receipts` | `store_id`, `request_key`, `order_id`, `session_id`, `register_id`, `order_revision`, `final_order_revision`, `reason`, `refunds_json`, `variance_ids_json`, `variance_reason`, `post_close`, `at_ms` |
| `sale_tenders` | `store_id`, `order_id`, `session_id`, `payment_id`, `parent_payment_id`, `direction`, `status`, `tender_code`, `tender_kind`, `cash_rounding_eligible`, `tendered_minor`, `applied_minor`, `change_minor`, `rounding_delta_minor`, `external_ref_digest`, `gift_card_digest`, `post_close`, `actor`, `at_ms`, `request_key` |
| `tender_reclassifications` | `store_id`, `reclassification_id`, `order_id`, `payment_id`, `from_tender_code`, `to_tender_code`, `amount_minor`, `reason`, `post_close`, `actor`, `at_ms`, `request_key` |
| `post_close_variances` | `store_id`, `variance_id`, `register_id`, `session_id`, `order_id`, `tender_code`, `delta_minor`, `reason`, `recorded_by`, `at_ms`, `request_key` |
| `z_close_links` | `store_id`, `register_id`, `session_id`, `report`, `local_day`, `currency`, `start_ms`, `end_ms`, `fingerprint`, `summary_json`, `archived_by`, `archived_at_ms` |
| `sale_bundles` | `store_id`, `order_id`, `line_id`, `selection_json` |
| `sale_tiers` | `store_id`, `order_id`, `schedule_id`, `schedule_revision`, `company_id`, `priority`, `total_scaled`, `losing_coupon_id`, `losing_coupon_revision`, `losing_coupon_fingerprint` |
| `sale_discount_evidence` | `store_id`, `order_id`, `company_id`, `manual_coupon_id`, `manual_coupon_revision`, `manual_fingerprint` |

## baskrel_previews

Created by `baskrel-previews-postgres`.

| Table | Columns |
| --- | --- |
| `documents` | `digest`, `store`, `epoch`, `session_id`, `permissions`, `issued_ms`, `expires_ms`, `kind`, `body` |

## baskrel_privacy

Created by `baskrel-privacy-postgres`.

| Table | Columns |
| --- | --- |
| `retention_policies` | `store`, `inactive_account_days`, `order_pii_retention_days`, `forms_retention_days`, `mail_retention_days`, `marketing_retention_days`, `revision`, `updated_by`, `updated_at_ms` |
| `erasure_audit` | `id`, `store`, `request_key`, `subject_digest`, `actor`, `at_ms`, `summary_json` |

## baskrel_reports

Created by `baskrel-reports-postgres`. Migration 0003 records authority for each staff schedule and binds its runs to the source records and delivery. Existing schedules stay on their original path. Migration 0004 adds private [variant cost history](operations/reporting.md#variant-costs) without backfilling older orders. Migration 0005 adds private [assortment costs](operations/reporting.md#assortment-costs). Each snapshot keeps the stock and extra parent rates known at acceptance, including missing rates.

| Table | Columns |
| --- | --- |
| `revisions` | `store`, `report_key`, `revision`, `actor`, `at_ms`, `definition` |
| `cost_edits` | `store`, `stream`, `revision`, `request`, `actor`, `amount`, `currency`, `unit`, `reason`, `recorded_at` |
| `sale_costs` | `store`, `order_id`, `revision`, `line_id`, `variant`, `currency`, `unit`, `standard_revision`, `amount` |
| `composition_costs` | `store`, `order_id`, `rates` |
| `digest_schedules` | `store`, `digest_key`, `cadence`, `zone`, `from_email`, `recipients`, `include_csv`, `enabled`, `revision`, `updated_by`, `updated_at_ms`, `staff`, `report_key`, `report_revision`, `author_profile`, `authority` |
| `digest_runs` | `store`, `digest_key`, `period_key`, `cadence`, `zone`, `start_ms`, `end_ms`, `from_email`, `content_sha256`, `recipients`, `recipient_count`, `outbox_ids`, `recorded_at_ms`, `staff_revision`, `record_digests`, `delivery_binding` |

## baskrel_search

Created by `baskrel-search-postgres`. Generic documents and catalogue builds share the [database limits](products/search.md#store-search-limits). For the catalogue, `offers.attributes` combines reachable values across groups. Only `offer_groups` preserves the winning combinations. [Catalogue reads](products/search.md#browse-the-public-catalogue) apply the live build and pending withdrawals to both cards and counts.

| Table | Columns |
| --- | --- |
| `documents` | `store`, `doc_id`, `revision`, `sku`, `title`, `body`, `visibility`, `availability`, `price_cents`, `currency`, `categories`, `tags`, `normalized_text`, `trigrams`, `dictionary`, `search_vector`, `updated_at_ms` |
| `document_attributes` | `store`, `doc_id`, `attr_key`, `attr_value` |
| `document_revisions` | `store`, `doc_id`, `revision`, `deleted`, `updated_at_ms` |
| `search_limits` | `singleton`, `max_concurrent`, `statement_timeout_ms`, `revision` |
| `product_revisions` | `store`, `channel`, `currency`, `build`, `product`, `generation`, `deleted` |
| `products` | `store`, `channel`, `currency`, `build`, `product`, `generation`, `title`, `representative_variant`, `sku`, `price_cents`, `availability`, `availability_buckets`, `attributes`, `categories`, `tags`, `updated_at_ms`, `dictionary`, `normalized_text`, `trigrams`, `search_vector` |
| `offers` | `store`, `channel`, `currency`, `build`, `product`, `variant`, `sku`, `title`, `price_cents`, `availability`, `updated_at_ms`, `attributes`, `choice_text`, `ordinary_text`, `ordinary_vector`, `normalized_text`, `trigrams`, `search_vector` |
| `offer_groups` | `store`, `channel`, `currency`, `build`, `product`, `variant`, `ordinal`, `attributes` |
| `refresh_work` | `id`, `store`, `channel`, `currency`, `product`, `withdrawal`, `variant`, `created_at_ms` |
| `search_builds` | `store`, `channel`, `currency`, `live`, `staging`, `scan_complete` |
| `product_generations` | `store`, `channel`, `currency`, `product`, `generation`, `withdrawn` |

## baskrel_seo

Created by `baskrel-seo-postgres`.

| Table | Columns |
| --- | --- |
| `redirects` | `store`, `id`, `pattern`, `kind`, `status`, `target`, `priority`, `enabled`, `hit_count`, `last_hit_ms`, `revision`, `updated_at_ms` |
| `editorial_overrides` | `store`, `canonical_path`, `title_override`, `description_override`, `robots_index`, `robots_follow`, `robots_noarchive`, `robots_nosnippet`, `primary_category`, `canonical_url_override`, `og_image_override`, `revision`, `updated_at_ms`, `focus_keyword`, `secondary_keywords`, `meta_keywords_override`, `og_title_override`, `og_description_override`, `og_image_alt_override`, `twitter_card_override`, `twitter_title_override`, `twitter_description_override`, `twitter_image_override`, `robots_noimageindex`, `robots_max_snippet`, `robots_max_image_preview`, `robots_max_video_preview`, `sitemap_exclude`, `notes` |
| `site_settings` | `store`, `settings_json`, `revision`, `updated_at_ms` |

## baskrel_sequences

Created by `baskrel-sequences-postgres`.

| Table | Columns |
| --- | --- |
| `counters` | `store_id`, `sequence_name`, `prefix`, `min_width`, `start_at`, `next_value` |
| `allocations` | `store_id`, `sequence_name`, `request_key`, `allocated_value`, `formatted` |

## baskrel_shipping

Created by `baskrel-shipping-postgres`.

| Table | Columns |
| --- | --- |
| `settings` | `store`, `revision`, `settings` |

## baskrel_tax

Created by `baskrel-tax-postgres`.

| Table | Columns |
| --- | --- |
| `schedules` | `schedule_id`, `country`, `region`, `postal_prefix`, `tax_class`, `kind`, `effective_from_ms`, `effective_to_ms` |
| `schedule_rates` | `revision_id`, `schedule_id`, `code`, `ppm`, `compound`, `priority` |

## baskrel_templates

Created by `baskrel-templates-postgres`.

| Table | Columns |
| --- | --- |
| `revisions` | `store`, `kind`, `template_key`, `revision`, `actor`, `template` |
| `schedules` | `store`, `kind`, `template_key`, `revision`, `start_at_ms`, `end_at_ms`, `priority`, `enabled` |
