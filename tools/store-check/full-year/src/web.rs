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
    load_order_line_attachments, resolve_and_bind_options, upsert_bundle, upsert_option_group,
    upsert_product, upsert_product_fee_override, upsert_taxonomy_term, upsert_variant,
};
use baskrel_companies::{
    Agreement, Challenge, Channel as CompanyChannel, HumanVerifier, Period, Permission, Standing,
};
use baskrel_companies_postgres::{
    BootstrapManagerInput, CompanyInput, bootstrap_initial_manager, list_memberships_for_buyer,
    revoke_all_for_buyer, upsert_company,
};
use baskrel_coupons::allocation::{
    GiftCardAllocationItem, GiftCardAllocationRequest, GiftCardAllocationTransition,
    GiftCardAllocator,
};
use baskrel_coupons::tier::{TierDiscountRule, WinningDiscount, select_winning_discount};
use baskrel_coupons::{Benefit, Context as CouponContext, Line as CouponLine, Rule as CouponRule};
use baskrel_coupons_postgres::{
    load_rule_by_id, upsert_rule, upsert_tier_schedule,
};
use baskrel_customer_accounts_postgres::{
    AccountEventKind, ApprovalStatus, ProfileFieldDefInput, RegistrationInput, TierDefInput,
    block_account_and_revoke_delegations, checkout_signup_and_guard, list_account_events,
    load_account, set_approval_status, unblock_account, upsert_profile_field_def, upsert_tier_def,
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
use baskrel_inventory::{Action as InventoryAction, ReturnDisposition};
use baskrel_inventory_postgres::{
    Key as StockKey, allocate_restock_to_obligations, capture_fulfilled_obligation, load_opening,
    record_obligation, reserve as reserve_stock, set_backorder_allowed, transition,
};
use baskrel_mail::{
    ClaimTokenLink, MailCategory, OutboundMessage, RetryPolicy, Sensitivity,
};
use baskrel_mail_postgres::worker::process_outbox;
use baskrel_mail_postgres::{OutboxStatus, list_delivery_audit, load_outbox_item};
use baskrel_marketing::abandoned_cart::{AbandonedCartPolicy, CartActivity};
use baskrel_marketing::anniversary::{AnniversaryCandidate, AnniversaryPolicy};
use baskrel_marketing::subject_key_hash;
use baskrel_marketing::winback::{BuyerActivity, Weekday, WinbackPolicy};
use baskrel_marketing_postgres::{
    PgConsentLedger, TriggerOutcome, attribute_abandoned_cart_conversion,
    cleanup_expired_anniversary_coupons, load_trigger, reconcile_mail_trigger_status,
    record_opt_in, record_unsubscribe, run_abandoned_cart_with_mail, run_anniversary_with_coupon,
    run_winback_with_mail,
};
use baskrel_media_store::{
    MediaDigest, MediaStore, MediaType, RetrievalScope, RetrievalToken, SigningKey, UploadPolicy,
    validate_upload,
};
use baskrel_oauth::{Client as OAuthClient, Server as OAuthServer};
use baskrel_orders::{Action as OrderAction, Order, Reason, Stamp};
use baskrel_orders_postgres::{
    Command as OrderCommand, LineMetadata, StockComponent, accept as accept_order,
    apply as apply_order, load as load_order, request_capture_from_authorization,
    reconcile as reconcile_order, reconcile_refund, return_bundle_line, return_line,
    save_line_metadata, save_stock_components_classified,
};
use baskrel_payments::eligibility::{
    AccountStanding as PaymentStanding, PaymentEligibilityPolicy, PaymentTierPolicy,
};
use baskrel_payments::gateway::{
    AuthorizeRequest, CaptureRequest, GatewayOutcome, PaymentGateway, RefundRequest,
};
use baskrel_payments::OverCapturePolicy;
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
use baskrel_seo::{Offer as SeoOffer, Page as SeoPage, Product as SeoProduct, SitemapEntry, sitemap_index};
use baskrel_seo_postgres::{resolve_and_record_hit, upsert_editorial, upsert_redirect};
use baskrel_shipping::eligibility::{
    AccountStanding as ShippingStanding, ShippingEligibilityPolicy, TierPolicy as ShippingTierPolicy,
};
use baskrel_shipping::zones::{
    CartItemClass, Destination as ShippingDestination, FreeShippingPolicy, PostalPattern,
    RateFormula, ServiceKind, ServiceRate, Zone, ZoneRule, ZoneTable, evaluate_free_shipping,
    resolve_and_quote,
};
use baskrel_tax::{RoundAt, Treatment};
use baskrel_tax_postgres::{
    Jurisdiction, RateInput, RuleKind as TaxRuleKind, ScheduleInput, define_schedule, resolve as resolve_tax,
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
const SHIPPING_CLASS_AMBIENT: u64 = 1;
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

const CART_CONVERTED_ID: u64 = 1_050_001;
const SEARCH_DOC_BASE: u64 = 1_060_000;

const OAUTH_CLIENT_ID: u64 = 1_070_001;
const OAUTH_PROOF_ID: i64 = 1_070_101;
const OAUTH_SCOPE: &str = "orders.read";
const OAUTH_CHALLENGE_VERIFIER: &str = "bp-oauth-pkce-verifier-2024-deterministic-0001";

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
    validate_upload(&policy, "note-card.png", Some("image/png"), TINY_PNG.to_vec())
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

async fn pg_now_ms(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> Outcome<i64> {
    sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint")
        .fetch_one(&mut **tx)
        .await
        .map_err(text)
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
        coupon_ttl_sec: 30 * 86_400,
        code_prefix: "BPANN".to_owned(),
        leap_day_as_feb_28: true,
        recipient_required: false,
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
        backorder_request_key: format!("web-bo-{ORDER_BACKORDER}"),
        backorder_variant_id,
        form_idempotency_key,
        form_mail_idempotency_key,
        mail_idempotency_keys,
        mail_outbox_ids: Vec::new(),
        redirect_ids: vec![REDIRECT_301_ID, REDIRECT_302_ID, REDIRECT_410_ID],
        search_doc_ids: scenario
            .products
            .iter()
            .filter(|p| p.kind == ProductKind::Regular)
            .map(|p| SEARCH_DOC_BASE + p.product_id as u64)
            .collect(),
        attachment_digest_hex: attachment_digest().to_hex(),
        attachment_order_line: (ORDER_OPTION_ADDON, 1, OPT_GROUP_WRAP, OPT_CHOICE_CARD_UPLOAD),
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
    run_uncertain_capture_order(db, scenario, effects)
        .await
        .map_err(|e| format!("run_uncertain_capture_order: {e}"))?;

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
    state.mail_outbox_ids = gc_outbox.into_iter().chain(ops_outbox).collect();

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

    let _ = OrderBounds::new(SellingUnit::new("each".to_owned(), 1000, 1000).map_err(text)?, 1000, None)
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
    if ship_policy
        .filter_computed_offers::<Cad>("retail", ShippingStanding::Pending, &[])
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
    // then block the account and atomically revoke both OAuth grants and company memberships.
    let secret_raw = "bp-oauth-client-secret-2024-deterministic-00";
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
    let challenge_b64 = url_safe_b64(&sha256_bytes(OAUTH_CHALLENGE_VERIFIER.as_bytes()));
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

    let mut tx = db.begin().await.map_err(text)?;
    let _code = authority
        .issue(&mut tx, subject, &authorization, OAUTH_SCOPE, OAUTH_PROOF_ID)
        .await
        .map_err(text)?;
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
        return Err(format!("expected 1 revoked OAuth grant, got {revoked_grants}"));
    }
    if blocked_acct.revision <= blocked_reg.account.revision {
        return Err("blocked account revision did not advance".to_owned());
    }
    let revoked_memberships = revoke_all_for_buyer(&mut tx, store, blocked_customer, now_ms + 2_000)
        .await
        .map_err(text)?;
    if revoked_memberships.is_empty() {
        return Err("expected blocked buyer company membership revocation".to_owned());
    }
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
            let order =
                Order::new(q, Stamp { actor, at_ms: now_ms + 3_000 }).map_err(|_| err())?;
            let gross = order.totals().gross;
            accept_order(tx, ORDER_REJECTED_SIGNUP, &order)
                .await
                .map_err(|_| err())?;
            let lease_exp = pg_now_ms(tx).await.map_err(|_| err())? + 3_600_000;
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
        Err(baskrel_customer_accounts_postgres::Error::ApprovalRequired(ApprovalStatus::Pending)) => {}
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
            unit_product_line(1, truffle.unit_price_minor, truffle.variant_id, 2, tax.as_treatment()),
            shipping_line(2, ship_minor, tax.as_treatment()),
        ],
        Promotion::None,
    )?;
    let order = Order::new(q, Stamp { actor, at_ms: now_ms }).map_err(text)?;
    let gross = order.totals().gross;
    accept_order(&mut tx, ORDER_GUEST_EXACT, &order)
        .await
        .map_err(text)?;
    let lease_exp = pg_now_ms(&mut tx).await? + 3_600_000;
    reserve_stock(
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
    start_authorize(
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
    tx.commit().await.map_err(text)?;

    // External Moneris calls strictly outside DB transaction.
    let gateway = moneris_gateway(&effects.moneris)?;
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
        ..
    } = auth_outcome.clone()
    else {
        return Err(format!("guest preauth not approved: {auth_outcome:?}"));
    };

    let mut tx = db.begin().await.map_err(text)?;
    let auth = resolve_authorize(&mut tx, AUTH_OP_GUEST, "CAD", Cad, &auth_outcome)
        .await
        .map_err(text)?
        .ok_or("guest authorization missing")?;
    let attempt = baskrel_orders::payments::Attempt {
        id: PAY_GUEST_CAPTURE,
        account: MONERIS_ACCOUNT.to_owned(),
        amount: gross,
    };
    request_capture_from_authorization::<Cad, i64>(
        &mut tx,
        ORDER_GUEST_EXACT,
        Cad,
        auth.authorization_id,
        OverCapturePolicy::none(),
        OrderCommand {
            id: 1_030_001,
            expected: 0,
            stamp: Stamp { actor, at_ms: now_ms },
            action: OrderAction::RequestCapture(attempt.clone()),
        },
    )
    .await
    .map_err(text)?;
    tx.commit().await.map_err(text)?;

    let cap_outcome = gateway
        .capture(CaptureRequest {
            attempt_id: PAY_GUEST_CAPTURE,
            account: MONERIS_ACCOUNT.to_owned(),
            authorization: auth_ref,
            amount: gross,
        })
        .await
        .map_err(text)?;

    let mut tx = db.begin().await.map_err(text)?;
    reconcile_order::<Cad, i64>(
        &mut tx,
        ORDER_GUEST_EXACT,
        1_030_002,
        Stamp { actor, at_ms: now_ms },
        capture_resolution(attempt, cap_outcome)?,
    )
    .await
    .map_err(text)?;
    transition(
        &mut tx,
        &format!("web-res-{ORDER_GUEST_EXACT}"),
        InventoryAction::Capture,
    )
    .await
    .map_err(text)?;
    apply_order::<Cad, i64>(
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
    for (spec, id) in scenario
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

    let line_spend_minor = truffle.unit_price_minor * 3; // 7200 minor = $72
    let manual_rule = load_rule_by_id(&mut tx, store, COUPON_WINTER10_ID)
        .await
        .map_err(text)?
        .ok_or("WINTER10 missing")?
        .rule;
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
    let tier_quote = tier_schedule
        .quote(spend, &coupon_lines)
        .map_err(text)?
        .ok_or("tier schedule did not match $72 spend")?;
    let ctx = CouponContext {
        now: now_ms / 1000,
        roles: Some(&["wholesale"]),
        recipient_matches: None,
        first_order: Some(false),
        spend,
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let manual_quote = manual_rule.quote(&ctx, &coupon_lines).map_err(text)?;
    let winner = select_winning_discount(Some(tier_quote), Some(manual_quote))
        .map_err(text)?
        .ok_or("expected winning discount")?;
    if !matches!(winner, WinningDiscount::Manual(_)) {
        return Err("expected tie between 10% tier and 10% manual coupon to break to manual".to_owned());
    }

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
            unit_product_line(1, truffle.unit_price_minor, truffle.variant_id, 3, qc_tax.as_treatment()),
            shipping_line(2, 1200, qc_tax.as_treatment()),
        ],
        Promotion::Fixed(cad(720)),
    )?;
    let order = Order::new(q, Stamp { actor, at_ms: now_ms }).map_err(text)?;
    accept_order(&mut tx, ORDER_B2B_COUPON, &order)
        .await
        .map_err(text)?;
    let lease_exp = pg_now_ms(&mut tx).await? + 3_600_000;
    reserve_stock(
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
    transition(
        &mut tx,
        &format!("web-res-{ORDER_B2B_COUPON}"),
        InventoryAction::Capture,
    )
    .await
    .map_err(text)?;
    apply_order::<Cad, i64>(
        &mut tx,
        ORDER_B2B_COUPON,
        Cad,
        OrderCommand {
            id: 1_030_010,
            expected: 0,
            stamp: Stamp { actor, at_ms: now_ms },
            action: OrderAction::Payment(baskrel_orders::payments::Payment {
                id: 1_021_002,
                kind: baskrel_orders::payments::Kind::Capture,
                amount: order.totals().gross,
            }),
        },
    )
    .await
    .map_err(text)?;
    apply_order::<Cad, i64>(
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
    let _ = SHIPPING_CLASS_AMBIENT;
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
        vec![unit_product_line(1, gc.unit_price_minor, gc.variant_id, 2, Treatment::Exempt)],
        Promotion::None,
    )?;
    let issue_order = Order::new(q_issue, Stamp { actor, at_ms: now_ms }).map_err(text)?;
    accept_order(&mut tx, ORDER_GIFT_CARD_ISSUE, &issue_order)
        .await
        .map_err(text)?;
    apply_order::<Cad, i64>(
        &mut tx,
        ORDER_GIFT_CARD_ISSUE,
        Cad,
        OrderCommand {
            id: 1_030_020,
            expected: 0,
            stamp: Stamp { actor, at_ms: now_ms },
            action: OrderAction::Payment(baskrel_orders::payments::Payment {
                id: 1_021_003,
                kind: baskrel_orders::payments::Kind::Capture,
                amount: issue_order.totals().gross,
            }),
        },
    )
    .await
    .map_err(text)?;
    apply_order::<Cad, i64>(
        &mut tx,
        ORDER_GIFT_CARD_ISSUE,
        Cad,
        OrderCommand {
            id: 1_030_021,
            expected: 1,
            stamp: Stamp { actor, at_ms: now_ms + 1_000 },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;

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
    issue_batch(&mut tx, &format!("web-paid-{ORDER_GIFT_CARD_ISSUE}"), &items)
        .await
        .map_err(text)?;

    for (idx, secret) in state.gift_card_claim_secrets.iter().enumerate() {
        effects.mail.record_secret_for_audit_check(secret);
        let url = format!("https://{}/gift-cards/claim?token={secret}", scenario.merchant_domain);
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
        outbox_ids.push(receipt.outbox_id);
    }

    // Redeem BOTH gift cards on a single order.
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
            unit_product_line(1, coffee.unit_price_minor, coffee.variant_id, 2, Treatment::ZeroRated),
            unit_product_line(2, truffle.unit_price_minor, truffle.variant_id, 2, tax.as_treatment()),
        ],
        Promotion::None,
    )?;
    let redeem_order = Order::new(q_redeem, Stamp { actor, at_ms: now_ms }).map_err(text)?;
    accept_order(&mut tx, ORDER_MULTI_GC_REDEEM, &redeem_order)
        .await
        .map_err(text)?;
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
    allocator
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
    allocator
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
    apply_order::<Cad, i64>(
        &mut tx,
        ORDER_MULTI_GC_REDEEM,
        Cad,
        OrderCommand {
            id: 1_030_022,
            expected: 0,
            stamp: Stamp { actor, at_ms: now_ms },
            action: OrderAction::Payment(baskrel_orders::payments::Payment {
                id: 1_021_004,
                kind: baskrel_orders::payments::Kind::Capture,
                amount: redeem_order.totals().gross,
            }),
        },
    )
    .await
    .map_err(text)?;
    let lease_exp = pg_now_ms(&mut tx).await? + 3_600_000;
    reserve_stock(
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
    transition(
        &mut tx,
        &format!("web-res-{ORDER_MULTI_GC_REDEEM}"),
        InventoryAction::Capture,
    )
    .await
    .map_err(text)?;
    apply_order::<Cad, i64>(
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
        vec![unit_product_line(1, oats.unit_price_minor, oats.variant_id, 4, Treatment::ZeroRated)],
        Promotion::None,
    )?;
    let order = Order::new(q0, Stamp { actor, at_ms: now_ms }).map_err(text)?;
    let auth_amount = order.totals().gross; // 2780 minor
    accept_order(&mut tx, ORDER_OVER_CAPTURE, &order)
        .await
        .map_err(text)?;
    let provider_order_id = format!("bp-web-{ORDER_OVER_CAPTURE}");
    start_authorize(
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
    tx.commit().await.map_err(text)?;

    let gateway = moneris_gateway(&effects.moneris)?;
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
        ..
    } = auth_outcome.clone()
    else {
        return Err("over-capture preauth declined".to_owned());
    };

    let mut tx = db.begin().await.map_err(text)?;
    let auth = resolve_authorize(&mut tx, AUTH_OP_OVER_CAP, "CAD", Cad, &auth_outcome)
        .await
        .map_err(text)?
        .ok_or("over-capture authorization missing")?;

    // Order revision adds one extra zero-rated jar so order gross exceeds initial preauth,
    // allowing policy-gated over-capture (15% tolerance, under-capture first then delta).
    let extra_q = build_product_quote(
        vec![unit_product_line(2, honey.unit_price_minor, honey.variant_id, 1, Treatment::ZeroRated)],
        Promotion::None,
    )?;
    // Keep total within 150% over-capture? Add only 1 oats (695) -> 3475 vs 2780 (+25%), wait:
    // Use 15% over-capture against 2780 => max +417 minor, so add a small fee line (350 minor)!
    let _ = extra_q;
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
    apply_order::<Cad, i64>(
        &mut tx,
        ORDER_OVER_CAPTURE,
        Cad,
        OrderCommand {
            id: 1_030_030,
            expected: 0,
            stamp: Stamp { actor, at_ms: now_ms + 1_000 },
            action: OrderAction::Add {
                quote: Box::new(fee_q),
                replace: None,
                reason: Reason::CustomerRequest,
            },
        },
    )
    .await
    .map_err(text)?;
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
    request_capture_from_authorization::<Cad, i64>(
        &mut tx,
        ORDER_OVER_CAPTURE,
        Cad,
        auth.authorization_id,
        over_policy,
        OrderCommand {
            id: 1_030_031,
            expected: 1,
            stamp: Stamp { actor, at_ms: now_ms + 2_000 },
            action: OrderAction::RequestCapture(attempt.clone()),
        },
    )
    .await
    .map_err(text)?;
    tx.commit().await.map_err(text)?;

    let cap = gateway
        .capture(CaptureRequest {
            attempt_id: PAY_OVER_CAP_FIRST,
            account: MONERIS_ACCOUNT.to_owned(),
            authorization: auth_ref,
            amount: new_gross,
        })
        .await
        .map_err(text)?;
    let mut tx = db.begin().await.map_err(text)?;
    reconcile_order::<Cad, i64>(
        &mut tx,
        ORDER_OVER_CAPTURE,
        1_030_032,
        Stamp { actor, at_ms: now_ms + 3_000 },
        capture_resolution(attempt, cap)?,
    )
    .await
    .map_err(text)?;
    let lease_exp = pg_now_ms(&mut tx).await? + 3_600_000;
    reserve_stock(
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
    transition(
        &mut tx,
        &format!("web-res-{ORDER_OVER_CAPTURE}"),
        InventoryAction::Capture,
    )
    .await
    .map_err(text)?;
    apply_order::<Cad, i64>(
        &mut tx,
        ORDER_OVER_CAPTURE,
        Cad,
        OrderCommand {
            id: 1_030_035,
            expected: 3,
            stamp: Stamp { actor, at_ms: now_ms + 6_000 },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;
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
        vec![unit_product_line(1, maple.unit_price_minor, maple.variant_id, 2, Treatment::ZeroRated)],
        Promotion::None,
    )?;
    let order = Order::new(q, Stamp { actor, at_ms: now_ms }).map_err(text)?;
    let gross = order.totals().gross;
    accept_order(&mut tx, ORDER_UNCERTAIN_CAPTURE, &order)
        .await
        .map_err(text)?;
    let provider_order_id = format!("bp-web-{ORDER_UNCERTAIN_CAPTURE}");
    start_authorize(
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
    tx.commit().await.map_err(text)?;

    let gateway = moneris_gateway(&effects.moneris)?;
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
        ..
    } = auth_outcome.clone()
    else {
        return Err("uncertain order preauth declined".to_owned());
    };

    let mut tx = db.begin().await.map_err(text)?;
    let auth = resolve_authorize(&mut tx, AUTH_OP_UNCERTAIN, "CAD", Cad, &auth_outcome)
        .await
        .map_err(text)?
        .ok_or("uncertain authorization missing")?;
    let attempt = baskrel_orders::payments::Attempt {
        id: PAY_UNCERTAIN_CAPTURE,
        account: MONERIS_ACCOUNT.to_owned(),
        amount: gross,
    };
    request_capture_from_authorization::<Cad, i64>(
        &mut tx,
        ORDER_UNCERTAIN_CAPTURE,
        Cad,
        auth.authorization_id,
        OverCapturePolicy::none(),
        OrderCommand {
            id: 1_030_040,
            expected: 0,
            stamp: Stamp { actor, at_ms: now_ms + 1_000 },
            action: OrderAction::RequestCapture(attempt.clone()),
        },
    )
    .await
    .map_err(text)?;
    tx.commit().await.map_err(text)?;

    // Fault injection: gateway accepts completion, then drops the ACK!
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
    let (candidates, report) = poll_pending_attempts(
        db,
        &gateway,
        MONERIS_ACCOUNT,
        "CAD",
        Cad,
        now_ms + 2_000,
        PaymentInquiryPolicy::single_shot(),
    )
    .await
    .map_err(text)?;
    if report.approved != 1 || candidates.len() != 1 {
        return Err(format!("expected 1 recovered capture, got report={report:?}"));
    }
    let recovered = &candidates[0];
    let mut tx = db.begin().await.map_err(text)?;
    reconcile_order::<Cad, i64>(
        &mut tx,
        recovered.pending.order_id,
        1_030_041,
        Stamp { actor, at_ms: now_ms + 3_000 },
        capture_resolution(attempt, recovered.outcome.clone())?,
    )
    .await
    .map_err(text)?;
    let lease_exp = pg_now_ms(&mut tx).await? + 3_600_000;
    reserve_stock(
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
    transition(
        &mut tx,
        &format!("web-res-{ORDER_UNCERTAIN_CAPTURE}"),
        InventoryAction::Capture,
    )
    .await
    .map_err(text)?;
    apply_order::<Cad, i64>(
        &mut tx,
        ORDER_UNCERTAIN_CAPTURE,
        Cad,
        OrderCommand {
            id: 1_030_042,
            expected: 2,
            stamp: Stamp { actor, at_ms: now_ms + 4_000 },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;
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
    let order = Order::new(q, Stamp { actor, at_ms: now_ms }).map_err(text)?;
    accept_order(&mut tx, ORDER_BUNDLE_RETURN, &order)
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
    let lease_exp = pg_now_ms(&mut tx).await? + 3_600_000;
    reserve_stock(&mut tx, &res_key, WEB_CHANNEL, lease_exp, &demand)
        .await
        .map_err(text)?;
    transition(&mut tx, &res_key, InventoryAction::Capture)
        .await
        .map_err(text)?;
    apply_order::<Cad, i64>(
        &mut tx,
        ORDER_BUNDLE_RETURN,
        Cad,
        OrderCommand {
            id: 1_030_050,
            expected: 0,
            stamp: Stamp { actor, at_ms: now_ms },
            action: OrderAction::Payment(baskrel_orders::payments::Payment {
                id: 1_021_008,
                kind: baskrel_orders::payments::Kind::Capture,
                amount: order.totals().gross,
            }),
        },
    )
    .await
    .map_err(text)?;
    apply_order::<Cad, i64>(
        &mut tx,
        ORDER_BUNDLE_RETURN,
        Cad,
        OrderCommand {
            id: 1_030_051,
            expected: 1,
            stamp: Stamp { actor, at_ms: now_ms + 1_000 },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;

    let component_cmds = [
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
    ];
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
    let validated = validate_upload(&policy, "note-card.png", Some("image/png"), TINY_PNG.to_vec())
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
    let placeholder_q = build_product_quote(
        vec![
            unit_product_line(1, caramel.unit_price_minor - 150, caramel.variant_id, 1, tax.as_treatment()),
            fee_line(2, 450, tax.as_treatment()), // overridden ribbon (250) + upload card (200)
        ],
        Promotion::None,
    )?;
    let order = Order::new(placeholder_q, Stamp { actor, at_ms: now_ms }).map_err(text)?;
    accept_order(&mut tx, ORDER_OPTION_ADDON, &order)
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
    if fee_sum != 450 {
        return Err(format!("expected 450 minor option fees (override 250 + 200), got {fee_sum}"));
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
    let lease_exp = pg_now_ms(&mut tx).await? + 3_600_000;
    reserve_stock(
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
    transition(
        &mut tx,
        &format!("web-res-{ORDER_OPTION_ADDON}"),
        InventoryAction::Capture,
    )
    .await
    .map_err(text)?;
    apply_order::<Cad, i64>(
        &mut tx,
        ORDER_OPTION_ADDON,
        Cad,
        OrderCommand {
            id: 1_030_060,
            expected: 0,
            stamp: Stamp { actor, at_ms: now_ms },
            action: OrderAction::Payment(baskrel_orders::payments::Payment {
                id: 1_021_010,
                kind: baskrel_orders::payments::Kind::Capture,
                amount: order.totals().gross,
            }),
        },
    )
    .await
    .map_err(text)?;
    apply_order::<Cad, i64>(
        &mut tx,
        ORDER_OPTION_ADDON,
        Cad,
        OrderCommand {
            id: 1_030_061,
            expected: 1,
            stamp: Stamp { actor, at_ms: now_ms + 1_000 },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;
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
        .get(&media_signing_key(store), store, &token, &scope, now_ms / 1000)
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
            unit_product_line(1, spark.unit_price_minor, spark.variant_id, 1, tax.as_treatment()),
            unit_product_line(2, honey.unit_price_minor, honey.variant_id, 1, Treatment::ZeroRated),
            unit_product_line(3, oats.unit_price_minor, oats.variant_id, 1, Treatment::ZeroRated),
            shipping_line(4, 1500, tax.as_treatment()),
        ],
        Promotion::None,
    )?;
    let order = Order::new(q, Stamp { actor, at_ms: now_ms }).map_err(text)?;
    let gross = order.totals().gross;
    accept_order(&mut tx, ORDER_RETURNS_CREDIT, &order)
        .await
        .map_err(text)?;
    let res_key = format!("web-res-{ORDER_RETURNS_CREDIT}");
    let lease_exp = pg_now_ms(&mut tx).await? + 3_600_000;
    reserve_stock(
        &mut tx,
        &res_key,
        WEB_CHANNEL,
        lease_exp,
        &[
            Quantity::from_thousandths(units(1), StockKey { location: loc, variant: spark.variant_id }),
            Quantity::from_thousandths(units(1), StockKey { location: loc, variant: honey.variant_id }),
            Quantity::from_thousandths(units(1), StockKey { location: loc, variant: oats.variant_id }),
        ],
    )
    .await
    .map_err(text)?;
    let provider_order_id = format!("bp-web-{ORDER_RETURNS_CREDIT}");
    let preauth_amt = cad(gross.minor + 200); // delayed under-capture: capture `gross` < preauth
    start_authorize(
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
    tx.commit().await.map_err(text)?;

    let gateway = moneris_gateway(&effects.moneris)?;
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
        ..
    } = auth_outcome.clone()
    else {
        return Err("returns order preauth declined".to_owned());
    };

    let mut tx = db.begin().await.map_err(text)?;
    let auth = resolve_authorize(&mut tx, AUTH_OP_RETURNS, "CAD", Cad, &auth_outcome)
        .await
        .map_err(text)?
        .ok_or("returns authorization missing")?;
    let cap_attempt = baskrel_orders::payments::Attempt {
        id: PAY_RETURNS_CAPTURE,
        account: MONERIS_ACCOUNT.to_owned(),
        amount: gross,
    };
    request_capture_from_authorization::<Cad, i64>(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        Cad,
        auth.authorization_id,
        OverCapturePolicy::none(),
        OrderCommand {
            id: 1_030_070,
            expected: 0,
            stamp: Stamp { actor, at_ms: now_ms + 1_000 },
            action: OrderAction::RequestCapture(cap_attempt.clone()),
        },
    )
    .await
    .map_err(text)?;
    tx.commit().await.map_err(text)?;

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
        ..
    } = cap_outcome.clone()
    else {
        return Err("returns capture declined".to_owned());
    };

    let mut tx = db.begin().await.map_err(text)?;
    reconcile_order::<Cad, i64>(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        1_030_071,
        Stamp { actor, at_ms: now_ms + 2_000 },
        capture_resolution(cap_attempt, cap_outcome)?,
    )
    .await
    .map_err(text)?;
    transition(&mut tx, &res_key, InventoryAction::Capture)
        .await
        .map_err(text)?;
    apply_order::<Cad, i64>(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        Cad,
        OrderCommand {
            id: 1_030_072,
            expected: 2,
            stamp: Stamp { actor, at_ms: now_ms + 3_000 },
            action: OrderAction::Complete,
        },
    )
    .await
    .map_err(text)?;
    apply_order::<Cad, i64>(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        Cad,
        OrderCommand {
            id: 1_030_073,
            expected: 3,
            stamp: Stamp {
                actor: finance_actor(scenario),
                at_ms: now_ms + 4_000,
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

    return_line::<Cad, i64>(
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
                at_ms: now_ms + 5_000,
            },
            action: OrderAction::Return {
                line_id: 1,
                quantity: Quantity::from_thousandths(units(1), spark.variant_id),
            },
        },
        |_line, v| StockKey { location: loc, variant: v },
    )
    .await
    .map_err(text)?;
    return_line::<Cad, i64>(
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
                at_ms: now_ms + 6_000,
            },
            action: OrderAction::Return {
                line_id: 2,
                quantity: Quantity::from_thousandths(units(1), honey.variant_id),
            },
        },
        |_line, v| StockKey { location: loc, variant: v },
    )
    .await
    .map_err(text)?;
    return_line::<Cad, i64>(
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
                at_ms: now_ms + 7_000,
            },
            action: OrderAction::Return {
                line_id: 3,
                quantity: Quantity::from_thousandths(units(1), oats.variant_id),
            },
        },
        |_line, v| StockKey { location: loc, variant: v },
    )
    .await
    .map_err(text)?;

    let refund_amt = cad(575); // covers 500 net shipping credit + 15% NS HST = 575 minor
    let refund_attempt = baskrel_orders::payments::Attempt {
        id: PAY_RETURNS_REFUND,
        account: MONERIS_ACCOUNT.to_owned(),
        amount: refund_amt,
    };
    apply_order::<Cad, i64>(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        Cad,
        OrderCommand {
            id: 1_030_077,
            expected: 7,
            stamp: Stamp {
                actor: finance_actor(scenario),
                at_ms: now_ms + 8_000,
            },
            action: OrderAction::RequestRefund {
                capture_id: PAY_RETURNS_CAPTURE,
                attempt: refund_attempt.clone(),
            },
        },
    )
    .await
    .map_err(text)?;
    tx.commit().await.map_err(text)?;

    let refund_outcome = gateway
        .refund(RefundRequest {
            attempt_id: PAY_RETURNS_REFUND,
            account: MONERIS_ACCOUNT.to_owned(),
            capture: cap_ref,
            amount: refund_amt,
        })
        .await
        .map_err(text)?;
    let mut tx = db.begin().await.map_err(text)?;
    reconcile_refund::<Cad, i64>(
        &mut tx,
        ORDER_RETURNS_CREDIT,
        1_030_078,
        Stamp {
            actor: finance_actor(scenario),
            at_ms: now_ms + 9_000,
        },
        PAY_RETURNS_CAPTURE,
        refund_resolution(refund_attempt, refund_outcome)?,
    )
    .await
    .map_err(text)?;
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
    let q = build_product_quote(
        vec![unit_product_line(1, tea.unit_price_minor, tea.variant_id, 5, Treatment::ZeroRated)],
        Promotion::None,
    )?;
    let order = Order::new(q, Stamp { actor, at_ms: now_ms }).map_err(text)?;
    accept_order(&mut tx, ORDER_BACKORDER, &order)
        .await
        .map_err(text)?;
    let qty = Quantity::from_thousandths(units(5), key);
    record_obligation(&mut tx, &state.backorder_request_key, WEB_CHANNEL, qty)
        .await
        .map_err(text)?;
    let allocated = allocate_restock_to_obligations(
        &mut tx,
        &format!("web-restock-{ORDER_BACKORDER}"),
        Quantity::from_thousandths(units(8), key),
    )
    .await
    .map_err(text)?;
    if allocated.value.iter().all(|(rk, _)| rk != &state.backorder_request_key) {
        return Err("backorder obligation was not allocated FIFO on restock".to_owned());
    }
    let cap = capture_fulfilled_obligation(
        &mut tx,
        &state.backorder_request_key,
        &format!("web-bo-cap-{ORDER_BACKORDER}"),
        key,
        qty,
    )
    .await
    .map_err(text)?;
    if cap.value.fulfilled != qty {
        return Err("backorder fulfilled quantity mismatch".to_owned());
    }
    apply_order::<Cad, i64>(
        &mut tx,
        ORDER_BACKORDER,
        Cad,
        OrderCommand {
            id: 1_030_080,
            expected: 0,
            stamp: Stamp { actor, at_ms: now_ms + 1_000 },
            action: OrderAction::Payment(baskrel_orders::payments::Payment {
                id: 1_021_011,
                kind: baskrel_orders::payments::Kind::Capture,
                amount: order.totals().gross,
            }),
        },
    )
    .await
    .map_err(text)?;
    apply_order::<Cad, i64>(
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
    let guard = HoneypotAndTimingGuard { min_elapsed_ms: 1_000 };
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
    effects.mail.arm_lost_ack_once(&state.form_mail_idempotency_key);

    // 2. Marketing consent, abandoned-cart conversion, winback, anniversary coupon + cleanup,
    //    and live unsubscribe-before-dispatch suppression.
    let buyer0 = &scenario.buyers[0];
    let buyer3 = &scenario.buyers[3];
    let buyer4 = &scenario.buyers[4];
    let cart_policy = abandoned_cart_policy();
    let wb_policy = winback_policy();
    let ann_policy = anniversary_policy();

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
            last_activity_ms: m.jun_midyear - 7_200_000,
            converted_order_id: None,
            opted_in: true,
        },
        m.jun_midyear,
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
            unsubscribe_url: Some(format!("https://{}/unsubscribe/cart", scenario.merchant_domain)),
            attachments: Vec::new(),
        },
    )
    .await
    .map_err(text)?;
    if let TriggerOutcome::Enqueued { record, .. } = cart_receipt.outcome
        && let Some(id) = record.mail_outbox_id
    {
        outbox_ids.push(id);
    }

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
            unsubscribe_url: Some(format!("https://{}/unsubscribe/wb", scenario.merchant_domain)),
            attachments: Vec::new(),
        },
    )
    .await
    .map_err(text)?;
    if let TriggerOutcome::Enqueued { record, .. } = wb_receipt.outcome
        && let Some(id) = record.mail_outbox_id
    {
        outbox_ids.push(id);
    }

    // Enqueue winback for buyer4, then unsubscribe BEFORE worker dispatches!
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
            unsubscribe_url: Some(format!("https://{}/unsubscribe/wb2", scenario.merchant_domain)),
            attachments: Vec::new(),
        },
    )
    .await
    .map_err(text)?;
    if let TriggerOutcome::Enqueued { record, .. } = unsub_receipt.outcome
        && let Some(id) = record.mail_outbox_id
    {
        outbox_ids.push(id);
    }
    record_unsubscribe(
        &mut tx,
        store,
        &consent_subject_for(buyer4.buyer_id),
        "unsubscribe_link",
        m.nov_dst_fall + 1_000,
    )
    .await
    .map_err(text)?;

    run_anniversary_with_coupon(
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
    )
    .await
    .map_err(text)?;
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
    process_outbox(db, || effects.now_ms(), 20, &retry_policy, &effects.mail, &ledger)
        .await
        .map_err(text)?;
    effects.set_now_ms(m.nov_dst_fall + 10_000);
    process_outbox(db, || effects.now_ms(), 20, &retry_policy, &effects.mail, &ledger)
        .await
        .map_err(text)?;

    let mut tx = db.begin().await.map_err(text)?;
    attribute_abandoned_cart_conversion(
        &mut tx,
        store,
        &cart_policy,
        CART_CONVERTED_ID,
        ORDER_UNCERTAIN_CAPTURE as u64,
        m.jun_midyear + 3_600_000,
        m.nov_dst_fall + 10_000,
    )
    .await
    .map_err(text)?;
    for key in [
        &state.converted_cart_trigger_key,
        &state.winback_trigger_key,
        &state.unsubscribed_trigger_key,
    ] {
        reconcile_mail_trigger_status(&mut tx, store, key, m.nov_dst_fall + 10_000)
            .await
            .map_err(text)?;
    }
    // Cleanup expired anniversary coupon at year-end.
    cleanup_expired_anniversary_coupons(&mut tx, store, m.dec_yearend / 1000, 10, m.dec_yearend)
        .await
        .map_err(text)?;
    tx.commit().await.map_err(text)?;

    // 3. Decoupled FTS/facet search indexing in SEARCH_EXT_SCHEMA.
    let ext = ExtensionConfig::with_schema(SEARCH_EXT_SCHEMA).map_err(text)?;
    let mut tx = db.begin().await.map_err(text)?;
    for p in scenario.products.iter().filter(|p| p.kind == ProductKind::Regular) {
        let cat = if p.tax_class == "taxable" { "sweets" } else { "pantry" };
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
                attributes: BTreeMap::from([("tax_class".to_owned(), BTreeSet::from([p.tax_class.clone()]))]),
                updated_at_ms: m.dec_yearend,
            },
            Dictionary::English,
            &ext,
        )
        .await
        .map_err(text)?;
    }

    // 4. SEO redirects (301 exact, 302 prefix, 410 safe-regex) + hit counts + editorial override.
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
            canonical_path: "/products/bp-maple-500".to_owned(),
            title_override: Some("Amber Maple Syrup — Boreal Pantry".to_owned()),
            description_override: Some("Small-batch Canadian amber maple syrup.".to_owned()),
            robots: Some(RobotsDirective {
                index: true,
                follow: true,
                noarchive: false,
                nosnippet: false,
            }),
            primary_category: Some("pantry".to_owned()),
            canonical_url_override: None,
            og_image_override: None,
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

    // 6. Consent-gated analytics events (outside DB tx).
    let mut analytics = effects.analytics.clone();
    let granted_event = AnalyticsEvent {
        event_id: format!("web-evt-granted-{ORDER_GUEST_EXACT}"),
        kind: AnalyticsEventKind::Purchase,
        occurred_at_ms: m.jan_open,
        path: "/checkout/complete".to_owned(),
        value_minor: Some(5424),
        currency: Some("CAD".to_owned()),
        items: vec![AnalyticsItem {
            item_id: "BP-TRUFFLE-12".to_owned(),
            quantity: 2,
            unit_price_minor: 2400,
        }],
    };
    let denied_event = AnalyticsEvent {
        event_id: format!("web-evt-denied-{ORDER_B2B_COUPON}"),
        kind: AnalyticsEventKind::PageView,
        occurred_at_ms: m.feb_leap_day,
        path: "/products/bp-maple-500".to_owned(),
        value_minor: None,
        currency: None,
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
        "SELECT EXISTS(SELECT 1 FROM baskrel_payments.events WHERE order_id = $1)",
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
    record(seen, "customer/pending_signup/order_exists".into(), json!(order_exists))?;
    record(seen, "customer/pending_signup/reservation_exists".into(), json!(res_exists))?;
    record(seen, "customer/pending_signup/payment_exists".into(), json!(pay_exists))?;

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
    record(seen, "customer/blocked/blocked".into(), json!(blocked.blocked))?;
    record(seen, "customer/blocked/was_blocked".into(), json!(was_blocked))?;
    record(seen, "customer/blocked/was_unblocked".into(), json!(was_unblocked))?;
    record(seen, "customer/blocked/revision".into(), json!(blocked.revision))?;
    record(seen, "customer/blocked/active_oauth_grants".into(), json!(active_grants))?;
    record(
        seen,
        "customer/blocked/active_company_memberships".into(),
        json!(active_memberships),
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
    let mail_snap = effects.mail.snapshot();
    let unsub_mail_key = format!("marketing:{}", state.unsubscribed_trigger_key);
    let unsub_delivered = mail_snap.delivered_idempotency_keys.contains(&unsub_mail_key);
    record(seen, "marketing/unsubscribed/trigger_status".into(), json!(unsub.status.as_str()))?;
    record(seen, "marketing/unsubscribed/delivered_by_transport".into(), json!(unsub_delivered))?;
    record(seen, "marketing/abandoned_cart/converted".into(), json!(conv.converted_order_id.is_some()))?;
    record(seen, "marketing/winback/status".into(), json!(wb.status.as_str()))?;
    record(seen, "marketing/anniversary/status".into(), json!(ann.status.as_str()))?;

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
    record(seen, "gift_cards/multi_card_redemption/count".into(), json!(gc_redeemed.len()))?;
    record(seen, "gift_cards/secret_audit_clean".into(), json!(secret_audit_clean))?;
    record(seen, "mail/outbox_statuses".into(), json!(outbox_statuses))?;
    let gc_audit_entries = list_delivery_audit(&mut tx, store, 100)
        .await
        .map_err(text)?;
    let redacted_sent = gc_audit_entries
        .iter()
        .filter(|e| e.event_key == "gift_card.claim_issued")
        .all(|e| e.subject_preview.is_none());
    record(seen, "gift_cards/audit_preview_redacted".into(), json!(redacted_sent))?;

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
    record(seen, "payments/uncertain_capture/reconciled".into(), json!(uncertain_resolved))?;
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
    record(seen, "orders/bundle/component_return_count".into(), json!(bundle_comp_count))?;
    record(seen, "orders/bundle/return_replayed_cleanly".into(), json!(bundle_comp_count == 2))?;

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
    record(
        seen,
        "orders/returns_credit/shipping_credit_minor".into(),
        json!(shipping_credit_minor),
    )?;
    record(seen, "orders/returns_credit/dispositions".into(), json!(dispositions))?;
    record(
        seen,
        "orders/returns_credit/net_captured_minor".into(),
        json!(returns_order.net_captured().minor),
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
    record(seen, "orders/totals_gross_minor".into(), json!(order_totals))?;

    // 6. Backorder obligation.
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
    record(seen, "search/facet_category_count".into(), json!(faceted.hits.len()))?;

    // 8. SEO redirects & editorial override.
    let r301 = baskrel_seo_postgres::resolve_redirect(&mut tx, store, "/old-maple")
        .await
        .map_err(text)?
        .ok_or("301 redirect missing")?;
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
    record(seen, "seo/redirects/301_status".into(), json!(r301.status.code()))?;
    record(seen, "seo/redirects/302_status".into(), json!(r302.status.code()))?;
    record(seen, "seo/redirects/410_status".into(), json!(r410.status.code()))?;
    record(seen, "seo/redirects/all_hits_recorded".into(), json!(redirect_hits_recorded))?;
    record(seen, "seo/editorial/title".into(), json!(merged_page.title))?;

    // 9. Scheduled CMS windows.
    let hero = load_page_block::<PageBlockContent>(&mut tx, store, &state.page_block_key, None)
        .await
        .map_err(text)?;
    let banners_mid = load_active::<ScheduledNoticeContent>(&mut tx, store, TemplateKind::Banner, m.jun_midyear)
        .await
        .map_err(text)?;
    let banners_after = load_active::<ScheduledNoticeContent>(&mut tx, store, TemplateKind::Banner, m.dec_yearend)
        .await
        .map_err(text)?;
    let popups_leap = load_active::<ScheduledNoticeContent>(&mut tx, store, TemplateKind::Popup, m.feb_leap_day)
        .await
        .map_err(text)?;
    record(seen, "cms/page_block_present".into(), json!(hero.is_some()))?;
    record(
        seen,
        "cms/banner_active_midyear".into(),
        json!(banners_mid.iter().any(|b| b.key == state.schedule_banner_key)),
    )?;
    record(
        seen,
        "cms/banner_active_after_end".into(),
        json!(banners_after.iter().any(|b| b.key == state.schedule_banner_key)),
    )?;
    record(
        seen,
        "cms/popup_active_leap_day".into(),
        json!(popups_leap.iter().any(|p| p.key == state.schedule_popup_key)),
    )?;
    tx.commit().await.map_err(text)?;

    // 10. Split XML sitemap index (2 shards).
    let sitemap_entries: Vec<SitemapEntry> = scenario
        .products
        .iter()
        .take(4)
        .map(|p| SitemapEntry {
            url: format!("https://{}/products/{}", scenario.merchant_domain, p.sku.to_ascii_lowercase()),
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
    record(seen, "seo/sitemap/shard_count".into(), json!(idx.shards.len()))?;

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
    let d1 = limiter.check_checkout(ip, Some("sess-1"), m.dec_yearend).map_err(text)?;
    let d2 = limiter.check_checkout(ip, Some("sess-1"), m.dec_yearend + 100).map_err(text)?;
    let d3 = limiter.check_checkout(ip, Some("sess-1"), m.dec_yearend + 200).map_err(text)?;
    let retry_after_ms = match d3 {
        RateDecision::Denied { retry_after_ms } => retry_after_ms,
        RateDecision::Allowed { .. } => 0,
    };
    let _ip_key = LimitKey::from_ip(ip, 24, 64).map_err(text)?;
    let mut standalone = baskrel_rate_limit::SlidingWindowLimiter::new(policy).map_err(text)?;
    let _ = standalone.check_and_record(&_ip_key, m.dec_yearend).map_err(text)?;
    let pruned = standalone.prune_expired(m.dec_yearend + 20_000).map_err(text)?;
    record(
        seen,
        "rate_limit/ipv6_blocked".into(),
        json!(matches!(d1, RateDecision::Allowed { .. }) && matches!(d2, RateDecision::Allowed { .. }) && matches!(d3, RateDecision::Denied { .. })),
    )?;
    record(seen, "rate_limit/retry_after_ms".into(), json!(retry_after_ms))?;
    record(seen, "rate_limit/pruned_buckets".into(), json!(pruned))?;

    // 12. Consent-gated analytics & catalog feed exports (CSV, XML, JSON:API).
    let analytics_events = effects.analytics.events();
    let granted_count = analytics_events
        .iter()
        .filter(|e| e.event_id == format!("web-evt-granted-{ORDER_GUEST_EXACT}"))
        .count();
    let denied_dropped = analytics_events
        .iter()
        .all(|e| e.event_id != format!("web-evt-denied-{ORDER_B2B_COUPON}"));
    record(seen, "analytics/granted_count".into(), json!(granted_count))?;
    record(seen, "analytics/denied_dropped".into(), json!(denied_dropped))?;

    let feed_items: Vec<FeedItem> = scenario
        .products
        .iter()
        .filter(|p| p.kind == ProductKind::Regular)
        .map(|p| FeedItem {
            id: p.sku.clone(),
            title: p.title_en.clone(),
            description: p.title_fr.clone(),
            url: format!("https://{}/products/{}", scenario.merchant_domain, p.sku.to_ascii_lowercase()),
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

/// Replay idempotent web commands, payment reconciliation, mail polls,
/// marketing lifecycle triggers, coupon cleanup, and form retries.
pub async fn replay(
    db: &mut PgConnection,
    pool: &PgPool,
    scenario: &Scenario,
    state: &WebState,
    effects: &Effects,
) -> Outcome<Vec<(String, Value)>> {
    let store = scenario.store_id;
    let m = scenario.milestones;
    let actor = owner_actor(scenario);
    let loc = scenario.location_id;
    let mut results = Vec::new();

    // 1. Replay accepted order & atomic bundle return & backorder obligation.
    let oats = find_sku(scenario, "BP-OATS-1KG")?;
    let truffle = find_sku(scenario, "BP-TRUFFLE-12")?;
    let bundle = find_sku(scenario, "BP-BOX-PANTRY")?;
    let tea = find_sku(scenario, "BP-TEA-100G")?;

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
            unit_product_line(1, truffle.unit_price_minor, truffle.variant_id, 2, truf_tax.as_treatment()),
            shipping_line(2, 950, truf_tax.as_treatment()),
        ],
        Promotion::None,
    )?;
    let guest_order = Order::new(guest_q, Stamp { actor, at_ms: m.jan_open }).map_err(text)?;
    let inserted = accept_order(&mut tx, ORDER_GUEST_EXACT, &guest_order)
        .await
        .map_err(text)?;
    results.push(("order.accept.guest".into(), json!({ "inserted": inserted })));

    let bundle_ret = return_bundle_line::<Cad, i64>(
        &mut tx,
        state.bundle_order_id,
        Cad,
        &format!("web-res-{}", state.bundle_order_id),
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
            (StockKey { location: loc, variant: oats.variant_id }, 1_030_053),
            (StockKey { location: loc, variant: truffle.variant_id }, 1_030_054),
        ],
    )
    .await
    .map_err(text)?;
    results.push(("order.return_bundle".into(), json!({ "replayed": bundle_ret.replayed })));

    let bo_receipt = record_obligation(
        &mut tx,
        &state.backorder_request_key,
        WEB_CHANNEL,
        Quantity::from_thousandths(units(5), StockKey { location: loc, variant: tea.variant_id }),
    )
    .await
    .map_err(text)?;
    results.push(("inventory.backorder.record".into(), json!({ "replayed": bo_receipt.replayed })));

    let ann_cleanup = cleanup_expired_anniversary_coupons(&mut tx, store, m.dec_yearend / 1000, 10, m.dec_yearend)
        .await
        .map_err(text)?;
    results.push((
        "marketing.anniversary_cleanup".into(),
        json!({ "deleted": ann_cleanup.deleted_coupon_ids.len() }),
    ));
    tx.commit().await.map_err(text)?;

    // 2. Payment status reconciliation outside DB tx (0 pending rows -> 0 charges).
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
    results.push((
        "payments.poll_pending".into(),
        json!({ "candidates": cands.len(), "approved": attempt_report.approved }),
    ));
    results.push((
        "payments.reconcile_auth_ops".into(),
        json!({ "approved": auth_report.approved, "errors": auth_report.errors }),
    ));

    // 3. Mail outbox worker poll outside DB tx (0 pending rows -> 0 deliveries).
    let ledger = PgConsentLedger::new(pool.clone());
    let retry_policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 1_000,
        max_delay_ms: 10_000,
        lease_duration_ms: 30_000,
    };
    let mail_report = process_outbox(db, || m.dec_yearend, 20, &retry_policy, &effects.mail, &ledger)
        .await
        .map_err(text)?;
    results.push((
        "mail.process_outbox".into(),
        json!({ "sent": mail_report.sent, "suppressed": mail_report.suppressed }),
    ));

    // 4. Form submission retry proves idempotency-key deduplication (no new outbox row).
    let inquiry = sample_contact_inquiry(scenario)?;
    let guard = HoneypotAndTimingGuard { min_elapsed_ms: 1_000 };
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
        &state.form_idempotency_key,
        &inquiry,
        &form_forwarding(scenario),
        m.jun_midyear,
    )
    .await
    .map_err(text)?;
    results.push(("forms.submit_retry".into(), json!({ "replayed": form_retry.replayed })));

    // 5. Verify form outbox item is terminally Sent (no duplicate mail row).
    let mut tx = db.begin().await.map_err(text)?;
    let form_outbox = load_outbox_item(&mut tx, store, form_retry.outbox_id)
        .await
        .map_err(text)?
        .ok_or("form outbox row missing")?;
    if form_outbox.status != OutboxStatus::Sent {
        return Err(format!("expected form outbox Sent, got {:?}", form_outbox.status));
    }
    tx.commit().await.map_err(text)?;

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
        assert!(a.order_ids.iter().all(|&id| (1_000_000..2_000_000).contains(&id)));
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

        let retries = replay(&mut db, &pool, &scenario, &state, &effects)
            .await
            .unwrap();
        let retry_map: BTreeMap<_, _> = retries.into_iter().collect();
        assert_eq!(retry_map["order.accept.guest"]["inserted"], false);
        assert_eq!(retry_map["order.return_bundle"]["replayed"], true);
        assert_eq!(retry_map["inventory.backorder.record"]["replayed"], true);
        assert_eq!(retry_map["forms.submit_retry"]["replayed"], true);
        assert!(
            mail_before.transport_attempts > mail_before.unique_deliveries,
            "form mail lost-ack retry must exercise deduplication"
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
        assert_eq!(before["customer/blocked/active_company_memberships"], 0);
        assert!(before["customer/blocked/revision"].as_u64().unwrap() >= 3);

        // Unsubscribe-before-dispatch suppressed marketing mail.
        assert_eq!(before["marketing/unsubscribed/trigger_status"], "suppressed");
        assert_eq!(before["marketing/unsubscribed/delivered_by_transport"], false);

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
        assert_eq!(before["gift_cards/audit_preview_redacted"], true);
        assert_eq!(before["gift_cards/multi_card_redemption/count"], 2);
        assert_eq!(before["marketing/anniversary/status"], "cleaned_up");
        assert_eq!(before["seo/redirects/all_hits_recorded"], true);
        assert_eq!(before["rate_limit/pruned_buckets"], 1);

        // Uncertain Moneris capture recovered cleanly without double-charge.
        assert_eq!(before["payments/uncertain_capture/reconciled"], true);
        assert_eq!(before["payments/uncertain_capture/gateway_captures"], 1);
        assert!(moneris_before.inquiries >= 1);

        // Shipping credit + Discard/Quarantine returns + atomic whole-bundle return.
        assert_eq!(before["orders/bundle/return_replayed_cleanly"], true);
        assert_eq!(before["orders/bundle/component_return_count"], 2);
        assert_eq!(before["orders/returns_credit/shipping_credit_minor"], 500);
        assert_eq!(before["orders/returns_credit/dispositions"], serde_json::json!(["discard", "quarantine", "restock"]));

        // Backorder obligation recorded and fulfilled FIFO on restock.
        assert_eq!(before["inventory/backorder/fulfilled_matches_requested"], true);
        assert_eq!(before["inventory/backorder/captured_matches_requested"], true);

        // Storefront ops: search, SEO redirects & split sitemap, CMS windows,
        // IPv6 rate limiter, consent-gated analytics, and catalog feeds.
        assert!(before["search/fts_hit_count"].as_u64().unwrap() >= 1);
        assert!(before["search/facet_category_count"].as_u64().unwrap() >= 1);
        assert_eq!(before["seo/redirects/301_status"], 301);
        assert_eq!(before["seo/redirects/302_status"], 302);
        assert_eq!(before["seo/redirects/410_status"], 410);
        assert_eq!(before["seo/sitemap/shard_count"], 2);
        assert_eq!(before["cms/banner_active_midyear"], true);
        assert_eq!(before["cms/banner_active_after_end"], false);
        assert_eq!(before["cms/popup_active_leap_day"], true);
        assert_eq!(before["rate_limit/ipv6_blocked"], true);
        assert!(before["rate_limit/retry_after_ms"].as_u64().unwrap() > 0);
        assert_eq!(before["analytics/granted_count"], 1);
        assert_eq!(before["analytics/denied_dropped"], true);
        assert_eq!(before["feeds/formats_generated"], serde_json::json!(["csv", "json_api", "xml"]));

        eprintln!(
            "web_workflow_composes_all_web_crates_and_replays_cleanly passed in {:.2?}",
            started.elapsed()
        );
    }
}
