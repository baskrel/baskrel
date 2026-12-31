//! 12-month synthetic web checkout and storefront operations workflow.
//!
//! Uses non-overlapping entity IDs in `WEB_ID_BASE..2_000_000` so web,
//! back-office (`2_000_000..`), and POS (`3_000_000..`) workflows share
//! `scenario.location_id` without collisions.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::time::{Duration, UNIX_EPOCH};

use baskrel_cart::{Kind as CartKind, Line as CartLine, Promotion, Quote, quote as quote_cart};
use baskrel_catalog::bundle::{AllowedChild, BundleDefinition, BundlePick, BundleSelection};
use baskrel_catalog::options::{
    OptionChoice as CatalogOptionChoice, OptionGroup as CatalogOptionGroup, OptionScope,
    ProductFeeOverride, SelectionMode,
};
use baskrel_catalog::units::OrderBounds;
use baskrel_catalog_postgres::{
    AttachmentRecord, BoundOptionSelection, CATEGORY_TAXONOMY, ProductInput, ProductStatus,
    TaxonomyTermInput, VariantInput, VariantStatus, assign_product_term, expand_bundle_from_db,
    load_option_group, load_order_line_attachments, load_product_fee_override, load_variant,
    resolve_and_bind_options, upsert_bundle, upsert_option_group, upsert_product,
    upsert_product_fee_override, upsert_taxonomy_term, upsert_variant,
};
use baskrel_companies::{
    Agreement, Buyer as CompanyBuyer, Challenge, Channel as CompanyChannel,
    Choice as CompanyChoice, HumanVerifier, Period, Permission, Standing,
};
use baskrel_companies_postgres::{
    BootstrapManagerInput, CompanyInput, bootstrap_initial_manager, checkout as company_checkout,
    list_memberships_for_buyer, purchase as company_purchase, revoke_all_for_buyer, upsert_company,
};
use baskrel_coupons::allocation::{
    GiftCardAllocationItem, GiftCardAllocationRequest, GiftCardAllocationTransition,
    GiftCardAllocator,
};
use baskrel_coupons::tier::{TierDiscountRule, WinningDiscount, select_winning_discount};
use baskrel_coupons::usage::{CouponUsageRequest, CouponUsageStore, CouponUsageTransition};
use baskrel_coupons::{Benefit, Context as CouponContext, Line as CouponLine, Rule as CouponRule};
use baskrel_coupons_postgres::{
    PgCouponUsageStore, count_active_usage, load_rule_by_id, select_buyer_tier_discount,
    upsert_rule, upsert_tier_schedule,
};
use baskrel_customer_accounts_postgres::{
    AccountEventKind, ApprovalStatus, ProfileFieldDefInput, RegistrationInput, TierDefInput,
    block_account_and_revoke_delegations, checkout_signup_and_guard, enforce_login_standing,
    list_account_events, load_account, set_approval_status, unblock_account,
    upsert_profile_field_def, upsert_tier_def, verify_session_revision,
};
use baskrel_customer_postgres::Authority as CustomerAuthority;
use baskrel_feeds::analytics::{
    AnalyticsConsent, AnalyticsEvent, AnalyticsEventKind, AnalyticsItem, dispatch_analytics_event,
};
use baskrel_feeds::catalog_feed::{
    FeedAvailability, FeedFormat, FeedItem, FeedSchedule, FeedScheduler,
};
use baskrel_forms::{
    AbuseContext, ContactInquiry, HoneypotAndTimingGuard, InquiryPayload, validate_inquiry,
};
use baskrel_forms_postgres::{ForwardingConfig, submit_checked_with_mail};
use baskrel_gift_cards_postgres::{
    Card as GiftCard, GiftCardDeliveryRequest, IssuanceItem, PgGiftCardAllocator,
    balance as gift_card_balance, enqueue_gift_card_delivery, issue_batch, redeemed_all,
};
use baskrel_inventory::{Action as InventoryAction, ReturnDisposition, State as StockState};
use baskrel_inventory_postgres::{
    Correction as StockCorrection, Key as StockKey, allocate_restock_to_obligations,
    availability as stock_availability, capture_fulfilled_obligation, correct as correct_stock,
    load_opening, record_obligation, reserve as reserve_stock, set_backorder_allowed,
    transition_receipt,
};
use baskrel_mail::{ClaimTokenLink, MailCategory, OutboundMessage, RetryPolicy, Sensitivity};
use baskrel_mail_postgres::worker::process_outbox;
use baskrel_mail_postgres::{OutboxStatus, list_delivery_audit, load_outbox_item};
use baskrel_marketing::abandoned_cart::{AbandonedCartPolicy, CartActivity};
use baskrel_marketing::anniversary::{AnniversaryCandidate, AnniversaryPolicy};
use baskrel_marketing::subject_key_hash;
use baskrel_marketing::winback::{BuyerActivity, Weekday, WinbackPolicy};
use baskrel_marketing_postgres::{
    PgConsentLedger, TriggerOutcome, attribute_abandoned_cart_conversion,
    cleanup_expired_anniversary_coupons, load_trigger, reconcile_mail_trigger_status,
    record_opt_in, record_unsubscribe, run_abandoned_cart_with_mail,
    run_anniversary_with_coupon_and_mail, run_winback_with_mail,
};
use baskrel_media_store::{
    MediaDigest, MediaStore, MediaType, RetrievalScope, RetrievalToken, SigningKey, UploadPolicy,
    validate_upload,
};
use baskrel_oauth::{Client as OAuthClient, Server as OAuthServer};
use baskrel_orders::{Action as OrderAction, Order, Reason, Stamp};
use baskrel_orders_postgres::{
    Command as OrderCommand, LineMetadata, StockComponent, accept as accept_order,
    apply as apply_order, load as load_order, reconcile as reconcile_order, reconcile_refund,
    request_capture_from_authorization, return_bundle_line, return_line, save_line_metadata,
    save_stock_components_classified,
};
use baskrel_payments::OverCapturePolicy;
use baskrel_payments::eligibility::{
    AccountStanding as PaymentStanding, PaymentEligibilityPolicy, PaymentTierPolicy,
};
use baskrel_payments::gateway::{
    AuthorizeRequest, CaptureRequest, GatewayOutcome, PaymentGateway, RefundRequest,
};
use baskrel_payments_moneris::{
    Credentials as MonerisCredentials, Environment as MonerisEnvironment, MonerisCodec,
    MonerisGateway,
};
use baskrel_payments_postgres::worker::{
    PaymentInquiryPolicy, poll_pending_attempts, reconcile_pending_authorization_ops,
};
use baskrel_payments_postgres::{resolve_authorize, start_authorize};
use baskrel_pricing::{SellingUnit, Tier as PriceTier};
use baskrel_rate_limit::{CheckoutLimiter, Decision as RateDecision, LimitKey, RateLimitPolicy};
use baskrel_search::{
    Availability as SearchAvailability, Dictionary, FacetFilter, SearchDocument, SearchQuery,
    SortOrder, Visibility as SearchVisibility,
};
use baskrel_search_postgres::{ExtensionConfig, search as pg_search, upsert as pg_search_upsert};
use baskrel_seo::editorial::{EditorialOverride, RobotsDirective, apply_editorial};
use baskrel_seo::redirects::{RedirectKind, RedirectRule, RedirectStatus};
use baskrel_seo::{
    Offer as SeoOffer, Page as SeoPage, Product as SeoProduct, SitemapEntry, sitemap_index,
};
use baskrel_seo_postgres::{resolve_and_record_hit, upsert_editorial, upsert_redirect};
use baskrel_shipping::eligibility::{
    AccountStanding as ShippingStanding, ShippingEligibilityPolicy,
    TierPolicy as ShippingTierPolicy,
};
use baskrel_shipping::zones::{
    CartItemClass, Destination as ShippingDestination, FreeShippingPolicy, PostalPattern,
    RateFormula, ServiceKind, ServiceRate, Zone, ZoneRule, ZoneTable, evaluate_free_shipping,
    resolve_and_quote,
};
use baskrel_tax::{RoundAt, Treatment};
use baskrel_tax_postgres::{
    Jurisdiction, RateInput, RuleKind as TaxRuleKind, ScheduleInput, define_schedule,
    resolve as resolve_tax,
};
use baskrel_template_mcp::content::{PageBlockContent, ScheduleWindow, ScheduledNoticeContent};
use baskrel_templates_postgres::{
    ContentSchedule, Kind as TemplateKind, Scope as TemplateScope, append as append_template,
    append_scheduled, load_active, load_page_block,
};
use baskrel_values::{ExactAmount, Money, Quantity, UnitPrice};
use http::Request as HttpRequest;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection, PgPool};

use crate::cluster::SEARCH_EXT_SCHEMA;
use crate::effects::{Effects, SimulatedMonerisExchange};
use crate::replay::StepRecorder;
use crate::scenario::{Product, ProductKind, Scenario};
use crate::{Cad, Outcome, Seen, cad, cad_bytes, record, text, units};

pub const WEB_ID_BASE: i64 = 1_000_000;
const MONERIS_ACCOUNT: &str = "bp-web-cad";
const MONERIS_STORE_ID: &str = "bp-moneris-store";
const MONERIS_API_TOKEN: &str = "bp-moneris-token-synthetic";
const MONERIS_TZ_OFFSET_MINUTES: i32 = -300;
const WEB_CHANNEL: &str = "web";
const B2B_AGREEMENT_ID: u64 = 1_004_301;
const TAX_CLASS_SHIPPING: u64 = 1;
const SHIPPING_CLASS_CHILLED: u64 = 2;
const SHIPPING_ZONE_CA_ON: u64 = 10;
const SHIPPING_ZONE_CA_QC: u64 = 20;
const SHIPPING_SERVICE_STD: u64 = 1;
const SHIPPING_SERVICE_FREE: u64 = 2;

const CAT_PANTRY: i64 = 1_001_001;
const CAT_SWEETS: i64 = 1_001_002;
const CAT_GIFTS: i64 = 1_001_003;

const OPT_GROUP_WRAP: i64 = 1_002_001;
const OPT_CHOICE_RIBBON: i64 = 1_002_101;
const OPT_CHOICE_CARD_UPLOAD: i64 = 1_002_102;

const COMPANY_ID: u64 = 1_004_001;
const MEMBERSHIP_MANAGER_ID: u64 = 1_004_101;
const MEMBERSHIP_BLOCKED_ID: u64 = 1_004_102;
const EVIDENCE_ID: u64 = 1_004_201;

const ACCT_B2B_APPROVED: u64 = 1_005_001;
const ACCT_PENDING_SIGNUP: u64 = 1_005_002;
const ACCT_BLOCKED_BUYER: u64 = 1_005_003;
const ACCT_MARKETING_BUYER: u64 = 1_005_004;

const COUPON_WINTER10_ID: u64 = 1_006_001;
const COUPON_FLAT500_ID: u64 = 1_006_002;
const COUPON_HOLIDAY15_ID: u64 = 1_006_003;
const COUPON_ANNIVERSARY_ID: u64 = 1_006_101;
const TIER_SCHEDULE_ID: u64 = 1_006_201;

const ORDER_GUEST_EXACT: i64 = 1_010_001;
const ORDER_B2B_COUPON: i64 = 1_010_002;
const ORDER_GIFT_CARD_ISSUE: i64 = 1_010_003;
const ORDER_MULTI_GC_REDEEM: i64 = 1_010_004;
const ORDER_OVER_CAPTURE: i64 = 1_010_005;
const ORDER_UNCERTAIN_CAPTURE: i64 = 1_010_006;
const ORDER_BUNDLE_RETURN: i64 = 1_010_007;
const ORDER_OPTION_ADDON: i64 = 1_010_008;
const ORDER_RETURNS_CREDIT: i64 = 1_010_009;
const ORDER_BACKORDER: i64 = 1_010_010;
const ORDER_BACKORDER_2: i64 = 1_010_011;
const ORDER_BACKORDER_DEPLETE: i64 = 1_010_012;
const ORDER_BLOCKED_BUYER_READ: i64 = 1_010_013;
const ORDER_REJECTED_SIGNUP: i64 = 1_010_099;

const AUTH_OP_GUEST: u64 = 1_020_001;
const AUTH_OP_OVER_CAP: u64 = 1_020_005;
const AUTH_OP_UNCERTAIN: u64 = 1_020_006;
const PAY_GUEST_CAPTURE: u64 = 1_021_001;
const PAY_OVER_CAP_FIRST: u64 = 1_021_005;
const PAY_UNCERTAIN_CAPTURE: u64 = 1_021_007;
const PAY_RETURNS_CAPTURE: u64 = 1_021_009;
const PAY_RETURNS_REFUND: u64 = 1_022_009;
const AUTH_OP_RETURNS: u64 = 1_020_009;

const REDIRECT_301_ID: u64 = 1_040_001;
const REDIRECT_302_ID: u64 = 1_040_002;
const REDIRECT_410_ID: u64 = 1_040_003;
const REDIRECT_301_PATTERN_ID: u64 = 1_040_004;

const CART_CONVERTED_ID: u64 = 1_050_001;
const SEARCH_DOC_BASE: u64 = 1_060_000;

const OAUTH_CLIENT_ID: u64 = 1_070_001;
const OAUTH_PROOF_ID: i64 = 1_070_101;
const OAUTH_SCOPE: &str = "orders.read";
const WEB_STOCK_HORIZON_MS: i64 = 20 * 365 * 86_400_000;
const BACKORDER_DEPLETE_RES_KEY: &str = "web-bo-deplete-1010012";
const BACKORDER_REQ_1: &str = "web-bo-1010010-1";
const BACKORDER_REQ_2: &str = "web-bo-1010010-2";
const BACKORDER_RESTOCK_KEY: &str = "web-restock-1010010";
const BACKORDER_COUNT_KEY: &str = "web-restock-count-1010010";

const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

/// Deterministic handles and audit tokens produced by the web workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebState {
    pub order_ids: Vec<i64>,
    pub rejected_signup_order_id: i64,
    pub pending_signup_account_id: u64,
    pub approved_b2b_account_id: u64,
    pub blocked_buyer_id: u64,
    pub blocked_buyer_customer_id: u64,
    pub blocked_buyer_company_id: u64,
    pub blocked_buyer_membership_id: u64,
    pub gift_card_claim_secrets: Vec<String>,
    pub gift_card_digests: Vec<[u8; 32]>,
    pub unsubscribed_trigger_key: String,
    pub converted_cart_trigger_key: String,
    pub winback_trigger_key: String,
    pub anniversary_trigger_key: String,
    pub anniversary_coupon_id: u64,
    pub uncertain_capture_order_id: i64,
    pub uncertain_capture_payment_id: u64,
    pub bundle_order_id: i64,
    pub option_addon_order_id: i64,
    pub returns_credit_order_id: i64,
    pub backorder_order_id: i64,
    pub backorder_request_key: String,
    pub backorder_second_request_key: String,
    pub backorder_variant_id: i64,
    pub form_idempotency_key: String,
    pub form_mail_idempotency_key: String,
    pub mail_idempotency_keys: Vec<String>,
    pub mail_outbox_ids: Vec<i64>,
    pub redirect_ids: Vec<u64>,
    pub search_doc_ids: Vec<u64>,
    pub attachment_digest_hex: String,
    pub attachment_order_line: (i64, u64, i64, i64),
    pub schedule_banner_key: String,
    pub schedule_popup_key: String,
    pub page_block_key: String,
}

fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    Sha256::digest(input).into()
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn deterministic_secret(label: &str) -> String {
    hex_encode(&sha256_bytes(label.as_bytes()))
}

fn gift_card_pair(store_id: u64) -> (Vec<String>, Vec<[u8; 32]>) {
    let secrets: Vec<String> = (1..=2)
        .map(|idx| deterministic_secret(&format!("bp-gc-claim:{store_id}:{idx}")))
        .collect();
    let digests = secrets.iter().map(|s| sha256_bytes(s.as_bytes())).collect();
    (secrets, digests)
}

fn media_signing_key(store_id: u64) -> SigningKey {
    SigningKey::new(sha256_bytes(
        format!("bp-media-signing-key:{store_id}").as_bytes(),
    ))
    .expect("32-byte signing key valid")
}

fn attachment_digest() -> MediaDigest {
    let policy = UploadPolicy {
        max_bytes: 1024 * 1024,
        allowed_types: vec![MediaType::Png],
    };
    validate_upload(
        &policy,
        "note-card.png",
        Some("image/png"),
        TINY_PNG.to_vec(),
    )
    .expect("tiny png valid")
    .digest()
}

fn capture_resolution(
    attempt: baskrel_orders::payments::Attempt<Cad>,
    outcome: GatewayOutcome,
) -> Outcome<baskrel_orders::payments::Resolution<Cad>> {
    match outcome {
        GatewayOutcome::Approved {
            provider_ref,
            occurred_ms,
        } => Ok(baskrel_orders::payments::Resolution {
            attempt,
            outcome: baskrel_orders::payments::Outcome::Captured {
                reference: provider_ref.encode(),
            },
            occurred_ms,
        }),
        GatewayOutcome::Declined { occurred_ms, .. } => Ok(baskrel_orders::payments::Resolution {
            attempt,
            outcome: baskrel_orders::payments::Outcome::Declined,
            occurred_ms,
        }),
        other => Err(format!("unexpected capture outcome: {other:?}")),
    }
}

fn refund_resolution(
    attempt: baskrel_orders::payments::Attempt<Cad>,
    outcome: GatewayOutcome,
) -> Outcome<baskrel_orders::payments::Resolution<Cad>> {
    match outcome {
        GatewayOutcome::Approved {
            provider_ref,
            occurred_ms,
        } => Ok(baskrel_orders::payments::Resolution {
            attempt,
            outcome: baskrel_orders::payments::Outcome::Refunded {
                reference: provider_ref.encode(),
            },
            occurred_ms,
        }),
        GatewayOutcome::Declined { occurred_ms, .. } => Ok(baskrel_orders::payments::Resolution {
            attempt,
            outcome: baskrel_orders::payments::Outcome::Declined,
            occurred_ms,
        }),
        other => Err(format!("unexpected refund outcome: {other:?}")),
    }
}

fn stock_expiry_ms(scenario: &Scenario) -> i64 {
    scenario.milestones.next_year_open + WEB_STOCK_HORIZON_MS
}

fn oauth_client_secret(store_id: u64) -> String {
    url_safe_b64(&sha256_bytes(
        format!("bp-oauth-client-secret:{store_id}").as_bytes(),
    ))
}

fn oauth_pkce_verifier(store_id: u64) -> String {
    url_safe_b64(&sha256_bytes(
        format!("bp-oauth-pkce-verifier:{store_id}").as_bytes(),
    ))
}

fn std_b64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

async fn lock_order_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    order_id: i64,
) -> Outcome<()> {
    let exists: Option<i64> = sqlx::query_scalar(
        "SELECT order_id FROM baskrel_orders.orders WHERE order_id = $1 FOR UPDATE",
    )
    .bind(order_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(text)?;
    if exists.is_none() {
        return Err(format!("order {order_id} missing before payment lock"));
    }
    Ok(())
}

async fn capture_stock_checked(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    res_key: &str,
    expect_replayed: bool,
) -> Outcome<()> {
    let receipt = transition_receipt(tx, res_key, InventoryAction::Capture)
        .await
        .map_err(text)?;
    if receipt.value != StockState::Captured || receipt.replayed != expect_replayed {
        return Err(format!(
            "stock transition mismatch for {res_key}: got state={:?} replayed={} (expected Captured, replayed={expect_replayed})",
            receipt.value, receipt.replayed
        ));
    }
    Ok(())
}

fn moneris_gateway(
    exchange: &SimulatedMonerisExchange,
) -> Outcome<MonerisGateway<SimulatedMonerisExchange, Cad>> {
    exchange.set_timezone_offset_minutes(MONERIS_TZ_OFFSET_MINUTES);
    let codec = MonerisCodec::new(MonerisCredentials {
        store_id: MONERIS_STORE_ID.to_owned(),
        api_token: MONERIS_API_TOKEN.to_owned(),
        environment: MonerisEnvironment::Sandbox,
        timezone_offset_minutes: MONERIS_TZ_OFFSET_MINUTES,
    })
    .map_err(text)?;
    MonerisGateway::new(codec, exchange.clone(), MONERIS_ACCOUNT, Cad).map_err(text)
}

fn find_sku<'a>(scenario: &'a Scenario, sku: &str) -> Outcome<&'a Product> {
    scenario
        .products
        .iter()
        .find(|p| p.sku == sku)
        .ok_or_else(|| format!("missing SKU {sku} in scenario"))
}

fn owner_actor(scenario: &Scenario) -> u64 {
    scenario.staff[0].actor_id as u64
}

fn fulfillment_actor(scenario: &Scenario) -> u64 {
    scenario
        .staff
        .get(2)
        .map_or(scenario.staff[0].actor_id as u64, |s| s.actor_id as u64)
}

fn finance_actor(scenario: &Scenario) -> u64 {
    scenario
        .staff
        .get(3)
        .map_or(scenario.staff[0].actor_id as u64, |s| s.actor_id as u64)
}

fn consent_subject_for(buyer_id: i64) -> String {
    format!("buyer:{buyer_id}")
}

fn abandoned_cart_policy() -> AbandonedCartPolicy {
    AbandonedCartPolicy {
        delay_ms: 3_600_000,
        cooldown_ms: 86_400_000,
        max_cart_age_ms: 7 * 86_400_000,
        attribution_window_ms: 3 * 86_400_000,
    }
}

fn winback_policy() -> WinbackPolicy {
    WinbackPolicy {
        inactivity_window_ms: 30 * 86_400_000,
        allowed_weekdays: BTreeSet::from([
            Weekday::Mon,
            Weekday::Tue,
            Weekday::Wed,
            Weekday::Thu,
            Weekday::Fri,
            Weekday::Sat,
            Weekday::Sun,
        ]),
        cooldown_ms: 30 * 86_400_000,
        utc_offset_minutes: -300,
    }
}

fn anniversary_policy() -> AnniversaryPolicy {
    AnniversaryPolicy {
        coupon_benefit: Benefit::FixedCart(Money::from_minor(1000, cad_bytes())),
        currency: cad_bytes(),
        minimum_spend: Some(Money::from_minor(2500, cad_bytes())),
        // Minted Feb 28 17:00 UTC, dispatched Nov 3 06:00 UTC, cleaned up Jan 1 04:59:59 UTC.
        coupon_ttl_sec: 270 * 86_400,
        code_prefix: "BPANN".to_owned(),
        leap_day_as_feb_28: true,
        recipient_required: false,
    }
}

fn anniversary_mail_message(
    domain: &str,
    trigger_key: &str,
    buyer_id: i64,
    to: &str,
    coupon_code: &str,
) -> OutboundMessage {
    OutboundMessage {
        idempotency_key: format!("marketing:{trigger_key}"),
        event_key: "marketing.anniversary".to_owned(),
        category: MailCategory::Marketing,
        sensitivity: Sensitivity::Standard,
        from_email: format!("hello@{domain}"),
        to_email: to.to_owned(),
        reply_to: None,
        consent_subject: Some(consent_subject_for(buyer_id)),
        subject: "Happy anniversary from Boreal Pantry".to_owned(),
        text_body: format!("Enjoy your anniversary reward code {coupon_code}."),
        html_body: None,
        unsubscribe_url: Some(format!("https://{domain}/unsubscribe/anniversary")),
        attachments: Vec::new(),
    }
}

fn form_forwarding(scenario: &Scenario) -> ForwardingConfig {
    ForwardingConfig {
        from_email: format!("storefront@{}", scenario.merchant_domain),
        staff_to_email: scenario.staff[0].email.clone(),
    }
}

fn sample_contact_inquiry(scenario: &Scenario) -> Outcome<baskrel_forms::ValidatedInquiry> {
    validate_inquiry(InquiryPayload::Contact(ContactInquiry {
        name: "Maya Chen".to_owned(),
        email: scenario.buyers[0].email.clone(),
        phone: Some("416-555-0192".to_owned()),
        subject: "Gift box lead time".to_owned(),
        message: "Do pantry boxes ship chilled during summer?".to_owned(),
    }))
    .map_err(text)
}

fn build_product_quote(
    lines: Vec<CartLine<'_, Cad, i64>>,
    promotion: Promotion<'_, Cad>,
) -> Outcome<Quote<Cad, i64>> {
    quote_cart(&lines, promotion, RoundAt::Line).map_err(text)
}

fn unit_product_line<'a>(
    line_id: u64,
    unit_minor: i64,
    variant_id: i64,
    qty: i64,
    treatment: Treatment<'a>,
) -> CartLine<'a, Cad, i64> {
    CartLine {
        id: line_id,
        kind: CartKind::Product {
            unit_price: UnitPrice {
                price: cad(unit_minor),
                unit: variant_id,
            },
            quantity: Quantity::from_thousandths(units(qty), variant_id),
            eligible: true,
        },
        treatment,
    }
}

fn shipping_line(line_id: u64, fee_minor: i64, treatment: Treatment<'_>) -> CartLine<'_, Cad, i64> {
    CartLine {
        id: line_id,
        kind: CartKind::Shipping(cad(fee_minor)),
        treatment,
    }
}

fn fee_line(line_id: u64, fee_minor: i64, treatment: Treatment<'_>) -> CartLine<'_, Cad, i64> {
    CartLine {
        id: line_id,
        kind: CartKind::Fee(cad(fee_minor)),
        treatment,
    }
}

struct AlwaysApproveVerifier {
    evidence_id: u64,
}

impl HumanVerifier for AlwaysApproveVerifier {
    fn consume(&mut self, _expected: &Challenge<'_>) -> Option<u64> {
        Some(self.evidence_id)
    }
}

/// Reconstruct [`WebState`] deterministically from [`Scenario`] alone.
pub fn state_for(scenario: &Scenario) -> WebState {
    let store = scenario.store_id;
    let (gift_card_claim_secrets, gift_card_digests) = gift_card_pair(store);
    let form_idempotency_key = format!("web-form-{store}-001");
    let form_mail_idempotency_key = format!("form:{form_idempotency_key}");
    let converted_cart_trigger_key = format!("abandoned_cart:{store}:{CART_CONVERTED_ID}");
    let winback_subject = consent_subject_for(scenario.buyers[3].buyer_id);
    let winback_trigger_key = format!(
        "winback:{store}:{}:{}",
        subject_key_hash(&winback_subject),
        scenario.milestones.jan_open
    );
    let unsub_subject = consent_subject_for(scenario.buyers[4].buyer_id);
    let unsubscribed_trigger_key = format!(
        "winback:{store}:{}:{}",
        subject_key_hash(&unsub_subject),
        scenario.milestones.jan_open
    );
    let anniv_subject = consent_subject_for(scenario.buyers[0].buyer_id);
    let anniversary_trigger_key = format!(
        "anniversary:{store}:{}:2024",
        subject_key_hash(&anniv_subject)
    );
    let mail_idempotency_keys = vec![
        format!("web-gc-mail-{store}-1"),
        format!("web-gc-mail-{store}-2"),
        form_mail_idempotency_key.clone(),
        format!("marketing:{converted_cart_trigger_key}"),
        format!("marketing:{winback_trigger_key}"),
        format!("marketing:{unsubscribed_trigger_key}"),
        format!("marketing:{anniversary_trigger_key}"),
    ];
    let backorder_variant_id = scenario
        .products
        .iter()
        .find(|p| p.sku == "BP-TEA-100G")
        .map_or(1008, |p| p.variant_id);

    WebState {
        order_ids: vec![
            ORDER_GUEST_EXACT,
            ORDER_B2B_COUPON,
            ORDER_GIFT_CARD_ISSUE,
            ORDER_MULTI_GC_REDEEM,
            ORDER_OVER_CAPTURE,
            ORDER_UNCERTAIN_CAPTURE,
            ORDER_BUNDLE_RETURN,
            ORDER_OPTION_ADDON,
            ORDER_RETURNS_CREDIT,
            ORDER_BACKORDER,
            ORDER_BACKORDER_2,
            ORDER_BACKORDER_DEPLETE,
            ORDER_BLOCKED_BUYER_READ,
        ],
        rejected_signup_order_id: ORDER_REJECTED_SIGNUP,
        pending_signup_account_id: ACCT_PENDING_SIGNUP,
        approved_b2b_account_id: ACCT_B2B_APPROVED,
        blocked_buyer_id: ACCT_BLOCKED_BUYER,
        blocked_buyer_customer_id: scenario.buyers[2].buyer_id as u64,
        blocked_buyer_company_id: COMPANY_ID,
        blocked_buyer_membership_id: MEMBERSHIP_BLOCKED_ID,
        gift_card_claim_secrets,
        gift_card_digests,
        unsubscribed_trigger_key,
        converted_cart_trigger_key,
        winback_trigger_key,
        anniversary_trigger_key,
        anniversary_coupon_id: COUPON_ANNIVERSARY_ID,
        uncertain_capture_order_id: ORDER_UNCERTAIN_CAPTURE,
        uncertain_capture_payment_id: PAY_UNCERTAIN_CAPTURE,
        bundle_order_id: ORDER_BUNDLE_RETURN,
        option_addon_order_id: ORDER_OPTION_ADDON,
        returns_credit_order_id: ORDER_RETURNS_CREDIT,
        backorder_order_id: ORDER_BACKORDER,
        backorder_request_key: BACKORDER_REQ_1.to_owned(),
        backorder_second_request_key: BACKORDER_REQ_2.to_owned(),
        backorder_variant_id,
        form_idempotency_key,
        form_mail_idempotency_key,
        mail_idempotency_keys,
        mail_outbox_ids: Vec::new(),
        redirect_ids: vec![
            REDIRECT_301_ID,
            REDIRECT_302_ID,
            REDIRECT_410_ID,
            REDIRECT_301_PATTERN_ID,
        ],
        search_doc_ids: scenario
            .products
            .iter()
            .filter(|p| p.kind == ProductKind::Regular)
            .map(|p| SEARCH_DOC_BASE + p.product_id as u64)
            .collect(),
        attachment_digest_hex: attachment_digest().to_hex(),
        attachment_order_line: (
            ORDER_OPTION_ADDON,
            1,
            OPT_GROUP_WRAP,
            OPT_CHOICE_CARD_UPLOAD,
        ),
        schedule_banner_key: "summer-pantry-banner".to_owned(),
        schedule_popup_key: "leap-day-popup".to_owned(),
        page_block_key: "homepage-hero".to_owned(),
    }
}

/// Execute the 12-month 2024 web checkout and storefront operations workflow.
pub async fn run(
    db: &mut PgConnection,
    pool: &PgPool,
    scenario: &Scenario,
    effects: &Effects,
) -> Outcome<WebState> {
    let mut state = state_for(scenario);
    let m = scenario.milestones;

    effects.set_now_ms(m.jan_open);
    seed_catalog_tax_and_inventory(db, scenario)
        .await
        .map_err(|e| format!("seed_catalog_tax_and_inventory: {e}"))?;
    run_customers_and_b2b(db, scenario)
        .await
        .map_err(|e| format!("run_customers_and_b2b: {e}"))?;
    run_guest_exact_order(db, scenario, effects)
        .await
        .map_err(|e| format!("run_guest_exact_order: {e}"))?;

    effects.set_now_ms(m.feb_leap_day);
    run_promotions_and_b2b_order(db, scenario)
        .await
        .map_err(|e| format!("run_promotions_and_b2b_order: {e}"))?;

    effects.set_now_ms(m.mar_dst_spring);
    let gc_outbox = run_gift_card_issue_and_redeem(db, scenario, &state, effects)
        .await
        .map_err(|e| format!("run_gift_card_issue_and_redeem: {e}"))?;

    effects.set_now_ms(m.jun_midyear);
    run_over_capture_order(db, scenario, effects)
        .await
        .map_err(|e| format!("run_over_capture_order: {e}"))?;
    let jun_cart_outbox = run_abandoned_cart_june(db, pool, scenario, &state, effects)
        .await
        .map_err(|e| format!("run_abandoned_cart_june: {e}"))?;
    run_uncertain_capture_order(db, scenario, effects)
        .await
        .map_err(|e| format!("run_uncertain_capture_order: {e}"))?;
    attribute_abandoned_cart_june(db, scenario, &state)
        .await
        .map_err(|e| format!("attribute_abandoned_cart_june: {e}"))?;

    effects.set_now_ms(m.nov_dst_fall);
    run_bundle_and_return_order(db, scenario)
        .await
        .map_err(|e| format!("run_bundle_and_return_order: {e}"))?;
    run_option_addon_order(db, scenario, effects)
        .await
        .map_err(|e| format!("run_option_addon_order: {e}"))?;
    let ops_outbox = run_storefront_ops(db, pool, scenario, &state, effects)
        .await
        .map_err(|e| format!("run_storefront_ops: {e}"))?;

    effects.set_now_ms(m.dec_yearend - 86_400_000);
    run_returns_and_credit_order(db, scenario, effects)
        .await
        .map_err(|e| format!("run_returns_and_credit_order: {e}"))?;
    effects.set_now_ms(m.dec_yearend);
    run_backorder_lifecycle(db, scenario, &state)
        .await
        .map_err(|e| format!("run_backorder_lifecycle: {e}"))?;
    state.mail_outbox_ids = gc_outbox
        .into_iter()
        .chain(jun_cart_outbox)
        .chain(ops_outbox)
        .collect();

    Ok(state)
}

async fn seed_catalog_tax_and_inventory(db: &mut PgConnection, scenario: &Scenario) -> Outcome<()> {
    let store = scenario.store_id;
    let actor = owner_actor(scenario);
    let now_ms = scenario.milestones.jan_open;
    let loc = scenario.location_id;

    let oats = find_sku(scenario, "BP-OATS-1KG")?;
    let maple = find_sku(scenario, "BP-MAPLE-500")?;
    let truffle = find_sku(scenario, "BP-TRUFFLE-12")?;
    let caramel = find_sku(scenario, "BP-CARAMEL-250")?;
    let tea = find_sku(scenario, "BP-TEA-100G")?;
    let bundle = find_sku(scenario, "BP-BOX-PANTRY")?;

    let mut tx = db.begin().await.map_err(text)?;
    for (term_id, slug, label) in [
        (CAT_PANTRY, "pantry", "Pantry Staples"),
        (CAT_SWEETS, "sweets", "Sweet Treats"),
        (CAT_GIFTS, "gifts", "Gift Cards"),
    ] {
        upsert_taxonomy_term(
            &mut tx,
            store,
            &TaxonomyTermInput {
                term_id,
                taxonomy: CATEGORY_TAXONOMY.to_owned(),
                slug: slug.to_owned(),
                label: label.to_owned(),
            },
            None,
            actor,
            now_ms,
        )
        .await
        .map_err(text)?;
    }

    let mut opening = Vec::new();
    for product in &scenario.products {
        let slug = product.sku.to_ascii_lowercase();
        upsert_product(
            &mut tx,
            store,
            &ProductInput {
                product_id: product.product_id,
                slug,
                title: product.title_en.clone(),
                description: String::new(),
                short_description: String::new(),
                purchase_note: String::new(),
                status: ProductStatus::Published,
                tax_class: product.tax_class.clone(),
            },
            None,
            actor,
            now_ms,
        )
        .await
        .map_err(text)?;

        let sale_price_minor = if product.sku == "BP-CARAMEL-250" {
            Some(product.unit_price_minor - 150)
        } else {
            None
        };
        let shipping_class = if product.sku == "BP-TRUFFLE-12" {
            "chilled"
        } else {
            "ambient"
        };
        let stored_variant = upsert_variant(
            &mut tx,
            store,
            &VariantInput {
                variant_id: product.variant_id,
                product_id: product.product_id,
                sku: product.sku.clone(),
                description: String::new(),
                currency: cad_bytes(),
                regular_price_minor: product.unit_price_minor,
                sale_price_minor,
                shipping_class: shipping_class.to_owned(),
                selling_unit: "each".to_owned(),
                step_thousandths: 1000,
                pieces_per_unit: 1000,
                min_thousandths: 1000,
                max_thousandths: None,
                status: VariantStatus::Active,
            },
            None,
            actor,
            now_ms,
        )
        .await
        .map_err(text)?;
        if product.sku == "BP-CARAMEL-250" && !stored_variant.on_sale().map_err(text)? {
            return Err("caramel variant expected to be on sale".to_owned());
        }
        let term = match product.kind {
            ProductKind::GiftCard => CAT_GIFTS,
            ProductKind::Bundle => CAT_SWEETS,
            ProductKind::Regular if product.tax_class == "taxable" => CAT_SWEETS,
            ProductKind::Regular => CAT_PANTRY,
        };
        assign_product_term(&mut tx, store, product.product_id, term)
            .await
            .map_err(text)?;

        if product.kind == ProductKind::Regular {
            opening.push(Quantity::from_thousandths(
                units(product.initial_on_hand),
                StockKey {
                    location: loc,
                    variant: product.variant_id,
                },
            ));
        }
    }

    let _ = OrderBounds::new(
        SellingUnit::new("each".to_owned(), 1000, 1000).map_err(text)?,
        1000,
        None,
    )
    .map_err(text)?;

    upsert_bundle(
        &mut tx,
        store,
        &BundleDefinition {
            parent_variant_id: bundle.variant_id,
            min_slots: 2,
            max_slots: 2,
            fixed_price: Money::from_minor(bundle.unit_price_minor, cad_bytes()),
            tax_class: bundle.tax_class.clone(),
            allowed_children: vec![
                AllowedChild {
                    variant_id: oats.variant_id,
                    location_id: loc,
                    unit_quantity_thousandths: units(1),
                    max_per_bundle: 1,
                },
                AllowedChild {
                    variant_id: truffle.variant_id,
                    location_id: loc,
                    unit_quantity_thousandths: units(1),
                    max_per_bundle: 1,
                },
                AllowedChild {
                    variant_id: maple.variant_id,
                    location_id: loc,
                    unit_quantity_thousandths: units(1),
                    max_per_bundle: 1,
                },
            ],
        },
        true,
        None,
        actor,
        now_ms,
    )
    .await
    .map_err(text)?;

    upsert_option_group(
        &mut tx,
        store,
        &CatalogOptionGroup {
            id: OPT_GROUP_WRAP,
            scope: OptionScope::Category(CAT_SWEETS),
            name: "Gift Wrap".to_owned(),
            required: false,
            mode: SelectionMode::Multiple { min: 0, max: 2 },
            choices: vec![
                CatalogOptionChoice {
                    id: OPT_CHOICE_RIBBON,
                    label: "Kraft Ribbon".to_owned(),
                    default_fee_minor: 350,
                    requires_attachment: false,
                    allowed_media_types: Vec::new(),
                },
                CatalogOptionChoice {
                    id: OPT_CHOICE_CARD_UPLOAD,
                    label: "Custom Note Card".to_owned(),
                    default_fee_minor: 200,
                    requires_attachment: true,
                    allowed_media_types: vec!["image/png".to_owned()],
                },
            ],
        },
        true,
        None,
        actor,
        now_ms,
    )
    .await
    .map_err(text)?;

    upsert_product_fee_override(
        &mut tx,
        store,
        ProductFeeOverride {
            product_id: caramel.product_id,
            group_id: OPT_GROUP_WRAP,
            choice_id: OPT_CHOICE_RIBBON,
            fee_minor: 250,
        },
        None,
        actor,
        now_ms,
    )
    .await
    .map_err(text)?;

    load_opening(&mut tx, &opening).await.map_err(text)?;
    set_backorder_allowed(
        &mut tx,
        StockKey {
            location: loc,
            variant: tea.variant_id,
        },
        WEB_CHANNEL,
        true,
    )
    .await
    .map_err(text)?;

    for province in &scenario.provinces {
        let rates: Vec<RateInput> = province
            .rates
            .iter()
            .enumerate()
            .map(|(idx, rate)| RateInput {
                code: rate.code.clone(),
                ppm: rate.ppm,
                compound: rate.compound,
                priority: idx as i32,
            })
            .collect();
        define_schedule(
            &mut tx,
            &ScheduleInput {
                jurisdiction: Jurisdiction {
                    country: "CA".to_owned(),
                    region: Some(province.code.clone()),
                    postal_prefix: None,
                },
                tax_class: "taxable".to_owned(),
                kind: TaxRuleKind::Taxable,
                effective_from_ms: now_ms,
                effective_to_ms: None,
                rates,
            },
        )
        .await
        .map_err(text)?;
        define_schedule(
            &mut tx,
            &ScheduleInput {
                jurisdiction: Jurisdiction {
                    country: "CA".to_owned(),
                    region: Some(province.code.clone()),
                    postal_prefix: None,
                },
                tax_class: "zero_rated".to_owned(),
                kind: TaxRuleKind::ZeroRated,
                effective_from_ms: now_ms,
                effective_to_ms: None,
                rates: Vec::new(),
            },
        )
        .await
        .map_err(text)?;
        define_schedule(
            &mut tx,
            &ScheduleInput {
                jurisdiction: Jurisdiction {
                    country: "CA".to_owned(),
                    region: Some(province.code.clone()),
                    postal_prefix: None,
                },
                tax_class: "non_taxable".to_owned(),
                kind: TaxRuleKind::Exempt,
                effective_from_ms: now_ms,
                effective_to_ms: None,
                rates: Vec::new(),
            },
        )
        .await
        .map_err(text)?;
    }

    tx.commit().await.map_err(text)?;

    // Verify fail-closed shipping & payment eligibility policies.
    let ship_policy = ShippingEligibilityPolicy::new([
        ShippingTierPolicy::active_only("retail", [SHIPPING_SERVICE_STD]).map_err(text)?,
        ShippingTierPolicy::active_only("wholesale", [SHIPPING_SERVICE_STD, SHIPPING_SERVICE_FREE])
            .map_err(text)?,
    ])
    .map_err(text)?;
    let pay_policy = PaymentEligibilityPolicy::new([
        PaymentTierPolicy::active_only("retail", ["moneris_card"]).map_err(text)?,
        PaymentTierPolicy::active_only("wholesale", ["moneris_card", "net_terms"]).map_err(text)?,
    ])
    .map_err(text)?;
    let (ship_zones, ship_rates) = shipping_zones_and_rates(now_ms)?;
    let (_, sample_offers) = resolve_and_quote(
        &ship_zones,
        &ShippingDestination {
            country: "CA".to_owned(),
            region: Some("ON".to_owned()),
            postal_code: Some("M5V 2T6".to_owned()),
        },
        cad(5_000),
        false,
        &ship_rates,
        UNIX_EPOCH + Duration::from_millis(now_ms as u64),
    )
    .map_err(text)?;
    let single_offer = sample_offers
        .into_iter()
        .find(|o| o.rate.service == SHIPPING_SERVICE_STD)
        .ok_or_else(|| "missing standard shipping offer for eligibility check".to_owned())?;
    let active_filtered = ship_policy
        .filter_computed_offers::<Cad>(
            "retail",
            ShippingStanding::Active,
            std::slice::from_ref(&single_offer),
        )
        .map_err(text)?;
    if active_filtered.len() != 1 {
        return Err(format!(
            "active shipping standing must allow 1 standard offer, got {}",
            active_filtered.len()
        ));
    }
    if ship_policy
        .filter_computed_offers::<Cad>(
            "retail",
            ShippingStanding::Pending,
            std::slice::from_ref(&single_offer),
        )
        .is_ok()
    {
        return Err("pending shipping standing must fail closed".to_owned());
    }
    if pay_policy
        .check_method("wholesale", PaymentStanding::Blocked, "net_terms")
        .is_ok()
    {
        return Err("blocked payment standing must fail closed".to_owned());
    }
    Ok(())
}

async fn run_customers_and_b2b(db: &mut PgConnection, scenario: &Scenario) -> Outcome<()> {
    let store = scenario.store_id;
    let actor = owner_actor(scenario);
    let now_ms = scenario.milestones.jan_open;

    let approved_customer = scenario.buyers[5].buyer_id as u64;
    let pending_customer = 1_005_902_u64;
    let blocked_customer = scenario.buyers[2].buyer_id as u64;
    let marketing_customer = scenario.buyers[0].buyer_id as u64;

    let mut tx = db.begin().await.map_err(text)?;
    for (tier_key, approval_required) in [("retail", false), ("wholesale", true)] {
        upsert_tier_def(
            &mut tx,
            store,
            TierDefInput {
                tier_key: tier_key.to_owned(),
                approval_required,
                active: true,
            },
            None,
            actor,
            now_ms,
        )
        .await
        .map_err(text)?;
    }

    upsert_profile_field_def(
        &mut tx,
        store,
        ProfileFieldDefInput {
            field_key: "company".to_owned(),
            required: false,
            max_len: 128,
            active: true,
        },
        None,
        actor,
        now_ms,
    )
    .await
    .map_err(text)?;

    let approved_reg = baskrel_customer_accounts_postgres::register_account(
        &mut tx,
        store,
        &RegistrationInput {
            account_id: ACCT_B2B_APPROVED,
            customer_id: approved_customer,
            request_key: format!("web-reg-{ACCT_B2B_APPROVED}"),
            tier_key: "wholesale".to_owned(),
            profile: BTreeMap::from([("company".to_owned(), "Cedar Bistro Ltd.".to_owned())]),
        },
        actor,
        now_ms,
    )
    .await
    .map_err(text)?;
    set_approval_status(
        &mut tx,
        store,
        ACCT_B2B_APPROVED,
        approved_reg.account.revision,
        ApprovalStatus::Approved,
        Some("verified_b2b"),
        actor,
        now_ms + 1_000,
    )
    .await
    .map_err(text)?;

    baskrel_customer_accounts_postgres::register_account(
        &mut tx,
        store,
        &RegistrationInput {
            account_id: ACCT_MARKETING_BUYER,
            customer_id: marketing_customer,
            request_key: format!("web-reg-{ACCT_MARKETING_BUYER}"),
            tier_key: "retail".to_owned(),
            profile: BTreeMap::new(),
        },
        actor,
        now_ms,
    )
    .await
    .map_err(text)?;

    let blocked_reg = baskrel_customer_accounts_postgres::register_account(
        &mut tx,
        store,
        &RegistrationInput {
            account_id: ACCT_BLOCKED_BUYER,
            customer_id: blocked_customer,
            request_key: format!("web-reg-{ACCT_BLOCKED_BUYER}"),
            tier_key: "retail".to_owned(),
            profile: BTreeMap::new(),
        },
        actor,
        now_ms,
    )
    .await
    .map_err(text)?;

    upsert_company(
        &mut tx,
        store,
        CompanyInput {
            company_id: COMPANY_ID,
            standing: Standing::Active,
            terms: Some(Agreement {
                id: B2B_AGREEMENT_ID,
                revision: 1,
                validity: Period {
                    from_ms: now_ms,
                    until_ms: None,
                },
            }),
        },
        None,
        actor,
        now_ms,
    )
    .await
    .map_err(text)?;

    bootstrap_initial_manager(
        &mut tx,
        store,
        BootstrapManagerInput {
            company_id: COMPANY_ID,
            membership_id: MEMBERSHIP_MANAGER_ID,
            buyer_person: approved_customer,
            validity: Period {
                from_ms: now_ms,
                until_ms: None,
            },
            permissions: vec![
                Permission::Buy,
                Permission::ApproveOrders,
                Permission::ManageMembers,
                Permission::ViewInvoices,
            ],
        },
        actor,
        EVIDENCE_ID,
        now_ms,
    )
    .await
    .map_err(text)?;

    let req = baskrel_companies_postgres::create_request(
        &mut tx,
        store,
        baskrel_companies_postgres::CreateRequestInput {
            request_id: MEMBERSHIP_BLOCKED_ID,
            company_id: COMPANY_ID,
            buyer_person: blocked_customer,
            channel: CompanyChannel::PrivateInvite,
            validity: Period {
                from_ms: now_ms,
                until_ms: None,
            },
            expires_ms: scenario.milestones.next_year_open,
            permissions: vec![Permission::Buy],
        },
        approved_customer,
        now_ms + 500,
    )
    .await
    .map_err(text)?;
    let mut verifier = AlwaysApproveVerifier {
        evidence_id: EVIDENCE_ID + 1,
    };
    baskrel_companies_postgres::approve_request(
        &mut tx,
        store,
        req.request_id,
        req.revision,
        1,
        approved_customer,
        &mut verifier,
        now_ms + 1_000,
    )
    .await
    .map_err(text)?;
    tx.commit().await.map_err(text)?;

    // Issue a real Decision 011 customer OAuth delegation for the soon-to-be-blocked buyer,
    // exchange the code for a bearer token, exercise delegated company purchase, then block
    // the account and prove original credentials stay denied both while blocked and after unblock.
    let secret_raw = oauth_client_secret(store);
    let pkce_verifier = oauth_pkce_verifier(store);
    let oauth_server = OAuthServer::customer(
        "https://auth.borealpantry.example",
        "https://shop.borealpantry.example/api",
        [OAuthClient {
            id: OAUTH_CLIENT_ID,
            name: "bp-web-portal".to_owned(),
            redirect: "https://shop.borealpantry.example/oauth/callback".to_owned(),
            secret_hash: sha256_bytes(secret_raw.as_bytes()),
        }],
        &[OAUTH_SCOPE],
    )
    .map_err(text)?;
    let challenge_b64 = url_safe_b64(&sha256_bytes(pkce_verifier.as_bytes()));
    let auth_req = HttpRequest::builder()
        .method("GET")
        .header("host", "auth.borealpantry.example")
        .uri(format!(
            "/authorize?response_type=code&client_id=bp-web-portal&redirect_uri=https%3A%2F%2Fshop.borealpantry.example%2Foauth%2Fcallback&resource=https%3A%2F%2Fshop.borealpantry.example%2Fapi&scope={OAUTH_SCOPE}&state=bp-state-001&code_challenge={challenge_b64}&code_challenge_method=S256"
        ))
        .body(Vec::new())
        .map_err(text)?;
    let authorization = oauth_server.authorize(&auth_req).map_err(text)?;
    let authority = CustomerAuthority::new(store as i64, &oauth_server);
    let subject = baskrel_customer_postgres::Subject {
        account: ACCT_BLOCKED_BUYER as i64,
        customer: blocked_customer as i64,
        revision: blocked_reg.account.revision as i64,
        company: Some(COMPANY_ID as i64),
        membership: Some(MEMBERSHIP_BLOCKED_ID as i64),
    };

    // Tx A: issue OAuth authorization code and commit.
    let mut tx = db.begin().await.map_err(text)?;
    let code = authority
        .issue(
            &mut tx,
            subject,
            &authorization,
            OAUTH_SCOPE,
            OAUTH_PROOF_ID,
        )
        .await
        .map_err(text)?;
    tx.commit().await.map_err(text)?;

    // Tx B: exchange code for bearer token via canonical account-first protocol and commit.
    let basic_auth = format!(
        "Basic {}",
        std_b64(format!("bp-web-portal:{secret_raw}").as_bytes())
    );
    let form_body = format!(
        "grant_type=authorization_code&code={code}&redirect_uri=https%3A%2F%2Fshop.borealpantry.example%2Foauth%2Fcallback&resource=https%3A%2F%2Fshop.borealpantry.example%2Fapi&code_verifier={pkce_verifier}"
    );
    let token_req = HttpRequest::builder()
        .method("POST")
        .header("host", "auth.borealpantry.example")
        .header("content-type", "application/x-www-form-urlencoded")
        .header("authorization", basic_auth)
        .uri("/token")
        .body(form_body.into_bytes())
        .map_err(text)?;
    let mut tx = db.begin().await.map_err(text)?;
    let code_subject = authority
        .peek_code_subject(&mut tx, &token_req)
        .await
        .map_err(text)?
        .ok_or("OAuth code subject missing before exchange")?;
    verify_session_revision(
        &mut tx,
        store,
        code_subject.account as u64,
        code_subject.revision as u64,
    )
    .await
    .map_err(text)?;
    let issued = authority
        .exchange(&mut tx, &token_req)
        .await
        .map_err(text)?
        .ok_or("OAuth token exchange denied before block")?;
    if issued.grant.subject() != subject {
        return Err("OAuth token subject mismatch".to_owned());
    }
    let bearer_token = issued.token;
    tx.commit().await.map_err(text)?;

    // Seed a real order for the soon-to-be-blocked buyer so Decision 011 OAuth
    // `orders.read` performs an actual authorized order read before block.
    let oats_for_read = find_sku(scenario, "BP-OATS-1KG")?;
    let blocked_order_q = build_product_quote(
        vec![unit_product_line(
            1,
            oats_for_read.unit_price_minor,
            oats_for_read.variant_id,
            1,
            Treatment::ZeroRated,
        )],
        Promotion::None,
    )?;
    let blocked_order = Order::new(
        blocked_order_q,
        Stamp {
            actor: blocked_customer,
            at_ms: now_ms,
        },
    )
    .map_err(text)?;
    let blocked_order_gross = blocked_order.totals().gross;
    let mut tx = db.begin().await.map_err(text)?;
    let accepted = accept_order(
        &mut tx,
        ORDER_BLOCKED_BUYER_READ,
        &baskrel_orders_postgres::OrderMeta::for_store(1),
        &blocked_order,
    )
    .await
    .map_err(text)?;
    if !accepted {
        return Err("fresh blocked-buyer order acceptance unexpectedly replayed".to_owned());
    }
    let blocked_pay = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_BLOCKED_BUYER_READ,
        Cad,
        OrderCommand {
            id: 1_030_090,
            expected: 0,
            stamp: Stamp {
                actor: blocked_customer,
                at_ms: now_ms + 100,
            },
            action: OrderAction::Payment(baskrel_orders::payments::Payment {
                id: 1_021_090,
                kind: baskrel_orders::payments::Kind::Capture,
                amount: blocked_order_gross,
            }),
        },
    )
    .await
    .map_err(text)?;
    if blocked_pay.replayed {
        return Err("fresh blocked-buyer payment unexpectedly replayed".to_owned());
    }
    tx.commit().await.map_err(text)?;

    // Tx C: perform permitted delegated `orders.read` with bearer token & company purchase check.
    let mut tx = db.begin().await.map_err(text)?;
    let tok_subject = authority
        .peek_token_subject(&mut tx, &bearer_token)
        .await
        .map_err(text)?
        .ok_or("bearer token rejected before account block")?;
    verify_session_revision(
        &mut tx,
        store,
        tok_subject.account as u64,
        tok_subject.revision as u64,
    )
    .await
    .map_err(text)?;
    let delegation = authority
        .lock(&mut tx, &bearer_token)
        .await
        .map_err(text)?
        .ok_or("delegation lock failed before block")?;
    if delegation.subject() != subject {
        return Err("delegation subject mismatch before block".to_owned());
    }
    if !delegation.allows(OAUTH_SCOPE) {
        return Err(format!("delegation missing required scope {OAUTH_SCOPE}"));
    }
    let delegated_order = load_order::<Cad, i64>(&mut tx, ORDER_BLOCKED_BUYER_READ, Cad)
        .await
        .map_err(text)?;
    if delegated_order.totals().gross != blocked_order_gross
        || delegated_order.accepted().actor != delegation.subject().customer as u64
    {
        return Err("delegated orders.read returned unexpected order".to_owned());
    }
    let read_at_ms = now_ms + 1_500;
    let before_purchase = company_purchase(
        &mut tx,
        store,
        CompanyBuyer {
            store,
            person: blocked_customer,
        },
        CompanyChoice::Company(COMPANY_ID),
        read_at_ms,
    )
    .await
    .map_err(text)?;
    let expected_membership = delegation
        .subject()
        .membership
        .ok_or("delegation missing membership binding")? as u64;
    if blocked_customer != delegation.subject().customer as u64 {
        return Err("delegated company purchase buyer mismatch".to_owned());
    }
    // Revalidate live company standing, permission, agreement terms, and validity
    // after acquiring shared locks via `company_checkout()`.
    let checked_purchase = company_checkout(
        &mut tx,
        store,
        CompanyBuyer {
            store,
            person: blocked_customer,
        },
        CompanyChoice::Company(COMPANY_ID),
        before_purchase,
        read_at_ms,
    )
    .await
    .map_err(text)?;
    if checked_purchase.scope().choice != CompanyChoice::Company(COMPANY_ID)
        || checked_purchase.scope().membership != Some(expected_membership)
    {
        return Err("delegated company checkout resolved wrong scope or membership".to_owned());
    }
    // Decision 011: revalidate the locked grant against PostgreSQL clock_timestamp()
    // after potentially blocking order/company lock waits and before commit.
    let rechecked = authority
        .lock(&mut tx, &bearer_token)
        .await
        .map_err(text)?
        .ok_or("delegation expired or revoked after lock waits")?;
    if rechecked.id() != delegation.id()
        || rechecked.subject() != subject
        || !rechecked.allows(OAUTH_SCOPE)
    {
        return Err("delegation binding or scope changed after lock waits".to_owned());
    }
    tx.commit().await.map_err(text)?;

    // Tx D: block account, revoke OAuth grants & company memberships, and commit.
    let mut tx = db.begin().await.map_err(text)?;
    let (blocked_acct, revoked_grants) = block_account_and_revoke_delegations(
        &mut tx,
        store,
        ACCT_BLOCKED_BUYER,
        blocked_reg.account.revision,
        Some("fraud_review"),
        actor,
        now_ms + 2_000,
    )
    .await
    .map_err(text)?;
    if revoked_grants != 1 {
        return Err(format!(
            "expected 1 revoked OAuth grant, got {revoked_grants}"
        ));
    }
    if blocked_acct.revision <= blocked_reg.account.revision {
        return Err("blocked account revision did not advance".to_owned());
    }
    let revoked_memberships =
        revoke_all_for_buyer(&mut tx, store, blocked_customer, now_ms + 2_000)
            .await
            .map_err(text)?;
    if revoked_memberships.is_empty() {
        return Err("expected blocked buyer company membership revocation".to_owned());
    }
    tx.commit().await.map_err(text)?;

    // Tx E: prove original bearer token, old session revision, and company purchase are denied while blocked.
    let mut tx = db.begin().await.map_err(text)?;
    if authority
        .peek_token_subject(&mut tx, &bearer_token)
        .await
        .map_err(text)?
        .is_some()
        || authority
            .lock(&mut tx, &bearer_token)
            .await
            .map_err(text)?
            .is_some()
    {
        return Err("original bearer token remained valid while account blocked".to_owned());
    }
    if verify_session_revision(
        &mut tx,
        store,
        ACCT_BLOCKED_BUYER,
        blocked_reg.account.revision,
    )
    .await
    .is_ok()
    {
        return Err("old session revision remained valid while account blocked".to_owned());
    }
    if company_purchase(
        &mut tx,
        store,
        CompanyBuyer {
            store,
            person: blocked_customer,
        },
        CompanyChoice::Company(COMPANY_ID),
        now_ms + 2_100,
    )
    .await
    .is_ok()
    {
        return Err("company purchase remained allowed while account blocked".to_owned());
    }
    tx.commit().await.map_err(text)?;

    // Tx F: unblock account and commit.
    let mut tx = db.begin().await.map_err(text)?;
    let unblocked_acct = unblock_account(
        &mut tx,
        store,
        ACCT_BLOCKED_BUYER,
        blocked_acct.revision,
        actor,
        now_ms + 2_500,
    )
    .await
    .map_err(text)?;
    if unblocked_acct.blocked || unblocked_acct.revision <= blocked_acct.revision {
        return Err("unblocked account must clear blocked flag and bump revision".to_owned());
    }
    tx.commit().await.map_err(text)?;

    // Tx G: prove original bearer token, old session revision, and revoked company purchase remain invalid after unblock.
    let mut tx = db.begin().await.map_err(text)?;
    if authority
        .peek_token_subject(&mut tx, &bearer_token)
        .await
        .map_err(text)?
        .is_some()
        || authority
            .lock(&mut tx, &bearer_token)
            .await
            .map_err(text)?
            .is_some()
    {
        return Err("original bearer token became valid again after unblock".to_owned());
    }
    if verify_session_revision(
        &mut tx,
        store,
        ACCT_BLOCKED_BUYER,
        blocked_reg.account.revision,
    )
    .await
    .is_ok()
    {
        return Err("old session revision became valid again after unblock".to_owned());
    }
    if company_purchase(
        &mut tx,
        store,
        CompanyBuyer {
            store,
            person: blocked_customer,
        },
        CompanyChoice::Company(COMPANY_ID),
        now_ms + 2_600,
    )
    .await
    .is_ok()
    {
        return Err("revoked company membership became valid again after unblock".to_owned());
    }
    tx.commit().await.map_err(text)?;

    // Checkout-signup Pending approval gate: commits Pending account, rejects order acceptance
    // before any order row, inventory reservation, or authorization row is created.
    let signup_input = RegistrationInput {
        account_id: ACCT_PENDING_SIGNUP,
        customer_id: pending_customer,
        request_key: format!("web-reg-{ACCT_PENDING_SIGNUP}"),
        tier_key: "wholesale".to_owned(),
        profile: BTreeMap::from([("company".to_owned(), "Pending Cafe Inc.".to_owned())]),
    };
    let oats = find_sku(scenario, "BP-OATS-1KG")?;
    let rejected = checkout_signup_and_guard(
        db,
        store,
        &signup_input,
        actor,
        now_ms + 3_000,
        async |tx, _acct| {
            let err = || baskrel_customer_accounts_postgres::Error::Invalid;
            let q = build_product_quote(
                vec![unit_product_line(
                    1,
                    oats.unit_price_minor,
                    oats.variant_id,
                    1,
                    Treatment::ZeroRated,
                )],
                Promotion::None,
            )
            .map_err(|_| err())?;
            let order = Order::new(
                q,
                Stamp {
                    actor,
                    at_ms: now_ms + 3_000,
                },
            )
            .map_err(|_| err())?;
            let gross = order.totals().gross;
            accept_order(
                tx,
                ORDER_REJECTED_SIGNUP,
                &baskrel_orders_postgres::OrderMeta::for_store(1),
                &order,
            )
            .await
            .map_err(|_| err())?;
            let lease_exp = stock_expiry_ms(scenario);
            reserve_stock(
                tx,
                &format!("web-res-{ORDER_REJECTED_SIGNUP}"),
                WEB_CHANNEL,
                lease_exp,
                &[Quantity::from_thousandths(
                    units(1),
                    StockKey {
                        location: scenario.location_id,
                        variant: oats.variant_id,
                    },
                )],
            )
            .await
            .map_err(|_| err())?;
            start_authorize(
                tx,
                ORDER_REJECTED_SIGNUP,
                1_020_099,
                MONERIS_ACCOUNT,
                "CAD",
                gross,
                gross,
                0,
                &format!("bp-web-{ORDER_REJECTED_SIGNUP}"),
                now_ms + 3_000,
                now_ms + 7 * 86_400_000,
            )
            .await
            .map_err(|_| err())?;
            Ok::<(), baskrel_customer_accounts_postgres::Error>(())
        },
    )
    .await;
    match rejected {
        Err(baskrel_customer_accounts_postgres::Error::ApprovalRequired(
            ApprovalStatus::Pending,
        )) => {}
        other => return Err(format!("expected Pending approval block, got {other:?}")),
    }

    Ok(())
}

fn url_safe_b64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        }
    }
    out
}

fn shipping_zones_and_rates(now_ms: i64) -> Outcome<(ZoneTable, Vec<ServiceRate<Cad>>)> {
    let zones = ZoneTable::new([
        Zone {
            id: SHIPPING_ZONE_CA_ON,
            priority: 1,
            rules: vec![ZoneRule {
                country: "CA".to_owned(),
                region: Some("ON".to_owned()),
                postal: Some(PostalPattern::parse("M5V*").map_err(text)?),
            }],
        },
        Zone {
            id: SHIPPING_ZONE_CA_QC,
            priority: 1,
            rules: vec![ZoneRule {
                country: "CA".to_owned(),
                region: Some("QC".to_owned()),
                postal: None,
            }],
        },
    ])
    .map_err(text)?;
    let expires_at = UNIX_EPOCH + Duration::from_millis((now_ms + 400 * 86_400_000) as u64);
    let rates = vec![
        ServiceRate {
            zone: SHIPPING_ZONE_CA_ON,
            service: SHIPPING_SERVICE_STD,
            kind: ServiceKind::Delivery,
            formula: RateFormula::Flat { fee: cad(950) },
            tax_class: TAX_CLASS_SHIPPING,
            revision: 1,
            expires_at,
        },
        ServiceRate {
            zone: SHIPPING_ZONE_CA_QC,
            service: SHIPPING_SERVICE_STD,
            kind: ServiceKind::Delivery,
            formula: RateFormula::Flat { fee: cad(1200) },
            tax_class: TAX_CLASS_SHIPPING,
            revision: 1,
            expires_at,
        },
        ServiceRate {
            zone: SHIPPING_ZONE_CA_QC,
            service: SHIPPING_SERVICE_FREE,
            kind: ServiceKind::Delivery,
            formula: RateFormula::FreeThreshold {
                free_from: cad(5000),
            },
            tax_class: TAX_CLASS_SHIPPING,
            revision: 1,
            expires_at,
        },
    ];
    Ok((zones, rates))
}

async fn run_guest_exact_order(
    db: &mut PgConnection,
    scenario: &Scenario,
    effects: &Effects,
) -> Outcome<()> {
    let now_ms = scenario.milestones.jan_open;
    let loc = scenario.location_id;
    let actor = owner_actor(scenario);
    let truffle = find_sku(scenario, "BP-TRUFFLE-12")?;

    let (zones, rates) = shipping_zones_and_rates(now_ms)?;
    let (_zone, offers) = resolve_and_quote(
        &zones,
        &ShippingDestination {
            country: "CA".to_owned(),
            region: Some("ON".to_owned()),
            postal_code: Some("M5V 2T6".to_owned()),
        },
        cad(truffle.unit_price_minor * 2),
        false,
        &rates,
        UNIX_EPOCH + Duration::from_millis(now_ms as u64),
    )
    .map_err(text)?;
    let ship_minor = (offers[0].amount.scaled() / 10_000_000_000) as i64;

    let mut tx = db.begin().await.map_err(text)?;
    let tax = resolve_tax(
        &mut tx,
        &Jurisdiction {
            country: "CA".to_owned(),
            region: Some("ON".to_owned()),
            postal_prefix: None,
        },
        "taxable",
        now_ms,
    )
    .await
    .map_err(text)?;
    let q = build_product_quote(
        vec![
            unit_product_line(
                1,
                truffle.unit_price_minor,
                truffle.variant_id,
                2,
                tax.as_treatment(),
            ),
            shipping_line(2, ship_minor, tax.as_treatment()),
        ],
        Promotion::None,
    )?;
    let order = Order::new(
        q,
        Stamp {
            actor,
            at_ms: now_ms,
        },
    )
    .map_err(text)?;
    let gross = order.totals().gross;
    let guest_accepted = accept_order(
        &mut tx,
        ORDER_GUEST_EXACT,
        &baskrel_orders_postgres::OrderMeta::for_store(1),
        &order,
    )
    .await
    .map_err(text)?;
    save_line_metadata(
        &mut tx,
        ORDER_GUEST_EXACT,
        0,
        &[LineMetadata {
            line_id: 1,
            description: truffle.title_en.clone(),
            sku: Some(truffle.sku.clone()),
            label: None,
        }],
    )
    .await
    .map_err(text)?;
    let lease_exp = stock_expiry_ms(scenario);
    let guest_res = reserve_stock(
        &mut tx,
        &format!("web-res-{ORDER_GUEST_EXACT}"),
        WEB_CHANNEL,
        lease_exp,
        &[Quantity::from_thousandths(
            units(2),
            StockKey {
                location: loc,
                variant: truffle.variant_id,
            },
        )],
    )
    .await
    .map_err(text)?;
    let provider_order_id = format!("bp-web-{ORDER_GUEST_EXACT}");
    let auth_started = start_authorize(
        &mut tx,
        ORDER_GUEST_EXACT,
        AUTH_OP_GUEST,
        MONERIS_ACCOUNT,
        "CAD",
        gross,
        gross,
        0,
        &provider_order_id,
        now_ms,
        now_ms + 7 * 86_400_000,
    )
    .await
    .map_err(text)?;
    if !guest_accepted || guest_res.replayed || guest_res.value != StockState::Held || !auth_started
    {
        return Err(format!(
            "fresh guest preauth receipt mismatch: accepted={guest_accepted} res={guest_res:?} started={auth_started}"
        ));
    }
    tx.commit().await.map_err(text)?;

    // External Moneris calls strictly outside DB transaction with monotonic whole-second timestamps.
    let gateway = moneris_gateway(&effects.moneris)?;
    let auth_call_ms = now_ms + 1_000;
    effects.set_now_ms(auth_call_ms);
    let auth_outcome = gateway
        .authorize(AuthorizeRequest {
            attempt_id: AUTH_OP_GUEST,
            account: MONERIS_ACCOUNT.to_owned(),
            provider_order_id,
            amount: gross,
            token: "ot-guest-001".to_owned(),
        })
        .await
        .map_err(text)?;
    let GatewayOutcome::Approved {
        provider_ref: auth_ref,
        occurred_ms: auth_occurred_ms,
    } = auth_outcome.clone()
    else {
        return Err(format!("guest preauth not approved: {auth_outcome:?}"));
    };
    if auth_occurred_ms < now_ms {
        return Err(format!(
            "guest auth occurred {auth_occurred_ms} before acceptance {now_ms}"
        ));
    }

    let cap_req_ms = now_ms + 2_000;
    let mut tx = db.begin().await.map_err(text)?;
    lock_order_row(&mut tx, ORDER_GUEST_EXACT).await?;
    let auth = resolve_authorize(&mut tx, AUTH_OP_GUEST, "CAD", Cad, &auth_outcome)
        .await
        .map_err(text)?
        .ok_or("guest authorization missing")?;
    let attempt = baskrel_orders::payments::Attempt {
        id: PAY_GUEST_CAPTURE,
        account: MONERIS_ACCOUNT.to_owned(),
        amount: gross,
    };
    let req_receipt = request_capture_from_authorization::<Cad, i64>(
        &mut tx,
        ORDER_GUEST_EXACT,
        Cad,
        auth.authorization_id,
        OverCapturePolicy::none(),
        OrderCommand {
            id: 1_030_001,
            expected: 0,
            stamp: Stamp {
                actor,
                at_ms: cap_req_ms,
            },
            action: OrderAction::RequestCapture(attempt.clone()),
        },
    )
    .await
    .map_err(text)?;
    if req_receipt.replayed {
        return Err(
            "guest capture request already persisted; refusing initial dispatch".to_owned(),
        );
    }
    tx.commit().await.map_err(text)?;

    let cap_call_ms = now_ms + 3_000;
    effects.set_now_ms(cap_call_ms);
    let cap_outcome = gateway
        .capture(CaptureRequest {
            attempt_id: PAY_GUEST_CAPTURE,
            account: MONERIS_ACCOUNT.to_owned(),
            authorization: auth_ref,
            amount: gross,
        })
        .await
        .map_err(text)?;
    let GatewayOutcome::Approved {
        occurred_ms: cap_occurred_ms,
        ..
    } = cap_outcome
    else {
        return Err(format!("guest capture not approved: {cap_outcome:?}"));
    };
    let cap_reconcile_ms = now_ms + 4_000;
    if !(now_ms <= auth_occurred_ms
        && auth_occurred_ms <= cap_req_ms
        && cap_req_ms <= cap_occurred_ms
        && cap_occurred_ms <= cap_reconcile_ms)
    {
        return Err(format!(
            "guest timestamps out of order: accept={now_ms} auth={auth_occurred_ms} req={cap_req_ms} cap={cap_occurred_ms} rec={cap_reconcile_ms}"
        ));
    }

    let mut tx = db.begin().await.map_err(text)?;
    lock_order_row(&mut tx, ORDER_GUEST_EXACT).await?;
    capture_stock_checked(&mut tx, &format!("web-res-{ORDER_GUEST_EXACT}"), false).await?;
    let rec = reconcile_order::<Cad, i64>(
        &mut tx,
        ORDER_GUEST_EXACT,
        1_030_002,
        Stamp {
            actor,
            at_ms: cap_reconcile_ms,
        },
        capture_resolution(attempt, cap_outcome)?,
    )
    .await
    .map_err(text)?;
    let complete = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_GUEST_EXACT,
        Cad,
        OrderCommand {
            id: 1_030_003,
            expected: 2,
            stamp: Stamp {
                actor: fulfillment_actor(scenario),
                at_ms: now_ms + 60_000,
            },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;
    if rec.replayed || complete.replayed {
        return Err(format!(
            "guest settlement receipt mismatch: rec={} complete={}",
            rec.replayed, complete.replayed
        ));
    }
    tx.commit().await.map_err(text)?;
    Ok(())
}

async fn run_promotions_and_b2b_order(db: &mut PgConnection, scenario: &Scenario) -> Outcome<()> {
    let store = scenario.store_id;
    let now_ms = scenario.milestones.feb_leap_day;
    let actor = owner_actor(scenario);
    let loc = scenario.location_id;
    let truffle = find_sku(scenario, "BP-TRUFFLE-12")?;

    let mut tx = db.begin().await.map_err(text)?;
    for (spec, id) in
        scenario
            .coupons
            .iter()
            .zip([COUPON_WINTER10_ID, COUPON_FLAT500_ID, COUPON_HOLIDAY15_ID])
    {
        let benefit = match spec.kind {
            crate::scenario::CouponKind::PercentBps => Benefit::Percent(spec.value as u16),
            crate::scenario::CouponKind::FixedMinor => {
                Benefit::FixedCart(Money::from_minor(spec.value, cad_bytes()))
            }
        };
        let mut rule = CouponRule::new(id, cad_bytes(), benefit);
        rule.minimum = Some(Money::from_minor(spec.min_spend_minor, cad_bytes()));
        rule.usage_limit = Some(u64::from(spec.max_uses));
        rule.expires_at = Some(spec.valid_until_ms / 1000);
        upsert_rule(&mut tx, store, &spec.code, &rule, true, None, actor, now_ms)
            .await
            .map_err(text)?;
    }

    let tier_schedule = TierDiscountRule {
        id: TIER_SCHEDULE_ID,
        revision: 1,
        company_id: COMPANY_ID,
        currency: cad_bytes(),
        priority: 10,
        tiers: vec![
            PriceTier::new(0, 0),
            PriceTier::new(5000, 1000), // 10% at $50 (ties WINTER10!)
        ],
        exclude_sale_items: false,
    };
    upsert_tier_schedule(&mut tx, store, &tier_schedule, true, None, actor, now_ms)
        .await
        .map_err(text)?;

    // Load and shared-lock buyer standing (checks BOTH approval and unblocked standing).
    let approved_acct = enforce_login_standing(&mut tx, store, ACCT_B2B_APPROVED, now_ms)
        .await
        .map_err(text)?;
    let approved_customer = approved_acct.customer_id;
    let purchase = company_purchase(
        &mut tx,
        store,
        CompanyBuyer {
            store,
            person: approved_customer,
        },
        CompanyChoice::Company(COMPANY_ID),
        now_ms,
    )
    .await
    .map_err(text)?;

    let line_spend_minor = truffle.unit_price_minor * 3; // 7200 minor = $72
    let stored_manual = load_rule_by_id(&mut tx, store, COUPON_WINTER10_ID)
        .await
        .map_err(text)?
        .ok_or("WINTER10 missing")?;
    let coupon_lines = [CouponLine {
        id: 1,
        product: truffle.product_id as u64,
        variant: truffle.variant_id as u64,
        categories: Some(&[CAT_SWEETS as u64]),
        quantity_thousandths: units(3),
        amount: ExactAmount::from(Money::from_minor(line_spend_minor, cad_bytes())),
        on_sale: Some(false),
    }];
    let spend = ExactAmount::from(Money::from_minor(line_spend_minor, cad_bytes()));
    let tier_quote = select_buyer_tier_discount(&mut tx, store, &purchase, spend, &coupon_lines)
        .await
        .map_err(text)?
        .ok_or("persisted tier schedule did not match approved buyer company purchase")?;
    let (used, used_by_customer) =
        count_active_usage(&mut tx, store, COUPON_WINTER10_ID, Some(approved_customer))
            .await
            .map_err(text)?;
    let roles = [approved_acct.tier_key.as_str()];
    let ctx = CouponContext {
        now: now_ms / 1000,
        roles: Some(&roles),
        recipient_matches: None,
        first_order: Some(false),
        spend,
        used: Some(used),
        used_by_customer,
        applied: &[],
    };
    let manual_quote = stored_manual
        .rule
        .quote(&ctx, &coupon_lines)
        .map_err(text)?;
    let winner = select_winning_discount(Some(tier_quote), Some(manual_quote))
        .map_err(text)?
        .ok_or("expected winning discount")?;
    let (winning_reductions, winning_total, manual_won) = match &winner {
        WinningDiscount::Manual(q) => (&q.reductions, q.total, true),
        WinningDiscount::Tier(t) => (&t.reductions, t.total, false),
    };
    if !manual_won {
        return Err(
            "expected tie between 10% tier and 10% manual coupon to break to manual".to_owned(),
        );
    }
    let promo_reductions: Vec<(u64, ExactAmount<Cad>)> = coupon_lines
        .iter()
        .zip(winning_reductions.iter())
        .map(|(line, red)| {
            Ok((
                line.id,
                ExactAmount::from_scaled(red.scaled(), Cad).map_err(text)?,
            ))
        })
        .collect::<Outcome<Vec<_>>>()?;
    let settled_discount_minor = (winning_total.scaled() / 10_000_000_000) as i64;

    // Class-excluded free-shipping check: chilled truffle excludes free shipping.
    let free_policy = FreeShippingPolicy::new([SHIPPING_CLASS_CHILLED]).map_err(text)?;
    let free_decision = evaluate_free_shipping(
        &free_policy,
        &[CartItemClass {
            line_id: 1,
            item_class: Some(SHIPPING_CLASS_CHILLED),
            parent_class: None,
        }],
    )
    .map_err(text)?;
    let (zones, rates) = shipping_zones_and_rates(now_ms)?;
    let (_z, offers) = resolve_and_quote(
        &zones,
        &ShippingDestination {
            country: "CA".to_owned(),
            region: Some("QC".to_owned()),
            postal_code: Some("H2Y 1C6".to_owned()),
        },
        cad(line_spend_minor),
        free_decision.is_eligible(),
        &rates,
        UNIX_EPOCH + Duration::from_millis(now_ms as u64),
    )
    .map_err(text)?;
    if offers.iter().any(|o| o.waived) {
        return Err("chilled item must exclude free shipping".to_owned());
    }
    let resolved_shipping_minor = (offers[0].amount.scaled() / 10_000_000_000) as i64;

    let qc_tax = resolve_tax(
        &mut tx,
        &Jurisdiction {
            country: "CA".to_owned(),
            region: Some("QC".to_owned()),
            postal_prefix: None,
        },
        "taxable",
        now_ms,
    )
    .await
    .map_err(text)?;
    let q = build_product_quote(
        vec![
            unit_product_line(
                1,
                truffle.unit_price_minor,
                truffle.variant_id,
                3,
                qc_tax.as_treatment(),
            ),
            shipping_line(2, resolved_shipping_minor, qc_tax.as_treatment()),
        ],
        Promotion::PerLine {
            reductions: &promo_reductions,
            settled: Some(cad(settled_discount_minor)),
        },
    )?;
    let order = Order::new(
        q,
        Stamp {
            actor,
            at_ms: now_ms,
        },
    )
    .map_err(text)?;

    // Revalidate reviewed company purchase under shared locks before order acceptance,
    // then follow canonical lock order: order -> reservation -> stock -> coupon usage -> payment.
    let revalidated = company_checkout(
        &mut tx,
        store,
        CompanyBuyer {
            store,
            person: approved_customer,
        },
        CompanyChoice::Company(COMPANY_ID),
        purchase,
        now_ms,
    )
    .await
    .map_err(text)?;
    if revalidated.scope().choice != CompanyChoice::Company(COMPANY_ID) {
        return Err("revalidated company checkout resolved wrong scope".to_owned());
    }
    let order_inserted = accept_order(
        &mut tx,
        ORDER_B2B_COUPON,
        &baskrel_orders_postgres::OrderMeta::for_store(1),
        &order,
    )
    .await
    .map_err(text)?;
    if !order_inserted {
        return Err("expected fresh B2B order acceptance".to_owned());
    }
    let lease_exp = stock_expiry_ms(scenario);
    let stock_res = reserve_stock(
        &mut tx,
        &format!("web-res-{ORDER_B2B_COUPON}"),
        WEB_CHANNEL,
        lease_exp,
        &[Quantity::from_thousandths(
            units(3),
            StockKey {
                location: loc,
                variant: truffle.variant_id,
            },
        )],
    )
    .await
    .map_err(text)?;
    if stock_res.replayed || stock_res.value != StockState::Held {
        return Err(format!(
            "expected fresh Held stock reservation for B2B order, got {stock_res:?}"
        ));
    }
    capture_stock_checked(&mut tx, &format!("web-res-{ORDER_B2B_COUPON}"), false).await?;
    let coupon_store = PgCouponUsageStore;
    let res_usage = coupon_store
        .reserve_usage(
            &mut tx,
            &CouponUsageRequest {
                store,
                order_id: ORDER_B2B_COUPON as u64,
                coupon_id: COUPON_WINTER10_ID,
                customer_id: Some(approved_customer),
                expected_rule_revision: Some(stored_manual.revision),
                request_key: format!("web-cpn-res-{ORDER_B2B_COUPON}"),
                at_ms: now_ms,
            },
        )
        .await
        .map_err(text)?;
    if res_usage.replayed {
        return Err("expected fresh WINTER10 usage reservation".to_owned());
    }
    let commit_usage = coupon_store
        .commit_usage(
            &mut tx,
            &CouponUsageTransition {
                store,
                order_id: ORDER_B2B_COUPON as u64,
                coupon_id: COUPON_WINTER10_ID,
                request_key: format!("web-cpn-com-{ORDER_B2B_COUPON}"),
                at_ms: now_ms + 500,
            },
        )
        .await
        .map_err(text)?;
    if commit_usage.replayed {
        return Err("expected fresh WINTER10 usage commit".to_owned());
    }
    let pay_receipt = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_B2B_COUPON,
        Cad,
        OrderCommand {
            id: 1_030_010,
            expected: 0,
            stamp: Stamp {
                actor,
                at_ms: now_ms,
            },
            action: OrderAction::Payment(baskrel_orders::payments::Payment {
                id: 1_021_002,
                kind: baskrel_orders::payments::Kind::Capture,
                amount: order.totals().gross,
            }),
        },
    )
    .await
    .map_err(text)?;
    let complete_receipt = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_B2B_COUPON,
        Cad,
        OrderCommand {
            id: 1_030_011,
            expected: 1,
            stamp: Stamp {
                actor: fulfillment_actor(scenario),
                at_ms: now_ms + 60_000,
            },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;
    if pay_receipt.replayed || complete_receipt.replayed {
        return Err("expected fresh B2B payment and completion receipts".to_owned());
    }
    tx.commit().await.map_err(text)?;
    Ok(())
}

async fn run_gift_card_issue_and_redeem(
    db: &mut PgConnection,
    scenario: &Scenario,
    state: &WebState,
    effects: &Effects,
) -> Outcome<Vec<i64>> {
    let store = scenario.store_id;
    let now_ms = scenario.milestones.mar_dst_spring;
    let actor = owner_actor(scenario);
    let gc = find_sku(scenario, "BP-GC-5000")?;
    let coffee = find_sku(scenario, "BP-COFFEE-340")?;
    let truffle = find_sku(scenario, "BP-TRUFFLE-12")?;

    let mut outbox_ids = Vec::new();
    let mut tx = db.begin().await.map_err(text)?;
    let q_issue = build_product_quote(
        vec![unit_product_line(
            1,
            gc.unit_price_minor,
            gc.variant_id,
            2,
            Treatment::Exempt,
        )],
        Promotion::None,
    )?;
    let issue_order = Order::new(
        q_issue,
        Stamp {
            actor,
            at_ms: now_ms,
        },
    )
    .map_err(text)?;
    let accepted = accept_order(
        &mut tx,
        ORDER_GIFT_CARD_ISSUE,
        &baskrel_orders_postgres::OrderMeta::for_store(1),
        &issue_order,
    )
    .await
    .map_err(text)?;
    let pay_r = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_GIFT_CARD_ISSUE,
        Cad,
        OrderCommand {
            id: 1_030_020,
            expected: 0,
            stamp: Stamp {
                actor,
                at_ms: now_ms,
            },
            action: OrderAction::Payment(baskrel_orders::payments::Payment {
                id: 1_021_003,
                kind: baskrel_orders::payments::Kind::Capture,
                amount: issue_order.totals().gross,
            }),
        },
    )
    .await
    .map_err(text)?;
    let comp_r = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_GIFT_CARD_ISSUE,
        Cad,
        OrderCommand {
            id: 1_030_021,
            expected: 1,
            stamp: Stamp {
                actor,
                at_ms: now_ms + 1_000,
            },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;
    if !accepted || pay_r.replayed || comp_r.replayed {
        return Err(format!(
            "fresh gift-card issuance receipt mismatch: accepted={accepted} pay={} complete={}",
            pay_r.replayed, comp_r.replayed
        ));
    }
    // Commit verified order settlement before acquiring gift-card issuance locks
    // so payment and gift-card locks never invert in one transaction (Spec §3).
    tx.commit().await.map_err(text)?;

    let mut tx = db.begin().await.map_err(text)?;
    let cards: Vec<GiftCard> = state
        .gift_card_digests
        .iter()
        .map(|digest| GiftCard {
            store: store as i64,
            currency: cad_bytes(),
            digest: *digest,
        })
        .collect();
    let gc_expires_at = (scenario.milestones.next_year_open / 1000) + 10 * 365 * 86_400;
    let items: Vec<IssuanceItem> = cards
        .iter()
        .enumerate()
        .map(|(i, card)| IssuanceItem {
            card: *card,
            cents: 5000,
            expires_at: Some(gc_expires_at),
            recipient_claim_ref: Some(format!("web-claim-ref-{ORDER_GIFT_CARD_ISSUE}-{}", i + 1)),
        })
        .collect();
    issue_batch(
        &mut tx,
        &format!("web-paid-{ORDER_GIFT_CARD_ISSUE}"),
        &items,
    )
    .await
    .map_err(text)?;

    for (idx, secret) in state.gift_card_claim_secrets.iter().enumerate() {
        effects.mail.record_secret_for_audit_check(secret);
        let url = format!(
            "https://{}/gift-cards/claim?token={secret}",
            scenario.merchant_domain
        );
        let claim_link = ClaimTokenLink::new(&url).map_err(text)?;
        let receipt = enqueue_gift_card_delivery(
            &mut tx,
            store,
            now_ms,
            &GiftCardDeliveryRequest {
                idempotency_key: format!("web-gc-mail-{store}-{}", idx + 1),
                event_key: "gift_card.claim_issued".to_owned(),
                from_email: format!("gifts@{}", scenario.merchant_domain),
                to_email: scenario.buyers[idx].email.clone(),
                subject: format!("Your {} gift card is ready", scenario.merchant_name),
                claim_link,
                amount_minor: 5000,
                currency: cad_bytes(),
                currency_scale: 2,
                expires_at: Some(gc_expires_at),
                message_note: Some("Enjoy seasonal pantry favourites.".to_owned()),
            },
        )
        .await
        .map_err(text)?;
        if receipt.replayed {
            return Err(format!(
                "fresh gift-card mail enqueue unexpectedly replayed for idx={idx}"
            ));
        }
        outbox_ids.push(receipt.outbox_id);
    }
    // Commit gift-card issuance + mail enqueue independently before redemption (lock ordering).
    tx.commit().await.map_err(text)?;

    // Redeem BOTH gift cards on a single order in a separate transaction.
    let mut tx = db.begin().await.map_err(text)?;
    let tax = resolve_tax(
        &mut tx,
        &Jurisdiction {
            country: "CA".to_owned(),
            region: Some("ON".to_owned()),
            postal_prefix: None,
        },
        "taxable",
        now_ms,
    )
    .await
    .map_err(text)?;
    let q_redeem = build_product_quote(
        vec![
            unit_product_line(
                1,
                coffee.unit_price_minor,
                coffee.variant_id,
                2,
                Treatment::ZeroRated,
            ),
            unit_product_line(
                2,
                truffle.unit_price_minor,
                truffle.variant_id,
                2,
                tax.as_treatment(),
            ),
        ],
        Promotion::None,
    )?;
    let redeem_order = Order::new(
        q_redeem,
        Stamp {
            actor,
            at_ms: now_ms,
        },
    )
    .map_err(text)?;
    // Canonical lock order: order -> reservation -> stock -> gift-card allocations -> payment -> complete.
    let redeem_inserted = accept_order(
        &mut tx,
        ORDER_MULTI_GC_REDEEM,
        &baskrel_orders_postgres::OrderMeta::for_store(1),
        &redeem_order,
    )
    .await
    .map_err(text)?;
    if !redeem_inserted {
        return Err("expected fresh multi gift-card redemption order".to_owned());
    }
    let lease_exp = stock_expiry_ms(scenario);
    let redeem_stock_res = reserve_stock(
        &mut tx,
        &format!("web-res-{ORDER_MULTI_GC_REDEEM}"),
        WEB_CHANNEL,
        lease_exp,
        &[
            Quantity::from_thousandths(
                units(2),
                StockKey {
                    location: scenario.location_id,
                    variant: coffee.variant_id,
                },
            ),
            Quantity::from_thousandths(
                units(2),
                StockKey {
                    location: scenario.location_id,
                    variant: truffle.variant_id,
                },
            ),
        ],
    )
    .await
    .map_err(text)?;
    if redeem_stock_res.replayed || redeem_stock_res.value != StockState::Held {
        return Err(format!(
            "expected fresh Held stock reservation for gift-card redemption, got {redeem_stock_res:?}"
        ));
    }
    capture_stock_checked(&mut tx, &format!("web-res-{ORDER_MULTI_GC_REDEEM}"), false).await?;
    let gross = redeem_order.totals().gross.minor;
    let first_leg = 4500_i64.min(gross);
    let second_leg = gross - first_leg;
    let allocator = PgGiftCardAllocator;
    let gc_items = vec![
        GiftCardAllocationItem {
            digest: cards[0].digest,
            amount_minor: first_leg,
        },
        GiftCardAllocationItem {
            digest: cards[1].digest,
            amount_minor: second_leg,
        },
    ];
    let gc_res = allocator
        .reserve_allocations(
            &mut tx,
            &GiftCardAllocationRequest {
                store,
                order_id: ORDER_MULTI_GC_REDEEM as u64,
                currency: cad_bytes(),
                request_key: format!("web-gc-res-{ORDER_MULTI_GC_REDEEM}"),
                items: gc_items.clone(),
                at_ms: now_ms,
            },
        )
        .await
        .map_err(text)?;
    let gc_cap = allocator
        .capture_allocations(
            &mut tx,
            &GiftCardAllocationTransition {
                store,
                order_id: ORDER_MULTI_GC_REDEEM as u64,
                currency: cad_bytes(),
                request_key: format!("web-gc-cap-{ORDER_MULTI_GC_REDEEM}"),
                items: gc_items,
                at_ms: now_ms + 1_000,
            },
        )
        .await
        .map_err(text)?;
    let pay_receipt = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_MULTI_GC_REDEEM,
        Cad,
        OrderCommand {
            id: 1_030_022,
            expected: 0,
            stamp: Stamp {
                actor,
                at_ms: now_ms,
            },
            action: OrderAction::Payment(baskrel_orders::payments::Payment {
                id: 1_021_004,
                kind: baskrel_orders::payments::Kind::Capture,
                amount: redeem_order.totals().gross,
            }),
        },
    )
    .await
    .map_err(text)?;
    let complete_receipt = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_MULTI_GC_REDEEM,
        Cad,
        OrderCommand {
            id: 1_030_023,
            expected: 1,
            stamp: Stamp {
                actor: fulfillment_actor(scenario),
                at_ms: now_ms + 60_000,
            },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;
    if gc_res.replayed || gc_cap.replayed || pay_receipt.replayed || complete_receipt.replayed {
        return Err("expected fresh gift-card redemption receipts".to_owned());
    }
    tx.commit().await.map_err(text)?;
    Ok(outbox_ids)
}

async fn run_over_capture_order(
    db: &mut PgConnection,
    scenario: &Scenario,
    effects: &Effects,
) -> Outcome<()> {
    let now_ms = scenario.milestones.jun_midyear;
    let actor = owner_actor(scenario);
    let oats = find_sku(scenario, "BP-OATS-1KG")?;
    let honey = find_sku(scenario, "BP-HONEY-375")?;

    let mut tx = db.begin().await.map_err(text)?;
    let q0 = build_product_quote(
        vec![unit_product_line(
            1,
            oats.unit_price_minor,
            oats.variant_id,
            4,
            Treatment::ZeroRated,
        )],
        Promotion::None,
    )?;
    let order = Order::new(
        q0,
        Stamp {
            actor,
            at_ms: now_ms,
        },
    )
    .map_err(text)?;
    let auth_amount = order.totals().gross; // 2780 minor
    let over_accepted = accept_order(
        &mut tx,
        ORDER_OVER_CAPTURE,
        &baskrel_orders_postgres::OrderMeta::for_store(1),
        &order,
    )
    .await
    .map_err(text)?;
    let provider_order_id = format!("bp-web-{ORDER_OVER_CAPTURE}");
    let auth_started = start_authorize(
        &mut tx,
        ORDER_OVER_CAPTURE,
        AUTH_OP_OVER_CAP,
        MONERIS_ACCOUNT,
        "CAD",
        auth_amount,
        auth_amount,
        0,
        &provider_order_id,
        now_ms,
        now_ms + 7 * 86_400_000,
    )
    .await
    .map_err(text)?;
    if !over_accepted || !auth_started {
        return Err(format!(
            "fresh over-capture authorize mismatch: accepted={over_accepted} started={auth_started}"
        ));
    }
    tx.commit().await.map_err(text)?;

    let gateway = moneris_gateway(&effects.moneris)?;
    let auth_call_ms = now_ms + 1_000;
    effects.set_now_ms(auth_call_ms);
    let auth_outcome = gateway
        .authorize(AuthorizeRequest {
            attempt_id: AUTH_OP_OVER_CAP,
            account: MONERIS_ACCOUNT.to_owned(),
            provider_order_id,
            amount: auth_amount,
            token: "ot-overcap-005".to_owned(),
        })
        .await
        .map_err(text)?;
    let GatewayOutcome::Approved {
        provider_ref: auth_ref,
        occurred_ms: auth_occurred_ms,
    } = auth_outcome.clone()
    else {
        return Err("over-capture preauth declined".to_owned());
    };
    if auth_occurred_ms < now_ms {
        return Err(format!(
            "over-cap auth occurred {auth_occurred_ms} before acceptance {now_ms}"
        ));
    }

    let mut tx = db.begin().await.map_err(text)?;
    lock_order_row(&mut tx, ORDER_OVER_CAPTURE).await?;
    let auth = resolve_authorize(&mut tx, AUTH_OP_OVER_CAP, "CAD", Cad, &auth_outcome)
        .await
        .map_err(text)?
        .ok_or("over-capture authorization missing")?;

    // Order revision adds a custom chilled-packing fee (350 minor, <= 15% tolerance on 2780)
    // so the final gross exceeds the initial preauth and exercises policy-gated over-capture.
    let fee_q = build_product_quote(
        vec![CartLine {
            id: 2,
            kind: CartKind::Custom {
                unit_price: UnitPrice {
                    price: cad(350),
                    unit: honey.variant_id,
                },
                quantity: Quantity::from_thousandths(units(1), honey.variant_id),
                discountable: false,
                returnable: false,
            },
            treatment: Treatment::ZeroRated,
        }],
        Promotion::None,
    )?;
    let add_ms = now_ms + 2_000;
    let add_receipt = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_OVER_CAPTURE,
        Cad,
        OrderCommand {
            id: 1_030_030,
            expected: 0,
            stamp: Stamp {
                actor,
                at_ms: add_ms,
            },
            action: OrderAction::Add {
                quote: Box::new(fee_q),
                replace: None,
                reason: Reason::CustomerRequest,
            },
        },
    )
    .await
    .map_err(text)?;
    if add_receipt.replayed {
        return Err(
            "over-capture fee revision already persisted; refusing capture request".to_owned(),
        );
    }
    let new_gross = load_order::<Cad, i64>(&mut tx, ORDER_OVER_CAPTURE, Cad)
        .await
        .map_err(text)?
        .totals()
        .gross;
    let over_policy = OverCapturePolicy {
        max_over_capture_bps: 1500,
        max_over_capture_minor: Some(500),
    };
    let attempt = baskrel_orders::payments::Attempt {
        id: PAY_OVER_CAP_FIRST,
        account: MONERIS_ACCOUNT.to_owned(),
        amount: new_gross,
    };
    let cap_req_ms = now_ms + 3_000;
    let req_receipt = request_capture_from_authorization::<Cad, i64>(
        &mut tx,
        ORDER_OVER_CAPTURE,
        Cad,
        auth.authorization_id,
        over_policy,
        OrderCommand {
            id: 1_030_031,
            expected: 1,
            stamp: Stamp {
                actor,
                at_ms: cap_req_ms,
            },
            action: OrderAction::RequestCapture(attempt.clone()),
        },
    )
    .await
    .map_err(text)?;
    if req_receipt.replayed {
        return Err("over-capture request already persisted; refusing initial dispatch".to_owned());
    }
    tx.commit().await.map_err(text)?;

    effects.set_now_ms(now_ms + 4_000);
    let cap = gateway
        .capture(CaptureRequest {
            attempt_id: PAY_OVER_CAP_FIRST,
            account: MONERIS_ACCOUNT.to_owned(),
            authorization: auth_ref,
            amount: new_gross,
        })
        .await
        .map_err(text)?;
    let GatewayOutcome::Approved {
        occurred_ms: cap_occurred_ms,
        ..
    } = cap
    else {
        return Err(format!("over-capture declined: {cap:?}"));
    };
    let cap_reconcile_ms = now_ms + 5_000;
    if !(now_ms <= auth_occurred_ms
        && auth_occurred_ms <= cap_req_ms
        && cap_req_ms <= cap_occurred_ms
        && cap_occurred_ms <= cap_reconcile_ms)
    {
        return Err(format!(
            "over-capture timestamps out of order: accept={now_ms} auth={auth_occurred_ms} req={cap_req_ms} cap={cap_occurred_ms} rec={cap_reconcile_ms}"
        ));
    }
    // Canonical lock order: order -> reservation -> stock -> linked payment auth -> complete.
    let mut tx = db.begin().await.map_err(text)?;
    let _ = load_order::<Cad, i64>(&mut tx, ORDER_OVER_CAPTURE, Cad)
        .await
        .map_err(text)?;
    let lease_exp = stock_expiry_ms(scenario);
    let stock_res = reserve_stock(
        &mut tx,
        &format!("web-res-{ORDER_OVER_CAPTURE}"),
        WEB_CHANNEL,
        lease_exp,
        &[Quantity::from_thousandths(
            units(4),
            StockKey {
                location: scenario.location_id,
                variant: oats.variant_id,
            },
        )],
    )
    .await
    .map_err(text)?;
    capture_stock_checked(&mut tx, &format!("web-res-{ORDER_OVER_CAPTURE}"), false).await?;
    let rec_cap = reconcile_order::<Cad, i64>(
        &mut tx,
        ORDER_OVER_CAPTURE,
        1_030_032,
        Stamp {
            actor,
            at_ms: cap_reconcile_ms,
        },
        capture_resolution(attempt, cap)?,
    )
    .await
    .map_err(text)?;
    let complete = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_OVER_CAPTURE,
        Cad,
        OrderCommand {
            id: 1_030_035,
            expected: 3,
            stamp: Stamp {
                actor,
                at_ms: now_ms + 6_000,
            },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;
    if stock_res.replayed
        || stock_res.value != StockState::Held
        || rec_cap.replayed
        || complete.replayed
    {
        return Err(format!(
            "fresh over-capture settlement receipt mismatch: stock_replayed={} stock_state={:?} rec={} complete={}",
            stock_res.replayed, stock_res.value, rec_cap.replayed, complete.replayed
        ));
    }
    tx.commit().await.map_err(text)?;
    Ok(())
}

async fn run_abandoned_cart_june(
    db: &mut PgConnection,
    pool: &PgPool,
    scenario: &Scenario,
    state: &WebState,
    effects: &Effects,
) -> Outcome<Vec<i64>> {
    let store = scenario.store_id;
    let m = scenario.milestones;
    let buyer0 = &scenario.buyers[0];
    let buyer3 = &scenario.buyers[3];
    let buyer4 = &scenario.buyers[4];
    let cart_policy = abandoned_cart_policy();
    let mut outbox_ids = Vec::new();

    let enqueue_ms = m.jun_midyear + 10_000;
    let mut tx = db.begin().await.map_err(text)?;
    for buyer in [buyer0, buyer3, buyer4] {
        record_opt_in(
            &mut tx,
            store,
            &consent_subject_for(buyer.buyer_id),
            &buyer.email,
            "web_checkout",
            m.jan_open,
        )
        .await
        .map_err(text)?;
    }
    let cart_receipt = run_abandoned_cart_with_mail(
        &mut tx,
        store,
        &cart_policy,
        &CartActivity {
            cart_id: CART_CONVERTED_ID,
            consent_subject: consent_subject_for(buyer0.buyer_id),
            email: buyer0.email.clone(),
            last_activity_ms: enqueue_ms - 7_200_000,
            converted_order_id: None,
            opted_in: true,
        },
        enqueue_ms,
        |to| OutboundMessage {
            idempotency_key: format!("marketing:{}", state.converted_cart_trigger_key),
            event_key: "marketing.abandoned_cart".to_owned(),
            category: MailCategory::Marketing,
            sensitivity: Sensitivity::Standard,
            from_email: format!("hello@{}", scenario.merchant_domain),
            to_email: to.to_owned(),
            reply_to: None,
            consent_subject: Some(consent_subject_for(buyer0.buyer_id)),
            subject: "You left pantry items in your cart".to_owned(),
            text_body: "Come back to finish your Boreal Pantry order.".to_owned(),
            html_body: None,
            unsubscribe_url: Some(format!(
                "https://{}/unsubscribe/cart",
                scenario.merchant_domain
            )),
            attachments: Vec::new(),
        },
    )
    .await
    .map_err(text)?;
    let TriggerOutcome::Enqueued {
        record: cart_record,
        replayed: false,
    } = cart_receipt.outcome
    else {
        return Err(format!(
            "fresh abandoned-cart trigger outcome mismatch: {:?}",
            cart_receipt.outcome
        ));
    };
    if let Some(id) = cart_record.mail_outbox_id {
        outbox_ids.push(id);
    }
    tx.commit().await.map_err(text)?;

    // Dispatch abandoned-cart email (and previously queued March gift-card emails) in June,
    // strictly outside DB tx with mail_enqueued <= mail_accepted.
    let dispatch_ms = m.jun_midyear + 20_000;
    effects.set_now_ms(dispatch_ms);
    let ledger = PgConsentLedger::new(pool.clone());
    let retry_policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 1_000,
        max_delay_ms: 10_000,
        lease_duration_ms: 30_000,
    };
    let report = process_outbox(
        db,
        || effects.now_ms(),
        20,
        &retry_policy,
        &effects.mail,
        &ledger,
    )
    .await
    .map_err(text)?;
    if report.sent < 1 {
        return Err(format!(
            "expected June outbox dispatch to send cart email, got {report:?}"
        ));
    }

    let mut tx = db.begin().await.map_err(text)?;
    let reconciled = reconcile_mail_trigger_status(
        &mut tx,
        store,
        &state.converted_cart_trigger_key,
        dispatch_ms + 1_000,
    )
    .await
    .map_err(text)?
    .ok_or("abandoned cart trigger missing during June reconciliation")?;
    if reconciled.status.as_str() != "dispatched" {
        return Err(format!(
            "expected abandoned cart trigger Dispatched in June, got {}",
            reconciled.status.as_str()
        ));
    }
    tx.commit().await.map_err(text)?;
    Ok(outbox_ids)
}

async fn attribute_abandoned_cart_june(
    db: &mut PgConnection,
    scenario: &Scenario,
    state: &WebState,
) -> Outcome<()> {
    let store = scenario.store_id;
    let m = scenario.milestones;
    let cart_policy = abandoned_cart_policy();
    let order_placed_ms = m.jun_midyear + 3_600_000;
    let mut tx = db.begin().await.map_err(text)?;
    let attributed = attribute_abandoned_cart_conversion(
        &mut tx,
        store,
        &cart_policy,
        CART_CONVERTED_ID,
        ORDER_UNCERTAIN_CAPTURE as u64,
        order_placed_ms,
        order_placed_ms + 10_000,
    )
    .await
    .map_err(text)?
    .ok_or("abandoned cart conversion returned None despite June dispatch before order")?;
    if attributed.converted_order_id != Some(ORDER_UNCERTAIN_CAPTURE as u64) {
        return Err(format!(
            "abandoned cart attributed wrong order: {:?} != {}",
            attributed.converted_order_id, ORDER_UNCERTAIN_CAPTURE
        ));
    }
    // Verify reload matches.
    let reloaded = load_trigger(&mut tx, store, &state.converted_cart_trigger_key)
        .await
        .map_err(text)?
        .ok_or("abandoned cart trigger missing after attribution")?;
    if reloaded.converted_order_id != Some(ORDER_UNCERTAIN_CAPTURE as u64) {
        return Err("reloaded abandoned cart trigger lost converted_order_id".to_owned());
    }
    tx.commit().await.map_err(text)?;
    Ok(())
}

async fn run_uncertain_capture_order(
    db: &mut PgConnection,
    scenario: &Scenario,
    effects: &Effects,
) -> Outcome<()> {
    let now_ms = scenario.milestones.jun_midyear + 3_600_000;
    let actor = owner_actor(scenario);
    let maple = find_sku(scenario, "BP-MAPLE-500")?;

    let mut tx = db.begin().await.map_err(text)?;
    let q = build_product_quote(
        vec![unit_product_line(
            1,
            maple.unit_price_minor,
            maple.variant_id,
            2,
            Treatment::ZeroRated,
        )],
        Promotion::None,
    )?;
    let order = Order::new(
        q,
        Stamp {
            actor,
            at_ms: now_ms,
        },
    )
    .map_err(text)?;
    let gross = order.totals().gross;
    let unc_accepted = accept_order(
        &mut tx,
        ORDER_UNCERTAIN_CAPTURE,
        &baskrel_orders_postgres::OrderMeta::for_store(1),
        &order,
    )
    .await
    .map_err(text)?;
    let provider_order_id = format!("bp-web-{ORDER_UNCERTAIN_CAPTURE}");
    let auth_started = start_authorize(
        &mut tx,
        ORDER_UNCERTAIN_CAPTURE,
        AUTH_OP_UNCERTAIN,
        MONERIS_ACCOUNT,
        "CAD",
        gross,
        gross,
        0,
        &provider_order_id,
        now_ms,
        now_ms + 7 * 86_400_000,
    )
    .await
    .map_err(text)?;
    if !unc_accepted || !auth_started {
        return Err(format!(
            "fresh uncertain-capture authorize mismatch: accepted={unc_accepted} started={auth_started}"
        ));
    }
    tx.commit().await.map_err(text)?;

    let gateway = moneris_gateway(&effects.moneris)?;
    effects.set_now_ms(now_ms + 1_000);
    let auth_outcome = gateway
        .authorize(AuthorizeRequest {
            attempt_id: AUTH_OP_UNCERTAIN,
            account: MONERIS_ACCOUNT.to_owned(),
            provider_order_id,
            amount: gross,
            token: "ot-uncertain-006".to_owned(),
        })
        .await
        .map_err(text)?;
    let GatewayOutcome::Approved {
        provider_ref: auth_ref,
        occurred_ms: auth_occurred_ms,
    } = auth_outcome.clone()
    else {
        return Err("uncertain order preauth declined".to_owned());
    };

    let cap_req_ms = now_ms + 2_000;
    let mut tx = db.begin().await.map_err(text)?;
    lock_order_row(&mut tx, ORDER_UNCERTAIN_CAPTURE).await?;
    let auth = resolve_authorize(&mut tx, AUTH_OP_UNCERTAIN, "CAD", Cad, &auth_outcome)
        .await
        .map_err(text)?
        .ok_or("uncertain authorization missing")?;
    let attempt = baskrel_orders::payments::Attempt {
        id: PAY_UNCERTAIN_CAPTURE,
        account: MONERIS_ACCOUNT.to_owned(),
        amount: gross,
    };
    let req_receipt = request_capture_from_authorization::<Cad, i64>(
        &mut tx,
        ORDER_UNCERTAIN_CAPTURE,
        Cad,
        auth.authorization_id,
        OverCapturePolicy::none(),
        OrderCommand {
            id: 1_030_040,
            expected: 0,
            stamp: Stamp {
                actor,
                at_ms: cap_req_ms,
            },
            action: OrderAction::RequestCapture(attempt.clone()),
        },
    )
    .await
    .map_err(text)?;
    if req_receipt.replayed {
        return Err(
            "uncertain-capture request already persisted; refusing initial dispatch".to_owned(),
        );
    }
    tx.commit().await.map_err(text)?;

    // Fault injection: gateway accepts completion, then drops the ACK!
    effects.set_now_ms(now_ms + 3_000);
    effects.moneris.arm_lost_ack_once("completion");
    let lost = gateway
        .capture(CaptureRequest {
            attempt_id: PAY_UNCERTAIN_CAPTURE,
            account: MONERIS_ACCOUNT.to_owned(),
            authorization: auth_ref,
            amount: gross,
        })
        .await;
    if lost.is_ok() {
        return Err("expected simulated lost ack on completion".to_owned());
    }

    // Recover outside DB tx via status inquiry worker — zero double-charge.
    let inquiry_ms = now_ms + 4_000;
    effects.set_now_ms(inquiry_ms);
    let (candidates, report) = poll_pending_attempts(
        db,
        &gateway,
        MONERIS_ACCOUNT,
        "CAD",
        Cad,
        inquiry_ms,
        PaymentInquiryPolicy::single_shot(),
    )
    .await
    .map_err(text)?;
    if report.approved != 1 || candidates.len() != 1 {
        return Err(format!(
            "expected 1 recovered capture, got report={report:?}"
        ));
    }
    let recovered = &candidates[0];
    let GatewayOutcome::Approved {
        occurred_ms: cap_occurred_ms,
        ..
    } = recovered.outcome
    else {
        return Err("recovered uncertain capture was not approved".to_owned());
    };
    let cap_reconcile_ms = now_ms + 5_000;
    if !(now_ms <= auth_occurred_ms
        && auth_occurred_ms <= cap_req_ms
        && cap_req_ms <= cap_occurred_ms
        && cap_occurred_ms <= cap_reconcile_ms)
    {
        return Err(format!(
            "uncertain capture timestamps out of order: accept={now_ms} auth={auth_occurred_ms} req={cap_req_ms} cap={cap_occurred_ms} rec={cap_reconcile_ms}"
        ));
    }
    // Canonical lock order: order -> reservation -> stock -> linked payment auth -> complete.
    let mut tx = db.begin().await.map_err(text)?;
    let _ = load_order::<Cad, i64>(&mut tx, recovered.pending.order_id, Cad)
        .await
        .map_err(text)?;
    let lease_exp = stock_expiry_ms(scenario);
    let stock_res = reserve_stock(
        &mut tx,
        &format!("web-res-{ORDER_UNCERTAIN_CAPTURE}"),
        WEB_CHANNEL,
        lease_exp,
        &[Quantity::from_thousandths(
            units(2),
            StockKey {
                location: scenario.location_id,
                variant: maple.variant_id,
            },
        )],
    )
    .await
    .map_err(text)?;
    capture_stock_checked(
        &mut tx,
        &format!("web-res-{ORDER_UNCERTAIN_CAPTURE}"),
        false,
    )
    .await?;
    let rec = reconcile_order::<Cad, i64>(
        &mut tx,
        recovered.pending.order_id,
        1_030_041,
        Stamp {
            actor,
            at_ms: cap_reconcile_ms,
        },
        capture_resolution(attempt, recovered.outcome.clone())?,
    )
    .await
    .map_err(text)?;
    let complete = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_UNCERTAIN_CAPTURE,
        Cad,
        OrderCommand {
            id: 1_030_042,
            expected: 2,
            stamp: Stamp {
                actor,
                at_ms: now_ms + 6_000,
            },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;
    if stock_res.replayed
        || stock_res.value != StockState::Held
        || rec.replayed
        || complete.replayed
    {
        return Err(format!(
            "fresh uncertain-capture settlement receipt mismatch: stock_replayed={} stock_state={:?} rec={} complete={}",
            stock_res.replayed, stock_res.value, rec.replayed, complete.replayed
        ));
    }
    tx.commit().await.map_err(text)?;
    Ok(())
}

async fn run_bundle_and_return_order(db: &mut PgConnection, scenario: &Scenario) -> Outcome<()> {
    let store = scenario.store_id;
    let now_ms = scenario.milestones.nov_dst_fall;
    let actor = owner_actor(scenario);
    let loc = scenario.location_id;
    let oats = find_sku(scenario, "BP-OATS-1KG")?;
    let truffle = find_sku(scenario, "BP-TRUFFLE-12")?;
    let bundle = find_sku(scenario, "BP-BOX-PANTRY")?;

    let mut tx = db.begin().await.map_err(text)?;
    let expanded = expand_bundle_from_db(
        &mut tx,
        store,
        bundle.variant_id,
        &BundleSelection {
            bundle_quantity_thousandths: units(1),
            picks: vec![
                BundlePick {
                    variant_id: oats.variant_id,
                    slots: 1,
                },
                BundlePick {
                    variant_id: truffle.variant_id,
                    slots: 1,
                },
            ],
        },
    )
    .await
    .map_err(text)?;
    let tax = resolve_tax(
        &mut tx,
        &Jurisdiction {
            country: "CA".to_owned(),
            region: Some("ON".to_owned()),
            postal_prefix: None,
        },
        "taxable",
        now_ms,
    )
    .await
    .map_err(text)?;
    let q = build_product_quote(
        vec![unit_product_line(
            1,
            expanded.fixed_price.minor,
            bundle.variant_id,
            1,
            tax.as_treatment(),
        )],
        Promotion::None,
    )?;
    let order = Order::new(
        q,
        Stamp {
            actor,
            at_ms: now_ms,
        },
    )
    .map_err(text)?;
    let bundle_accepted = accept_order(
        &mut tx,
        ORDER_BUNDLE_RETURN,
        &baskrel_orders_postgres::OrderMeta::for_store(1),
        &order,
    )
    .await
    .map_err(text)?;
    let components: Vec<StockComponent> = expanded
        .components
        .iter()
        .map(|d| StockComponent {
            line_id: 1,
            location_id: d.location_id,
            variant_id: d.variant_id,
            quantity_thousandths: d.quantity_thousandths,
        })
        .collect();
    save_stock_components_classified(&mut tx, ORDER_BUNDLE_RETURN, 0, &components, &[1])
        .await
        .map_err(text)?;
    let res_key = format!("web-res-{ORDER_BUNDLE_RETURN}");
    let demand: Vec<Quantity<StockKey>> = expanded
        .components
        .iter()
        .map(|d| {
            Quantity::from_thousandths(
                d.quantity_thousandths,
                StockKey {
                    location: d.location_id,
                    variant: d.variant_id,
                },
            )
        })
        .collect();
    let lease_exp = stock_expiry_ms(scenario);
    let bundle_res = reserve_stock(&mut tx, &res_key, WEB_CHANNEL, lease_exp, &demand)
        .await
        .map_err(text)?;
    capture_stock_checked(&mut tx, &res_key, false).await?;
    let pay_r = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_BUNDLE_RETURN,
        Cad,
        OrderCommand {
            id: 1_030_050,
            expected: 0,
            stamp: Stamp {
                actor,
                at_ms: now_ms,
            },
            action: OrderAction::Payment(baskrel_orders::payments::Payment {
                id: 1_021_008,
                kind: baskrel_orders::payments::Kind::Capture,
                amount: order.totals().gross,
            }),
        },
    )
    .await
    .map_err(text)?;
    let comp_r = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_BUNDLE_RETURN,
        Cad,
        OrderCommand {
            id: 1_030_051,
            expected: 1,
            stamp: Stamp {
                actor,
                at_ms: now_ms + 1_000,
            },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;
    if !bundle_accepted
        || bundle_res.replayed
        || bundle_res.value != StockState::Held
        || pay_r.replayed
        || comp_r.replayed
    {
        return Err(format!(
            "fresh bundle receipt mismatch: accepted={bundle_accepted} res={bundle_res:?} pay={} complete={}",
            pay_r.replayed, comp_r.replayed
        ));
    }

    let oats_key = StockKey {
        location: loc,
        variant: oats.variant_id,
    };
    let truffle_key = StockKey {
        location: loc,
        variant: truffle.variant_id,
    };
    let before_avail = stock_availability(&mut tx, WEB_CHANNEL, &[oats_key, truffle_key])
        .await
        .map_err(text)?;
    let before_adj: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_inventory.adjustments WHERE request_key = $1",
    )
    .bind(&res_key)
    .fetch_one(&mut *tx)
    .await
    .map_err(text)?;
    let component_cmds = [(oats_key, 1_030_053), (truffle_key, 1_030_054)];
    let ret = return_bundle_line::<Cad, i64>(
        &mut tx,
        ORDER_BUNDLE_RETURN,
        Cad,
        &res_key,
        0,
        ReturnDisposition::Restock,
        OrderCommand {
            id: 1_030_052,
            expected: 2,
            stamp: Stamp {
                actor: fulfillment_actor(scenario),
                at_ms: now_ms + 2_000,
            },
            action: OrderAction::Return {
                line_id: 1,
                quantity: Quantity::from_thousandths(units(1), bundle.variant_id),
            },
        },
        &component_cmds,
    )
    .await
    .map_err(text)?;
    if ret.replayed || ret.stock_revisions.len() != 2 {
        return Err("bundle return unexpected receipt".to_owned());
    }
    let after_avail = stock_availability(&mut tx, WEB_CHANNEL, &[oats_key, truffle_key])
        .await
        .map_err(text)?;
    let after_adj: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_inventory.adjustments WHERE request_key = $1",
    )
    .bind(&res_key)
    .fetch_one(&mut *tx)
    .await
    .map_err(text)?;
    for (label, k) in [("oats", oats_key), ("truffle", truffle_key)] {
        let b = &before_avail[&k];
        let a = &after_avail[&k];
        if a.on_hand.thousandths - b.on_hand.thousandths != units(1)
            || a.available.thousandths - b.available.thousandths != units(1)
            || a.quarantined.thousandths - b.quarantined.thousandths != 0
        {
            return Err(format!(
                "bundle return delta mismatch for {label}: on_hand {}->{}, avail {}->{}, quar {}->{}",
                b.on_hand.thousandths,
                a.on_hand.thousandths,
                b.available.thousandths,
                a.available.thousandths,
                b.quarantined.thousandths,
                a.quarantined.thousandths
            ));
        }
    }
    if after_adj - before_adj != 2 {
        return Err(format!(
            "expected 2 inventory adjustments for bundle return, got {}",
            after_adj - before_adj
        ));
    }
    tx.commit().await.map_err(text)?;
    Ok(())
}

async fn run_option_addon_order(
    db: &mut PgConnection,
    scenario: &Scenario,
    effects: &Effects,
) -> Outcome<()> {
    let store = scenario.store_id;
    let now_ms = scenario.milestones.nov_dst_fall + 3_600_000;
    let actor = owner_actor(scenario);
    let caramel = find_sku(scenario, "BP-CARAMEL-250")?;

    let policy = UploadPolicy {
        max_bytes: 1024 * 1024,
        allowed_types: vec![MediaType::Png],
    };
    let validated = validate_upload(
        &policy,
        "note-card.png",
        Some("image/png"),
        TINY_PNG.to_vec(),
    )
    .map_err(text)?;
    let stored_media = effects.media.put(&validated).map_err(text)?;

    let mut tx = db.begin().await.map_err(text)?;
    let tax = resolve_tax(
        &mut tx,
        &Jurisdiction {
            country: "CA".to_owned(),
            region: Some("BC".to_owned()),
            postal_prefix: None,
        },
        "taxable",
        now_ms,
    )
    .await
    .map_err(text)?;
    let opt_group = load_option_group(&mut tx, store, OPT_GROUP_WRAP)
        .await
        .map_err(text)?
        .ok_or("option group missing")?;
    let mut configured_fee_sum = 0_i64;
    for choice_id in [OPT_CHOICE_RIBBON, OPT_CHOICE_CARD_UPLOAD] {
        let override_fee = load_product_fee_override(
            &mut tx,
            store,
            caramel.product_id,
            OPT_GROUP_WRAP,
            choice_id,
        )
        .await
        .map_err(text)?;
        let fee = if let Some(ov) = override_fee {
            ov.override_rule.fee_minor
        } else {
            opt_group
                .group
                .choices
                .iter()
                .find(|c| c.id == choice_id)
                .ok_or_else(|| format!("missing option choice {choice_id}"))?
                .default_fee_minor
        };
        configured_fee_sum += fee;
    }
    let stored_caramel = load_variant(&mut tx, store, caramel.variant_id)
        .await
        .map_err(text)?
        .ok_or("caramel variant missing")?;
    let caramel_sale_price = stored_caramel
        .sale_price_minor
        .ok_or("caramel variant missing persisted sale price")?;
    if caramel_sale_price >= stored_caramel.regular_price_minor {
        return Err(format!(
            "caramel sale price {caramel_sale_price} must be < regular {}",
            stored_caramel.regular_price_minor
        ));
    }
    let placeholder_q = build_product_quote(
        vec![
            unit_product_line(
                1,
                caramel_sale_price,
                caramel.variant_id,
                1,
                tax.as_treatment(),
            ),
            fee_line(2, configured_fee_sum, tax.as_treatment()),
        ],
        Promotion::None,
    )?;
    let order = Order::new(
        placeholder_q,
        Stamp {
            actor,
            at_ms: now_ms,
        },
    )
    .map_err(text)?;
    let opt_accepted = accept_order(
        &mut tx,
        ORDER_OPTION_ADDON,
        &baskrel_orders_postgres::OrderMeta::for_store(1),
        &order,
    )
    .await
    .map_err(text)?;
    let resolved = resolve_and_bind_options(
        &mut tx,
        store,
        ORDER_OPTION_ADDON,
        1,
        caramel.product_id,
        cad_bytes(),
        &[BoundOptionSelection {
            group_id: OPT_GROUP_WRAP,
            choice_ids: vec![OPT_CHOICE_RIBBON, OPT_CHOICE_CARD_UPLOAD],
            attachment: Some(AttachmentRecord {
                digest: stored_media.digest,
                media_type: "image/png".to_owned(),
                byte_len: stored_media.byte_len,
            }),
        }],
        now_ms,
    )
    .await
    .map_err(text)?;
    let fee_sum: i64 = resolved.fee_addons.iter().map(|f| f.fee.minor).sum();
    if fee_sum != configured_fee_sum {
        return Err(format!(
            "resolved option fee sum {fee_sum} != persisted configured sum {configured_fee_sum}"
        ));
    }
    save_line_metadata(
        &mut tx,
        ORDER_OPTION_ADDON,
        0,
        &[LineMetadata {
            line_id: 2,
            description: "Gift wrap and custom note card fee".to_owned(),
            sku: None,
            label: Some("options".to_owned()),
        }],
    )
    .await
    .map_err(text)?;
    let lease_exp = stock_expiry_ms(scenario);
    let opt_res = reserve_stock(
        &mut tx,
        &format!("web-res-{ORDER_OPTION_ADDON}"),
        WEB_CHANNEL,
        lease_exp,
        &[Quantity::from_thousandths(
            units(1),
            StockKey {
                location: scenario.location_id,
                variant: caramel.variant_id,
            },
        )],
    )
    .await
    .map_err(text)?;
    capture_stock_checked(&mut tx, &format!("web-res-{ORDER_OPTION_ADDON}"), false).await?;
    let pay_r = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_OPTION_ADDON,
        Cad,
        OrderCommand {
            id: 1_030_060,
            expected: 0,
            stamp: Stamp {
                actor,
                at_ms: now_ms,
            },
            action: OrderAction::Payment(baskrel_orders::payments::Payment {
                id: 1_021_010,
                kind: baskrel_orders::payments::Kind::Capture,
                amount: order.totals().gross,
            }),
        },
    )
    .await
    .map_err(text)?;
    let comp_r = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_OPTION_ADDON,
        Cad,
        OrderCommand {
            id: 1_030_061,
            expected: 1,
            stamp: Stamp {
                actor,
                at_ms: now_ms + 1_000,
            },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;
    if !opt_accepted
        || opt_res.replayed
        || opt_res.value != StockState::Held
        || pay_r.replayed
        || comp_r.replayed
    {
        return Err(format!(
            "fresh option/add-on receipt mismatch: accepted={opt_accepted} res={opt_res:?} pay={} complete={}",
            pay_r.replayed, comp_r.replayed
        ));
    }
    tx.commit().await.map_err(text)?;

    // Verify signed RetrievalToken access against MemoryMediaStore.
    let scope = RetrievalScope::OrderAttachment {
        order_id: ORDER_OPTION_ADDON as u64,
    };
    let token = RetrievalToken::issue(
        &media_signing_key(store),
        store,
        stored_media.digest,
        scope,
        (now_ms / 1000) + 300,
    );
    let fetched = effects
        .media
        .get(
            &media_signing_key(store),
            store,
            &token,
            &scope,
            now_ms / 1000,
        )
        .map_err(text)?;
    if fetched.is_none() {
        return Err("signed media retrieval failed".to_owned());
    }
    Ok(())
}

async fn run_returns_and_credit_order(
    db: &mut PgConnection,
    scenario: &Scenario,
    effects: &Effects,
) -> Outcome<()> {
    let now_ms = scenario.milestones.dec_yearend - 86_400_000;
    let actor = owner_actor(scenario);
    let loc = scenario.location_id;
    let spark = find_sku(scenario, "BP-SPARK-4PK")?;
    let honey = find_sku(scenario, "BP-HONEY-375")?;
    let oats = find_sku(scenario, "BP-OATS-1KG")?;

    let mut tx = db.begin().await.map_err(text)?;
    let tax = resolve_tax(
        &mut tx,
        &Jurisdiction {
            country: "CA".to_owned(),
            region: Some("NS".to_owned()),
            postal_prefix: None,
        },
        "taxable",
        now_ms,
    )
    .await
    .map_err(text)?;
    let q = build_product_quote(
        vec![
            unit_product_line(
                1,
                spark.unit_price_minor,
                spark.variant_id,
                1,
                tax.as_treatment(),
            ),
            unit_product_line(
                2,
                honey.unit_price_minor,
                honey.variant_id,
                1,
                Treatment::ZeroRated,
            ),
            unit_product_line(
                3,
                oats.unit_price_minor,
                oats.variant_id,
                1,
                Treatment::ZeroRated,
            ),
            shipping_line(4, 1500, tax.as_treatment()),
        ],
        Promotion::None,
    )?;
    let order = Order::new(
        q,
        Stamp {
            actor,
            at_ms: now_ms,
        },
    )
    .map_err(text)?;
    let gross = order.totals().gross;
    let ret_accepted = accept_order(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        &baskrel_orders_postgres::OrderMeta::for_store(1),
        &order,
    )
    .await
    .map_err(text)?;
    let res_key = format!("web-res-{ORDER_RETURNS_CREDIT}");
    let lease_exp = stock_expiry_ms(scenario);
    let ret_res = reserve_stock(
        &mut tx,
        &res_key,
        WEB_CHANNEL,
        lease_exp,
        &[
            Quantity::from_thousandths(
                units(1),
                StockKey {
                    location: loc,
                    variant: spark.variant_id,
                },
            ),
            Quantity::from_thousandths(
                units(1),
                StockKey {
                    location: loc,
                    variant: honey.variant_id,
                },
            ),
            Quantity::from_thousandths(
                units(1),
                StockKey {
                    location: loc,
                    variant: oats.variant_id,
                },
            ),
        ],
    )
    .await
    .map_err(text)?;
    let provider_order_id = format!("bp-web-{ORDER_RETURNS_CREDIT}");
    let preauth_amt = cad(gross.minor + 200); // delayed under-capture: capture `gross` < preauth
    let auth_started = start_authorize(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        AUTH_OP_RETURNS,
        MONERIS_ACCOUNT,
        "CAD",
        preauth_amt,
        gross,
        0,
        &provider_order_id,
        now_ms,
        now_ms + 7 * 86_400_000,
    )
    .await
    .map_err(text)?;
    if !ret_accepted || ret_res.replayed || ret_res.value != StockState::Held || !auth_started {
        return Err(format!(
            "fresh returns preauth receipt mismatch: accepted={ret_accepted} res={ret_res:?} started={auth_started}"
        ));
    }
    tx.commit().await.map_err(text)?;

    let gateway = moneris_gateway(&effects.moneris)?;
    effects.set_now_ms(now_ms + 1_000);
    let auth_outcome = gateway
        .authorize(AuthorizeRequest {
            attempt_id: AUTH_OP_RETURNS,
            account: MONERIS_ACCOUNT.to_owned(),
            provider_order_id,
            amount: preauth_amt,
            token: "ot-returns-009".to_owned(),
        })
        .await
        .map_err(text)?;
    let GatewayOutcome::Approved {
        provider_ref: auth_ref,
        occurred_ms: auth_occurred_ms,
    } = auth_outcome.clone()
    else {
        return Err("returns order preauth declined".to_owned());
    };

    let cap_req_ms = now_ms + 2_000;
    let mut tx = db.begin().await.map_err(text)?;
    lock_order_row(&mut tx, ORDER_RETURNS_CREDIT).await?;
    let auth = resolve_authorize(&mut tx, AUTH_OP_RETURNS, "CAD", Cad, &auth_outcome)
        .await
        .map_err(text)?
        .ok_or("returns authorization missing")?;
    let cap_attempt = baskrel_orders::payments::Attempt {
        id: PAY_RETURNS_CAPTURE,
        account: MONERIS_ACCOUNT.to_owned(),
        amount: gross,
    };
    let req_receipt = request_capture_from_authorization::<Cad, i64>(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        Cad,
        auth.authorization_id,
        OverCapturePolicy::none(),
        OrderCommand {
            id: 1_030_070,
            expected: 0,
            stamp: Stamp {
                actor,
                at_ms: cap_req_ms,
            },
            action: OrderAction::RequestCapture(cap_attempt.clone()),
        },
    )
    .await
    .map_err(text)?;
    if req_receipt.replayed {
        return Err(
            "returns capture request already persisted; refusing initial dispatch".to_owned(),
        );
    }
    tx.commit().await.map_err(text)?;

    effects.set_now_ms(now_ms + 3_000);
    let cap_outcome = gateway
        .capture(CaptureRequest {
            attempt_id: PAY_RETURNS_CAPTURE,
            account: MONERIS_ACCOUNT.to_owned(),
            authorization: auth_ref,
            amount: gross,
        })
        .await
        .map_err(text)?;
    let GatewayOutcome::Approved {
        provider_ref: cap_ref,
        occurred_ms: cap_occurred_ms,
    } = cap_outcome.clone()
    else {
        return Err("returns capture declined".to_owned());
    };
    let cap_reconcile_ms = now_ms + 4_000;
    if !(now_ms <= auth_occurred_ms
        && auth_occurred_ms <= cap_req_ms
        && cap_req_ms <= cap_occurred_ms
        && cap_occurred_ms <= cap_reconcile_ms)
    {
        return Err(format!(
            "returns capture timestamps out of order: accept={now_ms} auth={auth_occurred_ms} req={cap_req_ms} cap={cap_occurred_ms} rec={cap_reconcile_ms}"
        ));
    }

    let mut tx = db.begin().await.map_err(text)?;
    lock_order_row(&mut tx, ORDER_RETURNS_CREDIT).await?;
    capture_stock_checked(&mut tx, &res_key, false).await?;
    let rec = reconcile_order::<Cad, i64>(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        1_030_071,
        Stamp {
            actor,
            at_ms: cap_reconcile_ms,
        },
        capture_resolution(cap_attempt, cap_outcome)?,
    )
    .await
    .map_err(text)?;
    let complete = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        Cad,
        OrderCommand {
            id: 1_030_072,
            expected: 2,
            stamp: Stamp {
                actor,
                at_ms: now_ms + 5_000,
            },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;
    if rec.replayed || complete.replayed {
        return Err(format!(
            "fresh returns settlement receipt mismatch: rec={} complete={}",
            rec.replayed, complete.replayed
        ));
    }
    let credit = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        Cad,
        OrderCommand {
            id: 1_030_073,
            expected: 3,
            stamp: Stamp {
                actor: finance_actor(scenario),
                at_ms: now_ms + 6_000,
            },
            action: OrderAction::CreditCharge {
                line_id: 4,
                amount: cad(500),
                reason: Reason::Correction,
            },
        },
    )
    .await
    .map_err(text)?;
    if credit.replayed {
        return Err("fresh returns CreditCharge unexpectedly replayed".to_owned());
    }

    let spark_k = StockKey {
        location: loc,
        variant: spark.variant_id,
    };
    let honey_k = StockKey {
        location: loc,
        variant: honey.variant_id,
    };
    let oats_k = StockKey {
        location: loc,
        variant: oats.variant_id,
    };
    let ret_before = stock_availability(&mut tx, WEB_CHANNEL, &[spark_k, honey_k, oats_k])
        .await
        .map_err(text)?;

    let ret_discard = return_line::<Cad, i64>(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        Cad,
        &res_key,
        0,
        ReturnDisposition::Discard,
        OrderCommand {
            id: 1_030_074,
            expected: 4,
            stamp: Stamp {
                actor: fulfillment_actor(scenario),
                at_ms: now_ms + 7_000,
            },
            action: OrderAction::Return {
                line_id: 1,
                quantity: Quantity::from_thousandths(units(1), spark.variant_id),
            },
        },
        |_line, v| StockKey {
            location: loc,
            variant: v,
        },
    )
    .await
    .map_err(text)?;
    let ret_quarantine = return_line::<Cad, i64>(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        Cad,
        &res_key,
        1,
        ReturnDisposition::Quarantine,
        OrderCommand {
            id: 1_030_075,
            expected: 5,
            stamp: Stamp {
                actor: fulfillment_actor(scenario),
                at_ms: now_ms + 8_000,
            },
            action: OrderAction::Return {
                line_id: 2,
                quantity: Quantity::from_thousandths(units(1), honey.variant_id),
            },
        },
        |_line, v| StockKey {
            location: loc,
            variant: v,
        },
    )
    .await
    .map_err(text)?;
    let ret_restock = return_line::<Cad, i64>(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        Cad,
        &res_key,
        2,
        ReturnDisposition::Restock,
        OrderCommand {
            id: 1_030_076,
            expected: 6,
            stamp: Stamp {
                actor: fulfillment_actor(scenario),
                at_ms: now_ms + 9_000,
            },
            action: OrderAction::Return {
                line_id: 3,
                quantity: Quantity::from_thousandths(units(1), oats.variant_id),
            },
        },
        |_line, v| StockKey {
            location: loc,
            variant: v,
        },
    )
    .await
    .map_err(text)?;
    if ret_discard.replayed || ret_quarantine.replayed || ret_restock.replayed {
        return Err(format!(
            "fresh return_line receipt mismatch: discard={} quarantine={} restock={}",
            ret_discard.replayed, ret_quarantine.replayed, ret_restock.replayed
        ));
    }
    let ret_after = stock_availability(&mut tx, WEB_CHANNEL, &[spark_k, honey_k, oats_k])
        .await
        .map_err(text)?;
    for (label, k, exp_on_hand, exp_avail, exp_quar) in [
        ("discard_spark", spark_k, 0, 0, 0),
        ("quarantine_honey", honey_k, units(1), 0, units(1)),
        ("restock_oats", oats_k, units(1), units(1), 0),
    ] {
        let b = &ret_before[&k];
        let a = &ret_after[&k];
        if a.on_hand.thousandths - b.on_hand.thousandths != exp_on_hand
            || a.available.thousandths - b.available.thousandths != exp_avail
            || a.quarantined.thousandths - b.quarantined.thousandths != exp_quar
        {
            return Err(format!(
                "return delta mismatch for {label}: got ({}, {}, {}), expected ({exp_on_hand}, {exp_avail}, {exp_quar})",
                a.on_hand.thousandths - b.on_hand.thousandths,
                a.available.thousandths - b.available.thousandths,
                a.quarantined.thousandths - b.quarantined.thousandths
            ));
        }
    }

    let refund_amt = cad(575); // covers 500 net shipping credit + 15% NS HST = 575 minor
    let refund_attempt = baskrel_orders::payments::Attempt {
        id: PAY_RETURNS_REFUND,
        account: MONERIS_ACCOUNT.to_owned(),
        amount: refund_amt,
    };
    let refund_req_ms = now_ms + 10_000;
    let refund_req = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        Cad,
        OrderCommand {
            id: 1_030_077,
            expected: 7,
            stamp: Stamp {
                actor: finance_actor(scenario),
                at_ms: refund_req_ms,
            },
            action: OrderAction::RequestRefund {
                capture_id: PAY_RETURNS_CAPTURE,
                attempt: refund_attempt.clone(),
            },
        },
    )
    .await
    .map_err(text)?;
    if refund_req.replayed {
        return Err(
            "fresh RequestRefund unexpectedly replayed; refusing Decision 004 dispatch".to_owned(),
        );
    }
    tx.commit().await.map_err(text)?;

    effects.set_now_ms(now_ms + 11_000);
    let refund_outcome = gateway
        .refund(RefundRequest {
            attempt_id: PAY_RETURNS_REFUND,
            account: MONERIS_ACCOUNT.to_owned(),
            capture: cap_ref,
            amount: refund_amt,
        })
        .await
        .map_err(text)?;
    let GatewayOutcome::Approved {
        occurred_ms: refund_occurred_ms,
        ..
    } = refund_outcome
    else {
        return Err(format!("returns refund declined: {refund_outcome:?}"));
    };
    let refund_reconcile_ms = now_ms + 12_000;
    if !(cap_reconcile_ms <= refund_req_ms
        && refund_req_ms <= refund_occurred_ms
        && refund_occurred_ms <= refund_reconcile_ms)
    {
        return Err(format!(
            "refund timestamps out of order: cap_rec={cap_reconcile_ms} ref_req={refund_req_ms} ref={refund_occurred_ms} ref_rec={refund_reconcile_ms}"
        ));
    }
    let mut tx = db.begin().await.map_err(text)?;
    let refund_rec = reconcile_refund::<Cad, i64>(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        1_030_078,
        Stamp {
            actor: finance_actor(scenario),
            at_ms: refund_reconcile_ms,
        },
        PAY_RETURNS_CAPTURE,
        refund_resolution(refund_attempt, refund_outcome)?,
    )
    .await
    .map_err(text)?;
    if refund_rec.replayed {
        return Err("fresh reconcile_refund unexpectedly replayed".to_owned());
    }
    tx.commit().await.map_err(text)?;
    Ok(())
}

async fn run_backorder_lifecycle(
    db: &mut PgConnection,
    scenario: &Scenario,
    state: &WebState,
) -> Outcome<()> {
    let now_ms = scenario.milestones.dec_yearend - 10_000;
    let actor = owner_actor(scenario);
    let tea = find_sku(scenario, "BP-TEA-100G")?;
    let key = StockKey {
        location: scenario.location_id,
        variant: tea.variant_id,
    };

    let mut tx = db.begin().await.map_err(text)?;
    // 1. Deplete BP-TEA-100G strictly to 0 available before recording competing obligations.
    let pre = stock_availability(&mut tx, WEB_CHANNEL, &[key])
        .await
        .map_err(text)?;
    let drain_qty = pre[&key].available;
    if drain_qty.thousandths <= 0 {
        return Err("expected positive BP-TEA-100G stock before depletion".to_owned());
    }
    let deplete_units = drain_qty.thousandths / 1000;
    let dep_q = build_product_quote(
        vec![unit_product_line(
            1,
            tea.unit_price_minor,
            tea.variant_id,
            deplete_units,
            Treatment::ZeroRated,
        )],
        Promotion::None,
    )?;
    let dep_order = Order::new(
        dep_q,
        Stamp {
            actor,
            at_ms: now_ms - 5_000,
        },
    )
    .map_err(text)?;
    let dep_accepted = accept_order(
        &mut tx,
        ORDER_BACKORDER_DEPLETE,
        &baskrel_orders_postgres::OrderMeta::for_store(1),
        &dep_order,
    )
    .await
    .map_err(text)?;
    let dep_res = reserve_stock(
        &mut tx,
        BACKORDER_DEPLETE_RES_KEY,
        WEB_CHANNEL,
        stock_expiry_ms(scenario),
        &[drain_qty],
    )
    .await
    .map_err(text)?;
    capture_stock_checked(&mut tx, BACKORDER_DEPLETE_RES_KEY, false).await?;
    let dep_pay = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_BACKORDER_DEPLETE,
        Cad,
        OrderCommand {
            id: 1_030_082,
            expected: 0,
            stamp: Stamp {
                actor,
                at_ms: now_ms - 4_000,
            },
            action: OrderAction::Payment(baskrel_orders::payments::Payment {
                id: 1_021_012,
                kind: baskrel_orders::payments::Kind::Capture,
                amount: dep_order.totals().gross,
            }),
        },
    )
    .await
    .map_err(text)?;
    let dep_comp = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_BACKORDER_DEPLETE,
        Cad,
        OrderCommand {
            id: 1_030_083,
            expected: 1,
            stamp: Stamp {
                actor,
                at_ms: now_ms - 3_000,
            },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;
    let depleted = stock_availability(&mut tx, WEB_CHANNEL, &[key])
        .await
        .map_err(text)?;
    if depleted[&key].available.thousandths != 0 {
        return Err(format!(
            "expected 0 available BP-TEA-100G after depletion, got {}",
            depleted[&key].available.thousandths
        ));
    }
    if !dep_accepted
        || dep_res.replayed
        || dep_res.value != StockState::Held
        || dep_pay.replayed
        || dep_comp.replayed
    {
        return Err(format!(
            "fresh backorder depletion receipt mismatch: accepted={dep_accepted} res={dep_res:?} pay={} complete={}",
            dep_pay.replayed, dep_comp.replayed
        ));
    }
    // Commit depletion separately before accepting competing backorder orders (Spec §3 lock order).
    tx.commit().await.map_err(text)?;

    // 2. Accept BOTH competing backorder orders before acquiring inventory/payment locks.
    let mut tx = db.begin().await.map_err(text)?;
    let qty_1 = Quantity::from_thousandths(units(5), key);
    let qty_2 = Quantity::from_thousandths(units(4), key);
    let q1 = build_product_quote(
        vec![unit_product_line(
            1,
            tea.unit_price_minor,
            tea.variant_id,
            5,
            Treatment::ZeroRated,
        )],
        Promotion::None,
    )?;
    let order1 = Order::new(
        q1,
        Stamp {
            actor,
            at_ms: now_ms,
        },
    )
    .map_err(text)?;
    let q2 = build_product_quote(
        vec![unit_product_line(
            1,
            tea.unit_price_minor,
            tea.variant_id,
            4,
            Treatment::ZeroRated,
        )],
        Promotion::None,
    )?;
    let order2 = Order::new(
        q2,
        Stamp {
            actor,
            at_ms: now_ms + 100,
        },
    )
    .map_err(text)?;
    let ord1_accepted = accept_order(
        &mut tx,
        ORDER_BACKORDER,
        &baskrel_orders_postgres::OrderMeta::for_store(1),
        &order1,
    )
    .await
    .map_err(text)?;
    let ord2_accepted = accept_order(
        &mut tx,
        ORDER_BACKORDER_2,
        &baskrel_orders_postgres::OrderMeta::for_store(1),
        &order2,
    )
    .await
    .map_err(text)?;
    let bo1_rec = record_obligation(&mut tx, &state.backorder_request_key, WEB_CHANNEL, qty_1)
        .await
        .map_err(text)?;
    let bo2_rec = record_obligation(
        &mut tx,
        &state.backorder_second_request_key,
        WEB_CHANNEL,
        qty_2,
    )
    .await
    .map_err(text)?;

    // 3. Receive a partial restock of 7 units and allocate strictly FIFO (5 to #1, 2 to #2).
    let restock_qty = Quantity::from_thousandths(units(7), key);
    let corr = correct_stock(
        &mut tx,
        BACKORDER_COUNT_KEY,
        StockCorrection {
            expected_on_hand: depleted[&key].on_hand.thousandths,
            on_hand: Quantity::from_thousandths(
                depleted[&key].on_hand.thousandths + restock_qty.thousandths,
                key,
            ),
            reason: "Partial supplier shipment of 7 units",
        },
    )
    .await
    .map_err(text)?;
    let allocated = allocate_restock_to_obligations(&mut tx, BACKORDER_RESTOCK_KEY, restock_qty)
        .await
        .map_err(text)?;
    let expected_alloc = vec![
        (
            state.backorder_request_key.clone(),
            Quantity::from_thousandths(units(5), key),
        ),
        (
            state.backorder_second_request_key.clone(),
            Quantity::from_thousandths(units(2), key),
        ),
    ];
    if allocated.value != expected_alloc {
        return Err(format!(
            "FIFO allocation mismatch: got {:?}, expected {:?}",
            allocated.value, expected_alloc
        ));
    }
    let cap = capture_fulfilled_obligation(
        &mut tx,
        &state.backorder_request_key,
        &format!("web-bo-cap-{ORDER_BACKORDER}"),
        key,
        qty_1,
    )
    .await
    .map_err(text)?;
    if cap.value.fulfilled != qty_1 {
        return Err("backorder #1 fulfilled quantity mismatch".to_owned());
    }
    let bo_pay = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_BACKORDER,
        Cad,
        OrderCommand {
            id: 1_030_080,
            expected: 0,
            stamp: Stamp {
                actor,
                at_ms: now_ms + 1_000,
            },
            action: OrderAction::Payment(baskrel_orders::payments::Payment {
                id: 1_021_011,
                kind: baskrel_orders::payments::Kind::Capture,
                amount: order1.totals().gross,
            }),
        },
    )
    .await
    .map_err(text)?;
    let bo_comp = apply_order::<Cad, i64>(
        &mut tx,
        ORDER_BACKORDER,
        Cad,
        OrderCommand {
            id: 1_030_081,
            expected: 1,
            stamp: Stamp {
                actor: fulfillment_actor(scenario),
                at_ms: now_ms + 2_000,
            },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;
    if !ord1_accepted
        || !ord2_accepted
        || bo1_rec.replayed
        || bo2_rec.replayed
        || corr.replayed
        || allocated.replayed
        || cap.replayed
        || bo_pay.replayed
        || bo_comp.replayed
    {
        return Err(format!(
            "fresh backorder receipt mismatch: ord1={ord1_accepted} ord2={ord2_accepted} bo1={} bo2={} corr={} alloc={} cap={} pay={} complete={}",
            bo1_rec.replayed,
            bo2_rec.replayed,
            corr.replayed,
            allocated.replayed,
            cap.replayed,
            bo_pay.replayed,
            bo_comp.replayed
        ));
    }
    tx.commit().await.map_err(text)?;
    Ok(())
}

async fn run_storefront_ops(
    db: &mut PgConnection,
    pool: &PgPool,
    scenario: &Scenario,
    state: &WebState,
    effects: &Effects,
) -> Outcome<Vec<i64>> {
    let store = scenario.store_id;
    let m = scenario.milestones;
    let actor = owner_actor(scenario);
    let mut outbox_ids = Vec::new();

    // 1. Inquiry form with anti-abuse check + lost-ack mail retry deduplication.
    let inquiry = sample_contact_inquiry(scenario)?;
    let guard = HoneypotAndTimingGuard {
        min_elapsed_ms: 1_000,
    };
    let abuse_ctx = AbuseContext {
        store,
        kind: inquiry.kind(),
        client_key_digest: sha256_bytes(b"2001:db8:4201::1"),
        now_ms: m.jun_midyear,
        honeypot_triggered: false,
        submission_elapsed_ms: Some(3_500),
    };
    let form_receipt = submit_checked_with_mail(
        db,
        &guard,
        &abuse_ctx,
        store,
        &state.form_idempotency_key,
        &inquiry,
        &form_forwarding(scenario),
        m.jun_midyear,
    )
    .await
    .map_err(text)?;
    outbox_ids.push(form_receipt.outbox_id);
    effects
        .mail
        .arm_lost_ack_once(&state.form_mail_idempotency_key);

    // 2. Marketing consent triggers (abandoned-cart already dispatched & converted in June):
    //    winback (buyer3), live unsubscribe-before-dispatch suppression (buyer4), anniversary coupon.
    let buyer0 = &scenario.buyers[0];
    let buyer3 = &scenario.buyers[3];
    let buyer4 = &scenario.buyers[4];
    let wb_policy = winback_policy();
    let ann_policy = anniversary_policy();

    // Separate each marketing workflow into its own transaction so consent,
    // mail outbox, and coupon locks are never held across independent workflows
    // (preserving coupon-before-outbox order), and assert fresh trigger outcomes
    // before each commit.
    let mut tx = db.begin().await.map_err(text)?;
    let wb_receipt = run_winback_with_mail(
        &mut tx,
        store,
        &wb_policy,
        &BuyerActivity {
            consent_subject: consent_subject_for(buyer3.buyer_id),
            email: buyer3.email.clone(),
            last_order_at_ms: m.jan_open,
            opted_in: true,
        },
        m.jun_midyear,
        |to| OutboundMessage {
            idempotency_key: format!("marketing:{}", state.winback_trigger_key),
            event_key: "marketing.winback".to_owned(),
            category: MailCategory::Marketing,
            sensitivity: Sensitivity::Standard,
            from_email: format!("hello@{}", scenario.merchant_domain),
            to_email: to.to_owned(),
            reply_to: None,
            consent_subject: Some(consent_subject_for(buyer3.buyer_id)),
            subject: "We miss you at Boreal Pantry".to_owned(),
            text_body: "Explore our summer pantry favourites.".to_owned(),
            html_body: None,
            unsubscribe_url: Some(format!(
                "https://{}/unsubscribe/wb",
                scenario.merchant_domain
            )),
            attachments: Vec::new(),
        },
    )
    .await
    .map_err(text)?;
    let TriggerOutcome::Enqueued {
        record: wb_record,
        replayed: false,
    } = wb_receipt.outcome
    else {
        return Err(format!(
            "fresh winback trigger outcome mismatch: {:?}",
            wb_receipt.outcome
        ));
    };
    if let Some(id) = wb_record.mail_outbox_id {
        outbox_ids.push(id);
    }
    tx.commit().await.map_err(text)?;

    // Enqueue winback for buyer4, then unsubscribe in a separate transaction
    // strictly BEFORE the worker dispatches!
    let mut tx = db.begin().await.map_err(text)?;
    let unsub_receipt = run_winback_with_mail(
        &mut tx,
        store,
        &wb_policy,
        &BuyerActivity {
            consent_subject: consent_subject_for(buyer4.buyer_id),
            email: buyer4.email.clone(),
            last_order_at_ms: m.jan_open,
            opted_in: true,
        },
        m.nov_dst_fall,
        |to| OutboundMessage {
            idempotency_key: format!("marketing:{}", state.unsubscribed_trigger_key),
            event_key: "marketing.winback".to_owned(),
            category: MailCategory::Marketing,
            sensitivity: Sensitivity::Standard,
            from_email: format!("hello@{}", scenario.merchant_domain),
            to_email: to.to_owned(),
            reply_to: None,
            consent_subject: Some(consent_subject_for(buyer4.buyer_id)),
            subject: "Autumn pantry picks".to_owned(),
            text_body: "Fresh harvest staples are back.".to_owned(),
            html_body: None,
            unsubscribe_url: Some(format!(
                "https://{}/unsubscribe/wb2",
                scenario.merchant_domain
            )),
            attachments: Vec::new(),
        },
    )
    .await
    .map_err(text)?;
    let TriggerOutcome::Enqueued {
        record: unsub_record,
        replayed: false,
    } = unsub_receipt.outcome
    else {
        return Err(format!(
            "fresh unsubscribed-winback trigger outcome mismatch: {:?}",
            unsub_receipt.outcome
        ));
    };
    if let Some(id) = unsub_record.mail_outbox_id {
        outbox_ids.push(id);
    }
    tx.commit().await.map_err(text)?;

    let mut tx = db.begin().await.map_err(text)?;
    let unsub_consent = record_unsubscribe(
        &mut tx,
        store,
        &consent_subject_for(buyer4.buyer_id),
        "unsubscribe_link",
        m.nov_dst_fall + 1_000,
    )
    .await
    .map_err(text)?;
    if unsub_consent.status != baskrel_marketing::ConsentStatus::Unsubscribed {
        return Err(format!(
            "expected Unsubscribed consent after unsubscribe, got {:?}",
            unsub_consent.status
        ));
    }
    tx.commit().await.map_err(text)?;

    let mut tx = db.begin().await.map_err(text)?;
    let ann_receipt = run_anniversary_with_coupon_and_mail(
        &mut tx,
        store,
        &ann_policy,
        &AnniversaryCandidate {
            consent_subject: consent_subject_for(buyer0.buyer_id),
            email: buyer0.email.clone(),
            milestone_year: 2023,
            milestone_month: 2,
            milestone_day: 28,
            opted_in: true,
        },
        (2024, 2, 28),
        COUPON_ANNIVERSARY_ID,
        "B0",
        actor,
        m.feb_leap_day - 86_400_000,
        |to, code| {
            anniversary_mail_message(
                &scenario.merchant_domain,
                &state.anniversary_trigger_key,
                buyer0.buyer_id,
                to,
                code,
            )
        },
    )
    .await
    .map_err(text)?;
    let TriggerOutcome::Enqueued {
        record: ann_record,
        replayed: false,
    } = ann_receipt.outcome
    else {
        return Err(format!(
            "fresh anniversary trigger outcome mismatch: {:?}",
            ann_receipt.outcome
        ));
    };
    let Some(ann_outbox_id) = ann_record.mail_outbox_id else {
        return Err("fresh anniversary trigger missing mail_outbox_id".to_owned());
    };
    outbox_ids.push(ann_outbox_id);
    tx.commit().await.map_err(text)?;

    // Flush mail outbox strictly OUTSIDE DB transactions (pass 1 triggers form lost-ack;
    // pass 2 retries cleanly and deduplicates inside SimulatedMailTransport).
    let ledger = PgConsentLedger::new(pool.clone());
    let retry_policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 1_000,
        max_delay_ms: 10_000,
        lease_duration_ms: 30_000,
    };
    effects.set_now_ms(m.nov_dst_fall + 5_000);
    process_outbox(
        db,
        || effects.now_ms(),
        20,
        &retry_policy,
        &effects.mail,
        &ledger,
    )
    .await
    .map_err(text)?;
    effects.set_now_ms(m.nov_dst_fall + 10_000);
    process_outbox(
        db,
        || effects.now_ms(),
        20,
        &retry_policy,
        &effects.mail,
        &ledger,
    )
    .await
    .map_err(text)?;

    let mut tx = db.begin().await.map_err(text)?;
    for key in [
        &state.winback_trigger_key,
        &state.unsubscribed_trigger_key,
        &state.anniversary_trigger_key,
    ] {
        let reconciled =
            reconcile_mail_trigger_status(&mut tx, store, key, m.nov_dst_fall + 10_000)
                .await
                .map_err(text)?;
        if key == &state.anniversary_trigger_key {
            let status = reconciled.as_ref().map(|r| r.status.as_str());
            if status != Some("dispatched") {
                return Err(format!(
                    "expected anniversary trigger dispatched before cleanup, got {status:?}"
                ));
            }
        }
    }
    // Cleanup expired anniversary coupon at year-end.
    let ann_cleanup = cleanup_expired_anniversary_coupons(
        &mut tx,
        store,
        m.dec_yearend / 1000,
        10,
        m.dec_yearend,
    )
    .await
    .map_err(text)?;
    if ann_cleanup.deleted_coupon_ids != [COUPON_ANNIVERSARY_ID]
        || ann_cleanup.marked_triggers != 1
        || ann_cleanup.retained_referenced != 0
    {
        return Err(format!(
            "unexpected fresh anniversary cleanup report: {ann_cleanup:?}"
        ));
    }
    tx.commit().await.map_err(text)?;

    // 3. Decoupled FTS/facet search indexing in SEARCH_EXT_SCHEMA.
    let ext = ExtensionConfig::with_schema(SEARCH_EXT_SCHEMA).map_err(text)?;
    let mut tx = db.begin().await.map_err(text)?;
    for p in scenario
        .products
        .iter()
        .filter(|p| p.kind == ProductKind::Regular)
    {
        let cat = if p.tax_class == "taxable" {
            "sweets"
        } else {
            "pantry"
        };
        pg_search_upsert(
            &mut tx,
            &SearchDocument {
                store,
                doc_id: SEARCH_DOC_BASE + p.product_id as u64,
                revision: 1,
                sku: Some(p.sku.clone()),
                title: p.title_en.clone(),
                body: p.title_fr.clone(),
                visibility: SearchVisibility::Public,
                availability: SearchAvailability::InStock,
                price_cents: Some(p.unit_price_minor),
                currency: Some(cad_bytes()),
                categories: BTreeSet::from([cat.to_owned()]),
                tags: BTreeSet::from(["boreal".to_owned()]),
                attributes: BTreeMap::from([(
                    "tax_class".to_owned(),
                    BTreeSet::from([p.tax_class.clone()]),
                )]),
                updated_at_ms: m.dec_yearend,
            },
            Dictionary::English,
            &ext,
        )
        .await
        .map_err(text)?;
    }

    // 4. SEO redirects (301 exact, 301 pattern prefix, 302 prefix, 410 safe-regex) + hit counts + editorial override.
    for rule in [
        RedirectRule {
            id: REDIRECT_301_ID,
            pattern: "/old-maple".to_owned(),
            kind: RedirectKind::Exact,
            status: RedirectStatus::MovedPermanently,
            target: Some("/products/bp-maple-500".to_owned()),
            priority: 10,
            enabled: true,
        },
        RedirectRule {
            id: REDIRECT_301_PATTERN_ID,
            pattern: "/legacy/".to_owned(),
            kind: RedirectKind::Prefix,
            status: RedirectStatus::MovedPermanently,
            target: Some("/collections/pantry".to_owned()),
            priority: 8,
            enabled: true,
        },
        RedirectRule {
            id: REDIRECT_302_ID,
            pattern: "/seasonal/".to_owned(),
            kind: RedirectKind::Prefix,
            status: RedirectStatus::Found,
            target: Some("/collections/holiday".to_owned()),
            priority: 5,
            enabled: true,
        },
        RedirectRule {
            id: REDIRECT_410_ID,
            pattern: "^/retired/[0-9]+$".to_owned(),
            kind: RedirectKind::Regex,
            status: RedirectStatus::Gone,
            target: None,
            priority: 1,
            enabled: true,
        },
    ] {
        upsert_redirect(&mut tx, store, &rule, 0, m.jun_midyear)
            .await
            .map_err(text)?;
    }
    let _ = resolve_and_record_hit(&mut tx, store, "/old-maple", m.dec_yearend)
        .await
        .map_err(text)?;
    let _ = resolve_and_record_hit(&mut tx, store, "/legacy/tea", m.dec_yearend)
        .await
        .map_err(text)?;
    let _ = resolve_and_record_hit(&mut tx, store, "/seasonal/winter", m.dec_yearend)
        .await
        .map_err(text)?;
    let _ = resolve_and_record_hit(&mut tx, store, "/retired/42", m.dec_yearend)
        .await
        .map_err(text)?;
    upsert_editorial(
        &mut tx,
        store,
        &EditorialOverride {
            title_override: Some("Amber Maple Syrup — Boreal Pantry".to_owned()),
            description_override: Some("Small-batch Canadian amber maple syrup.".to_owned()),
            robots: Some(RobotsDirective::index_follow()),
            primary_category: Some("pantry".to_owned()),
            ..EditorialOverride::for_path("/products/bp-maple-500")
        },
        0,
        m.dec_yearend,
    )
    .await
    .map_err(text)?;

    // 5. Scheduled CMS page block, banner, and popup windows.
    let block = PageBlockContent {
        slot: "hero".to_owned(),
        heading: Some("Winter Harvest".to_owned()),
        body_text: "Canadian pantry staples delivered fresh.".to_owned(),
        cta_label: Some("Shop Pantry".to_owned()),
        cta_href: Some("/collections/pantry".to_owned()),
        enabled: true,
    };
    append_template(
        &mut tx,
        TemplateScope {
            store,
            kind: TemplateKind::PageBlock,
            key: &state.page_block_key,
        },
        0,
        actor,
        &block,
        |b| b.validate().is_ok(),
    )
    .await
    .map_err(text)?;
    let banner = ScheduledNoticeContent {
        title: "Midyear Maple Event".to_owned(),
        body_text: "Free ambient delivery over $50.".to_owned(),
        cta_label: Some("Browse".to_owned()),
        cta_href: Some("/collections/pantry".to_owned()),
        placement: "top_bar".to_owned(),
        dismissible: true,
        priority: 1,
        window: ScheduleWindow {
            start_at_ms: m.mar_dst_spring,
            end_at_ms: m.nov_dst_fall,
        },
        enabled: true,
    };
    append_scheduled(
        &mut tx,
        TemplateScope {
            store,
            kind: TemplateKind::Banner,
            key: &state.schedule_banner_key,
        },
        0,
        actor,
        ContentSchedule {
            start_at_ms: banner.window.start_at_ms,
            end_at_ms: banner.window.end_at_ms,
            priority: banner.priority,
            enabled: banner.enabled,
        },
        &banner,
        |n| n.validate().is_ok(),
    )
    .await
    .map_err(text)?;
    let popup = ScheduledNoticeContent {
        title: "Leap Day Tasting Box".to_owned(),
        body_text: "Available February 29 only.".to_owned(),
        cta_label: None,
        cta_href: None,
        placement: "modal".to_owned(),
        dismissible: true,
        priority: 1,
        window: ScheduleWindow {
            start_at_ms: m.feb_leap_day - 3_600_000,
            end_at_ms: m.feb_leap_day + 3_600_000,
        },
        enabled: true,
    };
    append_scheduled(
        &mut tx,
        TemplateScope {
            store,
            kind: TemplateKind::Popup,
            key: &state.schedule_popup_key,
        },
        0,
        actor,
        ContentSchedule {
            start_at_ms: popup.window.start_at_ms,
            end_at_ms: popup.window.end_at_ms,
            priority: popup.priority,
            enabled: popup.enabled,
        },
        &popup,
        |n| n.validate().is_ok(),
    )
    .await
    .map_err(text)?;
    tx.commit().await.map_err(text)?;

    // 6. Consent-gated analytics events derived from accepted guest order (outside DB tx).
    let mut tx = db.begin().await.map_err(text)?;
    let guest_order = load_order::<Cad, i64>(&mut tx, ORDER_GUEST_EXACT, Cad)
        .await
        .map_err(text)?;
    let guest_line_meta =
        baskrel_orders_postgres::load_line_metadata(&mut tx, ORDER_GUEST_EXACT, 0)
            .await
            .map_err(text)?;
    tx.commit().await.map_err(text)?;
    let (item_sku, item_qty, item_unit_price) = match guest_order.original().lines.first() {
        Some(line) => {
            let sku = guest_line_meta
                .iter()
                .find(|m| m.line_id == line.id)
                .and_then(|m| m.sku.clone())
                .ok_or_else(|| {
                    format!(
                        "guest order line {} missing persisted SKU metadata",
                        line.id
                    )
                })?;
            match line.kind {
                CartKind::Product {
                    unit_price,
                    quantity,
                    ..
                }
                | CartKind::Custom {
                    unit_price,
                    quantity,
                    ..
                } => (
                    sku,
                    (quantity.thousandths / 1000).max(0) as u32,
                    unit_price.price.minor,
                ),
                CartKind::Shipping(m) | CartKind::Fee(m) => (sku, 1, m.minor),
            }
        }
        None => return Err("guest order missing line 1 for analytics".to_owned()),
    };
    let mut analytics = effects.analytics.clone();
    let granted_event = AnalyticsEvent {
        event_id: format!("web-evt-granted-{ORDER_GUEST_EXACT}"),
        kind: AnalyticsEventKind::Purchase,
        occurred_at_ms: m.jan_open,
        path: "/checkout/complete".to_owned(),
        value_minor: Some(guest_order.totals().gross.minor),
        currency: Some("CAD".to_owned()),
        currency_scale: Some(2),
        items: vec![AnalyticsItem {
            item_id: item_sku,
            name: None,
            quantity: item_qty,
            unit_price_minor: item_unit_price,
        }],
    };
    let denied_event = AnalyticsEvent {
        event_id: format!("web-evt-denied-{ORDER_B2B_COUPON}"),
        kind: AnalyticsEventKind::PageView,
        occurred_at_ms: m.feb_leap_day,
        path: "/products/bp-maple-500".to_owned(),
        value_minor: None,
        currency: None,
        currency_scale: None,
        items: Vec::new(),
    };
    dispatch_analytics_event(
        &granted_event,
        &AnalyticsConsent::Granted {
            latest_record: None,
            expected_email: None,
        },
        &mut analytics,
    )
    .map_err(text)?;
    dispatch_analytics_event(&denied_event, &AnalyticsConsent::Denied, &mut analytics)
        .map_err(text)?;

    Ok(outbox_ids)
}

/// Record deterministic observations across every web/storefront subsystem.
pub async fn observe(
    db: &mut PgConnection,
    _pool: &PgPool,
    scenario: &Scenario,
    state: &WebState,
    effects: &Effects,
    seen: &mut Seen,
) -> Outcome<()> {
    let store = scenario.store_id;
    let m = scenario.milestones;
    let loc = scenario.location_id;

    let mut tx = db.begin().await.map_err(text)?;

    // 1. Pending checkout-signup block.
    let pending = load_account(&mut tx, store, state.pending_signup_account_id)
        .await
        .map_err(text)?
        .ok_or("pending signup account missing")?;
    let order_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM baskrel_orders.orders WHERE order_id = $1)",
    )
    .bind(state.rejected_signup_order_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(text)?;
    let res_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM baskrel_inventory.reservations WHERE request_key = $1)",
    )
    .bind(format!("web-res-{}", state.rejected_signup_order_id))
    .fetch_one(&mut *tx)
    .await
    .map_err(text)?;
    let pay_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM baskrel_payments.events WHERE order_id = $1)
             OR EXISTS(SELECT 1 FROM baskrel_payments.authorization_operations WHERE order_id = $1)",
    )
    .bind(state.rejected_signup_order_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(text)?;
    record(
        seen,
        "customer/pending_signup/status".into(),
        json!(match pending.approval_status {
            ApprovalStatus::Pending => "pending",
            ApprovalStatus::Approved => "approved",
            ApprovalStatus::Exempt => "exempt",
            ApprovalStatus::Disapproved => "disapproved",
            ApprovalStatus::Unknown => "unknown",
        }),
    )?;
    record(
        seen,
        "customer/pending_signup/order_exists".into(),
        json!(order_exists),
    )?;
    record(
        seen,
        "customer/pending_signup/reservation_exists".into(),
        json!(res_exists),
    )?;
    record(
        seen,
        "customer/pending_signup/payment_exists".into(),
        json!(pay_exists),
    )?;

    // 2. Blocked buyer revision + revoked Decision 011 OAuth grants & company memberships.
    let blocked = load_account(&mut tx, store, state.blocked_buyer_id)
        .await
        .map_err(text)?
        .ok_or("blocked buyer account missing")?;
    let active_grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_customer.grants
         WHERE store = $1 AND account = $2 AND revoked_ms IS NULL",
    )
    .bind(store as i64)
    .bind(state.blocked_buyer_id as i64)
    .fetch_one(&mut *tx)
    .await
    .map_err(text)?;
    let exchanged_and_revoked_grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_customer.grants
         WHERE store = $1 AND account = $2 AND redeemed_ms IS NOT NULL AND revoked_ms IS NOT NULL",
    )
    .bind(store as i64)
    .bind(state.blocked_buyer_id as i64)
    .fetch_one(&mut *tx)
    .await
    .map_err(text)?;
    let memberships = list_memberships_for_buyer(&mut tx, store, state.blocked_buyer_customer_id)
        .await
        .map_err(text)?;
    let active_memberships = memberships
        .iter()
        .filter(|mb| mb.revoked_at_ms.is_none())
        .count();
    let events = list_account_events(&mut tx, store, state.blocked_buyer_id)
        .await
        .map_err(text)?;
    let was_blocked = events.iter().any(|e| e.kind == AccountEventKind::Blocked);
    let was_unblocked = events.iter().any(|e| e.kind == AccountEventKind::Unblocked);
    record(
        seen,
        "customer/blocked/blocked".into(),
        json!(blocked.blocked),
    )?;
    record(
        seen,
        "customer/blocked/was_blocked".into(),
        json!(was_blocked),
    )?;
    record(
        seen,
        "customer/blocked/was_unblocked".into(),
        json!(was_unblocked),
    )?;
    record(
        seen,
        "customer/blocked/revision".into(),
        json!(blocked.revision),
    )?;
    record(
        seen,
        "customer/blocked/active_oauth_grants".into(),
        json!(active_grants),
    )?;
    record(
        seen,
        "customer/blocked/exchanged_and_revoked_grants".into(),
        json!(exchanged_and_revoked_grants),
    )?;
    let oauth_order_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM baskrel_orders.orders WHERE order_id = $1)",
    )
    .bind(ORDER_BLOCKED_BUYER_READ)
    .fetch_one(&mut *tx)
    .await
    .map_err(text)?;
    record(
        seen,
        "customer/blocked/oauth_order_exists".into(),
        json!(oauth_order_exists),
    )?;
    record(
        seen,
        "customer/blocked/active_company_memberships".into(),
        json!(active_memberships),
    )?;

    // 2b. B2B order monetary components & persisted WINTER10 usage state.
    let b2b_order = load_order::<Cad, i64>(&mut tx, ORDER_B2B_COUPON, Cad)
        .await
        .map_err(text)?;
    let b2b_orig = &b2b_order.original().totals;
    let b2b_coupon_state: Option<String> = sqlx::query_scalar(
        "SELECT state FROM baskrel_coupons.usage_reservations
         WHERE store = $1 AND order_id = $2 AND coupon_id = $3",
    )
    .bind(store as i64)
    .bind(ORDER_B2B_COUPON)
    .bind(COUPON_WINTER10_ID as i64)
    .fetch_optional(&mut *tx)
    .await
    .map_err(text)?;
    record(
        seen,
        "b2b/discount_minor".into(),
        json!(b2b_orig.discount.minor),
    )?;
    record(
        seen,
        "b2b/shipping_minor".into(),
        json!(b2b_orig.shipping.minor),
    )?;
    record(seen, "b2b/tax_minor".into(), json!(b2b_orig.tax.minor))?;
    record(seen, "b2b/gross_minor".into(), json!(b2b_orig.gross.minor))?;
    record(
        seen,
        "b2b/coupon_usage_state".into(),
        json!(b2b_coupon_state),
    )?;

    // 3. Marketing triggers & unsubscribe-before-dispatch suppression.
    let unsub = load_trigger(&mut tx, store, &state.unsubscribed_trigger_key)
        .await
        .map_err(text)?
        .ok_or("unsubscribed trigger missing")?;
    let conv = load_trigger(&mut tx, store, &state.converted_cart_trigger_key)
        .await
        .map_err(text)?
        .ok_or("converted cart trigger missing")?;
    let wb = load_trigger(&mut tx, store, &state.winback_trigger_key)
        .await
        .map_err(text)?
        .ok_or("winback trigger missing")?;
    let ann = load_trigger(&mut tx, store, &state.anniversary_trigger_key)
        .await
        .map_err(text)?
        .ok_or("anniversary trigger missing")?;
    let ann_dispatched_at_ms = ann
        .dispatched_at_ms
        .ok_or("anniversary trigger missing dispatched_at_ms")?;
    let ann_coupon_expires_at = ann
        .coupon_expires_at
        .ok_or("anniversary trigger missing coupon_expires_at")?;
    if !(ann.created_at_ms <= ann_dispatched_at_ms
        && ann_dispatched_at_ms / 1_000 < ann_coupon_expires_at
        && ann_coupon_expires_at <= m.dec_yearend / 1_000)
    {
        return Err(format!(
            "anniversary coupon validity window violated: created_at_ms={}, dispatched_at_ms={}, coupon_expires_at={}, cleanup_at_ms={}",
            ann.created_at_ms, ann_dispatched_at_ms, ann_coupon_expires_at, m.dec_yearend
        ));
    }
    let mail_snap = effects.mail.snapshot();
    let unsub_mail_key = format!("marketing:{}", state.unsubscribed_trigger_key);
    let unsub_delivered = mail_snap
        .delivered_idempotency_keys
        .contains(&unsub_mail_key);
    record(
        seen,
        "marketing/unsubscribed/trigger_status".into(),
        json!(unsub.status.as_str()),
    )?;
    record(
        seen,
        "marketing/unsubscribed/delivered_by_transport".into(),
        json!(unsub_delivered),
    )?;
    record(
        seen,
        "marketing/abandoned_cart/converted".into(),
        json!(conv.converted_order_id.is_some()),
    )?;
    record(
        seen,
        "marketing/abandoned_cart/converted_order_id".into(),
        json!(conv.converted_order_id),
    )?;
    record(
        seen,
        "marketing/winback/status".into(),
        json!(wb.status.as_str()),
    )?;
    record(
        seen,
        "marketing/anniversary/status".into(),
        json!(ann.status.as_str()),
    )?;

    // 4. Gift cards: multi-card redemption + claim-secret audit scrubbing.
    let gc_redeemed = redeemed_all(&mut tx, store as i64, ORDER_MULTI_GC_REDEEM)
        .await
        .map_err(text)?;
    let audit_rows: Vec<(Option<String>, Option<String>, String)> = sqlx::query_as(
        "SELECT subject_preview, error_code, coalesce(provider_message_id, '')
         FROM baskrel_mail.delivery_audit WHERE store = $1",
    )
    .bind(store as i64)
    .fetch_all(&mut *tx)
    .await
    .map_err(text)?;
    let secret_audit_clean = state.gift_card_claim_secrets.iter().all(|secret| {
        audit_rows.iter().all(|(preview, err_code, provider_id)| {
            !preview.as_deref().unwrap_or("").contains(secret)
                && !err_code.as_deref().unwrap_or("").contains(secret)
                && !provider_id.contains(secret)
        })
    });
    let mut outbox_statuses = Vec::new();
    for key in &state.mail_idempotency_keys {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT status FROM baskrel_mail.outbox WHERE store = $1 AND idempotency_key = $2",
        )
        .bind(store as i64)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(text)?;
        if let Some((status,)) = row {
            outbox_statuses.push((key.clone(), status));
        }
    }
    record(
        seen,
        "gift_cards/multi_card_redemption/count".into(),
        json!(gc_redeemed.len()),
    )?;
    record(
        seen,
        "gift_cards/secret_audit_clean".into(),
        json!(secret_audit_clean),
    )?;
    record(seen, "mail/outbox_statuses".into(), json!(outbox_statuses))?;
    let mut gc_audit_count = 0usize;
    let mut gc_redacted_sent = true;
    for idx in 1..=2 {
        let key = format!("web-gc-mail-{store}-{idx}");
        let row: Option<(i64, String, String)> = sqlx::query_as(
            "SELECT id, status, sensitivity FROM baskrel_mail.outbox WHERE store = $1 AND idempotency_key = $2",
        )
        .bind(store as i64)
        .bind(&key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(text)?;
        let Some((outbox_id, status, sensitivity)) = row else {
            gc_redacted_sent = false;
            continue;
        };
        if status != "sent" || sensitivity != "redacted_audit" {
            gc_redacted_sent = false;
        }
        let entries = list_delivery_audit(&mut tx, store, outbox_id)
            .await
            .map_err(text)?;
        if entries.is_empty()
            || !entries.iter().any(|e| e.outcome.as_str() == "sent")
            || !entries
                .iter()
                .all(|e| e.sensitivity == Sensitivity::RedactedAudit && e.subject_preview.is_none())
        {
            gc_redacted_sent = false;
        }
        gc_audit_count += entries.len();
    }
    record(
        seen,
        "gift_cards/audit_entry_count".into(),
        json!(gc_audit_count),
    )?;
    record(
        seen,
        "gift_cards/audit_preview_redacted".into(),
        json!(gc_audit_count >= 2 && gc_redacted_sent),
    )?;

    // 5. Orders, uncertain capture recovery, returns/credits, bundle return, options attachment.
    let uncertain_order = load_order::<Cad, i64>(&mut tx, state.uncertain_capture_order_id, Cad)
        .await
        .map_err(text)?;
    let uncertain_resolved = uncertain_order.history().iter().any(|r| {
        matches!(
            r.action,
            OrderAction::ResolveCapture(baskrel_orders::payments::Resolution { .. })
        )
    });
    let moneris_snap = effects.moneris.snapshot();
    let uncertain_gateway_captures = moneris_snap
        .captures_by_order
        .get(&format!("bp-web-{}", state.uncertain_capture_order_id))
        .map_or(0, Vec::len);
    record(
        seen,
        "payments/uncertain_capture/reconciled".into(),
        json!(uncertain_resolved),
    )?;
    record(
        seen,
        "payments/uncertain_capture/gateway_captures".into(),
        json!(uncertain_gateway_captures),
    )?;
    record(
        seen,
        "payments/uncertain_capture/net_captured_minor".into(),
        json!(uncertain_order.net_captured().minor),
    )?;

    let bundle_comp_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_orders.return_components WHERE order_id = $1",
    )
    .bind(state.bundle_order_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(text)?;
    let bundle_restock_deltas: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT variant_id, restock_delta, quarantined
         FROM baskrel_inventory.adjustments
         WHERE request_key = $1 AND kind = 'return'
         ORDER BY variant_id",
    )
    .bind(format!("web-res-{}", state.bundle_order_id))
    .fetch_all(&mut *tx)
    .await
    .map_err(text)?;
    record(
        seen,
        "orders/bundle/component_return_count".into(),
        json!(bundle_comp_count),
    )?;
    record(
        seen,
        "orders/bundle/return_replayed_cleanly".into(),
        json!(bundle_comp_count == 2),
    )?;
    let bundle_oats = find_sku(scenario, "BP-OATS-1KG")?;
    let bundle_truffle = find_sku(scenario, "BP-TRUFFLE-12")?;
    let ret_spark = find_sku(scenario, "BP-SPARK-4PK")?;
    let ret_honey = find_sku(scenario, "BP-HONEY-375")?;
    let mut expected_bundle_deltas = vec![
        (bundle_oats.variant_id, 1000, 0),
        (bundle_truffle.variant_id, 1000, 0),
    ];
    expected_bundle_deltas.sort();
    let mut observed_bundle_deltas = bundle_restock_deltas.clone();
    observed_bundle_deltas.sort();
    let bundle_deltas_verified = observed_bundle_deltas == expected_bundle_deltas;
    record(
        seen,
        "orders/bundle/return_deltas_verified".into(),
        json!(bundle_deltas_verified),
    )?;
    record(
        seen,
        "orders/bundle/restock_deltas".into(),
        json!(
            bundle_restock_deltas
                .iter()
                .map(|(v, r, q)| json!({ "variant_id": v, "restock_delta": r, "quarantined": q }))
                .collect::<Vec<_>>()
        ),
    )?;

    let returns_order = load_order::<Cad, i64>(&mut tx, state.returns_credit_order_id, Cad)
        .await
        .map_err(text)?;
    let shipping_credit_minor: i64 = returns_order
        .history()
        .iter()
        .filter_map(|r| match r.action {
            OrderAction::CreditCharge { amount, .. } => Some(amount.minor),
            _ => None,
        })
        .sum();
    let mut dispositions: Vec<String> = sqlx::query_scalar(
        "SELECT disposition FROM baskrel_orders.returns WHERE order_id = $1 ORDER BY disposition",
    )
    .bind(state.returns_credit_order_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(text)?;
    dispositions.sort();
    let return_adjustments: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT variant_id, restock_delta, quarantined
         FROM baskrel_inventory.adjustments
         WHERE request_key = $1 AND kind = 'return'
         ORDER BY variant_id",
    )
    .bind(format!("web-res-{}", state.returns_credit_order_id))
    .fetch_all(&mut *tx)
    .await
    .map_err(text)?;
    record(
        seen,
        "orders/returns_credit/shipping_credit_minor".into(),
        json!(shipping_credit_minor),
    )?;
    record(
        seen,
        "orders/returns_credit/dispositions".into(),
        json!(dispositions),
    )?;
    let mut expected_return_deltas = vec![
        (bundle_oats.variant_id, 1000, 0),
        (ret_honey.variant_id, 1000, 1000),
        (ret_spark.variant_id, 0, 0),
    ];
    expected_return_deltas.sort();
    let mut observed_return_deltas = return_adjustments.clone();
    observed_return_deltas.sort();
    let return_deltas_verified = observed_return_deltas == expected_return_deltas;
    record(
        seen,
        "orders/returns_credit/stock_deltas_verified".into(),
        json!(return_deltas_verified),
    )?;
    record(
        seen,
        "orders/returns_credit/stock_deltas".into(),
        json!(
            return_adjustments
                .iter()
                .map(|(v, r, q)| json!({ "variant_id": v, "restock_delta": r, "quarantined": q }))
                .collect::<Vec<_>>()
        ),
    )?;
    record(
        seen,
        "orders/returns_credit/net_captured_minor".into(),
        json!(returns_order.net_captured().minor),
    )?;

    let addon_order = load_order::<Cad, i64>(&mut tx, state.option_addon_order_id, Cad)
        .await
        .map_err(text)?;
    let addon_unit_price = match addon_order.original().lines.first().map(|l| &l.kind) {
        Some(CartKind::Product { unit_price, .. }) => Some(unit_price.price.minor),
        _ => None,
    };
    record(
        seen,
        "orders/option_addon/unit_price_minor".into(),
        json!(addon_unit_price),
    )?;

    let attachments = load_order_line_attachments(
        &mut tx,
        store,
        state.attachment_order_line.0,
        state.attachment_order_line.1,
    )
    .await
    .map_err(text)?;
    record(
        seen,
        "orders/option_addon/attachment_count".into(),
        json!(attachments.len()),
    )?;

    let mut order_totals = BTreeMap::new();
    for &order_id in &state.order_ids {
        let ord = load_order::<Cad, i64>(&mut tx, order_id, Cad)
            .await
            .map_err(text)?;
        order_totals.insert(order_id.to_string(), ord.totals().gross.minor);
    }
    record(
        seen,
        "orders/totals_gross_minor".into(),
        json!(order_totals),
    )?;

    // 6. Competing FIFO backorder obligations.
    let (bo_req, bo_ful, bo_cap): (i64, i64, i64) = sqlx::query_as(
        "SELECT requested, fulfilled, captured FROM baskrel_inventory.obligations
         WHERE request_key = $1 AND location_id = $2 AND variant_id = $3",
    )
    .bind(&state.backorder_request_key)
    .bind(loc)
    .bind(state.backorder_variant_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(text)?;
    let (bo2_req, bo2_ful, bo2_cap): (i64, i64, i64) = sqlx::query_as(
        "SELECT requested, fulfilled, captured FROM baskrel_inventory.obligations
         WHERE request_key = $1 AND location_id = $2 AND variant_id = $3",
    )
    .bind(&state.backorder_second_request_key)
    .bind(loc)
    .bind(state.backorder_variant_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(text)?;
    record(
        seen,
        "inventory/backorder/fulfilled_matches_requested".into(),
        json!(bo_ful == bo_req),
    )?;
    record(
        seen,
        "inventory/backorder/captured_matches_requested".into(),
        json!(bo_cap == bo_req),
    )?;
    record(
        seen,
        "inventory/backorder/fifo_first_allocated".into(),
        json!(bo_ful),
    )?;
    record(
        seen,
        "inventory/backorder/fifo_second_allocated".into(),
        json!(bo2_ful),
    )?;
    record(
        seen,
        "inventory/backorder/fifo_first_remaining".into(),
        json!(bo_req - bo_ful),
    )?;
    record(
        seen,
        "inventory/backorder/fifo_second_remaining".into(),
        json!(bo2_req - bo2_ful),
    )?;
    record(
        seen,
        "inventory/backorder/fifo_second_captured".into(),
        json!(bo2_cap),
    )?;

    // 7. Search FTS & facets.
    let ext = ExtensionConfig::with_schema(SEARCH_EXT_SCHEMA).map_err(text)?;
    let mut fts_q = SearchQuery::storefront_default(store);
    fts_q.text = Some("maple".to_owned());
    fts_q.dictionary = Dictionary::English;
    let fts = pg_search(&mut tx, &fts_q, &ext).await.map_err(text)?;
    let mut facet_q = SearchQuery::storefront_default(store);
    facet_q.facets = FacetFilter {
        categories: BTreeSet::from(["pantry".to_owned()]),
        ..Default::default()
    };
    facet_q.sort = SortOrder::TitleAsc;
    let faceted = pg_search(&mut tx, &facet_q, &ext).await.map_err(text)?;
    record(seen, "search/fts_hit_count".into(), json!(fts.hits.len()))?;
    record(
        seen,
        "search/facet_category_count".into(),
        json!(faceted.hits.len()),
    )?;

    // 8. SEO redirects & editorial override.
    let r301 = baskrel_seo_postgres::resolve_redirect(&mut tx, store, "/old-maple")
        .await
        .map_err(text)?
        .ok_or("301 redirect missing")?;
    let r301_pattern = baskrel_seo_postgres::resolve_redirect(&mut tx, store, "/legacy/tea")
        .await
        .map_err(text)?
        .ok_or("pattern 301 redirect missing")?;
    let r302 = baskrel_seo_postgres::resolve_redirect(&mut tx, store, "/seasonal/winter")
        .await
        .map_err(text)?
        .ok_or("302 redirect missing")?;
    let r410 = baskrel_seo_postgres::resolve_redirect(&mut tx, store, "/retired/42")
        .await
        .map_err(text)?
        .ok_or("410 redirect missing")?;
    let ed = baskrel_seo_postgres::load_editorial(&mut tx, store, "/products/bp-maple-500")
        .await
        .map_err(text)?
        .ok_or("editorial override missing")?;
    let base_page = SeoPage {
        title: "Amber Maple Syrup".to_owned(),
        description: "Base".to_owned(),
        canonical: format!("https://{}/products/bp-maple-500", scenario.merchant_domain),
        language: "en".to_owned(),
        indexable: true,
        image: None,
        breadcrumbs: Vec::new(),
        alternates: Vec::new(),
        product: Some(SeoProduct {
            name: "Amber Maple Syrup 500 mL".to_owned(),
            offers: vec![SeoOffer {
                url: format!("https://{}/products/bp-maple-500", scenario.merchant_domain),
                price_cents: 1495,
                currency: "CAD".to_owned(),
                available: true,
            }],
        }),
    };
    let (merged_page, _) = apply_editorial(&base_page, &ed.entry).map_err(text)?;
    let redirects = baskrel_seo_postgres::load_redirects(&mut tx, store, false)
        .await
        .map_err(text)?;
    let redirect_hits_recorded = redirects.iter().all(|r| r.hit_count >= 1);
    record(
        seen,
        "seo/redirects/301_status".into(),
        json!(r301.status.code()),
    )?;
    record(
        seen,
        "seo/redirects/301_pattern_status".into(),
        json!(r301_pattern.status.code()),
    )?;
    record(
        seen,
        "seo/redirects/302_status".into(),
        json!(r302.status.code()),
    )?;
    record(
        seen,
        "seo/redirects/410_status".into(),
        json!(r410.status.code()),
    )?;
    record(
        seen,
        "seo/redirects/all_hits_recorded".into(),
        json!(redirect_hits_recorded),
    )?;
    record(seen, "seo/editorial/title".into(), json!(merged_page.title))?;

    // 9. Scheduled CMS windows.
    let hero = load_page_block::<PageBlockContent>(&mut tx, store, &state.page_block_key, None)
        .await
        .map_err(text)?;
    let banners_mid =
        load_active::<ScheduledNoticeContent>(&mut tx, store, TemplateKind::Banner, m.jun_midyear)
            .await
            .map_err(text)?;
    let banners_after =
        load_active::<ScheduledNoticeContent>(&mut tx, store, TemplateKind::Banner, m.dec_yearend)
            .await
            .map_err(text)?;
    let popups_leap =
        load_active::<ScheduledNoticeContent>(&mut tx, store, TemplateKind::Popup, m.feb_leap_day)
            .await
            .map_err(text)?;
    let popups_outside =
        load_active::<ScheduledNoticeContent>(&mut tx, store, TemplateKind::Popup, m.jun_midyear)
            .await
            .map_err(text)?;
    record(seen, "cms/page_block_present".into(), json!(hero.is_some()))?;
    record(
        seen,
        "cms/banner_active_midyear".into(),
        json!(
            banners_mid
                .iter()
                .any(|b| b.key == state.schedule_banner_key)
        ),
    )?;
    record(
        seen,
        "cms/banner_active_after_end".into(),
        json!(
            banners_after
                .iter()
                .any(|b| b.key == state.schedule_banner_key)
        ),
    )?;
    record(
        seen,
        "cms/popup_active_leap_day".into(),
        json!(
            popups_leap
                .iter()
                .any(|p| p.key == state.schedule_popup_key)
        ),
    )?;
    record(
        seen,
        "cms/popup_active_outside_window".into(),
        json!(
            popups_outside
                .iter()
                .any(|p| p.key == state.schedule_popup_key)
        ),
    )?;
    tx.commit().await.map_err(text)?;

    // 10. Split XML sitemap index (2 shards).
    let sitemap_entries: Vec<SitemapEntry> = scenario
        .products
        .iter()
        .take(4)
        .map(|p| SitemapEntry {
            url: format!(
                "https://{}/products/{}",
                scenario.merchant_domain,
                p.sku.to_ascii_lowercase()
            ),
            lastmod: Some("2024-12-31".to_owned()),
        })
        .collect();
    let idx = sitemap_index(
        &sitemap_entries,
        &format!("https://{}/sitemaps/", scenario.merchant_domain),
        "products",
        2,
    )
    .map_err(text)?;
    record(
        seen,
        "seo/sitemap/shard_count".into(),
        json!(idx.shards.len()),
    )?;

    // 11. IPv6 sliding-window checkout rate limiter.
    let policy = RateLimitPolicy {
        max_requests: 2,
        window_ms: 10_000,
        max_buckets: 128,
        ipv4_prefix_len: 24,
        ipv6_prefix_len: 64,
    };
    let mut limiter = CheckoutLimiter::new(policy, policy).map_err(text)?;
    let ip: IpAddr = "2001:db8:4201::10".parse().map_err(text)?;
    let d1 = limiter
        .check_checkout(ip, Some("sess-1"), m.dec_yearend)
        .map_err(text)?;
    let d2 = limiter
        .check_checkout(ip, Some("sess-1"), m.dec_yearend + 100)
        .map_err(text)?;
    let d3 = limiter
        .check_checkout(ip, Some("sess-1"), m.dec_yearend + 200)
        .map_err(text)?;
    let retry_after_ms = match d3 {
        RateDecision::Denied { retry_after_ms } => retry_after_ms,
        RateDecision::Allowed { .. } => 0,
    };
    let _ip_key = LimitKey::from_ip(ip, 24, 64).map_err(text)?;
    let mut standalone = baskrel_rate_limit::SlidingWindowLimiter::new(policy).map_err(text)?;
    let _ = standalone
        .check_and_record(&_ip_key, m.dec_yearend)
        .map_err(text)?;
    let pruned = standalone
        .prune_expired(m.dec_yearend + 20_000)
        .map_err(text)?;
    record(
        seen,
        "rate_limit/ipv6_blocked".into(),
        json!(
            matches!(d1, RateDecision::Allowed { .. })
                && matches!(d2, RateDecision::Allowed { .. })
                && matches!(d3, RateDecision::Denied { .. })
        ),
    )?;
    record(
        seen,
        "rate_limit/retry_after_ms".into(),
        json!(retry_after_ms),
    )?;
    record(seen, "rate_limit/pruned_buckets".into(), json!(pruned))?;

    // 12. Consent-gated analytics & catalog feed exports (CSV, XML, JSON:API).
    let analytics_events = effects.analytics.events();
    let granted_evt = analytics_events
        .iter()
        .find(|e| e.event_id == format!("web-evt-granted-{ORDER_GUEST_EXACT}"));
    let granted_count = analytics_events
        .iter()
        .filter(|e| e.event_id == format!("web-evt-granted-{ORDER_GUEST_EXACT}"))
        .count();
    let denied_dropped = analytics_events
        .iter()
        .all(|e| e.event_id != format!("web-evt-denied-{ORDER_B2B_COUPON}"));
    record(seen, "analytics/granted_count".into(), json!(granted_count))?;
    record(
        seen,
        "analytics/granted_value_minor".into(),
        json!(granted_evt.and_then(|e| e.value_minor)),
    )?;
    record(
        seen,
        "analytics/granted_currency".into(),
        json!(granted_evt.and_then(|e| e.currency.clone())),
    )?;
    record(
        seen,
        "analytics/denied_dropped".into(),
        json!(denied_dropped),
    )?;

    let feed_items: Vec<FeedItem> = scenario
        .products
        .iter()
        .filter(|p| p.kind == ProductKind::Regular)
        .map(|p| FeedItem {
            id: p.sku.clone(),
            title: p.title_en.clone(),
            description: p.title_fr.clone(),
            url: format!(
                "https://{}/products/{}",
                scenario.merchant_domain,
                p.sku.to_ascii_lowercase()
            ),
            image_url: None,
            price_minor: p.unit_price_minor,
            currency: "CAD".to_owned(),
            currency_scale: 2,
            availability: FeedAvailability::InStock,
        })
        .collect();
    let mut formats = Vec::new();
    for (name, format) in [
        ("csv", FeedFormat::Csv),
        ("json_api", FeedFormat::JsonApi),
        ("xml", FeedFormat::Xml),
    ] {
        let scheduler = FeedScheduler::new(FeedSchedule {
            feed_id: format!("bp-catalog-{name}"),
            format,
            interval_ms: 86_400_000,
            anchor_ms: m.jan_open,
        })
        .map_err(text)?;
        let (job, payload) = scheduler
            .build_job(&feed_items, m.jan_open, m.jan_open + 86_400_000)
            .map_err(text)?;
        if job.item_count != feed_items.len() || payload.is_empty() {
            return Err(format!("feed {name} item count mismatch"));
        }
        formats.push(name);
    }
    record(seen, "feeds/formats_generated".into(), json!(formats))?;

    // Check gift-card balances on standalone connection outside tx.
    let mut balances = Vec::new();
    for digest in &state.gift_card_digests {
        let b = gift_card_balance(
            db,
            GiftCard {
                store: store as i64,
                currency: cad_bytes(),
                digest: *digest,
            },
        )
        .await
        .map_err(text)?;
        balances.push(b.balance);
    }
    record(seen, "gift_cards/balances_minor".into(), json!(balances))?;
    Ok(())
}

/// Replay every independently committed idempotent web command through `StepRecorder`
/// so per-retry DB and external-effect diffs are checked individually.
pub async fn replay(
    db: &mut PgConnection,
    pool: &PgPool,
    scenario: &Scenario,
    state: &WebState,
    effects: &Effects,
    recorder: &mut StepRecorder<'_>,
) -> Outcome<Vec<(String, Value)>> {
    let store = scenario.store_id;
    let m = scenario.milestones;
    let actor = owner_actor(scenario);
    let loc = scenario.location_id;
    let mut results = Vec::new();

    let oats = find_sku(scenario, "BP-OATS-1KG")?.clone();
    let truffle = find_sku(scenario, "BP-TRUFFLE-12")?.clone();
    let bundle = find_sku(scenario, "BP-BOX-PANTRY")?.clone();
    let caramel = find_sku(scenario, "BP-CARAMEL-250")?.clone();
    let gc = find_sku(scenario, "BP-GC-5000")?.clone();
    let coffee = find_sku(scenario, "BP-COFFEE-340")?.clone();
    let maple = find_sku(scenario, "BP-MAPLE-500")?.clone();
    let spark = find_sku(scenario, "BP-SPARK-4PK")?.clone();
    let honey = find_sku(scenario, "BP-HONEY-375")?.clone();
    let tea = find_sku(scenario, "BP-TEA-100G")?.clone();
    let lease_exp = stock_expiry_ms(scenario);
    let buyer0 = scenario.buyers[0].clone();
    let buyer3 = scenario.buyers[3].clone();
    let buyer4 = scenario.buyers[4].clone();
    let domain = scenario.merchant_domain.clone();
    let merchant_name = scenario.merchant_name.clone();
    let gc_digests = state.gift_card_digests.clone();
    let gc_secrets = state.gift_card_claim_secrets.clone();
    let gc_expires_at = (scenario.milestones.next_year_open / 1000) + 10 * 365 * 86_400;

    // 1. Guest order accept replay.
    if let Some(val) = recorder
        .run(db, "web/order_accept_guest", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let truf_tax = resolve_tax(
                &mut tx,
                &Jurisdiction {
                    country: "CA".to_owned(),
                    region: Some("ON".to_owned()),
                    postal_prefix: None,
                },
                "taxable",
                m.jan_open,
            )
            .await
            .map_err(text)?;
            let guest_q = build_product_quote(
                vec![
                    unit_product_line(
                        1,
                        truffle.unit_price_minor,
                        truffle.variant_id,
                        2,
                        truf_tax.as_treatment(),
                    ),
                    shipping_line(2, 950, truf_tax.as_treatment()),
                ],
                Promotion::None,
            )?;
            let guest_order = Order::new(
                guest_q,
                Stamp {
                    actor,
                    at_ms: m.jan_open,
                },
            )
            .map_err(text)?;
            let inserted = accept_order(
                &mut tx,
                ORDER_GUEST_EXACT,
                &baskrel_orders_postgres::OrderMeta::for_store(1),
                &guest_order,
            )
            .await
            .map_err(text)?;
            if inserted {
                return Err("guest order replay unexpectedly inserted row".to_owned());
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "inserted": inserted }))
        })
        .await?
    {
        results.push(("order.accept.guest".into(), val));
    }

    if let Some(val) = recorder
        .run(db, "web/order_reserve_guest", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            lock_order_row(&mut tx, ORDER_GUEST_EXACT).await?;
            let stock_res = reserve_stock(
                &mut tx,
                &format!("web-res-{ORDER_GUEST_EXACT}"),
                WEB_CHANNEL,
                lease_exp,
                &[Quantity::from_thousandths(
                    units(2),
                    StockKey {
                        location: loc,
                        variant: truffle.variant_id,
                    },
                )],
            )
            .await
            .map_err(text)?;
            if !stock_res.replayed || stock_res.value != StockState::Captured {
                return Err(format!(
                    "expected replayed Captured guest reservation, got {stock_res:?}"
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": stock_res.replayed }))
        })
        .await?
    {
        results.push(("order.reserve.guest".into(), val));
    }

    // 1b. Guest capture request, reconciliation, and completion retries (zero external dispatch).
    if let Some(val) = recorder
        .run(db, "web/order_guest_capture_request", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            lock_order_row(&mut tx, ORDER_GUEST_EXACT).await?;
            let ord = load_order::<Cad, i64>(&mut tx, ORDER_GUEST_EXACT, Cad)
                .await
                .map_err(text)?;
            let guest_gross = ord.totals().gross;
            let (auth_order_id, captured_pay_id): (i64, Option<String>) = sqlx::query_as(
                "SELECT order_id, captured_payment_id::text
                 FROM baskrel_payments.authorizations
                 WHERE authorization_id = $1::text::numeric",
            )
            .bind(AUTH_OP_GUEST.to_string())
            .fetch_one(&mut *tx)
            .await
            .map_err(text)?;
            if auth_order_id != ORDER_GUEST_EXACT
                || captured_pay_id.as_deref() != Some(PAY_GUEST_CAPTURE.to_string().as_str())
            {
                return Err(format!(
                    "guest auth {AUTH_OP_GUEST} linkage mismatch: order={auth_order_id} captured_payment_id={captured_pay_id:?}"
                ));
            }
            let req_cap = request_capture_from_authorization::<Cad, i64>(
                &mut tx,
                ORDER_GUEST_EXACT,
                Cad,
                AUTH_OP_GUEST,
                OverCapturePolicy::none(),
                OrderCommand {
                    id: 1_030_001,
                    expected: 0,
                    stamp: Stamp {
                        actor,
                        at_ms: m.jan_open + 2_000,
                    },
                    action: OrderAction::RequestCapture(baskrel_orders::payments::Attempt {
                        id: PAY_GUEST_CAPTURE,
                        account: MONERIS_ACCOUNT.to_owned(),
                        amount: guest_gross,
                    }),
                },
            )
            .await
            .map_err(text)?;
            if !req_cap.replayed {
                return Err("guest capture request replay unexpectedly executed fresh".to_owned());
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": req_cap.replayed }))
        })
        .await?
    {
        results.push(("order.guest_capture_request".into(), val));
    }

    if let Some(val) = recorder
        .run(db, "web/order_guest_reconcile", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            lock_order_row(&mut tx, ORDER_GUEST_EXACT).await?;
            let ord = load_order::<Cad, i64>(&mut tx, ORDER_GUEST_EXACT, Cad)
                .await
                .map_err(text)?;
            let guest_gross = ord.totals().gross;
            let res = ord
                .history()
                .iter()
                .find_map(|r| match &r.action {
                    OrderAction::ResolveCapture(resolution) => Some(resolution.clone()),
                    _ => None,
                })
                .ok_or("missing ResolveCapture on guest order")?;
            if res.attempt.id != PAY_GUEST_CAPTURE || res.attempt.amount != guest_gross {
                return Err(format!(
                    "guest ResolveCapture attempt mismatch: id={} amount={:?}",
                    res.attempt.id, res.attempt.amount
                ));
            }
            let rec = reconcile_order::<Cad, i64>(
                &mut tx,
                ORDER_GUEST_EXACT,
                1_030_002,
                Stamp {
                    actor,
                    at_ms: m.jan_open + 4_000,
                },
                res,
            )
            .await
            .map_err(text)?;
            if !rec.replayed {
                return Err("guest reconciliation replay unexpectedly executed fresh".to_owned());
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": rec.replayed }))
        })
        .await?
    {
        results.push(("order.guest_reconcile".into(), val));
    }

    if let Some(val) = recorder
        .run(db, "web/order_guest_complete", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            lock_order_row(&mut tx, ORDER_GUEST_EXACT).await?;
            let comp = apply_order::<Cad, i64>(
                &mut tx,
                ORDER_GUEST_EXACT,
                Cad,
                OrderCommand {
                    id: 1_030_003,
                    expected: 2,
                    stamp: Stamp {
                        actor: fulfillment_actor(scenario),
                        at_ms: m.jan_open + 60_000,
                    },
                    action: OrderAction::Complete,
                },
            )
            .await
            .map_err(text)?;
            if !comp.replayed {
                return Err("guest completion replay unexpectedly executed fresh".to_owned());
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": comp.replayed }))
        })
        .await?
    {
        results.push(("order.guest_complete".into(), val));
    }

    // 2. B2B order acceptance, reservation/capture replay, coupon reserve/commit, payment, and completion replay.
    if let Some(val) = recorder
        .run(db, "web/b2b_coupon_and_stock", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let approved_acct =
                enforce_login_standing(&mut tx, store, ACCT_B2B_APPROVED, m.feb_leap_day)
                    .await
                    .map_err(text)?;
            let approved_customer = approved_acct.customer_id;
            let existing_b2b = load_order::<Cad, i64>(&mut tx, ORDER_B2B_COUPON, Cad)
                .await
                .map_err(text)?;
            let b2b_inserted = accept_order(
                &mut tx,
                ORDER_B2B_COUPON,
                &baskrel_orders_postgres::OrderMeta::for_store(1),
                &Order::new(existing_b2b.original().clone(), existing_b2b.accepted())
                    .map_err(text)?,
            )
            .await
            .map_err(text)?;
            let stock_res = reserve_stock(
                &mut tx,
                &format!("web-res-{ORDER_B2B_COUPON}"),
                WEB_CHANNEL,
                lease_exp,
                &[Quantity::from_thousandths(
                    units(3),
                    StockKey {
                        location: loc,
                        variant: truffle.variant_id,
                    },
                )],
            )
            .await
            .map_err(text)?;
            if !stock_res.replayed || stock_res.value != StockState::Captured {
                return Err(format!(
                    "expected replayed Captured B2B stock reservation, got {stock_res:?}"
                ));
            }
            capture_stock_checked(&mut tx, &format!("web-res-{ORDER_B2B_COUPON}"), true).await?;
            let stored = load_rule_by_id(&mut tx, store, COUPON_WINTER10_ID)
                .await
                .map_err(text)?
                .ok_or("WINTER10 missing on replay")?;
            let coupon_store = PgCouponUsageStore;
            let res_u = coupon_store
                .reserve_usage(
                    &mut tx,
                    &CouponUsageRequest {
                        store,
                        order_id: ORDER_B2B_COUPON as u64,
                        coupon_id: COUPON_WINTER10_ID,
                        customer_id: Some(approved_customer),
                        expected_rule_revision: Some(stored.revision),
                        request_key: format!("web-cpn-res-{ORDER_B2B_COUPON}"),
                        at_ms: m.feb_leap_day,
                    },
                )
                .await
                .map_err(text)?;
            let com_u = coupon_store
                .commit_usage(
                    &mut tx,
                    &CouponUsageTransition {
                        store,
                        order_id: ORDER_B2B_COUPON as u64,
                        coupon_id: COUPON_WINTER10_ID,
                        request_key: format!("web-cpn-com-{ORDER_B2B_COUPON}"),
                        at_ms: m.feb_leap_day + 500,
                    },
                )
                .await
                .map_err(text)?;
            let pay_r = apply_order::<Cad, i64>(
                &mut tx,
                ORDER_B2B_COUPON,
                Cad,
                OrderCommand {
                    id: 1_030_010,
                    expected: 0,
                    stamp: Stamp {
                        actor,
                        at_ms: m.feb_leap_day,
                    },
                    action: OrderAction::Payment(baskrel_orders::payments::Payment {
                        id: 1_021_002,
                        kind: baskrel_orders::payments::Kind::Capture,
                        amount: existing_b2b.totals().gross,
                    }),
                },
            )
            .await
            .map_err(text)?;
            let comp_r = apply_order::<Cad, i64>(
                &mut tx,
                ORDER_B2B_COUPON,
                Cad,
                OrderCommand {
                    id: 1_030_011,
                    expected: 1,
                    stamp: Stamp {
                        actor: fulfillment_actor(scenario),
                        at_ms: m.feb_leap_day + 60_000,
                    },
                    action: OrderAction::Complete,
                },
            )
            .await
            .map_err(text)?;
            let agreed = !b2b_inserted
                && stock_res.replayed
                && res_u.replayed
                && com_u.replayed
                && pay_r.replayed
                && comp_r.replayed;
            if !agreed {
                return Err(format!(
                    "B2B replay receipt mismatch: inserted={b2b_inserted} stock={} res={} com={} pay={} comp={}",
                    stock_res.replayed, res_u.replayed, com_u.replayed, pay_r.replayed, comp_r.replayed
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": agreed }))
        })
        .await?
    {
        results.push(("b2b.coupon_and_stock".into(), val));
    }

    // 3. Multi-card issuance + mail enqueue + redemption replays.
    if let Some(val) = recorder
        .run(db, "web/gift_card_issue", async |db| {
            // Canonical lock order: order FIRST, then gift-card batch issuance (matches fresh).
            let mut tx = db.begin().await.map_err(text)?;
            let q_issue = build_product_quote(
                vec![unit_product_line(
                    1,
                    gc.unit_price_minor,
                    gc.variant_id,
                    2,
                    Treatment::Exempt,
                )],
                Promotion::None,
            )?;
            let issue_order = Order::new(
                q_issue,
                Stamp {
                    actor,
                    at_ms: m.mar_dst_spring,
                },
            )
            .map_err(text)?;
            let inserted = accept_order(&mut tx, ORDER_GIFT_CARD_ISSUE, &baskrel_orders_postgres::OrderMeta::for_store(1), &issue_order)
                .await
                .map_err(text)?;
            let cards: Vec<GiftCard> = gc_digests
                .iter()
                .map(|digest| GiftCard {
                    store: store as i64,
                    currency: cad_bytes(),
                    digest: *digest,
                })
                .collect();
            let items: Vec<IssuanceItem> = cards
                .iter()
                .enumerate()
                .map(|(i, card)| IssuanceItem {
                    card: *card,
                    cents: 5000,
                    expires_at: Some(gc_expires_at),
                    recipient_claim_ref: Some(format!(
                        "web-claim-ref-{ORDER_GIFT_CARD_ISSUE}-{}",
                        i + 1
                    )),
                })
                .collect();
            let balances = issue_batch(
                &mut tx,
                &format!("web-paid-{ORDER_GIFT_CARD_ISSUE}"),
                &items,
            )
            .await
            .map_err(text)?;
            // Independently reconstruct expected post-redemption balances from the redemption order quote.
            let tax = resolve_tax(
                &mut tx,
                &Jurisdiction {
                    country: "CA".to_owned(),
                    region: Some("ON".to_owned()),
                    postal_prefix: None,
                },
                "taxable",
                m.mar_dst_spring,
            )
            .await
            .map_err(text)?;
            let expected_redeem_q = build_product_quote(
                vec![
                    unit_product_line(
                        1,
                        coffee.unit_price_minor,
                        coffee.variant_id,
                        2,
                        Treatment::ZeroRated,
                    ),
                    unit_product_line(
                        2,
                        truffle.unit_price_minor,
                        truffle.variant_id,
                        2,
                        tax.as_treatment(),
                    ),
                ],
                Promotion::None,
            )?;
            let expected_gross = expected_redeem_q.totals.gross.minor;
            let expected_leg0 = 4500_i64.min(expected_gross);
            let expected_leg1 = expected_gross - expected_leg0;
            let expected_balances = [5000 - expected_leg0, 5000 - expected_leg1];
            let balances_ok = balances.len() == 2
                && balances
                    .iter()
                    .zip(expected_balances.iter())
                    .all(|(b, &expected_bal)| {
                        b.balance == expected_bal && b.available == expected_bal
                    });
            if inserted || !balances_ok {
                return Err(format!(
                    "gift-card issuance replay mismatch: inserted={inserted}, balances={balances:?}, expected={expected_balances:?}"
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({
                "replayed": balances_ok && !inserted,
                "order_inserted": inserted,
                "balances_checked": balances_ok,
                "issued_count": balances.len(),
            }))
        })
        .await?
    {
        results.push(("gift_cards.issue".into(), val));
    }

    if let Some(val) = recorder
        .run(db, "web/gift_card_issue_payment", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            lock_order_row(&mut tx, ORDER_GIFT_CARD_ISSUE).await?;
            let ord = load_order::<Cad, i64>(&mut tx, ORDER_GIFT_CARD_ISSUE, Cad)
                .await
                .map_err(text)?;
            let pay_r = apply_order::<Cad, i64>(
                &mut tx,
                ORDER_GIFT_CARD_ISSUE,
                Cad,
                OrderCommand {
                    id: 1_030_020,
                    expected: 0,
                    stamp: Stamp {
                        actor,
                        at_ms: m.mar_dst_spring,
                    },
                    action: OrderAction::Payment(baskrel_orders::payments::Payment {
                        id: 1_021_003,
                        kind: baskrel_orders::payments::Kind::Capture,
                        amount: ord.totals().gross,
                    }),
                },
            )
            .await
            .map_err(text)?;
            if !pay_r.replayed {
                return Err(
                    "gift-card issuance payment replay unexpectedly executed fresh".to_owned(),
                );
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": pay_r.replayed }))
        })
        .await?
    {
        results.push(("gift_cards.issue_payment".into(), val));
    }

    if let Some(val) = recorder
        .run(db, "web/gift_card_issue_complete", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            lock_order_row(&mut tx, ORDER_GIFT_CARD_ISSUE).await?;
            let comp_r = apply_order::<Cad, i64>(
                &mut tx,
                ORDER_GIFT_CARD_ISSUE,
                Cad,
                OrderCommand {
                    id: 1_030_021,
                    expected: 1,
                    stamp: Stamp {
                        actor,
                        at_ms: m.mar_dst_spring + 1_000,
                    },
                    action: OrderAction::Complete,
                },
            )
            .await
            .map_err(text)?;
            if !comp_r.replayed {
                return Err(
                    "gift-card issuance completion replay unexpectedly executed fresh".to_owned(),
                );
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": comp_r.replayed }))
        })
        .await?
    {
        results.push(("gift_cards.issue_complete".into(), val));
    }

    if let Some(val) = recorder
        .run(db, "web/gift_card_mail_enqueue", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let mut all_replayed = true;
            for (idx, secret) in gc_secrets.iter().enumerate() {
                let to_email = if idx == 0 {
                    &buyer0.email
                } else {
                    &scenario.buyers[1].email
                };
                let url = format!("https://{domain}/gift-cards/claim?token={secret}");
                let claim_link = ClaimTokenLink::new(&url).map_err(text)?;
                let receipt = enqueue_gift_card_delivery(
                    &mut tx,
                    store,
                    m.mar_dst_spring,
                    &GiftCardDeliveryRequest {
                        idempotency_key: format!("web-gc-mail-{store}-{}", idx + 1),
                        event_key: "gift_card.claim_issued".to_owned(),
                        from_email: format!("gifts@{domain}"),
                        to_email: to_email.clone(),
                        subject: format!("Your {merchant_name} gift card is ready"),
                        claim_link,
                        amount_minor: 5000,
                        currency: cad_bytes(),
                        currency_scale: 2,
                        expires_at: Some(gc_expires_at),
                        message_note: Some("Enjoy seasonal pantry favourites.".to_owned()),
                    },
                )
                .await
                .map_err(text)?;
                if !receipt.replayed || receipt.status != OutboxStatus::Sent {
                    all_replayed = false;
                }
            }
            if !all_replayed {
                return Err("gift-card mail replay receipt mismatch before commit".to_owned());
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": all_replayed }))
        })
        .await?
    {
        results.push(("gift_cards.mail_enqueue".into(), val));
    }

    if let Some(val) = recorder
        .run(db, "web/gift_card_multi_redeem", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let tax = resolve_tax(
                &mut tx,
                &Jurisdiction {
                    country: "CA".to_owned(),
                    region: Some("ON".to_owned()),
                    postal_prefix: None,
                },
                "taxable",
                m.mar_dst_spring,
            )
            .await
            .map_err(text)?;
            let q_redeem = build_product_quote(
                vec![
                    unit_product_line(
                        1,
                        coffee.unit_price_minor,
                        coffee.variant_id,
                        2,
                        Treatment::ZeroRated,
                    ),
                    unit_product_line(
                        2,
                        truffle.unit_price_minor,
                        truffle.variant_id,
                        2,
                        tax.as_treatment(),
                    ),
                ],
                Promotion::None,
            )?;
            let redeem_order = Order::new(
                q_redeem,
                Stamp {
                    actor,
                    at_ms: m.mar_dst_spring,
                },
            )
            .map_err(text)?;
            let redeem_inserted = accept_order(&mut tx, ORDER_MULTI_GC_REDEEM, &baskrel_orders_postgres::OrderMeta::for_store(1), &redeem_order)
                .await
                .map_err(text)?;
            let redeem_stock_res = reserve_stock(
                &mut tx,
                &format!("web-res-{ORDER_MULTI_GC_REDEEM}"),
                WEB_CHANNEL,
                lease_exp,
                &[
                    Quantity::from_thousandths(
                        units(2),
                        StockKey {
                            location: loc,
                            variant: coffee.variant_id,
                        },
                    ),
                    Quantity::from_thousandths(
                        units(2),
                        StockKey {
                            location: loc,
                            variant: truffle.variant_id,
                        },
                    ),
                ],
            )
            .await
            .map_err(text)?;
            if !redeem_stock_res.replayed || redeem_stock_res.value != StockState::Captured {
                return Err(format!(
                    "expected replayed Captured gift-card redeem reservation, got {redeem_stock_res:?}"
                ));
            }
            capture_stock_checked(&mut tx, &format!("web-res-{ORDER_MULTI_GC_REDEEM}"), true)
                .await?;
            let gross = redeem_order.totals().gross.minor;
            let first_leg = 4500_i64.min(gross);
            let second_leg = gross - first_leg;
            let gc_items = vec![
                GiftCardAllocationItem {
                    digest: gc_digests[0],
                    amount_minor: first_leg,
                },
                GiftCardAllocationItem {
                    digest: gc_digests[1],
                    amount_minor: second_leg,
                },
            ];
            let allocator = PgGiftCardAllocator;
            let r_res = allocator
                .reserve_allocations(
                    &mut tx,
                    &GiftCardAllocationRequest {
                        store,
                        order_id: ORDER_MULTI_GC_REDEEM as u64,
                        currency: cad_bytes(),
                        request_key: format!("web-gc-res-{ORDER_MULTI_GC_REDEEM}"),
                        items: gc_items.clone(),
                        at_ms: m.mar_dst_spring,
                    },
                )
                .await
                .map_err(text)?;
            let r_cap = allocator
                .capture_allocations(
                    &mut tx,
                    &GiftCardAllocationTransition {
                        store,
                        order_id: ORDER_MULTI_GC_REDEEM as u64,
                        currency: cad_bytes(),
                        request_key: format!("web-gc-cap-{ORDER_MULTI_GC_REDEEM}"),
                        items: gc_items,
                        at_ms: m.mar_dst_spring + 1_000,
                    },
                )
                .await
                .map_err(text)?;
            let pay_r = apply_order::<Cad, i64>(
                &mut tx,
                ORDER_MULTI_GC_REDEEM,
                Cad,
                OrderCommand {
                    id: 1_030_022,
                    expected: 0,
                    stamp: Stamp {
                        actor,
                        at_ms: m.mar_dst_spring,
                    },
                    action: OrderAction::Payment(baskrel_orders::payments::Payment {
                        id: 1_021_004,
                        kind: baskrel_orders::payments::Kind::Capture,
                        amount: redeem_order.totals().gross,
                    }),
                },
            )
            .await
            .map_err(text)?;
            let comp_r = apply_order::<Cad, i64>(
                &mut tx,
                ORDER_MULTI_GC_REDEEM,
                Cad,
                OrderCommand {
                    id: 1_030_023,
                    expected: 1,
                    stamp: Stamp {
                        actor: fulfillment_actor(scenario),
                        at_ms: m.mar_dst_spring + 60_000,
                    },
                    action: OrderAction::Complete,
                },
            )
            .await
            .map_err(text)?;
            let agreed = !redeem_inserted
                && redeem_stock_res.replayed
                && r_res.replayed
                && r_cap.replayed
                && pay_r.replayed
                && comp_r.replayed;
            if !agreed {
                return Err(format!(
                    "gift-card redeem replay receipt mismatch: inserted={redeem_inserted} stock={} res={} cap={} pay={} comp={}",
                    redeem_stock_res.replayed, r_res.replayed, r_cap.replayed, pay_r.replayed, comp_r.replayed
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": agreed }))
        })
        .await?
    {
        results.push(("gift_cards.multi_redeem".into(), val));
    }

    // 4. Settled over-capture, uncertain capture, bundle return, returns/refund, and backorder replays.
    if let Some(val) = recorder
        .run(db, "web/over_capture_settled", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let ord = load_order::<Cad, i64>(&mut tx, ORDER_OVER_CAPTURE, Cad)
                .await
                .map_err(text)?;
            let new_gross = ord.totals().gross;
            // Canonical lock order: order -> reservation -> stock -> payment auth -> complete.
            let stock_res = reserve_stock(
                &mut tx,
                &format!("web-res-{ORDER_OVER_CAPTURE}"),
                WEB_CHANNEL,
                lease_exp,
                &[Quantity::from_thousandths(
                    units(4),
                    StockKey {
                        location: loc,
                        variant: oats.variant_id,
                    },
                )],
            )
            .await
            .map_err(text)?;
            if !stock_res.replayed || stock_res.value != StockState::Captured {
                return Err(format!(
                    "expected replayed Captured over-capture reservation, got {stock_res:?}"
                ));
            }
            capture_stock_checked(&mut tx, &format!("web-res-{ORDER_OVER_CAPTURE}"), true).await?;
            let (auth_order_id, captured_pay_id): (i64, Option<String>) = sqlx::query_as(
                "SELECT order_id, captured_payment_id::text
                 FROM baskrel_payments.authorizations
                 WHERE authorization_id = $1::text::numeric",
            )
            .bind(AUTH_OP_OVER_CAP.to_string())
            .fetch_one(&mut *tx)
            .await
            .map_err(text)?;
            if auth_order_id != ORDER_OVER_CAPTURE
                || captured_pay_id.as_deref() != Some(PAY_OVER_CAP_FIRST.to_string().as_str())
            {
                return Err(format!(
                    "over-capture auth {AUTH_OP_OVER_CAP} linkage mismatch: order={auth_order_id} captured_payment_id={captured_pay_id:?}"
                ));
            }
            let cap_linked: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                     SELECT 1 FROM baskrel_payments.authorization_captures
                     WHERE payment_id = $1::text::numeric AND authorization_id = $2::text::numeric
                 )",
            )
            .bind(PAY_OVER_CAP_FIRST.to_string())
            .bind(AUTH_OP_OVER_CAP.to_string())
            .fetch_one(&mut *tx)
            .await
            .map_err(text)?;
            if !cap_linked {
                return Err("over-capture authorization_captures linkage missing".to_owned());
            }
            let auth_id = AUTH_OP_OVER_CAP;
            let over_policy = OverCapturePolicy {
                max_over_capture_bps: 1500,
                max_over_capture_minor: Some(500),
            };
            let req_cap = request_capture_from_authorization::<Cad, i64>(
                &mut tx,
                ORDER_OVER_CAPTURE,
                Cad,
                auth_id,
                over_policy,
                OrderCommand {
                    id: 1_030_031,
                    expected: 1,
                    stamp: Stamp {
                        actor,
                        at_ms: m.jun_midyear + 3_000,
                    },
                    action: OrderAction::RequestCapture(baskrel_orders::payments::Attempt {
                        id: PAY_OVER_CAP_FIRST,
                        account: MONERIS_ACCOUNT.to_owned(),
                        amount: new_gross,
                    }),
                },
            )
            .await
            .map_err(text)?;
            let res = ord
                .history()
                .iter()
                .find_map(|r| match &r.action {
                    OrderAction::ResolveCapture(resolution) => Some(resolution.clone()),
                    _ => None,
                })
                .ok_or("missing ResolveCapture on over-capture order")?;
            let rec_cap = reconcile_order::<Cad, i64>(
                &mut tx,
                ORDER_OVER_CAPTURE,
                1_030_032,
                Stamp {
                    actor,
                    at_ms: m.jun_midyear + 5_000,
                },
                res,
            )
            .await
            .map_err(text)?;
            let complete = apply_order::<Cad, i64>(
                &mut tx,
                ORDER_OVER_CAPTURE,
                Cad,
                OrderCommand {
                    id: 1_030_035,
                    expected: 3,
                    stamp: Stamp {
                        actor,
                        at_ms: m.jun_midyear + 6_000,
                    },
                    action: OrderAction::Complete,
                },
            )
            .await
            .map_err(text)?;
            let agreed = stock_res.replayed && req_cap.replayed && rec_cap.replayed && complete.replayed;
            if !agreed {
                return Err(format!(
                    "over-capture replay disagreed: stock={} req={} rec={} complete={}",
                    stock_res.replayed, req_cap.replayed, rec_cap.replayed, complete.replayed
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": agreed }))
        })
        .await?
    {
        results.push(("order.over_capture_settled".into(), val));
    }

    let uncertain_id = state.uncertain_capture_order_id;
    if let Some(val) = recorder
        .run(db, "web/uncertain_capture_settled", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let ord = load_order::<Cad, i64>(&mut tx, uncertain_id, Cad)
                .await
                .map_err(text)?;
            let gross = ord.totals().gross;
            // Canonical lock order: order -> reservation -> stock -> payment auth -> complete.
            let stock_res = reserve_stock(
                &mut tx,
                &format!("web-res-{uncertain_id}"),
                WEB_CHANNEL,
                lease_exp,
                &[Quantity::from_thousandths(
                    units(2),
                    StockKey {
                        location: loc,
                        variant: maple.variant_id,
                    },
                )],
            )
            .await
            .map_err(text)?;
            if !stock_res.replayed || stock_res.value != StockState::Captured {
                return Err(format!(
                    "expected replayed Captured uncertain-capture reservation, got {stock_res:?}"
                ));
            }
            capture_stock_checked(&mut tx, &format!("web-res-{uncertain_id}"), true).await?;
            let (auth_order_id, captured_pay_id): (i64, Option<String>) = sqlx::query_as(
                "SELECT order_id, captured_payment_id::text
                 FROM baskrel_payments.authorizations
                 WHERE authorization_id = $1::text::numeric",
            )
            .bind(AUTH_OP_UNCERTAIN.to_string())
            .fetch_one(&mut *tx)
            .await
            .map_err(text)?;
            if auth_order_id != uncertain_id
                || captured_pay_id.as_deref() != Some(PAY_UNCERTAIN_CAPTURE.to_string().as_str())
            {
                return Err(format!(
                    "uncertain-capture auth {AUTH_OP_UNCERTAIN} linkage mismatch: order={auth_order_id} captured_payment_id={captured_pay_id:?}"
                ));
            }
            let cap_linked: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                     SELECT 1 FROM baskrel_payments.authorization_captures
                     WHERE payment_id = $1::text::numeric AND authorization_id = $2::text::numeric
                 )",
            )
            .bind(PAY_UNCERTAIN_CAPTURE.to_string())
            .bind(AUTH_OP_UNCERTAIN.to_string())
            .fetch_one(&mut *tx)
            .await
            .map_err(text)?;
            if !cap_linked {
                return Err("uncertain-capture authorization_captures linkage missing".to_owned());
            }
            let auth_id = AUTH_OP_UNCERTAIN;
            let req_cap = request_capture_from_authorization::<Cad, i64>(
                &mut tx,
                uncertain_id,
                Cad,
                auth_id,
                OverCapturePolicy::none(),
                OrderCommand {
                    id: 1_030_040,
                    expected: 0,
                    stamp: Stamp {
                        actor,
                        at_ms: m.jun_midyear + 3_602_000,
                    },
                    action: OrderAction::RequestCapture(baskrel_orders::payments::Attempt {
                        id: PAY_UNCERTAIN_CAPTURE,
                        account: MONERIS_ACCOUNT.to_owned(),
                        amount: gross,
                    }),
                },
            )
            .await
            .map_err(text)?;
            let res = ord
                .history()
                .iter()
                .find_map(|r| match &r.action {
                    OrderAction::ResolveCapture(resolution) => Some(resolution.clone()),
                    _ => None,
                })
                .ok_or("missing ResolveCapture on uncertain order")?;
            let rec = reconcile_order::<Cad, i64>(
                &mut tx,
                uncertain_id,
                1_030_041,
                Stamp {
                    actor,
                    at_ms: m.jun_midyear + 3_605_000,
                },
                res,
            )
            .await
            .map_err(text)?;
            let complete = apply_order::<Cad, i64>(
                &mut tx,
                uncertain_id,
                Cad,
                OrderCommand {
                    id: 1_030_042,
                    expected: 2,
                    stamp: Stamp {
                        actor,
                        at_ms: m.jun_midyear + 3_606_000,
                    },
                    action: OrderAction::Complete,
                },
            )
            .await
            .map_err(text)?;
            let agreed = stock_res.replayed && req_cap.replayed && rec.replayed && complete.replayed;
            if !agreed {
                return Err(format!(
                    "uncertain-capture replay disagreed: stock={} req={} rec={} complete={}",
                    stock_res.replayed, req_cap.replayed, rec.replayed, complete.replayed
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": agreed }))
        })
        .await?
    {
        results.push(("order.uncertain_capture_settled".into(), val));
    }

    let bundle_id = state.bundle_order_id;
    if let Some(val) = recorder
        .run(db, "web/bundle_reserve", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            lock_order_row(&mut tx, bundle_id).await?;
            let expanded = expand_bundle_from_db(
                &mut tx,
                store,
                bundle.variant_id,
                &BundleSelection {
                    bundle_quantity_thousandths: units(1),
                    picks: vec![
                        BundlePick {
                            variant_id: oats.variant_id,
                            slots: 1,
                        },
                        BundlePick {
                            variant_id: truffle.variant_id,
                            slots: 1,
                        },
                    ],
                },
            )
            .await
            .map_err(text)?;
            let demand: Vec<Quantity<StockKey>> = expanded
                .components
                .iter()
                .map(|d| {
                    Quantity::from_thousandths(
                        d.quantity_thousandths,
                        StockKey {
                            location: d.location_id,
                            variant: d.variant_id,
                        },
                    )
                })
                .collect();
            let stock_res = reserve_stock(
                &mut tx,
                &format!("web-res-{bundle_id}"),
                WEB_CHANNEL,
                lease_exp,
                &demand,
            )
            .await
            .map_err(text)?;
            // Both Pick-N components were fully restocked by `return_bundle_line`,
            // so the replayed reservation's exact current state is `Restocked`.
            if !stock_res.replayed || stock_res.value != StockState::Restocked {
                return Err(format!(
                    "expected replayed Restocked bundle reservation, got {stock_res:?}"
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": stock_res.replayed }))
        })
        .await?
    {
        results.push(("order.bundle_reserve".into(), val));
    }

    if let Some(val) = recorder
        .run(db, "web/order_return_bundle", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let bundle_ret = return_bundle_line::<Cad, i64>(
                &mut tx,
                bundle_id,
                Cad,
                &format!("web-res-{bundle_id}"),
                0,
                ReturnDisposition::Restock,
                OrderCommand {
                    id: 1_030_052,
                    expected: 2,
                    stamp: Stamp {
                        actor: fulfillment_actor(scenario),
                        at_ms: m.nov_dst_fall + 2_000,
                    },
                    action: OrderAction::Return {
                        line_id: 1,
                        quantity: Quantity::from_thousandths(units(1), bundle.variant_id),
                    },
                },
                &[
                    (
                        StockKey {
                            location: loc,
                            variant: oats.variant_id,
                        },
                        1_030_053,
                    ),
                    (
                        StockKey {
                            location: loc,
                            variant: truffle.variant_id,
                        },
                        1_030_054,
                    ),
                ],
            )
            .await
            .map_err(text)?;
            if !bundle_ret.replayed {
                return Err("bundle return replay unexpectedly executed fresh".to_owned());
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": bundle_ret.replayed }))
        })
        .await?
    {
        results.push(("order.return_bundle".into(), val));
    }

    let opt_id = state.option_addon_order_id;
    if let Some(val) = recorder
        .run(db, "web/option_addon_reserve", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            lock_order_row(&mut tx, opt_id).await?;
            let stock_res = reserve_stock(
                &mut tx,
                &format!("web-res-{opt_id}"),
                WEB_CHANNEL,
                lease_exp,
                &[Quantity::from_thousandths(
                    units(1),
                    StockKey {
                        location: loc,
                        variant: caramel.variant_id,
                    },
                )],
            )
            .await
            .map_err(text)?;
            if !stock_res.replayed || stock_res.value != StockState::Captured {
                return Err(format!(
                    "expected replayed Captured option add-on reservation, got {stock_res:?}"
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": stock_res.replayed }))
        })
        .await?
    {
        results.push(("order.option_addon_reserve".into(), val));
    }

    let ret_id = state.returns_credit_order_id;
    if let Some(val) = recorder
        .run(db, "web/returns_credit_reserve", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            lock_order_row(&mut tx, ret_id).await?;
            let stock_res = reserve_stock(
                &mut tx,
                &format!("web-res-{ret_id}"),
                WEB_CHANNEL,
                lease_exp,
                &[
                    Quantity::from_thousandths(
                        units(1),
                        StockKey {
                            location: loc,
                            variant: spark.variant_id,
                        },
                    ),
                    Quantity::from_thousandths(
                        units(1),
                        StockKey {
                            location: loc,
                            variant: honey.variant_id,
                        },
                    ),
                    Quantity::from_thousandths(
                        units(1),
                        StockKey {
                            location: loc,
                            variant: oats.variant_id,
                        },
                    ),
                ],
            )
            .await
            .map_err(text)?;
            if !stock_res.replayed || stock_res.value != StockState::Captured {
                return Err(format!(
                    "expected replayed Captured returns/credit reservation, got {stock_res:?}"
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": stock_res.replayed }))
        })
        .await?
    {
        results.push(("order.returns_credit_reserve".into(), val));
    }

    if let Some(val) = recorder
        .run(db, "web/order_returns_and_refund_settled", async |db| {
            let base = m.dec_yearend - 86_400_000;
            let res_key = format!("web-res-{ret_id}");
            let mut tx = db.begin().await.map_err(text)?;
            let r1 = return_line::<Cad, i64>(
                &mut tx,
                ret_id,
                Cad,
                &res_key,
                0,
                ReturnDisposition::Discard,
                OrderCommand {
                    id: 1_030_074,
                    expected: 4,
                    stamp: Stamp {
                        actor: fulfillment_actor(scenario),
                        at_ms: base + 7_000,
                    },
                    action: OrderAction::Return {
                        line_id: 1,
                        quantity: Quantity::from_thousandths(units(1), spark.variant_id),
                    },
                },
                |_line, v| StockKey {
                    location: loc,
                    variant: v,
                },
            )
            .await
            .map_err(text)?;
            let r2 = return_line::<Cad, i64>(
                &mut tx,
                ret_id,
                Cad,
                &res_key,
                1,
                ReturnDisposition::Quarantine,
                OrderCommand {
                    id: 1_030_075,
                    expected: 5,
                    stamp: Stamp {
                        actor: fulfillment_actor(scenario),
                        at_ms: base + 8_000,
                    },
                    action: OrderAction::Return {
                        line_id: 2,
                        quantity: Quantity::from_thousandths(units(1), honey.variant_id),
                    },
                },
                |_line, v| StockKey {
                    location: loc,
                    variant: v,
                },
            )
            .await
            .map_err(text)?;
            let r3 = return_line::<Cad, i64>(
                &mut tx,
                ret_id,
                Cad,
                &res_key,
                2,
                ReturnDisposition::Restock,
                OrderCommand {
                    id: 1_030_076,
                    expected: 6,
                    stamp: Stamp {
                        actor: fulfillment_actor(scenario),
                        at_ms: base + 9_000,
                    },
                    action: OrderAction::Return {
                        line_id: 3,
                        quantity: Quantity::from_thousandths(units(1), oats.variant_id),
                    },
                },
                |_line, v| StockKey {
                    location: loc,
                    variant: v,
                },
            )
            .await
            .map_err(text)?;
            let ord = load_order::<Cad, i64>(&mut tx, ret_id, Cad)
                .await
                .map_err(text)?;
            let req_ref = apply_order::<Cad, i64>(
                &mut tx,
                ret_id,
                Cad,
                OrderCommand {
                    id: 1_030_077,
                    expected: 7,
                    stamp: Stamp {
                        actor: finance_actor(scenario),
                        at_ms: base + 10_000,
                    },
                    action: OrderAction::RequestRefund {
                        capture_id: PAY_RETURNS_CAPTURE,
                        attempt: baskrel_orders::payments::Attempt {
                            id: PAY_RETURNS_REFUND,
                            account: MONERIS_ACCOUNT.to_owned(),
                            amount: cad(575),
                        },
                    },
                },
            )
            .await
            .map_err(text)?;
            let refund_res = ord
                .history()
                .iter()
                .find_map(|r| match &r.action {
                    OrderAction::ResolveRefund { result, .. } => Some(result.clone()),
                    _ => None,
                })
                .ok_or("missing ResolveRefund on returns order")?;
            let ref_rec = reconcile_refund::<Cad, i64>(
                &mut tx,
                ret_id,
                1_030_078,
                Stamp {
                    actor: finance_actor(scenario),
                    at_ms: base + 12_000,
                },
                PAY_RETURNS_CAPTURE,
                refund_res,
            )
            .await
            .map_err(text)?;
            let agreed =
                r1.replayed && r2.replayed && r3.replayed && req_ref.replayed && ref_rec.replayed;
            if !agreed {
                return Err(format!(
                    "returns/refund replay disagreed: r1={} r2={} r3={} req_ref={} ref_rec={}",
                    r1.replayed, r2.replayed, r3.replayed, req_ref.replayed, ref_rec.replayed
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": agreed }))
        })
        .await?
    {
        results.push(("order.returns_and_refund".into(), val));
    }

    let bo1_key = state.backorder_request_key.clone();
    let bo2_key = state.backorder_second_request_key.clone();
    if let Some(val) = recorder
        .run(db, "web/backorder_deplete_reserve", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let dep_ord = load_order::<Cad, i64>(&mut tx, ORDER_BACKORDER_DEPLETE, Cad)
                .await
                .map_err(text)?;
            let dep_qty = dep_ord
                .original()
                .lines
                .first()
                .and_then(|l| match &l.kind {
                    CartKind::Product { quantity, .. } | CartKind::Custom { quantity, .. } => {
                        Some(quantity.thousandths)
                    }
                    CartKind::Shipping(_) | CartKind::Fee(_) => None,
                })
                .ok_or("backorder depletion order missing product line 1")?;
            let key = StockKey {
                location: loc,
                variant: tea.variant_id,
            };
            let stock_res = reserve_stock(
                &mut tx,
                BACKORDER_DEPLETE_RES_KEY,
                WEB_CHANNEL,
                lease_exp,
                &[Quantity::from_thousandths(dep_qty, key)],
            )
            .await
            .map_err(text)?;
            if !stock_res.replayed || stock_res.value != StockState::Captured {
                return Err(format!(
                    "expected replayed Captured backorder depletion reservation, got {stock_res:?}"
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": stock_res.replayed }))
        })
        .await?
    {
        results.push(("inventory.backorder.deplete_reserve".into(), val));
    }

    if let Some(val) = recorder
        .run(db, "web/inventory_backorder_record", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let key = StockKey {
                location: loc,
                variant: tea.variant_id,
            };
            let bo1 = record_obligation(
                &mut tx,
                &bo1_key,
                WEB_CHANNEL,
                Quantity::from_thousandths(units(5), key),
            )
            .await
            .map_err(text)?;
            let bo2 = record_obligation(
                &mut tx,
                &bo2_key,
                WEB_CHANNEL,
                Quantity::from_thousandths(units(4), key),
            )
            .await
            .map_err(text)?;
            let corr = correct_stock(
                &mut tx,
                BACKORDER_COUNT_KEY,
                StockCorrection {
                    expected_on_hand: 0,
                    on_hand: Quantity::from_thousandths(units(7), key),
                    reason: "Partial supplier shipment of 7 units",
                },
            )
            .await
            .map_err(text)?;
            let restock = allocate_restock_to_obligations(
                &mut tx,
                BACKORDER_RESTOCK_KEY,
                Quantity::from_thousandths(units(7), key),
            )
            .await
            .map_err(text)?;
            let cap = capture_fulfilled_obligation(
                &mut tx,
                &bo1_key,
                &format!("web-bo-cap-{ORDER_BACKORDER}"),
                key,
                Quantity::from_thousandths(units(5), key),
            )
            .await
            .map_err(text)?;
            let agreed =
                bo1.replayed && bo2.replayed && corr.replayed && restock.replayed && cap.replayed;
            if !agreed {
                return Err(format!(
                    "backorder replay receipt mismatch: bo1={} bo2={} corr={} restock={} cap={}",
                    bo1.replayed, bo2.replayed, corr.replayed, restock.replayed, cap.replayed
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": agreed }))
        })
        .await?
    {
        results.push(("inventory.backorder.record".into(), val));
    }

    // 5. Marketing trigger replays (abandoned cart, winback, unsubscribed winback, anniversary & cleanup).
    let cart_key = state.converted_cart_trigger_key.clone();
    if let Some(val) = recorder
        .run(db, "web/marketing_abandoned_cart", async |db| {
            let enqueue_ms = m.jun_midyear + 10_000;
            let mut tx = db.begin().await.map_err(text)?;
            let r = run_abandoned_cart_with_mail(
                &mut tx,
                store,
                &abandoned_cart_policy(),
                &CartActivity {
                    cart_id: CART_CONVERTED_ID,
                    consent_subject: consent_subject_for(buyer0.buyer_id),
                    email: buyer0.email.clone(),
                    last_activity_ms: enqueue_ms - 7_200_000,
                    converted_order_id: None,
                    opted_in: true,
                },
                enqueue_ms,
                |to| OutboundMessage {
                    idempotency_key: format!("marketing:{cart_key}"),
                    event_key: "marketing.abandoned_cart".to_owned(),
                    category: MailCategory::Marketing,
                    sensitivity: Sensitivity::Standard,
                    from_email: format!("hello@{domain}"),
                    to_email: to.to_owned(),
                    reply_to: None,
                    consent_subject: Some(consent_subject_for(buyer0.buyer_id)),
                    subject: "You left pantry items in your cart".to_owned(),
                    text_body: "Come back to finish your Boreal Pantry order.".to_owned(),
                    html_body: None,
                    unsubscribe_url: Some(format!("https://{domain}/unsubscribe/cart")),
                    attachments: Vec::new(),
                },
            )
            .await
            .map_err(text)?;
            let outcome_replayed =
                matches!(r.outcome, TriggerOutcome::Enqueued { replayed: true, .. });
            if !outcome_replayed {
                return Err(format!(
                    "expected marketing Enqueued replay receipt, got {:?}",
                    r.outcome
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({
                "replayed": outcome_replayed,
                "outcome_kind": "enqueued_replay",
                "outcome_replayed": outcome_replayed,
            }))
        })
        .await?
    {
        results.push(("marketing.abandoned_cart".into(), val));
    }

    let wb_key = state.winback_trigger_key.clone();
    if let Some(val) = recorder
        .run(db, "web/marketing_winback", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let r = run_winback_with_mail(
                &mut tx,
                store,
                &winback_policy(),
                &BuyerActivity {
                    consent_subject: consent_subject_for(buyer3.buyer_id),
                    email: buyer3.email.clone(),
                    last_order_at_ms: m.jan_open,
                    opted_in: true,
                },
                m.jun_midyear,
                |to| OutboundMessage {
                    idempotency_key: format!("marketing:{wb_key}"),
                    event_key: "marketing.winback".to_owned(),
                    category: MailCategory::Marketing,
                    sensitivity: Sensitivity::Standard,
                    from_email: format!("hello@{domain}"),
                    to_email: to.to_owned(),
                    reply_to: None,
                    consent_subject: Some(consent_subject_for(buyer3.buyer_id)),
                    subject: "We miss you at Boreal Pantry".to_owned(),
                    text_body: "Explore our summer pantry favourites.".to_owned(),
                    html_body: None,
                    unsubscribe_url: Some(format!("https://{domain}/unsubscribe/wb")),
                    attachments: Vec::new(),
                },
            )
            .await
            .map_err(text)?;
            let outcome_replayed =
                matches!(r.outcome, TriggerOutcome::Enqueued { replayed: true, .. });
            if !outcome_replayed {
                return Err(format!(
                    "expected marketing Enqueued replay receipt, got {:?}",
                    r.outcome
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({
                "replayed": outcome_replayed,
                "outcome_kind": "enqueued_replay",
                "outcome_replayed": outcome_replayed,
            }))
        })
        .await?
    {
        results.push(("marketing.winback".into(), val));
    }

    let unsub_key = state.unsubscribed_trigger_key.clone();
    if let Some(val) = recorder
        .run(db, "web/marketing_unsubscribed", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let r = run_winback_with_mail(
                &mut tx,
                store,
                &winback_policy(),
                &BuyerActivity {
                    consent_subject: consent_subject_for(buyer4.buyer_id),
                    email: buyer4.email.clone(),
                    last_order_at_ms: m.jan_open,
                    opted_in: true,
                },
                m.nov_dst_fall,
                |to| OutboundMessage {
                    idempotency_key: format!("marketing:{unsub_key}"),
                    event_key: "marketing.winback".to_owned(),
                    category: MailCategory::Marketing,
                    sensitivity: Sensitivity::Standard,
                    from_email: format!("hello@{domain}"),
                    to_email: to.to_owned(),
                    reply_to: None,
                    consent_subject: Some(consent_subject_for(buyer4.buyer_id)),
                    subject: "Autumn pantry picks".to_owned(),
                    text_body: "Fresh harvest staples are back.".to_owned(),
                    html_body: None,
                    unsubscribe_url: Some(format!("https://{domain}/unsubscribe/wb2")),
                    attachments: Vec::new(),
                },
            )
            .await
            .map_err(text)?;
            let outcome_replayed =
                matches!(r.outcome, TriggerOutcome::Enqueued { replayed: true, .. });
            if !outcome_replayed {
                return Err(format!(
                    "expected marketing Enqueued replay receipt, got {:?}",
                    r.outcome
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({
                "replayed": outcome_replayed,
                "outcome_kind": "enqueued_replay",
                "outcome_replayed": outcome_replayed,
            }))
        })
        .await?
    {
        results.push(("marketing.unsubscribed".into(), val));
    }

    let ann_key = state.anniversary_trigger_key.clone();
    if let Some(val) = recorder
        .run(db, "web/marketing_anniversary_and_cleanup", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let ann = run_anniversary_with_coupon_and_mail(
                &mut tx,
                store,
                &anniversary_policy(),
                &AnniversaryCandidate {
                    consent_subject: consent_subject_for(buyer0.buyer_id),
                    email: buyer0.email.clone(),
                    milestone_year: 2023,
                    milestone_month: 2,
                    milestone_day: 28,
                    opted_in: true,
                },
                (2024, 2, 28),
                COUPON_ANNIVERSARY_ID,
                "B0",
                actor,
                m.feb_leap_day - 86_400_000,
                |to, code| anniversary_mail_message(&domain, &ann_key, buyer0.buyer_id, to, code),
            )
            .await
            .map_err(text)?;
            let ann_cleanup = cleanup_expired_anniversary_coupons(
                &mut tx,
                store,
                m.dec_yearend / 1000,
                10,
                m.dec_yearend,
            )
            .await
            .map_err(text)?;
            let outcome_replayed = matches!(
                ann.outcome,
                TriggerOutcome::Enqueued {
                    ref record,
                    replayed: true,
                } if record.mail_outbox_id.is_some()
            );
            if !outcome_replayed {
                return Err(format!(
                    "expected anniversary Enqueued replay receipt with mail_outbox_id, got {:?}",
                    ann.outcome
                ));
            }
            if !ann_cleanup.deleted_coupon_ids.is_empty() {
                return Err(format!(
                    "expected 0 expired anniversary coupons deleted on replay, got {}",
                    ann_cleanup.deleted_coupon_ids.len()
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({
                "replayed": outcome_replayed,
                "deleted": ann_cleanup.deleted_coupon_ids.len(),
                "outcome_kind": "enqueued_replay",
                "outcome_replayed": outcome_replayed,
            }))
        })
        .await?
    {
        results.push(("marketing.anniversary_cleanup".into(), val));
    }

    // 6. Payment status reconciliation & mail worker polls outside DB tx.
    if let Some(val) = recorder
        .run(db, "web/payments_poll_pending", async |db| {
            let gateway = moneris_gateway(&effects.moneris)?;
            let (cands, attempt_report) = poll_pending_attempts(
                db,
                &gateway,
                MONERIS_ACCOUNT,
                "CAD",
                Cad,
                m.dec_yearend,
                PaymentInquiryPolicy::single_shot(),
            )
            .await
            .map_err(text)?;
            let auth_report = reconcile_pending_authorization_ops(
                db,
                &gateway,
                MONERIS_ACCOUNT,
                "CAD",
                Cad,
                m.dec_yearend,
                PaymentInquiryPolicy::single_shot(),
                |_| None,
            )
            .await
            .map_err(text)?;
            let auth_candidates = auth_report.approved
                + auth_report.declined
                + auth_report.still_pending
                + auth_report.errors;
            Ok(json!({
                "candidates": cands.len(),
                "approved": attempt_report.approved,
                "declined": attempt_report.declined,
                "still_pending": attempt_report.still_pending,
                "errors": attempt_report.errors,
                "escalated": attempt_report.escalated.len(),
                "auth_candidates": auth_candidates,
                "auth_approved": auth_report.approved,
                "auth_declined": auth_report.declined,
                "auth_still_pending": auth_report.still_pending,
                "auth_errors": auth_report.errors,
                "auth_escalated": auth_report.escalated.len(),
            }))
        })
        .await?
    {
        results.push(("payments.poll_pending".into(), val));
    }

    if let Some(val) = recorder
        .run(db, "web/mail_process_outbox", async |db| {
            let ledger = PgConsentLedger::new(pool.clone());
            let retry_policy = RetryPolicy {
                max_attempts: 3,
                base_delay_ms: 1_000,
                max_delay_ms: 10_000,
                lease_duration_ms: 30_000,
            };
            let mail_report = process_outbox(
                db,
                || m.dec_yearend,
                20,
                &retry_policy,
                &effects.mail,
                &ledger,
            )
            .await
            .map_err(text)?;
            Ok(json!({
                "claimed": mail_report.claimed,
                "sent": mail_report.sent,
                "suppressed": mail_report.suppressed,
                "retried": mail_report.retried,
                "dead_lettered": mail_report.dead_lettered,
                "lease_lost": mail_report.lease_lost,
            }))
        })
        .await?
    {
        results.push(("mail.process_outbox".into(), val));
    }

    // 7. Form submission retry proves idempotency-key deduplication.
    let form_key = state.form_idempotency_key.clone();
    if let Some(val) = recorder
        .run(db, "web/forms_submit_retry", async |db| {
            let inquiry = sample_contact_inquiry(scenario)?;
            let guard = HoneypotAndTimingGuard {
                min_elapsed_ms: 1_000,
            };
            let abuse_ctx = AbuseContext {
                store,
                kind: inquiry.kind(),
                client_key_digest: sha256_bytes(b"2001:db8:4201::1"),
                now_ms: m.jun_midyear,
                honeypot_triggered: false,
                submission_elapsed_ms: Some(3_500),
            };
            let form_retry = submit_checked_with_mail(
                db,
                &guard,
                &abuse_ctx,
                store,
                &form_key,
                &inquiry,
                &form_forwarding(scenario),
                m.jun_midyear,
            )
            .await
            .map_err(text)?;
            let mut tx = db.begin().await.map_err(text)?;
            let form_outbox = load_outbox_item(&mut tx, store, form_retry.outbox_id)
                .await
                .map_err(text)?
                .ok_or("form outbox row missing")?;
            if form_outbox.status != OutboxStatus::Sent {
                return Err(format!(
                    "expected form outbox Sent, got {:?}",
                    form_outbox.status
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": form_retry.replayed }))
        })
        .await?
    {
        results.push(("forms.submit_retry".into(), val));
    }

    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::{Cluster, migrate_all};
    use std::path::Path;
    use std::time::Instant;

    fn load_scenario() -> Scenario {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios/boreal-pantry-2024.json");
        Scenario::load(&path).unwrap()
    }

    #[test]
    fn state_for_is_deterministic_and_stays_in_web_id_range() {
        let scenario = load_scenario();
        let a = state_for(&scenario);
        let b = state_for(&scenario);
        assert_eq!(a, b);
        assert!(
            a.order_ids
                .iter()
                .all(|&id| (1_000_000..2_000_000).contains(&id))
        );
        assert!((1_000_000..2_000_000).contains(&a.rejected_signup_order_id));
        assert!((1_000_000..2_000_000).contains(&(a.pending_signup_account_id as i64)));
        assert!((1_000_000..2_000_000).contains(&(a.blocked_buyer_id as i64)));
    }

    #[tokio::test]
    #[ignore = "needs PostgreSQL server tools; run through scripts/check-postgres.sh"]
    async fn web_workflow_composes_all_web_crates_and_replays_cleanly() {
        let started = Instant::now();
        let cluster = Cluster::start().await.unwrap();
        let mut db = cluster
            .database("CREATE DATABASE web_replay", "web_replay")
            .await
            .unwrap();
        let pool = cluster.pool("web_replay").await.unwrap();
        migrate_all(&mut db, &pool).await.unwrap();

        let scenario = load_scenario();
        let effects = Effects::new(scenario.milestones.jan_open);

        let state = run(&mut db, &pool, &scenario, &effects).await.unwrap();
        assert_eq!(state_for(&scenario).order_ids, state.order_ids);

        assert_eq!(effects.now_ms(), scenario.milestones.dec_yearend);

        let mut before = Seen::new();
        observe(&mut db, &pool, &scenario, &state, &effects, &mut before)
            .await
            .unwrap();

        let moneris_before = effects.moneris.snapshot();
        let mail_before = effects.mail.snapshot();

        let mut replay_seen = Seen::new();
        let mut recorder =
            StepRecorder::new(&effects, &state.gift_card_claim_secrets, &mut replay_seen);
        let retries = replay(&mut db, &pool, &scenario, &state, &effects, &mut recorder)
            .await
            .unwrap();
        let retry_map: BTreeMap<_, _> = retries.into_iter().collect();
        assert_eq!(retry_map["order.accept.guest"]["inserted"], false);
        assert_eq!(retry_map["b2b.coupon_and_stock"]["replayed"], true);
        assert_eq!(retry_map["gift_cards.issue"]["replayed"], true);
        assert_eq!(retry_map["gift_cards.issue"]["order_inserted"], false);
        assert_eq!(retry_map["gift_cards.issue"]["balances_checked"], true);
        assert_eq!(retry_map["gift_cards.issue"]["issued_count"], 2);
        assert_eq!(retry_map["gift_cards.mail_enqueue"]["replayed"], true);
        assert_eq!(retry_map["gift_cards.multi_redeem"]["replayed"], true);
        assert_eq!(retry_map["order.over_capture_settled"]["replayed"], true);
        assert_eq!(
            retry_map["order.uncertain_capture_settled"]["replayed"],
            true
        );
        assert_eq!(retry_map["order.return_bundle"]["replayed"], true);
        assert_eq!(retry_map["order.returns_and_refund"]["replayed"], true);
        assert_eq!(retry_map["inventory.backorder.record"]["replayed"], true);
        assert_eq!(retry_map["marketing.abandoned_cart"]["replayed"], true);
        assert_eq!(retry_map["marketing.winback"]["replayed"], true);
        assert_eq!(retry_map["marketing.unsubscribed"]["replayed"], true);
        assert_eq!(retry_map["marketing.anniversary_cleanup"]["replayed"], true);
        assert_eq!(retry_map["forms.submit_retry"]["replayed"], true);
        assert!(
            mail_before.transport_attempts > mail_before.unique_deliveries,
            "form mail lost-ack retry must exercise deduplication"
        );
        // Exact external effect counts across web workflow.
        assert_eq!(moneris_before.unique_charges, 4);
        assert_eq!(
            moneris_before
                .refunds_by_order
                .values()
                .map(Vec::len)
                .sum::<usize>(),
            1
        );
        assert_eq!(moneris_before.inquiries, 1);
        assert_eq!(moneris_before.http_calls, 10);
        assert_eq!(mail_before.unique_deliveries, 6);
        assert_eq!(mail_before.transport_attempts, 7);
        assert!(
            !replay_seen.keys().any(|k| k.ends_with("_state")),
            "web replay mutated DB or effects: {:?}",
            replay_seen
                .keys()
                .filter(|k| k.ends_with("_state"))
                .collect::<Vec<_>>()
        );

        let moneris_after = effects.moneris.snapshot();
        let mail_after = effects.mail.snapshot();
        assert_eq!(
            moneris_after.unique_charges, moneris_before.unique_charges,
            "replay must not trigger extra Moneris charges"
        );
        assert_eq!(
            mail_after.unique_deliveries, mail_before.unique_deliveries,
            "replay must not trigger extra mail deliveries"
        );

        let mut after = Seen::new();
        observe(&mut db, &pool, &scenario, &state, &effects, &mut after)
            .await
            .unwrap();
        assert_eq!(before, after, "observations changed across replay");

        // Checkout-signup Pending account persisted while order rejected.
        assert_eq!(before["customer/pending_signup/status"], "pending");
        assert_eq!(before["customer/pending_signup/order_exists"], false);
        assert_eq!(before["customer/pending_signup/reservation_exists"], false);
        assert_eq!(before["customer/pending_signup/payment_exists"], false);

        // Blocked buyer transitioned through block -> revoke -> unblock while Decision 011
        // OAuth grants and company memberships remained revoked.
        assert_eq!(before["customer/blocked/blocked"], false);
        assert_eq!(before["customer/blocked/was_blocked"], true);
        assert_eq!(before["customer/blocked/was_unblocked"], true);
        assert_eq!(before["customer/blocked/active_oauth_grants"], 0);
        assert_eq!(before["customer/blocked/exchanged_and_revoked_grants"], 1);
        assert_eq!(before["customer/blocked/oauth_order_exists"], true);
        assert_eq!(before["customer/blocked/active_company_memberships"], 0);
        assert!(before["customer/blocked/revision"].as_u64().unwrap() >= 3);

        // B2B pricing composition & persisted coupon usage.
        assert_eq!(before["b2b/discount_minor"], 720);
        assert_eq!(before["b2b/shipping_minor"], 1200);
        assert_eq!(before["b2b/coupon_usage_state"], "committed");

        // Abandoned cart converted after June dispatch; unsubscribe suppressed in November.
        assert_eq!(before["marketing/abandoned_cart/converted"], true);
        assert_eq!(
            before["marketing/abandoned_cart/converted_order_id"],
            ORDER_UNCERTAIN_CAPTURE
        );
        assert_eq!(
            before["marketing/unsubscribed/trigger_status"],
            "suppressed"
        );
        assert_eq!(
            before["marketing/unsubscribed/delivered_by_transport"],
            false
        );

        // Gift-card raw claim secrets never appear in baskrel_mail.delivery_audit.
        assert_eq!(state.gift_card_claim_secrets.len(), 2);
        let audit_rows: Vec<(Option<String>, Option<String>, String)> = sqlx::query_as(
            "SELECT subject_preview, error_code, coalesce(provider_message_id, '')
             FROM baskrel_mail.delivery_audit",
        )
        .fetch_all(&mut db)
        .await
        .unwrap();
        let outbox_rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT subject, coalesce(text_body, ''), html_body FROM baskrel_mail.outbox",
        )
        .fetch_all(&mut db)
        .await
        .unwrap();
        for secret in &state.gift_card_claim_secrets {
            for (preview, err_code, provider_id) in &audit_rows {
                assert!(
                    !preview.as_deref().unwrap_or("").contains(secret),
                    "gift-card claim secret leaked into delivery_audit.subject_preview"
                );
                assert!(
                    !err_code.as_deref().unwrap_or("").contains(secret),
                    "gift-card claim secret leaked into delivery_audit.error_code"
                );
                assert!(
                    !provider_id.contains(secret),
                    "gift-card claim secret leaked into delivery_audit.provider_message_id"
                );
            }
            for (subject, text_body, html_body) in &outbox_rows {
                assert!(
                    !subject.contains(secret)
                        && !text_body.contains(secret)
                        && !html_body.as_deref().unwrap_or("").contains(secret),
                    "gift-card claim secret persisted in baskrel_mail.outbox after delivery"
                );
            }
        }
        assert_eq!(before["gift_cards/secret_audit_clean"], true);
        assert!(before["gift_cards/audit_entry_count"].as_u64().unwrap() >= 2);
        assert_eq!(before["gift_cards/audit_preview_redacted"], true);
        assert_eq!(before["gift_cards/multi_card_redemption/count"], 2);
        assert_eq!(before["marketing/anniversary/status"], "cleaned_up");
        let mut ann_tx = db.begin().await.unwrap();
        let ann = load_trigger(
            &mut ann_tx,
            scenario.store_id,
            &state.anniversary_trigger_key,
        )
        .await
        .unwrap()
        .expect("anniversary trigger persisted");
        ann_tx.rollback().await.unwrap();
        let dispatched_at_ms = ann.dispatched_at_ms.expect("anniversary dispatched_at_ms");
        let coupon_expires_at = ann
            .coupon_expires_at
            .expect("anniversary coupon_expires_at");
        let cleanup_at_ms = scenario.milestones.dec_yearend;
        assert!(
            ann.created_at_ms <= dispatched_at_ms
                && dispatched_at_ms / 1_000 < coupon_expires_at
                && coupon_expires_at <= cleanup_at_ms / 1_000,
            "anniversary coupon validity window violated: created_at_ms={}, dispatched_at_ms={dispatched_at_ms}, coupon_expires_at={coupon_expires_at}, cleanup_at_ms={cleanup_at_ms}",
            ann.created_at_ms
        );
        assert_eq!(before["seo/redirects/all_hits_recorded"], true);
        assert_eq!(before["rate_limit/pruned_buckets"], 1);

        // Uncertain Moneris capture recovered cleanly without double-charge.
        assert_eq!(before["payments/uncertain_capture/reconciled"], true);
        assert_eq!(before["payments/uncertain_capture/gateway_captures"], 1);
        assert!(moneris_before.inquiries >= 1);

        // Shipping credit + Discard/Quarantine returns + atomic whole-bundle return.
        assert_eq!(before["orders/bundle/return_replayed_cleanly"], true);
        assert_eq!(before["orders/bundle/return_deltas_verified"], true);
        assert_eq!(
            before["orders/bundle/restock_deltas"],
            serde_json::json!([
                { "variant_id": 1001, "restock_delta": 1000, "quarantined": 0 },
                { "variant_id": 1004, "restock_delta": 1000, "quarantined": 0 },
            ])
        );
        assert_eq!(before["orders/bundle/component_return_count"], 2);
        assert_eq!(before["orders/returns_credit/shipping_credit_minor"], 500);
        assert_eq!(
            before["orders/returns_credit/dispositions"],
            serde_json::json!(["discard", "quarantine", "restock"])
        );
        assert_eq!(before["orders/returns_credit/stock_deltas_verified"], true);
        assert_eq!(
            before["orders/returns_credit/stock_deltas"],
            serde_json::json!([
                { "variant_id": 1001, "restock_delta": 1000, "quarantined": 0 },
                { "variant_id": 1003, "restock_delta": 1000, "quarantined": 1000 },
                { "variant_id": 1007, "restock_delta": 0, "quarantined": 0 },
            ])
        );
        assert_eq!(before["orders/option_addon/unit_price_minor"], 800);

        // Competing backorder obligations allocated strictly FIFO on partial restock of 7.
        assert_eq!(
            before["inventory/backorder/fulfilled_matches_requested"],
            true
        );
        assert_eq!(
            before["inventory/backorder/captured_matches_requested"],
            true
        );
        assert_eq!(before["inventory/backorder/fifo_first_allocated"], 5000);
        assert_eq!(before["inventory/backorder/fifo_second_allocated"], 2000);
        assert_eq!(before["inventory/backorder/fifo_first_remaining"], 0);
        assert_eq!(before["inventory/backorder/fifo_second_remaining"], 2000);
        assert_eq!(before["inventory/backorder/fifo_second_captured"], 0);

        // Storefront ops: search, SEO redirects & split sitemap, CMS windows,
        // IPv6 rate limiter, consent-gated analytics, and catalog feeds.
        assert!(before["search/fts_hit_count"].as_u64().unwrap() >= 1);
        assert!(before["search/facet_category_count"].as_u64().unwrap() >= 1);
        assert_eq!(before["seo/redirects/301_status"], 301);
        assert_eq!(before["seo/redirects/301_pattern_status"], 301);
        assert_eq!(before["seo/redirects/302_status"], 302);
        assert_eq!(before["seo/redirects/410_status"], 410);
        assert_eq!(before["seo/sitemap/shard_count"], 2);
        assert_eq!(before["cms/banner_active_midyear"], true);
        assert_eq!(before["cms/banner_active_after_end"], false);
        assert_eq!(before["cms/popup_active_leap_day"], true);
        assert_eq!(before["cms/popup_active_outside_window"], false);
        assert_eq!(before["rate_limit/ipv6_blocked"], true);
        assert!(before["rate_limit/retry_after_ms"].as_u64().unwrap() > 0);
        assert_eq!(before["analytics/granted_count"], 1);
        assert_eq!(
            before["analytics/granted_value_minor"],
            before["orders/totals_gross_minor"][ORDER_GUEST_EXACT.to_string()]
        );
        assert_eq!(before["analytics/granted_currency"], "CAD");
        assert_eq!(before["analytics/denied_dropped"], true);
        assert_eq!(
            before["feeds/formats_generated"],
            serde_json::json!(["csv", "json_api", "xml"])
        );

        eprintln!(
            "web_workflow_composes_all_web_crates_and_replays_cleanly passed in {:.2?}",
            started.elapsed()
        );
    }
}
