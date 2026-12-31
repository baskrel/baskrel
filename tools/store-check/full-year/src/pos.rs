//! In-store POS multi-shift, DST/overnight sessions, split tenders, counter
//! shortfall, tender reclassification, gift receipts, returns, and Z-close
//! reconciliation workflow.
//!
//! Uses non-overlapping entity IDs in `POS_ID_BASE..4_000_000` so web
//! (`1_000_000..`), back-office (`2_000_000..`), and POS (`3_000_000..`) share
//! `scenario.location_id` without collisions.

use std::collections::BTreeMap;
use std::marker::PhantomData;

use baskrel_access::{
    Access, Actor, Authorized, Change, Denied, Profile, Request, Session, Verifier,
};
use baskrel_access_postgres::{Confirmation, Delivery, StoredPermission as _};
use baskrel_cart::{Kind as CartKind, Line as CartLine, Promotion, quote as quote_cart};
use baskrel_catalog::bundle::{AllowedChild, BundleDefinition, BundlePick, BundleSelection};
use baskrel_catalog_postgres::{
    PgBundleCatalog, ProductInput, ProductStatus, VariantInput, VariantStatus, upsert_bundle,
    upsert_product, upsert_variant,
};
use baskrel_companies::{
    Agreement, Approval, Buyer, Choice as PurchaseChoice, Company, Directory, Membership, Period,
    Permission as CompanyPermission, Standing,
};
use baskrel_coupons::tier::TierDiscountRule;
use baskrel_coupons::{Benefit, Context as CouponContext, Rule as CouponRule};
use baskrel_coupons_postgres::{
    PgCouponUsageStore, count_active_usage, load_rule_by_id, upsert_rule, upsert_tier_schedule,
};
use baskrel_evidence_postgres as evidence;
use baskrel_gift_cards_postgres::{
    Card as GiftCard, IssuanceItem, PgGiftCardAllocator, issue_batch,
};
use baskrel_inventory::ReturnDisposition;
use baskrel_inventory_postgres::{
    Key as StockKey, availability as stock_availability, load_opening, reserve as reserve_stock,
};
use baskrel_orders::{Order, Reason, Stamp};
use baskrel_orders_postgres::{LineMetadata, load as load_order};
use baskrel_pos::authority::{
    OperatorShift, PosCommand, PosCommandEffect, PosPermission, PosReturnDisposition,
};
use baskrel_pos::basket::{
    BarcodeLookup, BasketLine, BasketLineKind, CatalogLookupItem, CounterBasket, DiscountTarget,
    LineTextMetadata, ManualDiscountOverride, quote_basket,
};
use baskrel_pos::session::{CashMovement, CashMovementKind, PostCloseVariance, RegisterConfig};
use baskrel_pos::tender::{
    CashRoundingPolicy, TenderCatalog, TenderKind, TenderReclassification, TenderSpec,
    TenderSplitEntry,
};
use baskrel_pos_postgres::authority::{DurablePosCommand, DurablePosPermission};
use baskrel_pos_postgres::baskets::{
    list_parked_baskets, load_basket, park_basket, resume_basket, save_basket,
};
use baskrel_pos_postgres::checkout::{
    AbortPartialRequest, BundleStockLine, CapturedRefundId, CommitSaleRequest,
    CompletePartialRequest, CouponCommitSpec, PosReturnRequest, ReclassifyRequest, SaleState,
    ShortfallOverride, StockLine, abort_partial_sale, commit_sale, complete_partial_sale,
    reclassify_tender, return_pos_bundle_line, return_pos_line,
};
use baskrel_pos_postgres::reconcile::{
    ArchiveZCloseRequest, PrepareZCloseRequest, append_variance_evidence, archive_z_close,
    build_reconciliation, prepare_z_close,
};
use baskrel_pos_postgres::sessions::{
    CashMovementRequest, CloseSessionRequest, OpenSessionRequest, close_session, load_session,
    open_session, record_cash_movement, record_post_close_variance, record_shift_end,
    record_shift_start, register_device,
};
use baskrel_postgres::transaction as pg_transaction;
use baskrel_pricing::Tier as PriceTier;
use baskrel_receipts::{
    Amount as ReceiptAmount, Item as ReceiptItem, Snapshot as ReceiptSnapshot,
    Template as ReceiptTemplate, fragment as receipt_fragment, render as receipt_render,
};
use baskrel_reports::close::{
    DailyCompletionSummary, ReconciliationDataset, ReconciliationStatus, TenderBucketTotal,
};
use baskrel_tax::{Rate as TaxRate, RoundAt, Treatment};
use baskrel_values::{ExactAmount, Money, Quantity};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Connection as _, PgConnection, PgPool};

use crate::clock::{local_day_bounds_toronto, local_day_toronto, utc_ms};
use crate::effects::Effects;
use crate::replay::{ExpectedAccessAudit, StepRecorder};
use crate::scenario::Scenario;
use crate::{Cad, Outcome, Seen, cad, cad_bytes, record, text, units};

pub const POS_ID_BASE: i64 = 3_000_000;
const POS_CHANNEL: &str = "pos";
const WEB_CHANNEL: &str = "web";
const TORONTO_ZONE: &str = "America/Toronto";
const Z_CLOSE_REPORT: &str = "z-close";
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

// Dedicated POS catalog & variant IDs in `3_001_000..3_001_999`.
const POS_VAR_TRUFFLE: i64 = 3_001_001;
const POS_VAR_HONEY: i64 = 3_001_002;
const POS_VAR_CHILD_A: i64 = 3_001_003;
const POS_VAR_CHILD_B: i64 = 3_001_004;
const POS_VAR_COFFEE: i64 = 3_001_005;
const POS_VAR_TEA: i64 = 3_001_006;
const POS_VAR_SPARK: i64 = 3_001_007;
const POS_VAR_BUNDLE: i64 = 3_001_010;

const BARCODE_TRUFFLE: &str = "074100300101";
const BARCODE_HONEY: &str = "074100300102";

const PRICE_TRUFFLE: i64 = 2_400;
const PRICE_HONEY: i64 = 1_150;
const PRICE_CHILD_A: i64 = 695;
const PRICE_CHILD_B: i64 = 950;
const PRICE_COFFEE: i64 = 1_650;
const PRICE_TEA: i64 = 1_350;
const PRICE_SPARK: i64 = 1_200;
const PRICE_BUNDLE: i64 = 1_800;
const PRICE_CUSTOM_WRAP: i64 = 349;

// Promotions, company, sessions, shifts, baskets, orders, payments, variances.
const POS_COUPON_ID: u64 = 3_002_001;
const POS_COUPON_CODE: &str = "POS10";
const POS_TIER_SCHEDULE_ID: u64 = 3_002_010;
const POS_COMPANY_ID: u64 = 3_002_100;
const POS_AGREEMENT_ID: u64 = 3_002_101;
const POS_MEMBERSHIP_ID: u64 = 3_002_102;
const POS_APPROVAL_EVIDENCE_ID: u64 = 3_002_103;
const POS_GC_A_ISSUED: i64 = 2_000;
const POS_GC_B_ISSUED: i64 = 1_500;

const POS_PROFILE_CASHIER: u64 = 1;
const POS_PROFILE_MANAGER: u64 = 2;
const POS_PROFILE_TEMP_MANAGER: u64 = 3;

const SESSION_1: u64 = 3_010_001;
const SESSION_2: u64 = 3_010_002;
const SESSION_3: u64 = 3_010_003;
const SESSION_4: u64 = 3_010_004;

const SHIFT_1: u64 = 3_020_001;
const SHIFT_2: u64 = 3_020_002;
const SHIFT_3: u64 = 3_020_003;
const SHIFT_4: u64 = 3_020_004;

const MOVEMENT_SHIFT1_CASH_IN: u64 = 3_025_001;

const BASKET_1_PARKED: u64 = 3_030_001;
const BASKET_1_TIER: u64 = 3_030_002;
const BASKET_2_PARTIAL_OK: u64 = 3_030_003;
const BASKET_2_PARTIAL_ABORT: u64 = 3_030_004;
const BASKET_2_SHORTFALL: u64 = 3_030_005;
const BASKET_3_RETURNS: u64 = 3_030_006;
const BASKET_4_OVERRIDE: u64 = 3_030_007;

const ORDER_1_MAIN: i64 = 3_040_001;
const ORDER_1_TIER: i64 = 3_040_002;
const ORDER_2_PARTIAL_OK: i64 = 3_040_003;
const ORDER_2_PARTIAL_ABORT: i64 = 3_040_004;
const ORDER_2_SHORTFALL: i64 = 3_040_005;
const ORDER_3_RETURNS: i64 = 3_040_006;
const ORDER_4_OVERRIDE: i64 = 3_040_007;

const PAY_1_GC_B: u64 = 3_050_001;
const PAY_1_GC_A: u64 = 3_050_002;
const PAY_1_CARD: u64 = 3_050_003;
const PAY_1_CASH: u64 = 3_050_004;
const PAY_1_TIER_CARD: u64 = 3_050_005;
const PAY_2_OK_GC_A: u64 = 3_050_006;
const PAY_2_OK_CARD: u64 = 3_050_007;
const PAY_2_ABORT_CASH: u64 = 3_050_008;
const PAY_2_ABORT_REFUND: u64 = 3_050_009;
const PAY_2_SHORTFALL_CASH: u64 = 3_050_010;
const PAY_3_CARD: u64 = 3_050_011;
const PAY_3_REFUND_SINGLE: u64 = 3_050_012;
const PAY_3_REFUND_BUNDLE: u64 = 3_050_013;
const PAY_4_CARD: u64 = 3_050_014;

const RECLASS_2_ID: u64 = 3_060_001;
const RECLASS_2_GC_ATTEMPT_ID: u64 = 3_060_002;
const VARIANCE_2_ID: u64 = 3_070_001;
const VARIANCE_2_DELTA_MINOR: i64 = -50;

const CMD_ACCESS_RECLASS_2: u64 = 3_080_001;
const CMD_ACCESS_RECLASS_DENIED: u64 = 3_080_002;
const CMD_ACCESS_ABORT_2: u64 = 3_080_003;
const CMD_ACCESS_VARIANCE_2: u64 = 3_080_004;
const CMD_ACCESS_RETURN_SINGLE_3: u64 = 3_080_005;
const CMD_ACCESS_RETURN_BUNDLE_3: u64 = 3_080_006;
const CMD_ACCESS_OVERRIDE_4: u64 = 3_080_007;

const FORBIDDEN_GIFT_RECEIPT_TOKENS: &[&str] =
    &["11.50", "CAD", "Subtotal", "Total", "Cash</span>", "$"];

/// Deterministic verifier matching exact minted challenge keys (zero passwords).
#[derive(Clone, Copy)]
struct ReplayVerifier;

impl Verifier for ReplayVerifier {
    type Proof = (u128, u64);

    fn verify(&self, challenge: baskrel_access::Challenge, proof: &(u128, u64)) -> bool {
        challenge.key() == *proof
    }
}

/// Static barcode lookup table for POS counter scanning.
struct StaticBarcodes {
    items: BTreeMap<String, CatalogLookupItem>,
}

impl BarcodeLookup for StaticBarcodes {
    fn lookup(
        &self,
        store: u64,
        code: &str,
    ) -> Result<Option<CatalogLookupItem>, baskrel_pos::Error> {
        Ok(self.items.get(code).filter(|i| i.store == store).cloned())
    }
}

/// Deterministic identifiers, evidence keys, fingerprints, reconciliation
/// statuses, and gift-receipt digest produced by the POS workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PosState {
    pub register_id: u64,
    pub location_id: i64,
    pub session_ids: Vec<u64>,
    pub shift_ids: Vec<u64>,
    pub parked_basket_id: u64,
    pub order_ids: Vec<i64>,
    pub shortfall_variant_id: i64,
    pub web_hold_request_key: String,
    pub z_close_report: String,
    pub z_close_days: Vec<String>,
    pub z_close_evidence_keys: Vec<(u64, String)>,
    pub z_close_fingerprints: BTreeMap<u64, [u8; 32]>,
    pub variance_keys: Vec<(u64, u64)>,
    pub reconciliation_statuses: BTreeMap<String, String>,
    pub shift2_reconcile_before_variance: Option<String>,
    pub gift_receipt_sha256: Option<[u8; 32]>,
}

struct GiftCards {
    a: GiftCard,
    b: GiftCard,
}

struct AuthSessions {
    admin: Session,
    cashier: Session,
    manager: Session,
    temp_manager: Session,
}

struct Shift1Result {
    parked_reserved: i64,
    parked_coupon_used: u64,
    tier_sale_written: bool,
    fingerprint: [u8; 32],
    recon_status: String,
}

struct Shift2Result {
    overdue: bool,
    partial_ok_state: String,
    partial_abort_state: String,
    web_reserved: i64,
    web_available: i64,
    reclass_gc_rejected: bool,
    cashier_reclass_denied: bool,
    gift_receipt_hides_prices: bool,
    gift_receipt_sha256: [u8; 32],
    z_close_duplicate_rejected: bool,
    variance_evidence_verified: bool,
    z_close_unchanged_after_variance: bool,
    reconcile_before: String,
    reconcile_after: String,
    fingerprint: [u8; 32],
}

struct Shift3Result {
    overdue: bool,
    fingerprint: [u8; 32],
    recon_status: String,
}

struct Shift4Result {
    overdue: bool,
    fingerprint: [u8; 32],
    recon_status: String,
}

struct ShiftInputs<'a> {
    scenario: &'a Scenario,
    cfg: &'a RegisterConfig,
    catalog: &'a TenderCatalog,
    rates: &'a [TaxRate; 1],
    barcodes: &'a StaticBarcodes,
    cards: &'a GiftCards,
    auth: &'a AuthSessions,
    stock_expiry_ms: i64,
}

#[derive(Debug)]
struct TxErr(String);

impl From<sqlx::Error> for TxErr {
    fn from(err: sqlx::Error) -> Self {
        Self(text(err))
    }
}

impl From<String> for TxErr {
    fn from(err: String) -> Self {
        Self(err)
    }
}

async fn transaction<T>(
    db: &mut PgConnection,
    work: impl AsyncFnOnce(&mut sqlx::Transaction<'_, sqlx::Postgres>) -> Result<T, TxErr>,
) -> Outcome<T> {
    pg_transaction(db, work).await.map_err(|e| e.0)
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn register_id_for(scenario: &Scenario) -> u64 {
    (POS_ID_BASE + scenario.register_id) as u64
}

fn owner_actor(scenario: &Scenario) -> u64 {
    scenario.staff[0].actor_id as u64
}

fn cashier_actor(scenario: &Scenario) -> u64 {
    scenario.staff[1].actor_id as u64
}

fn manager_actor(scenario: &Scenario) -> u64 {
    scenario.staff.get(3).unwrap_or(&scenario.staff[0]).actor_id as u64
}

fn register_config(scenario: &Scenario) -> RegisterConfig {
    RegisterConfig {
        store: scenario.store_id,
        register_id: register_id_for(scenario),
        location_id: scenario.location_id,
        code: format!("bp-reg-{}", scenario.register_id),
        label: "Main Counter".to_owned(),
        currency: cad_bytes(),
    }
}

/// Deterministic lease expiry anchored far past `next_year_open` so idempotent
/// replays match `existing.lease.expires_ms` without reading `clock_timestamp()`.
fn stock_expiry_ms(scenario: &Scenario) -> i64 {
    scenario.milestones.next_year_open + 20 * 365 * DAY_MS
}

fn web_hold_key() -> String {
    format!("pos-web-hold-{POS_VAR_HONEY}")
}

fn gc_seed_paid_ref(store: u64) -> String {
    format!("pos-gc-seed-{store}")
}

fn gift_cards_for(store: u64) -> GiftCards {
    let secret_a = format!("bp-pos-gc-a-{store}");
    let secret_b = format!("bp-pos-gc-b-{store}");
    GiftCards {
        a: GiftCard {
            store: store as i64,
            digest: sha256_bytes(secret_a.as_bytes()),
            currency: cad_bytes(),
        },
        b: GiftCard {
            store: store as i64,
            digest: sha256_bytes(secret_b.as_bytes()),
            currency: cad_bytes(),
        },
    }
}

fn on_hst_rates(scenario: &Scenario) -> Outcome<[TaxRate; 1]> {
    let on = scenario
        .provinces
        .iter()
        .find(|p| p.code == "ON")
        .ok_or_else(|| "missing ON province in scenario".to_owned())?;
    let hst = on
        .rates
        .first()
        .ok_or_else(|| "missing ON HST rate in scenario".to_owned())?;
    Ok([TaxRate {
        revision_id: hst.revision_id,
        #[cfg(baskrel_rate_code)]
        code: None,
        ppm: hst.ppm,
        compound: hst.compound,
    }])
}

fn treatment_for<'a>(
    tax_class: &str,
    rates: &'a [TaxRate; 1],
) -> Result<Treatment<'a>, baskrel_pos::Error> {
    match tax_class {
        "taxable" => Ok(Treatment::Taxable(rates)),
        "zero_rated" | "non_taxable" | "exempt" => Ok(Treatment::Exempt),
        _ => Err(baskrel_pos::Error::Invalid),
    }
}

fn tender_catalog() -> Outcome<TenderCatalog> {
    TenderCatalog::new(vec![
        TenderSpec {
            code: "cash".to_owned(),
            kind: TenderKind::Cash,
            label: "Cash".to_owned(),
            accepts_change: true,
            cash_rounding_eligible: true,
            reclassifiable: true,
            refund_priority: 10,
            enabled: true,
        },
        TenderSpec {
            code: "card".to_owned(),
            kind: TenderKind::ExternalTerminal,
            label: "External Card".to_owned(),
            accepts_change: false,
            cash_rounding_eligible: false,
            reclassifiable: true,
            refund_priority: 20,
            enabled: true,
        },
        TenderSpec {
            code: "gift_card".to_owned(),
            kind: TenderKind::GiftCard,
            label: "Gift Card".to_owned(),
            accepts_change: false,
            cash_rounding_eligible: false,
            reclassifiable: false,
            refund_priority: 30,
            enabled: true,
        },
    ])
    .map_err(text)
}

fn barcode_catalog(store: u64) -> StaticBarcodes {
    let mut items = BTreeMap::new();
    items.insert(
        BARCODE_TRUFFLE.to_owned(),
        CatalogLookupItem {
            store,
            product_id: POS_VAR_TRUFFLE as u64,
            variant_id: POS_VAR_TRUFFLE as u64,
            sku: "BP-POS-TRUFFLE-12".to_owned(),
            label: "Hazelnut Cocoa Truffles 12-Pack".to_owned(),
            description: "Hazelnut Cocoa Truffles 12-Pack".to_owned(),
            unit_price_minor: PRICE_TRUFFLE,
            tax_class: "taxable".to_owned(),
            categories: vec![10],
            on_sale: false,
            eligible: true,
            unit_id: 1,
        },
    );
    items.insert(
        BARCODE_HONEY.to_owned(),
        CatalogLookupItem {
            store,
            product_id: POS_VAR_HONEY as u64,
            variant_id: POS_VAR_HONEY as u64,
            sku: "BP-POS-HONEY-375".to_owned(),
            label: "Wildflower Clover Honey 375 g".to_owned(),
            description: "Wildflower Clover Honey 375 g".to_owned(),
            unit_price_minor: PRICE_HONEY,
            tax_class: "zero_rated".to_owned(),
            categories: vec![10],
            on_sale: false,
            eligible: true,
            unit_id: 1,
        },
    );
    StaticBarcodes { items }
}

fn lookup_basket_line(
    barcodes: &StaticBarcodes,
    store: u64,
    code: &str,
    line_id: u64,
    quantity_units: u32,
) -> Outcome<BasketLine> {
    let item = barcodes
        .lookup(store, code)
        .map_err(text)?
        .ok_or_else(|| format!("barcode {code} not found"))?;
    Ok(BasketLine {
        line_id,
        description: item.description,
        quantity_units,
        kind: BasketLineKind::Catalog {
            product_id: item.product_id,
            variant_id: item.variant_id,
            sku: item.sku,
            label: item.label,
            unit_price_minor: item.unit_price_minor,
            tax_class: item.tax_class,
            categories: item.categories,
            on_sale: item.on_sale,
            eligible: item.eligible,
            unit_id: item.unit_id,
        },
    })
}

fn simple_catalog_line(
    line_id: u64,
    variant_id: i64,
    sku: &str,
    label: &str,
    unit_price_minor: i64,
    tax_class: &str,
    quantity_units: u32,
) -> BasketLine {
    BasketLine {
        line_id,
        description: label.to_owned(),
        quantity_units,
        kind: BasketLineKind::Catalog {
            product_id: variant_id as u64,
            variant_id: variant_id as u64,
            sku: sku.to_owned(),
            label: label.to_owned(),
            unit_price_minor,
            tax_class: tax_class.to_owned(),
            categories: vec![10],
            on_sale: false,
            eligible: true,
            unit_id: 1,
        },
    }
}

fn metadata_from_quote(meta: &[LineTextMetadata]) -> Vec<LineMetadata> {
    meta.iter()
        .map(|m| LineMetadata {
            line_id: m.line_id,
            description: m.description.clone(),
            sku: Some(m.sku.clone()),
            label: Some(m.label.clone()),
        })
        .collect()
}

fn stock_key(location_id: i64, variant_id: i64) -> StockKey {
    StockKey {
        location: location_id,
        variant: variant_id,
    }
}

fn temp_manager_actor(scenario: &Scenario) -> u64 {
    scenario.staff[3].actor_id as u64
}

async fn render_gift_receipt_from_db(
    db: &mut PgConnection,
    scenario: &Scenario,
) -> Outcome<(String, String, [u8; 32])> {
    let store = scenario.store_id;
    let (created_at_ms, order_gross_minor, register_id, opened_by): (i64, i64, i64, i64) =
        sqlx::query_as(
            "SELECT s.created_at_ms, s.order_gross_minor, s.register_id, sess.opened_by
             FROM baskrel_pos.sales s
             JOIN baskrel_pos.sessions sess
               ON sess.store_id = s.store_id AND sess.session_id = s.opened_session_id
             WHERE s.store_id = $1 AND s.order_id = $2",
        )
        .bind(store as i64)
        .bind(ORDER_2_SHORTFALL)
        .fetch_one(&mut *db)
        .await
        .map_err(text)?;
    let (tender_code, applied_minor): (String, i64) = sqlx::query_as(
        "SELECT tender_code, applied_minor
         FROM baskrel_pos.sale_tenders
         WHERE store_id = $1 AND order_id = $2 AND direction = 'capture'
         ORDER BY payment_id ASC
         LIMIT 1",
    )
    .bind(store as i64)
    .bind(ORDER_2_SHORTFALL)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    let mut tx = db.begin().await.map_err(text)?;
    let stored_order = load_order::<Cad, i64>(&mut tx, ORDER_2_SHORTFALL, Cad)
        .await
        .map_err(text)?;
    let line_meta = baskrel_orders_postgres::load_line_metadata(&mut tx, ORDER_2_SHORTFALL, 0)
        .await
        .map_err(text)?;
    tx.commit().await.map_err(text)?;

    let cashier_name = scenario
        .staff
        .iter()
        .find(|s| s.actor_id == opened_by)
        .map_or_else(|| scenario.staff[1].name.clone(), |s| s.name.clone());
    let items: Vec<ReceiptItem> = stored_order
        .original()
        .lines
        .iter()
        .map(|line| {
            let label = line_meta
                .iter()
                .find(|m| m.line_id == line.id)
                .map_or_else(|| format!("Line {}", line.id), |m| m.description.clone());
            let qty_str = match line.kind {
                CartKind::Product { quantity, .. } | CartKind::Custom { quantity, .. } => {
                    (quantity.thousandths / 1000).to_string()
                }
                _ => "1".to_owned(),
            };
            let unit_price = match line.kind {
                CartKind::Product { unit_price, .. } | CartKind::Custom { unit_price, .. } => {
                    unit_price.price.minor
                }
                CartKind::Shipping(m) | CartKind::Fee(m) => m.minor,
            };
            ReceiptItem {
                label,
                quantity: qty_str,
                unit_price,
                unit_suffix: String::new(),
                amount: line.assessment.gross.minor,
                regular_amount: None,
            }
        })
        .collect();
    let subtotal = stored_order.original().totals.net.minor;
    let template = ReceiptTemplate {
        header: format!("Gift Receipt — {}", scenario.merchant_name),
        footer: "Exchange within 30 days with this gift receipt.".to_owned(),
        subtotal_label: "Subtotal".to_owned(),
        total_label: "Total".to_owned(),
        cashier_label: "Cashier".to_owned(),
        register_label: "Register".to_owned(),
        reference_label: "Reference".to_owned(),
        datetime_label: "Date".to_owned(),
        client_label: "Client".to_owned(),
        show_client: false,
        show_logo: false,
        show_cashier: true,
        show_register: true,
        show_comparison: false,
        paper_mm: 80,
        font_px: 12,
        hide_prices: true,
    };
    let snapshot = ReceiptSnapshot {
        merchant: scenario.merchant_name.clone(),
        notice: String::new(),
        copy_label: "COPY".to_owned(),
        reference: format!("BP-POS-{ORDER_2_SHORTFALL}"),
        datetime: local_day_toronto(created_at_ms),
        register: format!("Main Counter #{register_id}"),
        cashier: cashier_name,
        client: String::new(),
        logo: None,
        currency: "CAD".to_owned(),
        decimal: '.',
        currency_prefix: true,
        items,
        subtotal,
        adjustments: Vec::new(),
        total: order_gross_minor,
        tenders: vec![ReceiptAmount {
            label: tender_code,
            amount: applied_minor,
        }],
        change: None,
    };
    let frag = receipt_fragment(&snapshot, &template, false).map_err(text)?;
    let html = receipt_render(&snapshot, &template, false).map_err(text)?;
    let digest = sha256_bytes(html.as_bytes());
    Ok((frag, html, digest))
}

fn gift_receipt_hides_prices(fragment: &str) -> bool {
    fragment.contains("wr-gift")
        && fragment.contains("Wildflower Clover Honey 375 g")
        && fragment.contains(&format!("BP-POS-{ORDER_2_SHORTFALL}"))
        && FORBIDDEN_GIFT_RECEIPT_TOKENS
            .iter()
            .all(|token| !fragment.contains(token))
}

fn z_close_days() -> Vec<String> {
    vec![
        "2024-02-29".to_owned(),
        "2024-03-10".to_owned(),
        "2024-11-03".to_owned(),
        "2025-01-01".to_owned(),
    ]
}

fn z_close_doc(session_id: u64, day: &str) -> Vec<u8> {
    format!("BOREAL PANTRY Z-CLOSE session={session_id} day={day}").into_bytes()
}

fn variance_doc(session_id: u64, variance_id: u64, delta_minor: i64) -> Vec<u8> {
    format!(
        "BOREAL PANTRY POST-CLOSE VARIANCE session={session_id} variance={variance_id} delta={delta_minor}"
    )
    .into_bytes()
}

fn status_name(status: ReconciliationStatus) -> &'static str {
    match status {
        ReconciliationStatus::Balanced => "balanced",
        ReconciliationStatus::Discrepancy => "discrepancy",
    }
}

/// Reconstruct deterministic POS identifiers and keys from `Scenario` without any sidecar file.
pub fn state_for(scenario: &Scenario) -> PosState {
    let session_ids = vec![SESSION_1, SESSION_2, SESSION_3, SESSION_4];
    let z_close_evidence_keys = session_ids
        .iter()
        .map(|&sid| (sid, Z_CLOSE_REPORT.to_owned()))
        .collect();
    PosState {
        register_id: register_id_for(scenario),
        location_id: scenario.location_id,
        session_ids,
        shift_ids: vec![SHIFT_1, SHIFT_2, SHIFT_3, SHIFT_4],
        parked_basket_id: BASKET_1_PARKED,
        order_ids: vec![
            ORDER_1_MAIN,
            ORDER_1_TIER,
            ORDER_2_PARTIAL_OK,
            ORDER_2_PARTIAL_ABORT,
            ORDER_2_SHORTFALL,
            ORDER_3_RETURNS,
            ORDER_4_OVERRIDE,
        ],
        shortfall_variant_id: POS_VAR_HONEY,
        web_hold_request_key: web_hold_key(),
        z_close_report: Z_CLOSE_REPORT.to_owned(),
        z_close_days: z_close_days(),
        z_close_evidence_keys,
        z_close_fingerprints: BTreeMap::new(),
        variance_keys: vec![(SESSION_2, VARIANCE_2_ID)],
        reconciliation_statuses: BTreeMap::new(),
        shift2_reconcile_before_variance: None,
        gift_receipt_sha256: None,
    }
}

fn map_access_err(
    err: impl std::fmt::Debug,
    detail: &mut Option<String>,
) -> baskrel_access_postgres::Error {
    *detail = Some(format!("{err:?}"));
    baskrel_access_postgres::Error::Invalid
}

fn to_cad_rule(rule: &CouponRule<[u8; 3]>) -> CouponRule<Cad> {
    let money = |m: Money<[u8; 3]>| Money::from_minor(m.minor, Cad);
    let benefit = match rule.benefit {
        Benefit::Percent(bps) => Benefit::Percent(bps),
        Benefit::FixedCart(m) => Benefit::FixedCart(money(m)),
        Benefit::FixedProduct(m) => Benefit::FixedProduct(money(m)),
        Benefit::StoreCredit => Benefit::StoreCredit,
    };
    CouponRule {
        id: rule.id,
        currency: Cad,
        benefit,
        minimum: rule.minimum.map(money),
        maximum: rule.maximum.map(money),
        cap: rule.cap.map(money),
        usage_limit: rule.usage_limit,
        per_customer_limit: rule.per_customer_limit,
        item_limit: rule.item_limit,
        expires_at: rule.expires_at,
        individual_use: rule.individual_use,
        exclude_sale_items: rule.exclude_sale_items,
        recipient_required: rule.recipient_required,
        first_order_only: rule.first_order_only,
        allowed_roles: rule.allowed_roles.clone(),
        excluded_roles: rule.excluded_roles.clone(),
        products: rule.products.clone(),
        excluded_products: rule.excluded_products.clone(),
        categories: rule.categories.clone(),
        excluded_categories: rule.excluded_categories.clone(),
    }
}

async fn seed_catalog_and_inventory(db: &mut PgConnection, scenario: &Scenario) -> Outcome<()> {
    let store = scenario.store_id;
    let loc = scenario.location_id;
    let actor = owner_actor(scenario);
    let now_ms = scenario.milestones.jan_open;
    let items: &[(i64, &str, &str, i64, &str, i64)] = &[
        (
            POS_VAR_TRUFFLE,
            "BP-POS-TRUFFLE-12",
            "Hazelnut Cocoa Truffles 12-Pack",
            PRICE_TRUFFLE,
            "taxable",
            20,
        ),
        (
            POS_VAR_HONEY,
            "BP-POS-HONEY-375",
            "Wildflower Clover Honey 375 g",
            PRICE_HONEY,
            "zero_rated",
            1,
        ),
        (
            POS_VAR_CHILD_A,
            "BP-POS-OATS-1KG",
            "Steel-Cut Pantry Oats 1 kg",
            PRICE_CHILD_A,
            "zero_rated",
            20,
        ),
        (
            POS_VAR_CHILD_B,
            "BP-POS-CARAMEL-250",
            "Sea Salt Caramel Spread 250 mL",
            PRICE_CHILD_B,
            "taxable",
            20,
        ),
        (
            POS_VAR_COFFEE,
            "BP-POS-COFFEE-340",
            "Northern Roast Coffee 340 g",
            PRICE_COFFEE,
            "zero_rated",
            10,
        ),
        (
            POS_VAR_TEA,
            "BP-POS-TEA-100G",
            "Roasted Barley Herbal Tea 100 g",
            PRICE_TEA,
            "zero_rated",
            10,
        ),
        (
            POS_VAR_SPARK,
            "BP-POS-SPARK-4PK",
            "Spruce Tip Sparkling Water 4-Pack",
            PRICE_SPARK,
            "zero_rated",
            10,
        ),
        (
            POS_VAR_BUNDLE,
            "BP-POS-BOX-PANTRY",
            "Build-Your-Own Pantry Box",
            PRICE_BUNDLE,
            "taxable",
            0,
        ),
    ];

    transaction(db, async |tx| {
        let mut openings = Vec::new();
        for &(id, sku, title, price, tax_class, qty) in items {
            upsert_product(
                tx,
                store,
                &ProductInput {
                    product_id: id,
                    slug: sku.to_ascii_lowercase(),
                    title: title.to_owned(),
                    description: String::new(),
                    short_description: String::new(),
                    purchase_note: String::new(),
                    status: ProductStatus::Published,
                    tax_class: tax_class.to_owned(),
                },
                None,
                actor,
                now_ms,
            )
            .await
            .map_err(text)?;
            upsert_variant(
                tx,
                store,
                &VariantInput {
                    variant_id: id,
                    product_id: id,
                    sku: sku.to_owned(),
                    description: String::new(),
                    currency: cad_bytes(),
                    regular_price_minor: price,
                    sale_price_minor: None,
                    shipping_class: "ambient".to_owned(),
                    selling_unit: "each".to_owned(),
                    step_thousandths: 1_000,
                    pieces_per_unit: 1,
                    min_thousandths: 1_000,
                    max_thousandths: None,
                    status: VariantStatus::Active,
                },
                None,
                actor,
                now_ms,
            )
            .await
            .map_err(text)?;
            if qty > 0 {
                openings.push(Quantity::from_thousandths(units(qty), stock_key(loc, id)));
            }
        }
        upsert_bundle(
            tx,
            store,
            &BundleDefinition {
                parent_variant_id: POS_VAR_BUNDLE,
                min_slots: 2,
                max_slots: 2,
                fixed_price: Money::from_minor(PRICE_BUNDLE, cad_bytes()),
                tax_class: "taxable".to_owned(),
                allowed_children: vec![
                    AllowedChild {
                        variant_id: POS_VAR_CHILD_A,
                        location_id: loc,
                        unit_quantity_thousandths: 1_000,
                        max_per_bundle: 2,
                    },
                    AllowedChild {
                        variant_id: POS_VAR_CHILD_B,
                        location_id: loc,
                        unit_quantity_thousandths: 1_000,
                        max_per_bundle: 2,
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
        load_opening(tx, &openings).await.map_err(text)?;
        Ok::<_, TxErr>(())
    })
    .await
    .map_err(text)
}

async fn seed_promotions_and_gift_cards(db: &mut PgConnection, scenario: &Scenario) -> Outcome<()> {
    let store = scenario.store_id;
    let actor = owner_actor(scenario);
    let now_ms = scenario.milestones.jan_open;
    let cards = gift_cards_for(store);

    let mut coupon = CouponRule::new(POS_COUPON_ID, cad_bytes(), Benefit::Percent(1_000));
    coupon.usage_limit = Some(5);

    let tier = TierDiscountRule {
        id: POS_TIER_SCHEDULE_ID,
        revision: 1,
        company_id: POS_COMPANY_ID,
        currency: cad_bytes(),
        priority: 10,
        tiers: vec![PriceTier::new(0, 1_500)],
        exclude_sale_items: false,
    };

    transaction(db, async |tx| {
        upsert_rule(
            tx,
            store,
            POS_COUPON_CODE,
            &coupon,
            true,
            None,
            actor,
            now_ms,
        )
        .await
        .map_err(text)?;
        upsert_tier_schedule(tx, store, &tier, true, None, actor, now_ms)
            .await
            .map_err(text)?;
        issue_batch(
            tx,
            &gc_seed_paid_ref(store),
            &[
                IssuanceItem {
                    card: cards.a,
                    cents: POS_GC_A_ISSUED,
                    expires_at: None,
                    recipient_claim_ref: None,
                },
                IssuanceItem {
                    card: cards.b,
                    cents: POS_GC_B_ISSUED,
                    expires_at: None,
                    recipient_claim_ref: None,
                },
            ],
        )
        .await
        .map_err(text)?;
        Ok::<_, TxErr>(())
    })
    .await
    .map_err(text)
}

async fn seed_register_and_access(
    db: &mut PgConnection,
    scenario: &Scenario,
    cfg: &RegisterConfig,
) -> Outcome<AuthSessions> {
    let store = scenario.store_id;
    let owner_id = owner_actor(scenario);
    let cashier_id = cashier_actor(scenario);
    let manager_id = manager_actor(scenario);
    let temp_mgr_id = temp_manager_actor(scenario);
    let t0 = scenario.milestones.jan_open;
    let session_expiry = scenario.milestones.next_year_open + 30 * DAY_MS;

    transaction(db, async |tx| {
        register_device(tx, cfg).await.map_err(text)?;
        Ok::<_, TxErr>(())
    })
    .await
    .map_err(text)?;

    let cashier_grants = [
        DurablePosPermission(PosPermission::OpenSession),
        DurablePosPermission(PosPermission::CloseSession),
        DurablePosPermission(PosPermission::ParkBasket),
        DurablePosPermission(PosPermission::LookupItem),
        DurablePosPermission(PosPermission::Checkout),
        DurablePosPermission(PosPermission::ApplyCashierCoupon),
        DurablePosPermission(PosPermission::RecordCashMovement),
    ];
    let manager_grants = [
        DurablePosPermission(PosPermission::ManualDiscountOverride),
        DurablePosPermission(PosPermission::TenderReclassify),
        DurablePosPermission(PosPermission::ProcessReturn),
        DurablePosPermission(PosPermission::RecordPostCloseVariance),
    ];
    let temp_manager_grants = [DurablePosPermission(PosPermission::ManualDiscountOverride)];
    let admin_grants: Vec<_> = cashier_grants.into_iter().chain(manager_grants).collect();

    baskrel_access_postgres::bootstrap(
        db,
        Access::<DurablePosCommand, ReplayVerifier>::bootstrap(
            store,
            owner_id,
            admin_grants,
            store as u128,
            ReplayVerifier,
        ),
    )
    .await
    .map_err(text)?;

    let admin = Actor {
        store,
        client: 1,
        person: owner_id,
        profile: Profile::Admin,
    };
    let cashier = Actor {
        store,
        client: 2,
        person: cashier_id,
        profile: Profile::Staff(POS_PROFILE_CASHIER),
    };
    let manager = Actor {
        store,
        client: 3,
        person: manager_id,
        profile: Profile::Staff(POS_PROFILE_MANAGER),
    };
    let temp_manager = Actor {
        store,
        client: 4,
        person: temp_mgr_id,
        profile: Profile::Staff(POS_PROFILE_TEMP_MANAGER),
    };

    baskrel_access_postgres::run(
        db,
        store,
        ReplayVerifier,
        async |_, access: &mut Access<DurablePosCommand, ReplayVerifier>| {
            let admin_sess = access.sign_in(admin, t0, session_expiry)?;
            let changes = [
                Change::Create(POS_PROFILE_CASHIER, cashier_grants.into_iter().collect()),
                Change::Create(POS_PROFILE_MANAGER, manager_grants.into_iter().collect()),
                Change::Create(
                    POS_PROFILE_TEMP_MANAGER,
                    temp_manager_grants.into_iter().collect(),
                ),
                Change::Assign(cashier_id, Profile::Staff(POS_PROFILE_CASHIER)),
                Change::Assign(manager_id, Profile::Staff(POS_PROFILE_MANAGER)),
                Change::Assign(temp_mgr_id, Profile::Staff(POS_PROFILE_TEMP_MANAGER)),
            ];
            for (idx, change) in changes.into_iter().enumerate() {
                let tick = t0 + (idx as i64 + 1) * 10;
                let req = Request::Manage(change);
                let ch = access.propose(admin_sess, tick, tick + 60_000, req.clone())?;
                access.confirm(admin_sess, tick + 1, ch, &ch.key(), req)?;
            }
            let cashier_sess = access.sign_in(cashier, t0 + 100, session_expiry)?;
            let manager_sess = access.sign_in(manager, t0 + 101, session_expiry)?;
            let temp_mgr_sess = access.sign_in(temp_manager, t0 + 102, session_expiry)?;
            Ok(AuthSessions {
                admin: admin_sess,
                cashier: cashier_sess,
                manager: manager_sess,
                temp_manager: temp_mgr_sess,
            })
        },
    )
    .await
    .map_err(text)
}

async fn run_confirmed_pos_op(
    db: &mut PgConnection,
    store: u64,
    session: Session,
    op: DurablePosCommand,
    now_ms: i64,
    label: &str,
    effect: impl AsyncFnOnce(
        &mut sqlx::Transaction<'_, sqlx::Postgres>,
        Authorized<DurablePosCommand>,
        &mut Option<String>,
    ) -> Result<(), baskrel_access_postgres::Error>,
) -> Outcome<Delivery> {
    let challenge = baskrel_access_postgres::run(
        db,
        store,
        ReplayVerifier,
        async |_, access: &mut Access<DurablePosCommand, ReplayVerifier>| {
            let live = access.resume(session.actor(), session.key())?;
            Ok(access.propose(live, now_ms, now_ms + 60_000, Request::Perform(op.clone()))?)
        },
    )
    .await
    .map_err(|e| format!("{label} propose: {e:?}"))?;
    let mut detail = None;
    let res = baskrel_access_postgres::run(
        db,
        store,
        ReplayVerifier,
        async |tx, access: &mut Access<DurablePosCommand, ReplayVerifier>| {
            let live = access.resume(session.actor(), session.key())?;
            baskrel_access_postgres::execute(
                tx,
                access,
                Confirmation {
                    session: live,
                    challenge: challenge.key(),
                    proof: &challenge.key(),
                    now_ms: now_ms + 1,
                    current: op,
                },
                async |tx, permit| effect(tx, permit, &mut detail).await,
            )
            .await
        },
    )
    .await;
    match res {
        Ok(delivery) => Ok(delivery),
        Err(err) => Err(match detail {
            Some(inner) => format!("{label} execute: {err:?} ({inner})"),
            None => format!("{label} execute: {err:?}"),
        }),
    }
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

fn tender_bucket(code: &str, captures: i64, refunds: i64) -> TenderBucketTotal {
    TenderBucketTotal {
        tender_code: code.to_owned(),
        captures_minor: captures,
        refunds_minor: refunds,
        net_minor: captures - refunds,
    }
}

struct CloseSpec<'a> {
    session_id: u64,
    shift_id: u64,
    closed_at_ms: i64,
    archive_at_ms: i64,
    bounds: (i64, i64),
    daily: &'a DailyCompletionSummary,
    check_duplicate_reject: bool,
}

async fn close_archive_and_reconcile(
    db: &mut PgConnection,
    inputs: &ShiftInputs<'_>,
    spec: CloseSpec<'_>,
) -> Outcome<([u8; 32], ReconciliationDataset, bool)> {
    let store = inputs.scenario.store_id;
    let register_id = inputs.cfg.register_id;
    let cashier = cashier_actor(inputs.scenario);
    let manager = manager_actor(inputs.scenario);
    let closed_day = local_day_toronto(spec.closed_at_ms);
    let doc = z_close_doc(spec.session_id, &closed_day);

    let (fp, recon) = transaction(db, async |tx| {
        record_shift_end(tx, store, spec.shift_id, spec.closed_at_ms)
            .await
            .map_err(text)?;
        let session = load_session(tx, store, spec.session_id)
            .await
            .map_err(text)?;
        let counted = session.expected_cash_minor();
        let closed = close_session(
            tx,
            &CloseSessionRequest {
                store,
                session_id: spec.session_id,
                expected_revision: session.revision(),
                actor: cashier,
                at_ms: spec.closed_at_ms,
                closed_local_day: &closed_day,
                counted_cash_minor: counted,
                closing_note: Some("Balanced drawer count"),
            },
        )
        .await
        .map_err(text)?;
        if closed.open_partial_count != 0 || closed.summary.variance_minor != Some(0) {
            return Err(TxErr(format!(
                "session {} closed with open_partial={} variance={:?}",
                spec.session_id, closed.open_partial_count, closed.summary.variance_minor
            )));
        }

        let prepared = prepare_z_close(
            tx,
            &PrepareZCloseRequest {
                store,
                register_id,
                session_id: spec.session_id,
                report: Z_CLOSE_REPORT,
                zone: TORONTO_ZONE,
                period_start_ms: Some(spec.bounds.0),
                period_end_ms: Some(spec.bounds.1),
                document: doc.clone(),
            },
        )
        .await
        .map_err(text)?;
        let archived = archive_z_close(
            tx,
            &ArchiveZCloseRequest {
                store,
                register_id,
                session_id: spec.session_id,
                report: Z_CLOSE_REPORT,
                zone: TORONTO_ZONE,
                period_start_ms: Some(spec.bounds.0),
                period_end_ms: Some(spec.bounds.1),
                actor: manager,
                now_ms: spec.archive_at_ms,
                document: doc.clone(),
                expected_fingerprint: prepared.fingerprint,
            },
        )
        .await
        .map_err(text)?;
        let recon = build_reconciliation(tx, store, Z_CLOSE_REPORT, &spec.daily.day, spec.daily)
            .await
            .map_err(text)?;
        Ok::<_, TxErr>((archived.fingerprint, recon))
    })
    .await
    .map_err(text)?;

    let duplicate_rejected = if spec.check_duplicate_reject {
        let dup = pg_transaction(db, async |tx| {
            archive_z_close(
                tx,
                &ArchiveZCloseRequest {
                    store,
                    register_id,
                    session_id: spec.session_id,
                    report: Z_CLOSE_REPORT,
                    zone: TORONTO_ZONE,
                    period_start_ms: Some(spec.bounds.0),
                    period_end_ms: Some(spec.bounds.1),
                    actor: manager,
                    now_ms: spec.archive_at_ms,
                    document: doc,
                    expected_fingerprint: fp,
                },
            )
            .await
        })
        .await;
        matches!(dup, Err(baskrel_pos_postgres::Error::Conflict))
    } else {
        false
    };

    Ok((fp, recon, duplicate_rejected))
}

fn build_shift1_main_basket(inputs: &ShiftInputs<'_>) -> Outcome<CounterBasket> {
    let store = inputs.scenario.store_id;
    let mut b = CounterBasket::new(BASKET_1_PARKED, store, inputs.cfg.register_id).map_err(text)?;
    b.add_line(lookup_basket_line(
        inputs.barcodes,
        store,
        BARCODE_TRUFFLE,
        1,
        1,
    )?)
    .map_err(text)?;
    b.set_coupon(POS_COUPON_ID).map_err(text)?;
    Ok(b)
}

fn finish_shift1_main_basket(basket: &mut CounterBasket) -> Outcome<()> {
    basket
        .add_line(BasketLine {
            line_id: 2,
            description: "Custom Gift Ribbon & Card".to_owned(),
            quantity_units: 1,
            kind: BasketLineKind::Custom {
                sku: "BP-POS-GIFT-WRAP".to_owned(),
                label: "Custom Gift Ribbon & Card".to_owned(),
                unit_price_minor: PRICE_CUSTOM_WRAP,
                tax_class: "taxable".to_owned(),
                discountable: false,
                returnable: true,
                unit_id: 1,
            },
        })
        .map_err(text)?;
    basket
        .add_line(simple_catalog_line(
            3,
            POS_VAR_BUNDLE,
            "BP-POS-BOX-PANTRY",
            "Build-Your-Own Pantry Box",
            PRICE_BUNDLE,
            "taxable",
            1,
        ))
        .map_err(text)?;
    Ok(())
}

fn shift1_bundle_selection() -> BundleSelection {
    BundleSelection {
        bundle_quantity_thousandths: 1_000,
        picks: vec![
            BundlePick {
                variant_id: POS_VAR_CHILD_B,
                slots: 1,
            },
            BundlePick {
                variant_id: POS_VAR_CHILD_A,
                slots: 1,
            },
        ],
    }
}

fn shift1_main_entries(cards: &GiftCards) -> [TenderSplitEntry; 4] {
    // Deliberately pass gc_b before gc_a to exercise canonical digest locking.
    [
        TenderSplitEntry {
            tender_code: "gift_card".to_owned(),
            amount_minor: 500,
            external_ref: None,
            gift_card_digest: Some(cards.b.digest),
            payment_id: PAY_1_GC_B,
        },
        TenderSplitEntry {
            tender_code: "gift_card".to_owned(),
            amount_minor: 1_000,
            external_ref: None,
            gift_card_digest: Some(cards.a.digest),
            payment_id: PAY_1_GC_A,
        },
        TenderSplitEntry {
            tender_code: "card".to_owned(),
            amount_minor: 1_500,
            external_ref: Some("TERM-BP-3040001".to_owned()),
            gift_card_digest: None,
            payment_id: PAY_1_CARD,
        },
        TenderSplitEntry {
            tender_code: "cash".to_owned(),
            amount_minor: 2_000,
            external_ref: None,
            gift_card_digest: None,
            payment_id: PAY_1_CASH,
        },
    ]
}

async fn run_shift1_leap_day(
    db: &mut PgConnection,
    inputs: &ShiftInputs<'_>,
) -> Outcome<Shift1Result> {
    let store = inputs.scenario.store_id;
    let loc = inputs.scenario.location_id;
    let cashier = cashier_actor(inputs.scenario);
    let opened_at = utc_ms(2024, 2, 29, 14, 0, 0);
    let move_at = utc_ms(2024, 2, 29, 14, 5, 0);
    let sale_at = utc_ms(2024, 2, 29, 14, 15, 0);
    let tier_at = utc_ms(2024, 2, 29, 14, 25, 0);
    let closed_at = utc_ms(2024, 2, 29, 23, 0, 0);
    let bounds = local_day_bounds_toronto(2024, 2, 29);

    let (parked_coupon_used, stored_coupon_id) = transaction(db, async |tx| {
        let sess = open_session(
            tx,
            &OpenSessionRequest {
                session_id: SESSION_1,
                config: inputs.cfg,
                actor: cashier,
                at_ms: opened_at,
                local_day: "2024-02-29",
                opening_float_minor: Some(20_000),
                request_key: "pos-sess-1-open",
            },
        )
        .await
        .map_err(text)?;
        record_shift_start(
            tx,
            SHIFT_1,
            &OperatorShift {
                store,
                register_id: inputs.cfg.register_id,
                session_id: SESSION_1,
                operator_person: cashier,
                started_at_ms: opened_at,
                ended_at_ms: None,
            },
            "pos-shift-1-start",
        )
        .await
        .map_err(text)?;
        record_cash_movement(
            tx,
            &CashMovementRequest {
                store,
                session_id: SESSION_1,
                expected_revision: sess.revision(),
                movement: CashMovement {
                    id: MOVEMENT_SHIFT1_CASH_IN,
                    kind: CashMovementKind::CashIn,
                    amount_minor: 5_000,
                    reason: "Extra coin rolls for leap-day counter".to_owned(),
                    actor: cashier,
                    at_ms: move_at,
                },
                request_key: "pos-move-1-cash-in",
            },
        )
        .await
        .map_err(text)?;

        let parked = build_shift1_main_basket(inputs)?;
        save_basket(tx, &parked, None).await.map_err(text)?;
        park_basket(tx, store, BASKET_1_PARKED)
            .await
            .map_err(text)?;
        if list_parked_baskets(tx, store, inputs.cfg.register_id)
            .await
            .map_err(text)?
            .len()
            != 1
        {
            return Err(TxErr("expected 1 parked basket on shift 1".to_owned()));
        }
        let (used, _) = count_active_usage(tx, store, POS_COUPON_ID, None)
            .await
            .map_err(text)?;
        Ok::<_, TxErr>((used, POS_COUPON_ID))
    })
    .await
    .map_err(text)?;

    // Check inventory availability while BASKET_1_PARKED is still committed in 'parked' status.
    let truffle_avail = stock_availability(db, POS_CHANNEL, &[stock_key(loc, POS_VAR_TRUFFLE)])
        .await
        .map_err(text)?;
    let parked_reserved = truffle_avail[&stock_key(loc, POS_VAR_TRUFFLE)]
        .on_hand
        .thousandths
        - truffle_avail[&stock_key(loc, POS_VAR_TRUFFLE)]
            .available
            .thousandths;

    let (stored_coupon, mut resumed) = transaction(db, async |tx| {
        resume_basket(tx, store, BASKET_1_PARKED)
            .await
            .map_err(text)?;
        let loaded = load_basket(tx, store, BASKET_1_PARKED)
            .await
            .map_err(text)?;
        let stored_coupon = load_rule_by_id(tx, store, stored_coupon_id)
            .await
            .map_err(text)?
            .ok_or_else(|| "POS10 coupon missing".to_owned())?;
        Ok::<_, TxErr>((stored_coupon, loaded))
    })
    .await
    .map_err(text)?;

    let prev_rev = resumed.revision();
    finish_shift1_main_basket(&mut resumed)?;
    let cad_rule = to_cad_rule(&stored_coupon.rule);
    let coupon_ctx = CouponContext {
        now: sale_at / 1_000,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(cad(PRICE_TRUFFLE + PRICE_BUNDLE)),
        used: Some(0),
        used_by_customer: None,
        applied: &[],
    };
    let quoted = quote_basket::<Cad, i64>(
        &resumed,
        Cad,
        RoundAt::Line,
        |tc| treatment_for(tc, inputs.rates),
        Some((&cad_rule, &coupon_ctx)),
    )
    .map_err(text)?;
    let stamp = Stamp {
        actor: cashier,
        at_ms: sale_at,
    };
    let order = Order::new(quoted.cart_quote, stamp).map_err(text)?;
    let meta = metadata_from_quote(&quoted.line_metadata);
    let entries = shift1_main_entries(inputs.cards);
    let stock_lines = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(units(1), stock_key(loc, POS_VAR_TRUFFLE)),
    }];
    let bundle_lines = [BundleStockLine {
        line_id: 3,
        selection: shift1_bundle_selection(),
    }];

    let main_receipt = transaction(db, async |tx| {
        let rev = save_basket(tx, &resumed, Some(prev_rev))
            .await
            .map_err(text)?;
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: inputs.cfg.register_id,
                session_id: SESSION_1,
                basket_id: Some(BASKET_1_PARKED),
                expected_basket_revision: Some(rev),
                order_id: ORDER_1_MAIN,
                order_number: None,
                order: &order,
                line_metadata: &meta,
                channel: POS_CHANNEL,
                stock_lines: &stock_lines,
                bundle_lines: &bundle_lines,
                stock_expires_ms: inputs.stock_expiry_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: POS_COUPON_ID,
                    customer_id: None,
                    expected_rule_revision: Some(stored_coupon.revision),
                }),
                coupon_rule: Some((&cad_rule, &coupon_ctx)),
                tier_purchase: None,
                entries: &entries,
                catalog: inputs.catalog,
                rounding: CashRoundingPolicy::NearestIncrement { increment_minor: 5 },
                base_command_id: 1,
                stamp,
                request_key: "pos-sale-3040001",
            },
            &PgCouponUsageStore,
            &PgGiftCardAllocator,
            &PgBundleCatalog,
            None::<Authorized<PosCommand>>,
        )
        .await
        .map_err(|e| TxErr(text(e)))
    })
    .await
    .map_err(text)?;
    let _settlement = main_receipt
        .settlement
        .ok_or_else(|| "shift 1 main sale missing settlement".to_owned())?;

    // B2B company tier sale: 15% tier schedule beats 10% POS10 coupon via TierScheduleStore.
    let _tier_gross = run_shift1_tier_sale(db, inputs, &stored_coupon, &cad_rule, tier_at).await?;
    let tier_sale_written: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM baskrel_pos.sale_tiers
             WHERE store_id = $1 AND order_id = $2 AND schedule_id = $3
         )",
    )
    .bind(store as i64)
    .bind(ORDER_1_TIER)
    .bind(POS_TIER_SCHEDULE_ID as i64)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;

    let daily = derive_daily_summary_for_day(db, store, "2024-02-29", bounds).await?;
    let (fingerprint, recon, _) = close_archive_and_reconcile(
        db,
        inputs,
        CloseSpec {
            session_id: SESSION_1,
            shift_id: SHIFT_1,
            closed_at_ms: closed_at,
            archive_at_ms: utc_ms(2024, 3, 1, 5, 0, 0),
            bounds,
            daily: &daily,
            check_duplicate_reject: false,
        },
    )
    .await?;

    Ok(Shift1Result {
        parked_reserved,
        parked_coupon_used,
        tier_sale_written,
        fingerprint,
        recon_status: status_name(recon.status).to_owned(),
    })
}

async fn run_shift1_tier_sale(
    db: &mut PgConnection,
    inputs: &ShiftInputs<'_>,
    stored_coupon: &baskrel_coupons_postgres::StoredRule,
    cad_rule: &CouponRule<Cad>,
    at_ms: i64,
) -> Outcome<i64> {
    let store = inputs.scenario.store_id;
    let loc = inputs.scenario.location_id;
    let buyer_person = inputs.scenario.buyers[5].buyer_id as u64;
    let approver_person = owner_actor(inputs.scenario);
    let validity = Period {
        from_ms: inputs.scenario.milestones.jan_open,
        until_ms: Some(inputs.scenario.milestones.next_year_open),
    };
    let companies = [Company {
        store,
        id: POS_COMPANY_ID,
        revision: 1,
        standing: Standing::Active,
        terms: Some(Agreement {
            id: POS_AGREEMENT_ID,
            revision: 1,
            validity,
        }),
    }];
    let buy_perms = [CompanyPermission::Buy];
    let memberships = [Membership {
        approval: Approval {
            actor: Buyer {
                store,
                person: approver_person,
            },
            manager: approver_person,
            evidence: POS_APPROVAL_EVIDENCE_ID,
            at_ms: inputs.scenario.milestones.jan_open,
        },
        id: POS_MEMBERSHIP_ID,
        revision: 1,
        buyer: Buyer {
            store,
            person: buyer_person,
        },
        company: POS_COMPANY_ID,
        validity,
        revoked_at_ms: None,
        permissions: &buy_perms,
    }];
    let purchase = Directory::new(&companies, &memberships, at_ms)
        .purchase(
            Buyer {
                store,
                person: buyer_person,
            },
            PurchaseChoice::Company(POS_COMPANY_ID),
        )
        .map_err(text)?;

    let mut basket =
        CounterBasket::new(BASKET_1_TIER, store, inputs.cfg.register_id).map_err(text)?;
    basket
        .add_line(simple_catalog_line(
            1,
            POS_VAR_TRUFFLE,
            "BP-POS-TRUFFLE-12",
            "Hazelnut Cocoa Truffles 12-Pack",
            PRICE_TRUFFLE,
            "taxable",
            1,
        ))
        .map_err(text)?;
    basket
        .set_customer(Some(buyer_person), Some(vec![]))
        .map_err(text)?;
    basket.set_coupon(POS_COUPON_ID).map_err(text)?;

    // Tier schedule applies 15% (360 minor) beating POS10 10% (240 minor).
    let tier_reduction = ExactAmount::from(cad(360));
    let cart_quote = quote_cart(
        &[CartLine {
            id: 1,
            kind: CartKind::Product {
                unit_price: cad(PRICE_TRUFFLE).per(1_i64),
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                eligible: true,
            },
            treatment: Treatment::Taxable(inputs.rates),
        }],
        Promotion::PerLine {
            reductions: &[(1, tier_reduction)],
            settled: Some(cad(360)),
        },
        RoundAt::Line,
    )
    .map_err(text)?;
    let gross = cart_quote.totals.gross.minor;
    let stamp = Stamp {
        actor: cashier_actor(inputs.scenario),
        at_ms,
    };
    let order = Order::new(cart_quote, stamp).map_err(text)?;
    let meta = [LineMetadata {
        line_id: 1,
        description: "Hazelnut Cocoa Truffles 12-Pack".to_owned(),
        sku: Some("BP-POS-TRUFFLE-12".to_owned()),
        label: Some("Hazelnut Cocoa Truffles 12-Pack".to_owned()),
    }];
    let coupon_ctx = CouponContext {
        now: at_ms / 1_000,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(cad(PRICE_TRUFFLE)),
        used: Some(1),
        used_by_customer: None,
        applied: &[],
    };
    let stock_lines = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(units(1), stock_key(loc, POS_VAR_TRUFFLE)),
    }];
    let entries = [TenderSplitEntry {
        tender_code: "card".to_owned(),
        amount_minor: gross,
        external_ref: Some("TERM-BP-3040002".to_owned()),
        gift_card_digest: None,
        payment_id: PAY_1_TIER_CARD,
    }];

    transaction(db, async |tx| {
        let rev = save_basket(tx, &basket, None).await.map_err(text)?;
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: inputs.cfg.register_id,
                session_id: SESSION_1,
                basket_id: Some(BASKET_1_TIER),
                expected_basket_revision: Some(rev),
                order_id: ORDER_1_TIER,
                order_number: None,
                order: &order,
                line_metadata: &meta,
                channel: POS_CHANNEL,
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms: inputs.stock_expiry_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: POS_COUPON_ID,
                    customer_id: Some(buyer_person),
                    expected_rule_revision: Some(stored_coupon.revision),
                }),
                coupon_rule: Some((cad_rule, &coupon_ctx)),
                tier_purchase: Some(&purchase),
                entries: &entries,
                catalog: inputs.catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp,
                request_key: "pos-sale-3040002",
            },
            &PgCouponUsageStore,
            &PgGiftCardAllocator,
            &PgBundleCatalog,
            None::<Authorized<PosCommand>>,
        )
        .await
        .map_err(text)?;
        Ok::<_, TxErr>(gross)
    })
    .await
    .map_err(text)
}

async fn run_shift2_dst_spring(
    db: &mut PgConnection,
    inputs: &ShiftInputs<'_>,
) -> Outcome<Shift2Result> {
    let store = inputs.scenario.store_id;
    let loc = inputs.scenario.location_id;
    let cashier = cashier_actor(inputs.scenario);
    let manager = manager_actor(inputs.scenario);
    let opened_at = utc_ms(2024, 3, 10, 3, 0, 0); // 2024-03-09 22:00 EST
    let check_overdue_at = utc_ms(2024, 3, 10, 7, 30, 0); // 2024-03-10 03:30 EDT
    let sale_ok_at = utc_ms(2024, 3, 10, 7, 40, 0);
    let sale_abort_at = utc_ms(2024, 3, 10, 7, 50, 0);
    let sale_shortfall_at = utc_ms(2024, 3, 10, 8, 10, 0);
    let closed_at = utc_ms(2024, 3, 10, 10, 0, 0); // 2024-03-10 06:00 EDT
    let archive_at = utc_ms(2024, 3, 11, 4, 0, 0);
    let variance_at = utc_ms(2024, 3, 11, 4, 30, 0);
    let bounds = local_day_bounds_toronto(2024, 3, 10);

    let overdue = transaction(db, async |tx| {
        let sess = open_session(
            tx,
            &OpenSessionRequest {
                session_id: SESSION_2,
                config: inputs.cfg,
                actor: cashier,
                at_ms: opened_at,
                local_day: "2024-03-09",
                opening_float_minor: Some(15_000),
                request_key: "pos-sess-2-open",
            },
        )
        .await
        .map_err(text)?;
        record_shift_start(
            tx,
            SHIFT_2,
            &OperatorShift {
                store,
                register_id: inputs.cfg.register_id,
                session_id: SESSION_2,
                operator_person: cashier,
                started_at_ms: opened_at,
                ended_at_ms: None,
            },
            "pos-shift-2-start",
        )
        .await
        .map_err(text)?;
        reserve_stock(
            tx,
            &web_hold_key(),
            WEB_CHANNEL,
            inputs.stock_expiry_ms,
            &[Quantity::from_thousandths(
                units(1),
                stock_key(loc, POS_VAR_HONEY),
            )],
        )
        .await
        .map_err(text)?;
        Ok::<_, TxErr>(sess.is_overdue(
            &local_day_toronto(check_overdue_at),
            check_overdue_at,
            24 * HOUR_MS,
        ))
    })
    .await
    .map_err(text)?;

    // Partial split failure #1 -> completed via complete_partial_sale.
    let partial_ok_state = run_shift2_partial_complete(db, inputs, sale_ok_at).await?;

    // Partial split failure #2 -> aborted & refunded via AbortPaid permit.
    let partial_abort_state = run_shift2_partial_abort(db, inputs, sale_abort_at).await?;

    // Audited counter shortfall protecting the active web hold + reclassify + gift receipt.
    let (_web_on_hand, web_reserved, web_available, reclass_gc_rejected, cashier_reclass_denied) =
        run_shift2_shortfall_and_reclass(db, inputs, sale_shortfall_at).await?;

    let (fragment, _, gift_receipt_sha256) =
        render_gift_receipt_from_db(db, inputs.scenario).await?;
    let hides_prices = gift_receipt_hides_prices(&fragment);

    let daily = derive_daily_summary_for_day(db, store, "2024-03-10", bounds).await?;
    let (fp, recon_before, duplicate_rejected) = close_archive_and_reconcile(
        db,
        inputs,
        CloseSpec {
            session_id: SESSION_2,
            shift_id: SHIFT_2,
            closed_at_ms: closed_at,
            archive_at_ms: archive_at,
            bounds,
            daily: &daily,
            check_duplicate_reject: true,
        },
    )
    .await?;

    // Record immutable post-close variance separately and archive under Key::RegisterVariance.
    let session_rev = transaction(db, async |tx| {
        Ok::<_, TxErr>(
            load_session(tx, store, SESSION_2)
                .await
                .map_err(text)?
                .revision(),
        )
    })
    .await
    .map_err(text)?;
    let variance = PostCloseVariance {
        id: VARIANCE_2_ID,
        store,
        register_id: inputs.cfg.register_id,
        session_id: SESSION_2,
        order_id: None,
        tender_code: None,
        delta_minor: VARIANCE_2_DELTA_MINOR,
        reason: "Short coin roll found during morning safe audit".to_owned(),
        recorded_by: manager,
        at_ms: variance_at,
    };
    let var_cmd = DurablePosCommand {
        command_id: CMD_ACCESS_VARIANCE_2,
        command: PosCommand {
            permission: PosPermission::RecordPostCloseVariance,
            store,
            register_id: inputs.cfg.register_id,
            session_id: SESSION_2,
            expected_revision: session_rev,
            order_id: None,
            amount_minor: Some(VARIANCE_2_DELTA_MINOR),
            effect: Some(PosCommandEffect::PostCloseVariance {
                order_id: None,
                tender_code: None,
                delta_minor: VARIANCE_2_DELTA_MINOR,
                currency: cad_bytes(),
            }),
        },
    };
    let var_doc = variance_doc(SESSION_2, VARIANCE_2_ID, VARIANCE_2_DELTA_MINOR);
    let variance_clone = variance.clone();
    run_confirmed_pos_op(
        db,
        store,
        inputs.auth.manager,
        var_cmd,
        variance_at,
        "shift2_post_close_variance",
        async |tx, permit, detail| {
            record_post_close_variance(
                tx,
                &variance_clone,
                cad_bytes(),
                None,
                None,
                "pos-variance-3070001",
                permit,
            )
            .await
            .map_err(|e| map_access_err(e, detail))?;
            append_variance_evidence(tx, &variance_clone, var_doc.clone())
                .await
                .map_err(|e| map_access_err(e, detail))?;
            Ok(())
        },
    )
    .await?;

    let (variance_evidence_verified, z_close_unchanged, recon_after) =
        transaction(db, async |tx| {
            let var_rec = evidence::load(
                tx,
                evidence::Key::RegisterVariance {
                    store,
                    register: inputs.cfg.register_id,
                    session: SESSION_2,
                    variance: VARIANCE_2_ID,
                },
            )
            .await
            .map_err(text)?
            .ok_or_else(|| "variance evidence missing".to_owned())?;
            let close_rec = evidence::load(
                tx,
                evidence::Key::RegisterClose {
                    store,
                    register: inputs.cfg.register_id,
                    report: Z_CLOSE_REPORT,
                    session: SESSION_2,
                },
            )
            .await
            .map_err(text)?
            .ok_or_else(|| "shift 2 z-close evidence missing".to_owned())?;
            let unchanged = baskrel_reports::close::Review::evidence_fingerprint(
                &close_rec.facts,
                &close_rec.document,
            ) == fp;
            let recon_after = build_reconciliation(tx, store, Z_CLOSE_REPORT, &daily.day, &daily)
                .await
                .map_err(text)?;
            Ok::<_, TxErr>((var_rec.document == var_doc, unchanged, recon_after))
        })
        .await
        .map_err(text)?;

    Ok(Shift2Result {
        overdue,
        partial_ok_state,
        partial_abort_state,
        web_reserved,
        web_available,
        reclass_gc_rejected,
        cashier_reclass_denied,
        gift_receipt_hides_prices: hides_prices,
        gift_receipt_sha256,
        z_close_duplicate_rejected: duplicate_rejected,
        variance_evidence_verified,
        z_close_unchanged_after_variance: z_close_unchanged,
        reconcile_before: status_name(recon_before.status).to_owned(),
        reconcile_after: status_name(recon_after.status).to_owned(),
        fingerprint: fp,
    })
}

async fn run_shift2_partial_complete(
    db: &mut PgConnection,
    inputs: &ShiftInputs<'_>,
    at_ms: i64,
) -> Outcome<String> {
    let store = inputs.scenario.store_id;
    let loc = inputs.scenario.location_id;
    let cashier = cashier_actor(inputs.scenario);
    let mut basket =
        CounterBasket::new(BASKET_2_PARTIAL_OK, store, inputs.cfg.register_id).map_err(text)?;
    basket
        .add_line(simple_catalog_line(
            1,
            POS_VAR_COFFEE,
            "BP-POS-COFFEE-340",
            "Northern Roast Coffee 340 g",
            PRICE_COFFEE,
            "zero_rated",
            1,
        ))
        .map_err(text)?;
    let quoted = quote_basket::<Cad, i64>(
        &basket,
        Cad,
        RoundAt::Line,
        |tc| treatment_for(tc, inputs.rates),
        None,
    )
    .map_err(text)?;
    let stamp = Stamp {
        actor: cashier,
        at_ms,
    };
    let order = Order::new(quoted.cart_quote, stamp).map_err(text)?;
    let meta = metadata_from_quote(&quoted.line_metadata);
    let stock_lines = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(units(1), stock_key(loc, POS_VAR_COFFEE)),
    }];
    let leg1 = [TenderSplitEntry {
        tender_code: "gift_card".to_owned(),
        amount_minor: 650,
        external_ref: None,
        gift_card_digest: Some(inputs.cards.a.digest),
        payment_id: PAY_2_OK_GC_A,
    }];
    let leg2 = [TenderSplitEntry {
        tender_code: "card".to_owned(),
        amount_minor: 1_000,
        external_ref: Some("TERM-BP-3040003".to_owned()),
        gift_card_digest: None,
        payment_id: PAY_2_OK_CARD,
    }];

    // Transaction 1: commit leg 1 (partial gift-card tender) and leave sale open_partial.
    let held = transaction(db, async |tx| {
        let rev = save_basket(tx, &basket, None).await.map_err(text)?;
        let held = commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: inputs.cfg.register_id,
                session_id: SESSION_2,
                basket_id: Some(BASKET_2_PARTIAL_OK),
                expected_basket_revision: Some(rev),
                order_id: ORDER_2_PARTIAL_OK,
                order_number: None,
                order: &order,
                line_metadata: &meta,
                channel: POS_CHANNEL,
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms: inputs.stock_expiry_ms,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &leg1,
                catalog: inputs.catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp,
                request_key: "pos-sale-3040003-leg1",
            },
            &PgCouponUsageStore,
            &PgGiftCardAllocator,
            &PgBundleCatalog,
            None::<Authorized<PosCommand>>,
        )
        .await
        .map_err(text)?;
        Ok::<_, TxErr>(held)
    })
    .await
    .map_err(text)?;
    if held.state != SaleState::OpenPartial {
        return Err("expected OpenPartial on partial sale #1 leg 1".to_owned());
    }

    // Transaction 2: reload persisted OpenPartial state, partial tender, held reservation,
    // and positive balance due across a real transaction boundary.
    let (
        reloaded_state,
        reloaded_completed_sess,
        persisted_leg1_minor,
        held_res_state,
        reloaded_due,
    ): (String, Option<i64>, i64, String, i64) = transaction(db, async |tx| {
        let (state, comp_sess): (String, Option<i64>) = sqlx::query_as(
            "SELECT state, completed_session_id
             FROM baskrel_pos.sales
             WHERE store_id = $1 AND order_id = $2",
        )
        .bind(store as i64)
        .bind(ORDER_2_PARTIAL_OK)
        .fetch_one(&mut **tx)
        .await?;
        let paid: i64 = sqlx::query_scalar(
            "SELECT COALESCE(sum(applied_minor), 0)::bigint
             FROM baskrel_pos.sale_tenders
             WHERE store_id = $1 AND order_id = $2 AND direction = 'capture' AND status = 'held'",
        )
        .bind(store as i64)
        .bind(ORDER_2_PARTIAL_OK)
        .fetch_one(&mut **tx)
        .await?;
        let res_state: String = sqlx::query_scalar(
            "SELECT r.state
             FROM baskrel_inventory.reservations r
             WHERE r.request_key = $1",
        )
        .bind("pos-sale-3040003-leg1")
        .fetch_one(&mut **tx)
        .await?;
        let reloaded_order = load_order::<Cad, i64>(tx, ORDER_2_PARTIAL_OK, Cad)
            .await
            .map_err(text)?;
        let due = match reloaded_order.balance() {
            baskrel_orders::Balance::Due(m) => m.minor,
            other => {
                return Err(TxErr(format!(
                    "expected Balance::Due across tx boundary on partial sale #1, got {other:?}"
                )));
            }
        };
        Ok::<_, TxErr>((state, comp_sess, paid, res_state, due))
    })
    .await
    .map_err(text)?;
    if reloaded_state != "open_partial"
        || reloaded_completed_sess.is_some()
        || persisted_leg1_minor != 650
        || held_res_state != "held"
        || reloaded_due != 1_650
        || reloaded_due - persisted_leg1_minor != 1_000
    {
        return Err(format!(
            "partial split-tender state did not survive tx boundary: state={reloaded_state}, completed_sess={reloaded_completed_sess:?}, leg1={persisted_leg1_minor}, res={held_res_state}, due={reloaded_due}"
        ));
    }

    // Transaction 3: complete remaining tender in a new transaction.
    let completed = transaction(db, async |tx| {
        Ok::<_, TxErr>(
            complete_partial_sale::<Cad, i64, _, _>(
                tx,
                &CompletePartialRequest {
                    store,
                    session_id: SESSION_2,
                    order_id: ORDER_2_PARTIAL_OK,
                    currency: Cad,
                    expected_order_revision: held.order_revision as usize,
                    remaining_entries: &leg2,
                    catalog: inputs.catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 10,
                    stamp: Stamp {
                        actor: cashier,
                        at_ms: at_ms + 30_000,
                    },
                    request_key: "pos-sale-3040003-leg2",
                    unit: PhantomData,
                },
                &PgCouponUsageStore,
                &PgGiftCardAllocator,
            )
            .await
            .map_err(text)?,
        )
    })
    .await
    .map_err(text)?;
    Ok(if completed.state == SaleState::Completed {
        "completed"
    } else {
        "unexpected"
    }
    .to_owned())
}

async fn run_shift2_partial_abort(
    db: &mut PgConnection,
    inputs: &ShiftInputs<'_>,
    at_ms: i64,
) -> Outcome<String> {
    let store = inputs.scenario.store_id;
    let loc = inputs.scenario.location_id;
    let cashier = cashier_actor(inputs.scenario);
    let mut basket =
        CounterBasket::new(BASKET_2_PARTIAL_ABORT, store, inputs.cfg.register_id).map_err(text)?;
    basket
        .add_line(simple_catalog_line(
            1,
            POS_VAR_TEA,
            "BP-POS-TEA-100G",
            "Roasted Barley Herbal Tea 100 g",
            PRICE_TEA,
            "zero_rated",
            1,
        ))
        .map_err(text)?;
    let quoted = quote_basket::<Cad, i64>(
        &basket,
        Cad,
        RoundAt::Line,
        |tc| treatment_for(tc, inputs.rates),
        None,
    )
    .map_err(text)?;
    let stamp = Stamp {
        actor: cashier,
        at_ms,
    };
    let order = Order::new(quoted.cart_quote, stamp).map_err(text)?;
    let meta = metadata_from_quote(&quoted.line_metadata);
    let stock_lines = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(units(1), stock_key(loc, POS_VAR_TEA)),
    }];
    let leg1 = [TenderSplitEntry {
        tender_code: "cash".to_owned(),
        amount_minor: 500,
        external_ref: None,
        gift_card_digest: None,
        payment_id: PAY_2_ABORT_CASH,
    }];

    let held = transaction(db, async |tx| {
        let rev = save_basket(tx, &basket, None).await.map_err(text)?;
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: inputs.cfg.register_id,
                session_id: SESSION_2,
                basket_id: Some(BASKET_2_PARTIAL_ABORT),
                expected_basket_revision: Some(rev),
                order_id: ORDER_2_PARTIAL_ABORT,
                order_number: None,
                order: &order,
                line_metadata: &meta,
                channel: POS_CHANNEL,
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms: inputs.stock_expiry_ms,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &leg1,
                catalog: inputs.catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp,
                request_key: "pos-sale-3040004-leg1",
            },
            &PgCouponUsageStore,
            &PgGiftCardAllocator,
            &PgBundleCatalog,
            None::<Authorized<PosCommand>>,
        )
        .await
        .map_err(|e| TxErr(text(e)))
    })
    .await
    .map_err(text)?;

    let abort_cmd = DurablePosCommand {
        command_id: CMD_ACCESS_ABORT_2,
        command: PosCommand {
            permission: PosPermission::ProcessReturn,
            store,
            register_id: inputs.cfg.register_id,
            session_id: SESSION_2,
            expected_revision: held.order_revision as u64,
            order_id: Some(ORDER_2_PARTIAL_ABORT as u64),
            amount_minor: Some(500),
            effect: Some(PosCommandEffect::AbortPaid {
                order_id: ORDER_2_PARTIAL_ABORT as u64,
                session_id: SESSION_2,
                currency: cad_bytes(),
                post_close: false,
                variance_reason: None,
                refunds: vec![(PAY_2_ABORT_CASH, "cash".to_owned(), 500, 500)],
            }),
        },
    };
    let refund_ids = [CapturedRefundId {
        capture_payment_id: PAY_2_ABORT_CASH,
        refund_payment_id: PAY_2_ABORT_REFUND,
    }];
    let abort_stamp = Stamp {
        actor: manager_actor(inputs.scenario),
        at_ms: at_ms + 30_000,
    };
    run_confirmed_pos_op(
        db,
        store,
        inputs.auth.manager,
        abort_cmd,
        at_ms + 30_000,
        "shift2_partial_abort",
        async |tx, permit, detail| {
            abort_partial_sale::<Cad, i64, _, _, _>(
                tx,
                &AbortPartialRequest {
                    store,
                    session_id: SESSION_2,
                    order_id: ORDER_2_PARTIAL_ABORT,
                    currency: Cad,
                    expected_order_revision: held.order_revision as usize,
                    expected_stock_revision: 0,
                    reason: Reason::CustomerRequest,
                    refund_ids: &refund_ids,
                    variance_ids: &[],
                    variance_reason: None,
                    base_command_id: 20,
                    stamp: abort_stamp,
                    request_key: "pos-sale-3040004-abort",
                    unit: PhantomData,
                },
                &PgCouponUsageStore,
                &PgGiftCardAllocator,
                Some(permit),
            )
            .await
            .map_err(|e| map_access_err(e, detail))?;
            Ok(())
        },
    )
    .await?;

    let state: String = sqlx::query_scalar(
        "SELECT state FROM baskrel_pos.sales WHERE store_id = $1 AND order_id = $2",
    )
    .bind(store as i64)
    .bind(ORDER_2_PARTIAL_ABORT)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    Ok(state)
}

async fn run_shift2_shortfall_and_reclass(
    db: &mut PgConnection,
    inputs: &ShiftInputs<'_>,
    at_ms: i64,
) -> Outcome<(i64, i64, i64, bool, bool)> {
    let store = inputs.scenario.store_id;
    let loc = inputs.scenario.location_id;
    let cashier = cashier_actor(inputs.scenario);
    let manager = manager_actor(inputs.scenario);
    let mut basket =
        CounterBasket::new(BASKET_2_SHORTFALL, store, inputs.cfg.register_id).map_err(text)?;
    basket
        .add_line(lookup_basket_line(
            inputs.barcodes,
            store,
            BARCODE_HONEY,
            1,
            1,
        )?)
        .map_err(text)?;
    let quoted = quote_basket::<Cad, i64>(
        &basket,
        Cad,
        RoundAt::Line,
        |tc| treatment_for(tc, inputs.rates),
        None,
    )
    .map_err(text)?;
    let stamp = Stamp {
        actor: cashier,
        at_ms,
    };
    let order = Order::new(quoted.cart_quote, stamp).map_err(text)?;
    let meta = metadata_from_quote(&quoted.line_metadata);
    let stock_lines = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(units(1), stock_key(loc, POS_VAR_HONEY)),
    }];
    let entries = [TenderSplitEntry {
        tender_code: "cash".to_owned(),
        amount_minor: PRICE_HONEY,
        external_ref: None,
        gift_card_digest: None,
        payment_id: PAY_2_SHORTFALL_CASH,
    }];
    let overrides = [ShortfallOverride {
        line_id: 1,
        reason: "Unrecorded shelf unit sold at counter while web hold protected".to_owned(),
    }];

    let sold = transaction(db, async |tx| {
        let rev = save_basket(tx, &basket, None).await.map_err(text)?;
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: inputs.cfg.register_id,
                session_id: SESSION_2,
                basket_id: Some(BASKET_2_SHORTFALL),
                expected_basket_revision: Some(rev),
                order_id: ORDER_2_SHORTFALL,
                order_number: None,
                order: &order,
                line_metadata: &meta,
                channel: POS_CHANNEL,
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms: inputs.stock_expiry_ms,
                shortfall_overrides: &overrides,
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &entries,
                catalog: inputs.catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp,
                request_key: "pos-sale-3040005",
            },
            &PgCouponUsageStore,
            &PgGiftCardAllocator,
            &PgBundleCatalog,
            None::<Authorized<PosCommand>>,
        )
        .await
        .map_err(|e| TxErr(text(e)))
    })
    .await
    .map_err(text)?;

    let avail = stock_availability(db, WEB_CHANNEL, &[stock_key(loc, POS_VAR_HONEY)])
        .await
        .map_err(text)?;
    let honey = &avail[&stock_key(loc, POS_VAR_HONEY)];
    let web_reserved: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(remaining), 0)::bigint FROM baskrel_inventory.claim_lines
         WHERE request_key = $1 AND location_id = $2 AND variant_id = $3",
    )
    .bind(web_hold_key())
    .bind(loc)
    .bind(POS_VAR_HONEY)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;

    // Append-only tender reclassification (cash -> card) authorized via durable access proof.
    let reclass_cmd = DurablePosCommand {
        command_id: CMD_ACCESS_RECLASS_2,
        command: PosCommand {
            permission: PosPermission::TenderReclassify,
            store,
            register_id: inputs.cfg.register_id,
            session_id: SESSION_2,
            expected_revision: sold.order_revision as u64,
            order_id: Some(ORDER_2_SHORTFALL as u64),
            amount_minor: Some(PRICE_HONEY),
            effect: Some(PosCommandEffect::Reclassify {
                original_payment_id: PAY_2_SHORTFALL_CASH,
                from_tender_code: "cash".to_owned(),
                to_tender_code: "card".to_owned(),
                amount_minor: PRICE_HONEY,
                currency: cad_bytes(),
                post_close: false,
            }),
        },
    };
    let delivery = run_confirmed_pos_op(
        db,
        store,
        inputs.auth.manager,
        reclass_cmd.clone(),
        at_ms + 10_000,
        "shift2_reclassify_tender",
        async |tx, permit, detail| {
            reclassify_tender(
                tx,
                &ReclassifyRequest {
                    store,
                    order_id: ORDER_2_SHORTFALL,
                    reclassification: &TenderReclassification {
                        id: RECLASS_2_ID,
                        payment_id: PAY_2_SHORTFALL_CASH,
                        from_tender_code: "cash".to_owned(),
                        to_tender_code: "card".to_owned(),
                        amount_minor: PRICE_HONEY,
                        reason: "Operator selected wrong tender key at counter".to_owned(),
                        actor: manager,
                        at_ms: at_ms + 10_000,
                    },
                    catalog: inputs.catalog,
                    request_key: "pos-reclass-3060001",
                },
                permit,
            )
            .await
            .map_err(|e| map_access_err(e, detail))?;
            Ok(())
        },
    )
    .await?;
    if delivery != Delivery::Committed {
        return Err("expected Committed delivery for shift 2 reclassification".to_owned());
    }

    // Negative check 1: cashier lacking TenderReclassify is denied by baskrel-access-postgres.
    let denied_cmd = DurablePosCommand {
        command_id: CMD_ACCESS_RECLASS_DENIED,
        ..reclass_cmd
    };
    let cashier_denied = run_confirmed_pos_op(
        db,
        store,
        inputs.auth.cashier,
        denied_cmd,
        at_ms + 11_000,
        "shift2_cashier_reclass_denied",
        async |_, _, _| Ok(()),
    )
    .await
    .is_err_and(|msg| msg.contains("Denied("));

    // Negative check 2: reclassifying a gift card capture is rejected with NotReclassifiable.
    let gc_reclass_rejected = {
        let mut fake = Access::<PosCommand, ReplayVerifier>::bootstrap(
            store,
            manager,
            [PosPermission::TenderReclassify],
            99,
            ReplayVerifier,
        );
        let s = fake
            .sign_in(
                Actor {
                    store,
                    client: 9,
                    person: manager,
                    profile: Profile::Admin,
                },
                at_ms + 12_000,
                at_ms + 120_000,
            )
            .map_err(text)?;
        let gc_order_rev: i64 =
            sqlx::query_scalar("SELECT count(*) FROM baskrel_orders.revisions WHERE order_id = $1")
                .bind(ORDER_2_PARTIAL_OK)
                .fetch_one(&mut *db)
                .await
                .map_err(text)?;
        let cmd = PosCommand {
            permission: PosPermission::TenderReclassify,
            store,
            register_id: inputs.cfg.register_id,
            session_id: SESSION_2,
            expected_revision: gc_order_rev as u64,
            order_id: Some(ORDER_2_PARTIAL_OK as u64),
            amount_minor: Some(650),
            effect: Some(PosCommandEffect::Reclassify {
                original_payment_id: PAY_2_OK_GC_A,
                from_tender_code: "gift_card".to_owned(),
                to_tender_code: "card".to_owned(),
                amount_minor: 650,
                currency: cad_bytes(),
                post_close: false,
            }),
        };
        let ch = fake
            .propose(
                s,
                at_ms + 12_001,
                at_ms + 60_000,
                Request::Perform(cmd.clone()),
            )
            .map_err(text)?;
        let permit = match fake
            .confirm(s, at_ms + 12_002, ch, &ch.key(), Request::Perform(cmd))
            .map_err(text)?
        {
            baskrel_access::Outcome::Permit(p) => p,
            _ => return Err("unexpected access outcome for negative GC reclass check".to_owned()),
        };
        let res = pg_transaction(db, async |tx| {
            reclassify_tender(
                tx,
                &ReclassifyRequest {
                    store,
                    order_id: ORDER_2_PARTIAL_OK,
                    reclassification: &TenderReclassification {
                        id: RECLASS_2_GC_ATTEMPT_ID,
                        payment_id: PAY_2_OK_GC_A,
                        from_tender_code: "gift_card".to_owned(),
                        to_tender_code: "card".to_owned(),
                        amount_minor: 650,
                        reason: "Attempted gift-card reclass".to_owned(),
                        actor: manager,
                        at_ms: at_ms + 12_000,
                    },
                    catalog: inputs.catalog,
                    request_key: "pos-reclass-gc-reject",
                },
                permit,
            )
            .await
        })
        .await;
        matches!(
            res,
            Err(baskrel_pos_postgres::Error::Pos(
                baskrel_pos::Error::NotReclassifiable
            ))
        )
    };

    Ok((
        honey.on_hand.thousandths,
        web_reserved,
        honey.available.thousandths,
        gc_reclass_rejected,
        cashier_denied,
    ))
}

async fn run_shift3_dst_fall(
    db: &mut PgConnection,
    inputs: &ShiftInputs<'_>,
) -> Outcome<Shift3Result> {
    let store = inputs.scenario.store_id;
    let loc = inputs.scenario.location_id;
    let cashier = cashier_actor(inputs.scenario);
    let manager = manager_actor(inputs.scenario);
    let opened_at = utc_ms(2024, 11, 3, 2, 0, 0); // 2024-11-02 22:00 EDT
    let overdue_at = utc_ms(2024, 11, 3, 6, 30, 0); // 2024-11-03 01:30 EST
    let sale_at = utc_ms(2024, 11, 3, 7, 0, 0);
    let ret1_at = utc_ms(2024, 11, 3, 8, 0, 0);
    let ret2_at = utc_ms(2024, 11, 3, 8, 15, 0);
    let closed_at = utc_ms(2024, 11, 3, 10, 0, 0); // 2024-11-03 05:00 EST
    let bounds = local_day_bounds_toronto(2024, 11, 3);

    let overdue = transaction(db, async |tx| {
        let sess = open_session(
            tx,
            &OpenSessionRequest {
                session_id: SESSION_3,
                config: inputs.cfg,
                actor: cashier,
                at_ms: opened_at,
                local_day: "2024-11-02",
                opening_float_minor: Some(15_000),
                request_key: "pos-sess-3-open",
            },
        )
        .await
        .map_err(text)?;
        record_shift_start(
            tx,
            SHIFT_3,
            &OperatorShift {
                store,
                register_id: inputs.cfg.register_id,
                session_id: SESSION_3,
                operator_person: cashier,
                started_at_ms: opened_at,
                ended_at_ms: None,
            },
            "pos-shift-3-start",
        )
        .await
        .map_err(text)?;
        Ok::<_, TxErr>(sess.is_overdue(&local_day_toronto(overdue_at), overdue_at, 24 * HOUR_MS))
    })
    .await
    .map_err(text)?;

    let mut basket =
        CounterBasket::new(BASKET_3_RETURNS, store, inputs.cfg.register_id).map_err(text)?;
    basket
        .add_line(simple_catalog_line(
            1,
            POS_VAR_SPARK,
            "BP-POS-SPARK-4PK",
            "Spruce Tip Sparkling Water 4-Pack",
            PRICE_SPARK,
            "zero_rated",
            1,
        ))
        .map_err(text)?;
    basket
        .add_line(simple_catalog_line(
            2,
            POS_VAR_BUNDLE,
            "BP-POS-BOX-PANTRY",
            "Build-Your-Own Pantry Box",
            PRICE_BUNDLE,
            "taxable",
            1,
        ))
        .map_err(text)?;
    let quoted = quote_basket::<Cad, i64>(
        &basket,
        Cad,
        RoundAt::Line,
        |tc| treatment_for(tc, inputs.rates),
        None,
    )
    .map_err(text)?;
    let gross = quoted.cart_quote.totals.gross.minor;
    let bundle_gross = quoted.cart_quote.lines[1].assessment.gross.minor;
    let stamp = Stamp {
        actor: cashier,
        at_ms: sale_at,
    };
    let order = Order::new(quoted.cart_quote, stamp).map_err(text)?;
    let meta = metadata_from_quote(&quoted.line_metadata);
    let stock_lines = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(units(1), stock_key(loc, POS_VAR_SPARK)),
    }];
    let bundle_lines = [BundleStockLine {
        line_id: 2,
        selection: shift1_bundle_selection(),
    }];
    let entries = [TenderSplitEntry {
        tender_code: "card".to_owned(),
        amount_minor: gross,
        external_ref: Some("TERM-BP-3040006".to_owned()),
        gift_card_digest: None,
        payment_id: PAY_3_CARD,
    }];

    let sold = transaction(db, async |tx| {
        let rev = save_basket(tx, &basket, None).await.map_err(text)?;
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: inputs.cfg.register_id,
                session_id: SESSION_3,
                basket_id: Some(BASKET_3_RETURNS),
                expected_basket_revision: Some(rev),
                order_id: ORDER_3_RETURNS,
                order_number: None,
                order: &order,
                line_metadata: &meta,
                channel: POS_CHANNEL,
                stock_lines: &stock_lines,
                bundle_lines: &bundle_lines,
                stock_expires_ms: inputs.stock_expiry_ms,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &entries,
                catalog: inputs.catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp,
                request_key: "pos-sale-3040006",
            },
            &PgCouponUsageStore,
            &PgGiftCardAllocator,
            &PgBundleCatalog,
            None::<Authorized<PosCommand>>,
        )
        .await
        .map_err(|e| TxErr(text(e)))
    })
    .await
    .map_err(text)?;

    // Decision 006 single-line return after capture.
    let ret1_cmd = DurablePosCommand {
        command_id: CMD_ACCESS_RETURN_SINGLE_3,
        command: PosCommand {
            permission: PosPermission::ProcessReturn,
            store,
            register_id: inputs.cfg.register_id,
            session_id: SESSION_3,
            expected_revision: sold.order_revision as u64,
            order_id: Some(ORDER_3_RETURNS as u64),
            amount_minor: Some(PRICE_SPARK),
            effect: Some(PosCommandEffect::Return {
                line_id: 1,
                quantity_thousandths: 1_000,
                disposition: PosReturnDisposition::Restock,
                currency: cad_bytes(),
                post_close: false,
                variance_reason: None,
                refunds: vec![(PAY_3_CARD, "card".to_owned(), PRICE_SPARK, 0)],
            }),
        },
    };
    let mut after_ret1_rev = sold.order_revision;
    let spark_key = stock_key(loc, POS_VAR_SPARK);
    run_confirmed_pos_op(
        db,
        store,
        inputs.auth.manager,
        ret1_cmd,
        ret1_at,
        "shift3_return_single",
        async |tx, permit, detail| {
            let receipt = return_pos_line(
                tx,
                &PosReturnRequest {
                    store,
                    session_id: SESSION_3,
                    order_id: ORDER_3_RETURNS,
                    currency: Cad,
                    line_id: 1,
                    quantity: Quantity::from_thousandths(1_000, 1_i64),
                    disposition: ReturnDisposition::Restock,
                    expected_order_revision: sold.order_revision as usize,
                    expected_stock_revision: 0,
                    catalog: inputs.catalog,
                    refund_payment_ids: &[PAY_3_REFUND_SINGLE],
                    variance_ids: &[],
                    variance_reason: None,
                    base_command_id: 100,
                    stamp: Stamp {
                        actor: manager,
                        at_ms: ret1_at,
                    },
                    request_key: "pos-sale-3040006-ret-single",
                },
                &PgGiftCardAllocator,
                permit,
                |_, _| spark_key,
            )
            .await
            .map_err(|e| map_access_err(e, detail))?;
            after_ret1_rev = receipt.order_revision;
            Ok(())
        },
    )
    .await?;

    // Decision 006 whole-bundle return after capture.
    let ret2_cmd = DurablePosCommand {
        command_id: CMD_ACCESS_RETURN_BUNDLE_3,
        command: PosCommand {
            permission: PosPermission::ProcessReturn,
            store,
            register_id: inputs.cfg.register_id,
            session_id: SESSION_3,
            expected_revision: after_ret1_rev as u64,
            order_id: Some(ORDER_3_RETURNS as u64),
            amount_minor: Some(bundle_gross),
            effect: Some(PosCommandEffect::Return {
                line_id: 2,
                quantity_thousandths: 1_000,
                disposition: PosReturnDisposition::Restock,
                currency: cad_bytes(),
                post_close: false,
                variance_reason: None,
                refunds: vec![(PAY_3_CARD, "card".to_owned(), bundle_gross, 0)],
            }),
        },
    };
    let child_cmds = [
        (stock_key(loc, POS_VAR_CHILD_A), 111),
        (stock_key(loc, POS_VAR_CHILD_B), 112),
    ];
    run_confirmed_pos_op(
        db,
        store,
        inputs.auth.manager,
        ret2_cmd,
        ret2_at,
        "shift3_return_bundle",
        async |tx, permit, detail| {
            return_pos_bundle_line(
                tx,
                &PosReturnRequest {
                    store,
                    session_id: SESSION_3,
                    order_id: ORDER_3_RETURNS,
                    currency: Cad,
                    line_id: 2,
                    quantity: Quantity::from_thousandths(1_000, 1_i64),
                    disposition: ReturnDisposition::Restock,
                    expected_order_revision: after_ret1_rev as usize,
                    expected_stock_revision: 1,
                    catalog: inputs.catalog,
                    refund_payment_ids: &[PAY_3_REFUND_BUNDLE],
                    variance_ids: &[],
                    variance_reason: None,
                    base_command_id: 110,
                    stamp: Stamp {
                        actor: manager,
                        at_ms: ret2_at,
                    },
                    request_key: "pos-sale-3040006-ret-bundle",
                },
                &child_cmds,
                &PgGiftCardAllocator,
                permit,
            )
            .await
            .map_err(|e| map_access_err(e, detail))?;
            Ok(())
        },
    )
    .await?;

    let daily = derive_daily_summary_for_day(db, store, "2024-11-03", bounds).await?;
    let (fingerprint, recon, _) = close_archive_and_reconcile(
        db,
        inputs,
        CloseSpec {
            session_id: SESSION_3,
            shift_id: SHIFT_3,
            closed_at_ms: closed_at,
            archive_at_ms: utc_ms(2024, 11, 4, 5, 0, 0),
            bounds,
            daily: &daily,
            check_duplicate_reject: false,
        },
    )
    .await?;

    Ok(Shift3Result {
        overdue,
        fingerprint,
        recon_status: status_name(recon.status).to_owned(),
    })
}

async fn run_shift4_year_end(
    db: &mut PgConnection,
    inputs: &ShiftInputs<'_>,
) -> Outcome<Shift4Result> {
    let store = inputs.scenario.store_id;
    let loc = inputs.scenario.location_id;
    let cashier = cashier_actor(inputs.scenario);
    let manager = manager_actor(inputs.scenario);
    let opened_at = utc_ms(2025, 1, 1, 3, 0, 0); // 2024-12-31 22:00 EST
    let overdue_at = utc_ms(2025, 1, 1, 5, 30, 0); // 2025-01-01 00:30 EST
    let sale_at = utc_ms(2025, 1, 1, 5, 35, 0);
    let closed_at = utc_ms(2025, 1, 1, 6, 0, 0);
    let bounds = local_day_bounds_toronto(2025, 1, 1);

    let overdue = transaction(db, async |tx| {
        let sess = open_session(
            tx,
            &OpenSessionRequest {
                session_id: SESSION_4,
                config: inputs.cfg,
                actor: cashier,
                at_ms: opened_at,
                local_day: "2024-12-31",
                opening_float_minor: Some(10_000),
                request_key: "pos-sess-4-open",
            },
        )
        .await
        .map_err(text)?;
        record_shift_start(
            tx,
            SHIFT_4,
            &OperatorShift {
                store,
                register_id: inputs.cfg.register_id,
                session_id: SESSION_4,
                operator_person: cashier,
                started_at_ms: opened_at,
                ended_at_ms: None,
            },
            "pos-shift-4-start",
        )
        .await
        .map_err(text)?;
        Ok::<_, TxErr>(sess.is_overdue(&local_day_toronto(overdue_at), overdue_at, 24 * HOUR_MS))
    })
    .await
    .map_err(text)?;

    let mut basket =
        CounterBasket::new(BASKET_4_OVERRIDE, store, inputs.cfg.register_id).map_err(text)?;
    basket
        .add_line(lookup_basket_line(
            inputs.barcodes,
            store,
            BARCODE_TRUFFLE,
            1,
            1,
        )?)
        .map_err(text)?;
    basket
        .set_manual_override(ManualDiscountOverride {
            target: DiscountTarget::Cart,
            amount_minor: 400,
            reason: "Year-end counter appreciation comp".to_owned(),
            authorized_by: manager,
            at_ms: sale_at,
        })
        .map_err(text)?;
    let basket_rev = transaction(db, async |tx| {
        save_basket(tx, &basket, None)
            .await
            .map_err(|e| TxErr(text(e)))
    })
    .await
    .map_err(text)?;
    let quoted = quote_basket::<Cad, i64>(
        &basket,
        Cad,
        RoundAt::Line,
        |tc| treatment_for(tc, inputs.rates),
        None,
    )
    .map_err(text)?;
    let gross = quoted.cart_quote.totals.gross.minor;
    let stamp = Stamp {
        actor: cashier,
        at_ms: sale_at,
    };
    let order = Order::new(quoted.cart_quote, stamp).map_err(text)?;
    let meta = metadata_from_quote(&quoted.line_metadata);
    let stock_lines = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(units(1), stock_key(loc, POS_VAR_TRUFFLE)),
    }];
    let entries = [TenderSplitEntry {
        tender_code: "card".to_owned(),
        amount_minor: gross,
        external_ref: Some("TERM-BP-3040007".to_owned()),
        gift_card_digest: None,
        payment_id: PAY_4_CARD,
    }];

    let override_cmd = DurablePosCommand {
        command_id: CMD_ACCESS_OVERRIDE_4,
        command: PosCommand {
            permission: PosPermission::ManualDiscountOverride,
            store,
            register_id: inputs.cfg.register_id,
            session_id: SESSION_4,
            expected_revision: basket_rev,
            order_id: Some(ORDER_4_OVERRIDE as u64),
            amount_minor: Some(400),
            effect: Some(PosCommandEffect::ManualOverride {
                target: DiscountTarget::Cart,
                amount_minor: 400,
                currency: cad_bytes(),
            }),
        },
    };
    run_confirmed_pos_op(
        db,
        store,
        inputs.auth.temp_manager,
        override_cmd,
        sale_at,
        "shift4_manual_override",
        async |tx, permit, detail| {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id: inputs.cfg.register_id,
                    session_id: SESSION_4,
                    basket_id: Some(BASKET_4_OVERRIDE),
                    expected_basket_revision: Some(basket_rev),
                    order_id: ORDER_4_OVERRIDE,
                    order_number: None,
                    order: &order,
                    line_metadata: &meta,
                    channel: POS_CHANNEL,
                    stock_lines: &stock_lines,
                    bundle_lines: &[],
                    stock_expires_ms: inputs.stock_expiry_ms,
                    shortfall_overrides: &[],
                    coupon: None,
                    coupon_rule: None,
                    tier_purchase: None,
                    entries: &entries,
                    catalog: inputs.catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 1,
                    stamp,
                    request_key: "pos-sale-3040007",
                },
                &PgCouponUsageStore,
                &PgGiftCardAllocator,
                &PgBundleCatalog,
                Some(permit),
            )
            .await
            .map_err(|e| map_access_err(e, detail))?;
            Ok(())
        },
    )
    .await?;

    let daily = derive_daily_summary_for_day(db, store, "2025-01-01", bounds).await?;
    let (fingerprint, recon, _) = close_archive_and_reconcile(
        db,
        inputs,
        CloseSpec {
            session_id: SESSION_4,
            shift_id: SHIFT_4,
            closed_at_ms: closed_at,
            archive_at_ms: utc_ms(2025, 1, 2, 5, 0, 0),
            bounds,
            daily: &daily,
            check_duplicate_reject: false,
        },
    )
    .await?;

    Ok(Shift4Result {
        overdue,
        fingerprint,
        recon_status: status_name(recon.status).to_owned(),
    })
}

/// Execute the full POS workflow across leap-day, spring-forward DST, fall-back DST,
/// and year-end shifts.
pub async fn run(
    db: &mut PgConnection,
    _pool: &PgPool,
    scenario: &Scenario,
    effects: &Effects,
) -> Outcome<PosState> {
    let prior_now = effects.now_ms();
    effects.set_now_ms(scenario.milestones.feb_leap_day);

    let cfg = register_config(scenario);
    let catalog = tender_catalog()?;
    let rates = on_hst_rates(scenario)?;
    let barcodes = barcode_catalog(scenario.store_id);
    let cards = gift_cards_for(scenario.store_id);
    let expiry_ms = stock_expiry_ms(scenario);

    seed_catalog_and_inventory(db, scenario).await?;
    seed_promotions_and_gift_cards(db, scenario).await?;
    let auth = seed_register_and_access(db, scenario, &cfg).await?;

    let inputs = ShiftInputs {
        scenario,
        cfg: &cfg,
        catalog: &catalog,
        rates: &rates,
        barcodes: &barcodes,
        cards: &cards,
        auth: &auth,
        stock_expiry_ms: expiry_ms,
    };

    let s1 = run_shift1_leap_day(db, &inputs).await?;
    effects.set_now_ms(scenario.milestones.mar_dst_spring);
    let s2 = run_shift2_dst_spring(db, &inputs).await?;
    effects.set_now_ms(scenario.milestones.nov_dst_fall);
    let s3 = run_shift3_dst_fall(db, &inputs).await?;
    effects.set_now_ms(scenario.milestones.next_year_open);
    let s4 = run_shift4_year_end(db, &inputs).await?;

    // Revoke ManualDiscountOverride from the temporary operator profile while keeping
    // the operator's session live so durable replay proves check_receipt denies revoked staff.
    let revoke_at = utc_ms(2025, 1, 1, 6, 30, 0);
    let store = scenario.store_id;
    baskrel_access_postgres::run(
        db,
        store,
        ReplayVerifier,
        async |_, access: &mut Access<DurablePosCommand, ReplayVerifier>| {
            let live_admin = access.resume(auth.admin.actor(), auth.admin.key())?;
            let req = Request::Manage(Change::Replace(
                POS_PROFILE_TEMP_MANAGER,
                std::collections::BTreeSet::new(),
            ));
            let ch = access.propose(live_admin, revoke_at, revoke_at + 60_000, req.clone())?;
            access.confirm(live_admin, revoke_at + 1, ch, &ch.key(), req)?;
            Ok(())
        },
    )
    .await
    .map_err(text)?;

    // Guard against silently swallowing failed negative security/audit assertions.
    let ensure =
        |ok: bool, msg: &str| -> Outcome<()> { if ok { Ok(()) } else { Err(msg.to_owned()) } };
    ensure(s1.tier_sale_written, "shift1 tier sale row missing")?;
    ensure(
        s1.parked_reserved == 0,
        &format!("shift1 parked_reserved={}", s1.parked_reserved),
    )?;
    ensure(
        s1.parked_coupon_used == 0,
        &format!("shift1 parked_coupon_used={}", s1.parked_coupon_used),
    )?;
    ensure(s2.overdue, "shift2 overdue not detected")?;
    ensure(
        s2.partial_ok_state == "completed",
        "shift2 partial ok state mismatch",
    )?;
    ensure(
        s2.partial_abort_state == "aborted",
        "shift2 partial abort state mismatch",
    )?;
    ensure(
        s2.web_reserved == 1_000,
        &format!("shift2 web_reserved={}", s2.web_reserved),
    )?;
    ensure(
        s2.web_available == 0,
        &format!("shift2 web_available={}", s2.web_available),
    )?;
    ensure(
        s2.reclass_gc_rejected,
        "shift2 gift-card reclass not rejected",
    )?;
    ensure(
        s2.cashier_reclass_denied,
        "shift2 cashier reclass not denied",
    )?;
    ensure(
        s2.gift_receipt_hides_prices,
        "shift2 gift receipt leaked price token",
    )?;
    ensure(
        s2.z_close_duplicate_rejected,
        "shift2 duplicate z-close not rejected",
    )?;
    ensure(
        s2.variance_evidence_verified,
        "shift2 variance evidence mismatch",
    )?;
    ensure(
        s2.z_close_unchanged_after_variance,
        "shift2 z-close mutated after variance",
    )?;
    ensure(
        s2.reconcile_before == "balanced",
        &format!("shift2 reconcile_before={}", s2.reconcile_before),
    )?;
    ensure(s3.overdue, "shift3 overdue not detected")?;
    ensure(s4.overdue, "shift4 overdue not detected")?;

    effects.set_now_ms(prior_now);

    let mut state = state_for(scenario);
    state.z_close_fingerprints.insert(SESSION_1, s1.fingerprint);
    state.z_close_fingerprints.insert(SESSION_2, s2.fingerprint);
    state.z_close_fingerprints.insert(SESSION_3, s3.fingerprint);
    state.z_close_fingerprints.insert(SESSION_4, s4.fingerprint);
    state
        .reconciliation_statuses
        .insert("2024-02-29".to_owned(), s1.recon_status);
    state
        .reconciliation_statuses
        .insert("2024-03-10".to_owned(), s2.reconcile_after);
    state
        .reconciliation_statuses
        .insert("2024-11-03".to_owned(), s3.recon_status);
    state
        .reconciliation_statuses
        .insert("2025-01-01".to_owned(), s4.recon_status);
    state.shift2_reconcile_before_variance = Some(s2.reconcile_before);
    state.gift_receipt_sha256 = Some(s2.gift_receipt_sha256);
    Ok(state)
}

/// Independently derive daily completion, refund, and tender totals from persisted
/// PostgreSQL rows strictly filtered by UTC business-day `[start_ms, end_ms)` bounds
/// (independent of register-session aggregation).
async fn derive_daily_summary_for_day(
    db: &mut PgConnection,
    store: u64,
    day: &str,
    bounds: (i64, i64),
) -> Outcome<DailyCompletionSummary> {
    let gross_completed_minor: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(order_gross_minor), 0)::bigint
         FROM baskrel_pos.sales
         WHERE store_id = $1
           AND state = 'completed'
           AND settled_at_ms >= $2
           AND settled_at_ms < $3",
    )
    .bind(store as i64)
    .bind(bounds.0)
    .bind(bounds.1)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    let tender_rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT tender_code, direction, COALESCE(sum(applied_minor), 0)::bigint
         FROM baskrel_pos.sale_tenders
         WHERE store_id = $1
           AND status = 'captured'
           AND NOT post_close
           AND at_ms >= $2
           AND at_ms < $3
         GROUP BY tender_code, direction
         ORDER BY tender_code ASC, direction ASC",
    )
    .bind(store as i64)
    .bind(bounds.0)
    .bind(bounds.1)
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;

    let mut buckets = BTreeMap::<String, (i64, i64)>::new();
    let mut refunds_minor = 0_i64;
    for (code, direction, amount) in tender_rows {
        let entry = buckets.entry(code).or_insert((0, 0));
        match direction.as_str() {
            "capture" => entry.0 += amount,
            "refund" => {
                entry.1 += amount;
                refunds_minor += amount;
            }
            other => return Err(format!("unexpected tender direction {other}")),
        }
    }
    // Apply append-only tender reclassifications within the same business day window
    // so independent tender buckets match Z-close reclassification accounting.
    let reclasses: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT from_tender_code, to_tender_code, amount_minor
         FROM baskrel_pos.tender_reclassifications
         WHERE store_id = $1
           AND NOT post_close
           AND at_ms >= $2
           AND at_ms < $3
         ORDER BY reclassification_id ASC",
    )
    .bind(store as i64)
    .bind(bounds.0)
    .bind(bounds.1)
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    for (from_code, to_code, amount) in reclasses {
        buckets.entry(from_code).or_insert((0, 0)).0 -= amount;
        buckets.entry(to_code).or_insert((0, 0)).0 += amount;
    }
    let tenders = buckets
        .into_iter()
        .filter(|(_, (cap, ref_amt))| *cap != 0 || *ref_amt != 0)
        .map(|(code, (cap, ref_amt))| tender_bucket(&code, cap, ref_amt))
        .collect();
    Ok(DailyCompletionSummary {
        store,
        currency: "CAD".to_owned(),
        day: day.to_owned(),
        start_ms: bounds.0,
        end_ms: bounds.1,
        gross_completed_minor,
        refunds_minor,
        tenders,
    })
}

async fn derive_daily_summaries_from_db(
    db: &mut PgConnection,
    store: u64,
) -> Outcome<[DailyCompletionSummary; 4]> {
    Ok([
        derive_daily_summary_for_day(
            db,
            store,
            "2024-02-29",
            local_day_bounds_toronto(2024, 2, 29),
        )
        .await?,
        derive_daily_summary_for_day(
            db,
            store,
            "2024-03-10",
            local_day_bounds_toronto(2024, 3, 10),
        )
        .await?,
        derive_daily_summary_for_day(
            db,
            store,
            "2024-11-03",
            local_day_bounds_toronto(2024, 11, 3),
        )
        .await?,
        derive_daily_summary_for_day(
            db,
            store,
            "2025-01-01",
            local_day_bounds_toronto(2025, 1, 1),
        )
        .await?,
    ])
}

struct DurableReceiptBinding {
    epoch: u128,
    session_serial: u64,
    challenge_serial: u64,
    actor: Actor,
    session_expires_ms: i64,
    last_ms: i64,
}

fn expected_pos_command_spec(
    scenario: &Scenario,
    command_id: u64,
) -> Outcome<(Actor, PosPermission, u64, i64)> {
    let store = scenario.store_id;
    let manager = Actor {
        store,
        client: 3,
        person: manager_actor(scenario),
        profile: Profile::Staff(POS_PROFILE_MANAGER),
    };
    let temp_manager = Actor {
        store,
        client: 4,
        person: temp_manager_actor(scenario),
        profile: Profile::Staff(POS_PROFILE_TEMP_MANAGER),
    };
    match command_id {
        CMD_ACCESS_ABORT_2 => Ok((
            manager,
            PosPermission::ProcessReturn,
            ORDER_2_PARTIAL_ABORT as u64,
            utc_ms(2024, 3, 10, 7, 50, 0) + 30_000 + 1,
        )),
        CMD_ACCESS_RECLASS_2 => Ok((
            manager,
            PosPermission::TenderReclassify,
            ORDER_2_SHORTFALL as u64,
            utc_ms(2024, 3, 10, 8, 10, 0) + 10_000 + 1,
        )),
        CMD_ACCESS_VARIANCE_2 => Ok((
            manager,
            PosPermission::RecordPostCloseVariance,
            SESSION_2,
            utc_ms(2024, 3, 11, 4, 30, 0) + 1,
        )),
        CMD_ACCESS_RETURN_SINGLE_3 => Ok((
            manager,
            PosPermission::ProcessReturn,
            ORDER_3_RETURNS as u64,
            utc_ms(2024, 11, 3, 8, 0, 0) + 1,
        )),
        CMD_ACCESS_RETURN_BUNDLE_3 => Ok((
            manager,
            PosPermission::ProcessReturn,
            ORDER_3_RETURNS as u64,
            utc_ms(2024, 11, 3, 8, 15, 0) + 1,
        )),
        CMD_ACCESS_OVERRIDE_4 => Ok((
            temp_manager,
            PosPermission::ManualDiscountOverride,
            ORDER_4_OVERRIDE as u64,
            utc_ms(2025, 1, 1, 5, 35, 0) + 1,
        )),
        other => Err(format!("unknown durable POS command id {other}")),
    }
}

/// Resolve the expected actor, live session, and original confirmation challenge
/// strictly from scenario constants and immutable `baskrel_access.audit` +
/// `baskrel_access.sessions` records — NEVER reading `baskrel_access.receipts`.
async fn load_durable_receipt_binding(
    db: &mut PgConnection,
    scenario: &Scenario,
    command_id: u64,
) -> Outcome<DurableReceiptBinding> {
    let store = scenario.store_id;
    let (actor, permission, target, confirmed_at_ms) =
        expected_pos_command_spec(scenario, command_id)?;
    let profile_code = match actor.profile {
        Profile::Admin => -1_i64,
        Profile::Staff(id) => id as i64,
    };
    let (epoch_bytes, last_ms): (Vec<u8>, i64) =
        sqlx::query_as("SELECT epoch, last_ms FROM baskrel_access.authorities WHERE store = $1")
            .bind(store as i64)
            .fetch_one(&mut *db)
            .await
            .map_err(text)?;
    let epoch_arr: [u8; 16] = epoch_bytes
        .try_into()
        .map_err(|_| "invalid authority epoch length".to_owned())?;
    let epoch = u128::from_be_bytes(epoch_arr);

    let sessions: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT serial, expires_ms
         FROM baskrel_access.sessions
         WHERE store = $1 AND person = $2 AND profile = $3 AND client = $4",
    )
    .bind(store as i64)
    .bind(actor.person as i64)
    .bind(profile_code)
    .bind(actor.client as i64)
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    if sessions.len() != 1 {
        return Err(format!(
            "expected exactly 1 live session for command {command_id}, found {}",
            sessions.len()
        ));
    }
    let (session_serial, session_expires_ms) = sessions[0];

    let operation = format!("operation:{}", DurablePosPermission(permission).code());
    let challenges: Vec<i64> = sqlx::query_scalar(
        "SELECT challenge::bigint
         FROM baskrel_access.audit
         WHERE store = $1
           AND person = $2::text::numeric
           AND profile = $3::text::numeric
           AND client = $4::text::numeric
           AND stage = 'confirm'
           AND operation = $5
           AND target = $6::text::numeric
           AND at_ms = $7
           AND outcome = 'allowed'",
    )
    .bind(store as i64)
    .bind(actor.person.to_string())
    .bind(profile_code.to_string())
    .bind(actor.client.to_string())
    .bind(&operation)
    .bind(target.to_string())
    .bind(confirmed_at_ms)
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    if challenges.len() != 1 {
        return Err(format!(
            "expected exactly 1 confirmation audit row for command {command_id}, found {}",
            challenges.len()
        ));
    }
    let challenge_serial = challenges[0];

    Ok(DurableReceiptBinding {
        epoch,
        session_serial: session_serial as u64,
        challenge_serial: challenge_serial as u64,
        actor,
        session_expires_ms,
        last_ms,
    })
}

fn shift3_sale_totals(scenario: &Scenario) -> Outcome<(i64, i64)> {
    let rates = on_hst_rates(scenario)?;
    let mut basket = CounterBasket::new(
        BASKET_3_RETURNS,
        scenario.store_id,
        register_id_for(scenario),
    )
    .map_err(text)?;
    basket
        .add_line(simple_catalog_line(
            1,
            POS_VAR_SPARK,
            "BP-POS-SPARK-4PK",
            "Spruce Tip Sparkling Water 4-Pack",
            PRICE_SPARK,
            "zero_rated",
            1,
        ))
        .map_err(text)?;
    basket
        .add_line(simple_catalog_line(
            2,
            POS_VAR_BUNDLE,
            "BP-POS-BOX-PANTRY",
            "Build-Your-Own Pantry Box",
            PRICE_BUNDLE,
            "taxable",
            1,
        ))
        .map_err(text)?;
    let quoted = quote_basket::<Cad, i64>(
        &basket,
        Cad,
        RoundAt::Line,
        |tc| treatment_for(tc, &rates),
        None,
    )
    .map_err(text)?;
    Ok((
        quoted.cart_quote.totals.gross.minor,
        quoted.cart_quote.lines[1].assessment.gross.minor,
    ))
}

/// Independently reconstruct the expected durable POS command from scenario and
/// deterministic workflow constants without decoding `baskrel_access.receipts.terms`.
fn reconstruct_durable_pos_command(
    scenario: &Scenario,
    command_id: u64,
) -> Outcome<DurablePosCommand> {
    let store = scenario.store_id;
    let register_id = register_id_for(scenario);
    let command = match command_id {
        CMD_ACCESS_ABORT_2 => PosCommand {
            permission: PosPermission::ProcessReturn,
            store,
            register_id,
            session_id: SESSION_2,
            expected_revision: 1,
            order_id: Some(ORDER_2_PARTIAL_ABORT as u64),
            amount_minor: Some(500),
            effect: Some(PosCommandEffect::AbortPaid {
                order_id: ORDER_2_PARTIAL_ABORT as u64,
                session_id: SESSION_2,
                currency: cad_bytes(),
                post_close: false,
                variance_reason: None,
                refunds: vec![(PAY_2_ABORT_CASH, "cash".to_owned(), 500, 500)],
            }),
        },
        CMD_ACCESS_RECLASS_2 => PosCommand {
            permission: PosPermission::TenderReclassify,
            store,
            register_id,
            session_id: SESSION_2,
            expected_revision: 2,
            order_id: Some(ORDER_2_SHORTFALL as u64),
            amount_minor: Some(PRICE_HONEY),
            effect: Some(PosCommandEffect::Reclassify {
                original_payment_id: PAY_2_SHORTFALL_CASH,
                from_tender_code: "cash".to_owned(),
                to_tender_code: "card".to_owned(),
                amount_minor: PRICE_HONEY,
                currency: cad_bytes(),
                post_close: false,
            }),
        },
        CMD_ACCESS_VARIANCE_2 => PosCommand {
            permission: PosPermission::RecordPostCloseVariance,
            store,
            register_id,
            session_id: SESSION_2,
            // open(0) -> abort cash sale(1) -> abort cash refund(2) -> shortfall cash sale(3) -> close(4).
            expected_revision: 4,
            order_id: None,
            amount_minor: Some(VARIANCE_2_DELTA_MINOR),
            effect: Some(PosCommandEffect::PostCloseVariance {
                order_id: None,
                tender_code: None,
                delta_minor: VARIANCE_2_DELTA_MINOR,
                currency: cad_bytes(),
            }),
        },
        CMD_ACCESS_RETURN_SINGLE_3 => PosCommand {
            permission: PosPermission::ProcessReturn,
            store,
            register_id,
            session_id: SESSION_3,
            expected_revision: 2,
            order_id: Some(ORDER_3_RETURNS as u64),
            amount_minor: Some(PRICE_SPARK),
            effect: Some(PosCommandEffect::Return {
                line_id: 1,
                quantity_thousandths: 1_000,
                disposition: PosReturnDisposition::Restock,
                currency: cad_bytes(),
                post_close: false,
                variance_reason: None,
                refunds: vec![(PAY_3_CARD, "card".to_owned(), PRICE_SPARK, 0)],
            }),
        },
        CMD_ACCESS_RETURN_BUNDLE_3 => {
            let (_, bundle_gross) = shift3_sale_totals(scenario)?;
            PosCommand {
                permission: PosPermission::ProcessReturn,
                store,
                register_id,
                session_id: SESSION_3,
                expected_revision: 4,
                order_id: Some(ORDER_3_RETURNS as u64),
                amount_minor: Some(bundle_gross),
                effect: Some(PosCommandEffect::Return {
                    line_id: 2,
                    quantity_thousandths: 1_000,
                    disposition: PosReturnDisposition::Restock,
                    currency: cad_bytes(),
                    post_close: false,
                    variance_reason: None,
                    refunds: vec![(PAY_3_CARD, "card".to_owned(), bundle_gross, 0)],
                }),
            }
        }
        CMD_ACCESS_OVERRIDE_4 => PosCommand {
            permission: PosPermission::ManualDiscountOverride,
            store,
            register_id,
            session_id: SESSION_4,
            // CounterBasket::new(0) -> add_line(1) -> set_manual_override(2).
            expected_revision: 2,
            order_id: Some(ORDER_4_OVERRIDE as u64),
            amount_minor: Some(400),
            effect: Some(PosCommandEffect::ManualOverride {
                target: DiscountTarget::Cart,
                amount_minor: 400,
                currency: cad_bytes(),
            }),
        },
        other => return Err(format!("unknown durable POS command id {other}")),
    };
    Ok(DurablePosCommand {
        command_id,
        command,
    })
}

fn expected_audit_for(
    scenario: &Scenario,
    command_id: u64,
    binding: &DurableReceiptBinding,
    outcome: &str,
    expected_ms: i64,
) -> Outcome<ExpectedAccessAudit> {
    let (actor, permission, target, _) = expected_pos_command_spec(scenario, command_id)?;
    let actor_profile = match actor.profile {
        Profile::Admin => -1,
        Profile::Staff(id) => id as i64,
    };
    Ok(ExpectedAccessAudit {
        store: actor.store,
        actor_person: actor.person,
        actor_profile,
        actor_client: actor.client,
        stage: "direct",
        operation: format!("operation:{}", DurablePosPermission(permission).code()),
        target: Some(target),
        challenge_serial: Some(binding.challenge_serial),
        outcome: outcome.to_owned(),
        expected_ms,
    })
}

/// Strictly scoped in-memory permit helper used ONLY for direct adapter-idempotency
/// replay tests without mutating `baskrel_access.*` database tables.
fn scoped_adapter_permit(
    scenario: &Scenario,
    actor_person: u64,
    cmd: DurablePosCommand,
    at_ms: i64,
) -> Outcome<Authorized<DurablePosCommand>> {
    let store = scenario.store_id;
    let perm = DurablePosPermission(cmd.command.permission);
    let mut local = Access::<DurablePosCommand, ReplayVerifier>::bootstrap(
        store,
        actor_person,
        [perm],
        900 + store as u128,
        ReplayVerifier,
    );
    let s = local
        .sign_in(
            Actor {
                store,
                client: 9,
                person: actor_person,
                profile: Profile::Admin,
            },
            at_ms,
            at_ms + 120_000,
        )
        .map_err(text)?;
    let ch = local
        .propose(s, at_ms + 1, at_ms + 60_000, Request::Perform(cmd.clone()))
        .map_err(text)?;
    match local
        .confirm(s, at_ms + 2, ch, &ch.key(), Request::Perform(cmd))
        .map_err(text)?
    {
        baskrel_access::Outcome::Permit(p) => Ok(p),
        _ => Err("unexpected access outcome for scoped adapter replay permit".to_owned()),
    }
}

async fn verify_locked_pos_terms(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    scenario: &Scenario,
    binding: &DurableReceiptBinding,
    command_id: u64,
    expected: &PosCommand,
) -> Result<(), baskrel_access_postgres::Error> {
    let store_i64 = scenario.store_id as i64;
    let register_i64 = register_id_for(scenario) as i64;
    use baskrel_access_postgres::Error::Invalid as invalid;
    let verify_sale_binding = async |tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
                                     order_id: i64,
                                     expected_session: u64|
           -> Result<
        (Option<i64>, Option<i64>, String),
        baskrel_access_postgres::Error,
    > {
        let ord_currency: Option<String> = sqlx::query_scalar(
            "SELECT currency FROM baskrel_orders.orders WHERE order_id = $1 FOR UPDATE",
        )
        .bind(order_id)
        .fetch_optional(&mut **tx)
        .await?;
        if ord_currency.as_deref() != Some("CAD") {
            return Err(baskrel_access_postgres::Error::Missing);
        }
        type SaleRow = (i64, i64, String, Option<i64>, Option<i64>, String);
        let sale: Option<SaleRow> = sqlx::query_as(
            "SELECT register_id, opened_session_id, currency, basket_id, basket_revision, state
             FROM baskrel_pos.sales
             WHERE store_id = $1 AND order_id = $2
             FOR UPDATE",
        )
        .bind(store_i64)
        .bind(order_id)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((reg, opened_sess, sale_curr, basket_id, basket_rev, state)) = sale else {
            return Err(baskrel_access_postgres::Error::Missing);
        };
        if reg != register_i64 || opened_sess != expected_session as i64 || sale_curr != "CAD" {
            return Err(invalid);
        }
        Ok((basket_id, basket_rev, state))
    };

    match (command_id, expected.effect.as_ref()) {
        (
            CMD_ACCESS_ABORT_2,
            Some(PosCommandEffect::AbortPaid {
                order_id,
                session_id,
                currency,
                post_close,
                variance_reason,
                refunds,
            }),
        ) => {
            let (_, _, sale_state) = verify_sale_binding(tx, *order_id as i64, *session_id).await?;
            if sale_state != "aborted" || currency != &cad_bytes() {
                return Err(invalid);
            }
            let row: Option<(i64, i64, i64, bool, Option<String>, String)> = sqlx::query_as(
                "SELECT session_id, register_id, order_revision, post_close,
                        variance_reason, refunds_json::text
                 FROM baskrel_pos.abort_receipts
                 WHERE store_id = $1 AND order_id = $2",
            )
            .bind(store_i64)
            .bind(*order_id as i64)
            .fetch_optional(&mut **tx)
            .await?;
            let Some((sess, reg, order_rev, persisted_post_close, persisted_var, refunds_raw)) =
                row
            else {
                return Err(baskrel_access_postgres::Error::Missing);
            };
            let persisted_refunds: Vec<serde_json::Value> =
                serde_json::from_str(&refunds_raw).map_err(|_| invalid)?;
            if sess != *session_id as i64
                || reg != register_i64
                || order_rev != expected.expected_revision as i64
                || persisted_post_close != *post_close
                || persisted_var.as_deref() != variance_reason.as_deref()
                || persisted_refunds.len() != refunds.len()
            {
                return Err(invalid);
            }
            for (got, (pay_id, code, applied, physical)) in
                persisted_refunds.iter().zip(refunds.iter())
            {
                if got
                    .get("capture_payment_id")
                    .and_then(serde_json::Value::as_u64)
                    != Some(*pay_id)
                    || got.get("tender_code").and_then(serde_json::Value::as_str)
                        != Some(code.as_str())
                    || got.get("applied_minor").and_then(serde_json::Value::as_i64)
                        != Some(*applied)
                    || got
                        .get("physical_minor")
                        .and_then(serde_json::Value::as_i64)
                        != Some(*physical)
                {
                    return Err(invalid);
                }
            }
        }
        (
            CMD_ACCESS_RECLASS_2,
            Some(PosCommandEffect::Reclassify {
                original_payment_id,
                from_tender_code,
                to_tender_code,
                amount_minor,
                currency,
                post_close,
            }),
        ) => {
            let order_id = expected.order_id.ok_or(invalid)? as i64;
            let _ = verify_sale_binding(tx, order_id, expected.session_id).await?;
            if currency != &cad_bytes() {
                return Err(invalid);
            }
            let row: Option<(i64, String, String, String, i64, bool)> = sqlx::query_as(
                "SELECT order_id, payment_id::text, from_tender_code, to_tender_code,
                        amount_minor, post_close
                 FROM baskrel_pos.tender_reclassifications
                 WHERE store_id = $1 AND reclassification_id = $2",
            )
            .bind(store_i64)
            .bind(RECLASS_2_ID as i64)
            .fetch_optional(&mut **tx)
            .await?;
            let Some((persisted_ord, pay_id, from_code, to_code, amt, persisted_post_close)) = row
            else {
                return Err(baskrel_access_postgres::Error::Missing);
            };
            if persisted_ord != order_id
                || pay_id != original_payment_id.to_string()
                || from_code != *from_tender_code
                || to_code != *to_tender_code
                || amt != *amount_minor
                || persisted_post_close != *post_close
            {
                return Err(invalid);
            }
            let tender: Option<(String, i64)> = sqlx::query_as(
                "SELECT tender_code, applied_minor
                 FROM baskrel_pos.sale_tenders
                 WHERE store_id = $1 AND order_id = $2 AND payment_id = $3::text::numeric",
            )
            .bind(store_i64)
            .bind(order_id)
            .bind(original_payment_id.to_string())
            .fetch_optional(&mut **tx)
            .await?;
            if tender.as_ref().map(|(c, a)| (c.as_str(), *a))
                != Some((from_tender_code.as_str(), *amount_minor))
            {
                return Err(invalid);
            }
        }
        (
            CMD_ACCESS_VARIANCE_2,
            Some(PosCommandEffect::PostCloseVariance {
                order_id,
                tender_code,
                delta_minor,
                currency,
            }),
        ) => {
            if currency != &cad_bytes() {
                return Err(invalid);
            }
            let sess_row: Option<(i64, String, String, i64)> = sqlx::query_as(
                "SELECT register_id, currency, status, revision
                 FROM baskrel_pos.sessions
                 WHERE store_id = $1 AND session_id = $2
                 FOR UPDATE",
            )
            .bind(store_i64)
            .bind(SESSION_2 as i64)
            .fetch_optional(&mut **tx)
            .await?;
            let Some((reg, sess_curr, status, rev)) = sess_row else {
                return Err(baskrel_access_postgres::Error::Missing);
            };
            if reg != register_i64
                || sess_curr != "CAD"
                || status != "closed"
                || rev != expected.expected_revision as i64
            {
                return Err(invalid);
            }
            type VarRow = (i64, i64, i64, Option<i64>, Option<String>, i64, i64);
            let var_row: Option<VarRow> = sqlx::query_as(
                "SELECT variance_id, register_id, session_id, order_id, tender_code, delta_minor,
                        recorded_by
                 FROM baskrel_pos.post_close_variances
                 WHERE store_id = $1 AND variance_id = $2",
            )
            .bind(store_i64)
            .bind(VARIANCE_2_ID as i64)
            .fetch_optional(&mut **tx)
            .await?;
            let Some((v_id, v_reg, v_sess, v_ord, v_tender, v_delta, v_recorded_by)) = var_row
            else {
                return Err(baskrel_access_postgres::Error::Missing);
            };
            let expected_person = i64::try_from(binding.actor.person).map_err(|_| invalid)?;
            if v_id != VARIANCE_2_ID as i64
                || v_reg != register_i64
                || v_sess != SESSION_2 as i64
                || v_ord != order_id.map(|id| id as i64)
                || v_tender.as_deref() != tender_code.as_deref()
                || v_delta != *delta_minor
                || v_recorded_by != expected_person
            {
                return Err(invalid);
            }
        }
        (
            CMD_ACCESS_RETURN_SINGLE_3 | CMD_ACCESS_RETURN_BUNDLE_3,
            Some(PosCommandEffect::Return {
                line_id,
                quantity_thousandths,
                disposition,
                currency,
                post_close,
                variance_reason,
                refunds,
            }),
        ) => {
            let order_id = expected.order_id.ok_or(invalid)? as i64;
            let (_, _, sale_state) = verify_sale_binding(tx, order_id, expected.session_id).await?;
            if sale_state != "completed" || currency != &cad_bytes() {
                return Err(invalid);
            }
            let (expected_capture_gross, _) = shift3_sale_totals(scenario).map_err(|_| invalid)?;
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct PersistedReturnAlloc {
                refund_payment_id: u64,
                capture_payment_id: u64,
                tender_code: String,
                tender_kind: TenderKind,
                tendered_minor: i64,
                applied_minor: i64,
                rounding_delta_minor: i64,
                variance_id: Option<u64>,
            }
            let (req_key, expected_refund_ids, expected_order_cmd_id, disp_str) = (
                if command_id == CMD_ACCESS_RETURN_SINGLE_3 {
                    "pos-sale-3040006-ret-single"
                } else {
                    "pos-sale-3040006-ret-bundle"
                },
                if command_id == CMD_ACCESS_RETURN_SINGLE_3 {
                    &[PAY_3_REFUND_SINGLE][..]
                } else {
                    &[PAY_3_REFUND_BUNDLE][..]
                },
                if command_id == CMD_ACCESS_RETURN_SINGLE_3 {
                    100_i64
                } else {
                    110_i64
                },
                match disposition {
                    PosReturnDisposition::Restock => "restock",
                    PosReturnDisposition::Discard => "discard",
                    PosReturnDisposition::Quarantine => "quarantine",
                },
            );
            type RetRow = (
                i64,
                i64,
                i64,
                i64,
                i64,
                i64,
                String,
                i64,
                String,
                i64,
                bool,
                Option<String>,
                String,
                String,
            );
            let row: Option<RetRow> = sqlx::query_as(
                "SELECT order_id, order_revision, final_order_revision, order_command_id,
                        session_id, register_id, line_id::text, quantity_thousandths,
                        disposition, refund_amount_minor, post_close, variance_reason,
                        refund_allocations_json::text, variance_ids_json::text
                 FROM baskrel_pos.return_receipts
                 WHERE store_id = $1 AND request_key = $2",
            )
            .bind(store_i64)
            .bind(req_key)
            .fetch_optional(&mut **tx)
            .await?;
            let Some((
                r_ord,
                r_rev,
                r_final_rev,
                r_order_cmd_id,
                r_sess,
                r_reg,
                r_line,
                r_qty,
                r_disp,
                r_amt,
                r_post_close,
                r_var_reason,
                allocs_raw,
                var_ids_raw,
            )) = row
            else {
                return Err(baskrel_access_postgres::Error::Missing);
            };
            let allocs: Vec<PersistedReturnAlloc> =
                serde_json::from_str(&allocs_raw).map_err(|_| invalid)?;
            let var_ids: Vec<u64> = serde_json::from_str(&var_ids_raw).map_err(|_| invalid)?;
            let expected_ret_rev = (expected.expected_revision + 1) as i64;
            let expected_final_rev = (expected.expected_revision + 1 + refunds.len() as u64) as i64;
            let expected_person = i64::try_from(binding.actor.person).map_err(|_| invalid)?;
            if r_ord != order_id
                || r_rev != expected_ret_rev
                || r_final_rev != expected_final_rev
                || r_order_cmd_id != expected_order_cmd_id
                || r_sess != expected.session_id as i64
                || r_reg != register_i64
                || r_line != line_id.to_string()
                || r_qty != *quantity_thousandths
                || r_disp != disp_str
                || Some(r_amt) != expected.amount_minor
                || r_post_close != *post_close
                || r_var_reason.as_deref() != variance_reason.as_deref()
                || !var_ids.is_empty()
                || allocs.len() != refunds.len()
                || allocs.len() != expected_refund_ids.len()
            {
                return Err(invalid);
            }
            type CaptureTenderRow = (String, String, i64, String, String, i64, i64, bool);
            type RefundTenderRow = (
                Option<String>,
                String,
                String,
                i64,
                String,
                String,
                i64,
                i64,
                i64,
                bool,
                i64,
                String,
            );
            for ((got, (pay_id, code, applied, expected_physical_cash)), expected_refund_id) in
                allocs
                    .iter()
                    .zip(refunds.iter())
                    .zip(expected_refund_ids.iter())
            {
                let cap_row: Option<CaptureTenderRow> = sqlx::query_as(
                    "SELECT direction, status, session_id, tender_code, tender_kind,
                            tendered_minor, applied_minor, (gift_card_digest IS NULL)
                     FROM baskrel_pos.sale_tenders
                     WHERE store_id = $1 AND order_id = $2 AND payment_id = $3::text::numeric",
                )
                .bind(store_i64)
                .bind(order_id)
                .bind(pay_id.to_string())
                .fetch_optional(&mut **tx)
                .await?;
                let Some((
                    cap_dir,
                    cap_status,
                    cap_sess,
                    cap_code,
                    cap_kind,
                    cap_tendered,
                    cap_applied,
                    cap_no_gc,
                )) = cap_row
                else {
                    return Err(baskrel_access_postgres::Error::Missing);
                };
                if cap_dir != "capture"
                    || cap_status != "captured"
                    || cap_sess != expected.session_id as i64
                    || cap_code != *code
                    || cap_kind != "external_terminal"
                    || cap_tendered != expected_capture_gross
                    || cap_applied != expected_capture_gross
                    || !cap_no_gc
                {
                    return Err(invalid);
                }

                // Match Core (`baskrel_pos_postgres::checkout`): bind to the original
                // capture's `ExternalTerminal` kind, require exact noncash amount and
                // zero rounding, and reconstruct physical cash as 0.
                let physical_cash_minor = if got.tender_kind == TenderKind::Cash {
                    got.tendered_minor
                } else {
                    0
                };
                if got.refund_payment_id != *expected_refund_id
                    || got.capture_payment_id != *pay_id
                    || got.tender_code != *code
                    || got.tender_kind != TenderKind::ExternalTerminal
                    || got.tendered_minor != *applied
                    || got.applied_minor != *applied
                    || got.rounding_delta_minor != 0
                    || physical_cash_minor != *expected_physical_cash
                    || got.variance_id.is_some()
                {
                    return Err(invalid);
                }

                let refund_row: Option<RefundTenderRow> = sqlx::query_as(
                    "SELECT parent_payment_id::text, direction, status, session_id, tender_code,
                            tender_kind, tendered_minor, applied_minor, rounding_delta_minor,
                            post_close, actor, request_key
                     FROM baskrel_pos.sale_tenders
                     WHERE store_id = $1 AND order_id = $2 AND payment_id = $3::text::numeric",
                )
                .bind(store_i64)
                .bind(order_id)
                .bind(expected_refund_id.to_string())
                .fetch_optional(&mut **tx)
                .await?;
                let Some((
                    t_parent,
                    t_dir,
                    t_status,
                    t_sess,
                    t_code,
                    t_kind,
                    t_tendered,
                    t_applied,
                    t_rounding,
                    t_post_close,
                    t_actor,
                    t_req_key,
                )) = refund_row
                else {
                    return Err(baskrel_access_postgres::Error::Missing);
                };
                if t_parent.as_deref() != Some(pay_id.to_string().as_str())
                    || t_dir != "refund"
                    || t_status != "captured"
                    || t_sess != expected.session_id as i64
                    || t_code != *code
                    || t_kind != cap_kind
                    || t_tendered != *applied
                    || t_applied != *applied
                    || t_rounding != 0
                    || t_post_close != *post_close
                    || t_actor != expected_person
                    || t_req_key != req_key
                {
                    return Err(invalid);
                }
            }
        }
        (
            CMD_ACCESS_OVERRIDE_4,
            Some(PosCommandEffect::ManualOverride {
                target,
                amount_minor,
                currency,
            }),
        ) => {
            if currency != &cad_bytes() {
                return Err(invalid);
            }
            let (basket_id, basket_rev, _) =
                verify_sale_binding(tx, ORDER_4_OVERRIDE, SESSION_4).await?;
            if basket_id != Some(BASKET_4_OVERRIDE as i64)
                || basket_rev != Some(expected.expected_revision as i64)
            {
                return Err(invalid);
            }
            let basket_row: Option<(i64, String, i64, Option<String>)> = sqlx::query_as(
                "SELECT register_id, status, revision, manual_override_json::text
                 FROM baskrel_pos.baskets
                 WHERE store_id = $1 AND basket_id = $2
                 FOR UPDATE",
            )
            .bind(store_i64)
            .bind(BASKET_4_OVERRIDE as i64)
            .fetch_optional(&mut **tx)
            .await?;
            let Some((b_reg, b_status, b_rev, ov_raw)) = basket_row else {
                return Err(baskrel_access_postgres::Error::Missing);
            };
            let ov_json = ov_raw.ok_or(invalid)?;
            let ov: ManualDiscountOverride = serde_json::from_str(&ov_json).map_err(|_| invalid)?;
            // `baskrel_pos.sales.basket_revision` stores the pre-commit revision (2),
            // whereas `mark_committed` bumps `baskrel_pos.baskets.revision` to 3.
            if b_reg != register_i64
                || b_status != "committed"
                || b_rev != (expected.expected_revision + 1) as i64
                || ov.authorized_by != binding.actor.person
                || ov.target != *target
                || ov.amount_minor != *amount_minor
            {
                return Err(invalid);
            }
        }
        _ => return Err(invalid),
    }
    Ok(())
}

async fn replay_durable_pos_command(
    db: &mut PgConnection,
    scenario: &Scenario,
    command_id: u64,
    binding: &DurableReceiptBinding,
    expected_ms: i64,
) -> Result<Delivery, baskrel_access_postgres::Error> {
    let store = scenario.store_id;
    baskrel_access_postgres::run(
        db,
        store,
        ReplayVerifier,
        async |tx, access: &mut Access<DurablePosCommand, ReplayVerifier>| {
            // Reconstruct the independent expectation, then lock authoritative application
            // rows and verify every persisted material term BEFORE calling `execute()`.
            let expected_cmd = reconstruct_durable_pos_command(scenario, command_id)
                .map_err(|_| baskrel_access_postgres::Error::Invalid)?;
            verify_locked_pos_terms(tx, scenario, binding, command_id, &expected_cmd.command)
                .await?;
            let live = access.resume(binding.actor, (binding.epoch, binding.session_serial))?;
            baskrel_access_postgres::execute(
                tx,
                access,
                Confirmation {
                    session: live,
                    challenge: (binding.epoch, binding.challenge_serial),
                    proof: &(binding.epoch, binding.challenge_serial),
                    now_ms: expected_ms,
                    current: expected_cmd,
                },
                async |_, _| Err(baskrel_access_postgres::Error::Invalid),
            )
            .await
        },
    )
    .await
}

/// Read and record deterministic POS observations directly from PostgreSQL.
pub async fn observe(
    db: &mut PgConnection,
    scenario: &Scenario,
    state: &PosState,
    seen: &mut Seen,
) -> Outcome<()> {
    let store = scenario.store_id;
    let loc = state.location_id;
    let dailies = derive_daily_summaries_from_db(db, store).await?;

    let (spring_start, spring_end) = local_day_bounds_toronto(2024, 3, 10);
    let (fall_start, fall_end) = local_day_bounds_toronto(2024, 11, 3);
    record(
        seen,
        "pos/dst/spring_day_hours".into(),
        json!((spring_end - spring_start) / HOUR_MS),
    )?;
    record(
        seen,
        "pos/dst/fall_day_hours".into(),
        json!((fall_end - fall_start) / HOUR_MS),
    )?;

    let (overdue2, overdue3, overdue4) = transaction(db, async |tx| {
        let s2 = load_session(tx, store, SESSION_2).await.map_err(text)?;
        let s3 = load_session(tx, store, SESSION_3).await.map_err(text)?;
        let s4 = load_session(tx, store, SESSION_4).await.map_err(text)?;
        let check = |s: &baskrel_pos::session::RegisterSession, at_ms: i64| {
            let day = local_day_toronto(at_ms);
            day != s.opened_local_day() || at_ms.saturating_sub(s.opened_at_ms()) >= 24 * HOUR_MS
        };
        Ok::<_, TxErr>((
            check(&s2, utc_ms(2024, 3, 10, 7, 30, 0)),
            check(&s3, utc_ms(2024, 11, 3, 6, 30, 0)),
            check(&s4, utc_ms(2025, 1, 1, 5, 30, 0)),
        ))
    })
    .await
    .map_err(text)?;
    record(seen, "pos/shift2/overdue_detected".into(), json!(overdue2))?;
    record(seen, "pos/shift3/overdue_detected".into(), json!(overdue3))?;
    record(seen, "pos/shift4/overdue_detected".into(), json!(overdue4))?;

    let parked_still_parked: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM baskrel_pos.baskets
             WHERE store_id = $1 AND basket_id = $2 AND status = 'parked'
         )",
    )
    .bind(store as i64)
    .bind(state.parked_basket_id as i64)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    let parked_inventory_holds: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_inventory.reservations
         WHERE request_key LIKE $1 OR (channel = $2 AND state = 'held')",
    )
    .bind(format!("%{}%", state.parked_basket_id))
    .bind(POS_CHANNEL)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    let (active_coupon_used, _) = transaction(db, async |tx| {
        count_active_usage(tx, store, POS_COUPON_ID, None)
            .await
            .map_err(|e| TxErr(text(e)))
    })
    .await
    .map_err(text)?;
    record(
        seen,
        "pos/shift1/parked_basket_still_parked".into(),
        json!(parked_still_parked),
    )?;
    record(
        seen,
        "pos/shift1/parked_inventory_holds".into(),
        json!(parked_inventory_holds),
    )?;
    record(
        seen,
        "pos/shift1/active_coupon_used".into(),
        json!(active_coupon_used),
    )?;

    let (db_gross_main, db_rounding_delta): (i64, i64) = sqlx::query_as(
        "SELECT order_gross_minor, cash_rounding_delta_minor
         FROM baskrel_pos.sales
         WHERE store_id = $1 AND order_id = $2",
    )
    .bind(store as i64)
    .bind(ORDER_1_MAIN)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    let shift1_tenders: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT tender_code, applied_minor, rounding_delta_minor
         FROM baskrel_pos.sale_tenders
         WHERE store_id = $1 AND order_id = $2 AND direction = 'capture'
         ORDER BY payment_id",
    )
    .bind(store as i64)
    .bind(ORDER_1_MAIN)
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    let mut gift_card_legs = 0usize;
    let mut card_legs = 0usize;
    let mut cash_legs = Vec::new();
    let mut non_cash_legs = 0usize;
    let mut non_cash_rounding_zero = true;
    for (code, _applied, delta) in &shift1_tenders {
        match code.as_str() {
            "cash" => cash_legs.push(*delta),
            "gift_card" => {
                gift_card_legs += 1;
                non_cash_legs += 1;
                if *delta != 0 {
                    non_cash_rounding_zero = false;
                }
            }
            "card" => {
                card_legs += 1;
                non_cash_legs += 1;
                if *delta != 0 {
                    non_cash_rounding_zero = false;
                }
            }
            _ => {
                non_cash_legs += 1;
                if *delta != 0 {
                    non_cash_rounding_zero = false;
                }
            }
        }
    }
    if cash_legs.len() != 1 {
        return Err(format!(
            "expected exactly 1 cash leg on Shift 1 main sale, got {}",
            cash_legs.len()
        ));
    }
    if non_cash_legs < 1 {
        return Err("expected at least 1 non-cash leg on Shift 1 main sale".to_owned());
    }
    let cash_tender_rounding = Some(cash_legs[0]);
    let tenders_exact_verified = shift1_tenders.len() == 4
        && gift_card_legs == 2
        && card_legs == 1
        && cash_legs == vec![-1]
        && non_cash_rounding_zero;
    let shift1_tenders_exact: Vec<Value> = shift1_tenders
        .iter()
        .map(|(code, applied, delta)| {
            json!({
                "tender_code": code,
                "applied_minor": applied,
                "rounding_delta_minor": delta,
            })
        })
        .collect();
    let tier_written: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM baskrel_pos.sale_tiers
         WHERE store_id = $1 AND order_id = $2 AND schedule_id = $3)",
    )
    .bind(store as i64)
    .bind(ORDER_1_TIER)
    .bind(POS_TIER_SCHEDULE_ID as i64)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    record(
        seen,
        "pos/shift1/cash_rounding_delta_minor".into(),
        json!(db_rounding_delta),
    )?;
    record(
        seen,
        "pos/shift1/cash_tender_rounding_delta_minor".into(),
        json!(cash_tender_rounding),
    )?;
    record(
        seen,
        "pos/shift1/non_cash_rounding_zero".into(),
        json!(non_cash_rounding_zero),
    )?;
    record(
        seen,
        "pos/shift1/tenders_exact_verified".into(),
        json!(tenders_exact_verified),
    )?;
    record(
        seen,
        "pos/shift1/tenders_exact".into(),
        json!(shift1_tenders_exact),
    )?;
    record(
        seen,
        "pos/shift1/sale_gross_minor".into(),
        json!(db_gross_main),
    )?;
    record(
        seen,
        "pos/shift1/tier_sale_written".into(),
        json!(tier_written),
    )?;

    let partial_ok_state: String = sqlx::query_scalar(
        "SELECT state FROM baskrel_pos.sales WHERE store_id = $1 AND order_id = $2",
    )
    .bind(store as i64)
    .bind(ORDER_2_PARTIAL_OK)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    let partial_sale_legs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_pos.sale_legs WHERE store_id = $1 AND order_id = $2",
    )
    .bind(store as i64)
    .bind(ORDER_2_PARTIAL_OK)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    let partial_abort_state: String = sqlx::query_scalar(
        "SELECT state FROM baskrel_pos.sales WHERE store_id = $1 AND order_id = $2",
    )
    .bind(store as i64)
    .bind(ORDER_2_PARTIAL_ABORT)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    record(
        seen,
        "pos/shift2/partial_completed_state".into(),
        json!(partial_ok_state),
    )?;
    record(
        seen,
        "pos/shift2/partial_sale_legs".into(),
        json!(partial_sale_legs),
    )?;
    record(
        seen,
        "pos/shift2/partial_aborted_state".into(),
        json!(partial_abort_state),
    )?;

    let avail = stock_availability(
        db,
        WEB_CHANNEL,
        &[stock_key(loc, state.shortfall_variant_id)],
    )
    .await
    .map_err(text)?;
    let honey = &avail[&stock_key(loc, state.shortfall_variant_id)];
    let web_reserved: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(remaining), 0)::bigint FROM baskrel_inventory.claim_lines
         WHERE request_key = $1 AND location_id = $2 AND variant_id = $3",
    )
    .bind(&state.web_hold_request_key)
    .bind(loc)
    .bind(state.shortfall_variant_id)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    record(
        seen,
        "pos/shift2/shortfall_web_on_hand".into(),
        json!(honey.on_hand.thousandths),
    )?;
    record(
        seen,
        "pos/shift2/shortfall_web_reserved".into(),
        json!(web_reserved),
    )?;
    record(
        seen,
        "pos/shift2/shortfall_web_available".into(),
        json!(honey.available.thousandths),
    )?;

    let (orig_tender, orig_applied, orig_direction, orig_status): (String, i64, String, String) =
        sqlx::query_as(
            "SELECT tender_code, applied_minor, direction, status
             FROM baskrel_pos.sale_tenders
             WHERE store_id = $1 AND order_id = $2 AND payment_id = $3::text::numeric",
        )
        .bind(store as i64)
        .bind(ORDER_2_SHORTFALL)
        .bind(PAY_2_SHORTFALL_CASH.to_string())
        .fetch_one(&mut *db)
        .await
        .map_err(text)?;
    let (rc_order_id, rc_payment_id, rc_from, rc_to, rc_amount, rc_post_close): (
        i64,
        String,
        String,
        String,
        i64,
        bool,
    ) = sqlx::query_as(
        "SELECT order_id, payment_id::text, from_tender_code, to_tender_code,
                amount_minor, post_close
         FROM baskrel_pos.tender_reclassifications
         WHERE store_id = $1 AND reclassification_id = $2",
    )
    .bind(store as i64)
    .bind(RECLASS_2_ID as i64)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    let reclass_audit_verified = rc_order_id == ORDER_2_SHORTFALL
        && rc_payment_id == PAY_2_SHORTFALL_CASH.to_string()
        && rc_from == "cash"
        && rc_to == "card"
        && rc_amount == PRICE_HONEY
        && !rc_post_close;
    let (pay_amount, pay_refunded): (i64, i64) = sqlx::query_as(
        "SELECT amount_minor, refunded_minor
         FROM baskrel_payments.events
         WHERE payment_id = $1::text::numeric AND capture_id IS NULL",
    )
    .bind(PAY_2_SHORTFALL_CASH.to_string())
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    let pay_child_refunds: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(amount_minor), 0)::bigint
         FROM baskrel_payments.events
         WHERE capture_id = $1::text::numeric",
    )
    .bind(PAY_2_SHORTFALL_CASH.to_string())
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    let reclass_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_pos.tender_reclassifications WHERE store_id = $1",
    )
    .bind(store as i64)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    let gc_reclass_absent: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT 1 FROM baskrel_pos.tender_reclassifications
         WHERE store_id = $1 AND reclassification_id = $2)",
    )
    .bind(store as i64)
    .bind(RECLASS_2_GC_ATTEMPT_ID as i64)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    record(
        seen,
        "pos/shift2/reclass_original_tender".into(),
        json!(orig_tender),
    )?;
    record(
        seen,
        "pos/shift2/reclass_original_applied_minor".into(),
        json!(orig_applied),
    )?;
    record(
        seen,
        "pos/shift2/reclass_original_direction".into(),
        json!(orig_direction),
    )?;
    record(
        seen,
        "pos/shift2/reclass_original_status".into(),
        json!(orig_status),
    )?;
    record(
        seen,
        "pos/shift2/reclass_audit_count".into(),
        json!(reclass_count),
    )?;
    record(
        seen,
        "pos/shift2/reclass_audit_verified".into(),
        json!(reclass_audit_verified),
    )?;
    record(
        seen,
        "pos/shift2/reclass_refundable_capacity_minor".into(),
        json!(pay_amount - pay_refunded),
    )?;
    record(
        seen,
        "pos/shift2/reclass_payment_capture_intact".into(),
        json!(pay_amount == PRICE_HONEY && pay_refunded == 0 && pay_child_refunds == 0),
    )?;
    record(
        seen,
        "pos/shift2/reclass_gift_card_rejected".into(),
        json!(gc_reclass_absent),
    )?;
    let denied_access_exists: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT 1 FROM baskrel_access.receipts
         WHERE store = $1 AND command = $2::text::numeric)",
    )
    .bind(store as i64)
    .bind(CMD_ACCESS_RECLASS_DENIED.to_string())
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    record(
        seen,
        "pos/shift2/cashier_reclass_denied".into(),
        json!(denied_access_exists),
    )?;

    let (fragment, _, digest) = render_gift_receipt_from_db(db, scenario).await?;
    if let Some(expected_digest) = state.gift_receipt_sha256
        && digest != expected_digest
    {
        return Err("gift receipt SHA-256 mismatch".to_owned());
    }
    record(
        seen,
        "pos/shift2/gift_receipt_hides_prices".into(),
        json!(gift_receipt_hides_prices(&fragment)),
    )?;
    record(
        seen,
        "pos/shift2/gift_receipt_sha256".into(),
        json!(hex_encode(&digest)),
    )?;

    let (r1, r2_after, r3, r4, dup_rejected, var_verified, close_unchanged) =
        transaction(db, async |tx| {
            let r1 = build_reconciliation(
                tx,
                store,
                &state.z_close_report,
                &dailies[0].day,
                &dailies[0],
            )
            .await
            .map_err(text)?;
            let r2 = build_reconciliation(
                tx,
                store,
                &state.z_close_report,
                &dailies[1].day,
                &dailies[1],
            )
            .await
            .map_err(text)?;
            let r3 = build_reconciliation(
                tx,
                store,
                &state.z_close_report,
                &dailies[2].day,
                &dailies[2],
            )
            .await
            .map_err(text)?;
            let r4 = build_reconciliation(
                tx,
                store,
                &state.z_close_report,
                &dailies[3].day,
                &dailies[3],
            )
            .await
            .map_err(text)?;

            for &(sid, ref report) in &state.z_close_evidence_keys {
                let rec = evidence::load(
                    tx,
                    evidence::Key::RegisterClose {
                        store,
                        register: state.register_id,
                        report,
                        session: sid,
                    },
                )
                .await
                .map_err(text)?
                .ok_or_else(|| format!("missing Z-close evidence for session {sid}"))?;
                let fp =
                    baskrel_reports::close::Review::evidence_fingerprint(&rec.facts, &rec.document);
                if let Some(&expected_fp) = state.z_close_fingerprints.get(&sid)
                    && fp != expected_fp
                {
                    return Err(TxErr(format!(
                        "Z-close fingerprint mismatch for session {sid}"
                    )));
                }
            }

            let close2 = evidence::load(
                tx,
                evidence::Key::RegisterClose {
                    store,
                    register: state.register_id,
                    report: &state.z_close_report,
                    session: SESSION_2,
                },
            )
            .await
            .map_err(text)?
            .ok_or_else(|| "missing shift 2 z-close evidence".to_owned())?;
            let dup = evidence::insert(
                tx,
                evidence::Key::RegisterClose {
                    store,
                    register: state.register_id,
                    report: &state.z_close_report,
                    session: SESSION_2,
                },
                &close2,
            )
            .await;
            let var_rec = evidence::load(
                tx,
                evidence::Key::RegisterVariance {
                    store,
                    register: state.register_id,
                    session: SESSION_2,
                    variance: VARIANCE_2_ID,
                },
            )
            .await
            .map_err(text)?
            .ok_or_else(|| "missing shift 2 variance evidence".to_owned())?;
            let expected_var_doc = variance_doc(SESSION_2, VARIANCE_2_ID, VARIANCE_2_DELTA_MINOR);
            let close_unchanged = close2.document == z_close_doc(SESSION_2, "2024-03-10");
            Ok::<_, TxErr>((
                r1,
                r2,
                r3,
                r4,
                matches!(dup, Err(evidence::Error::Conflict)),
                var_rec.document == expected_var_doc,
                close_unchanged,
            ))
        })
        .await
        .map_err(text)?;

    for (day, actual) in [
        (&r1.day, status_name(r1.status)),
        (&r2_after.day, status_name(r2_after.status)),
        (&r3.day, status_name(r3.status)),
        (&r4.day, status_name(r4.status)),
    ] {
        if let Some(expected_status) = state.reconciliation_statuses.get(day)
            && expected_status != actual
        {
            return Err(format!(
                "reconciliation status mismatch for {day}: expected {expected_status}, got {actual}"
            ));
        }
    }

    record(
        seen,
        "pos/shift2/z_close_duplicate_rejected".into(),
        json!(dup_rejected),
    )?;
    record(
        seen,
        "pos/shift2/variance_evidence_verified".into(),
        json!(var_verified),
    )?;
    record(
        seen,
        "pos/shift2/z_close_unchanged_after_variance".into(),
        json!(close_unchanged),
    )?;
    let non_variance_balanced = r2_after.gross_delta_minor == 0
        && r2_after.refunds_delta_minor == 0
        && r2_after.drawer_variance_minor == 0
        && r2_after.tenders.iter().all(|t| t.delta_minor == 0);
    let non_variance_all_days_balanced = non_variance_balanced
        && [&r1, &r3, &r4].iter().all(|r| {
            r.gross_delta_minor == 0
                && r.refunds_delta_minor == 0
                && r.drawer_variance_minor == 0
                && r.post_close_variance_minor == 0
                && r.tenders.iter().all(|t| t.delta_minor == 0)
        });
    record(
        seen,
        "pos/shift2/reconcile_non_variance_balanced".into(),
        json!(non_variance_balanced),
    )?;
    record(
        seen,
        "pos/non_variance_all_days_balanced".into(),
        json!(non_variance_all_days_balanced),
    )?;
    if let Some(ref captured_before) = state.shift2_reconcile_before_variance {
        record(
            seen,
            "pos/shift2/reconcile_before_variance".into(),
            json!(captured_before),
        )?;
    }
    record(
        seen,
        "pos/shift2/reconcile_after_variance".into(),
        json!(status_name(r2_after.status)),
    )?;
    record(
        seen,
        "pos/shift2/post_close_variance_minor".into(),
        json!(r2_after.post_close_variance_minor),
    )?;
    record(
        seen,
        "pos/shift1/reconcile_status".into(),
        json!(status_name(r1.status)),
    )?;
    record(
        seen,
        "pos/shift3/reconcile_status".into(),
        json!(status_name(r3.status)),
    )?;
    record(
        seen,
        "pos/shift4/reconcile_status".into(),
        json!(status_name(r4.status)),
    )?;

    let capture_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_pos.sale_tenders
         WHERE store_id = $1 AND direction = 'capture'",
    )
    .bind(store as i64)
    .fetch_one(&mut *db)
    .await
    .map_err(text)?;
    record(seen, "pos/total_capture_rows".into(), json!(capture_count))?;
    Ok(())
}

/// Replay idempotent POS operations, durable `baskrel_access_postgres` authorization
/// receipts (including revoked-operator denial), and immutability guards through `StepRecorder`.
pub async fn replay(
    db: &mut PgConnection,
    scenario: &Scenario,
    state: &PosState,
    _effects: &Effects,
    recorder: &mut StepRecorder<'_>,
) -> Outcome<Vec<(String, Value)>> {
    let store = scenario.store_id;
    let loc = scenario.location_id;
    let cfg = register_config(scenario);
    let catalog = tender_catalog()?;
    let rates = on_hst_rates(scenario)?;
    let barcodes = barcode_catalog(store);
    let cards = gift_cards_for(store);
    let expiry_ms = stock_expiry_ms(scenario);
    let cashier = cashier_actor(scenario);
    let manager = manager_actor(scenario);
    // Strictly after the final Jan 2 05:00 Z-close archive timestamp.
    let replay_now_ms = utc_ms(2025, 1, 2, 6, 0, 0);

    let mut checks = Vec::new();

    // 1. Replay register device, session open, shift start, and cash movement in separate tx steps.
    if let Some(val) = recorder
        .run(db, "pos/register_device", async |db| {
            transaction(db, async |tx| {
                register_device(tx, &cfg).await.map_err(text)?;
                Ok::<_, TxErr>(())
            })
            .await
            .map_err(|e| format!("replay/register_device: {e}"))?;
            Ok(json!(true))
        })
        .await?
    {
        checks.push(("pos/replay/register_device".to_owned(), val));
    }

    if let Some(val) = recorder
        .run(db, "pos/open_session_1", async |db| {
            let session_replayed = transaction(db, async |tx| {
                let s1 = open_session(
                    tx,
                    &OpenSessionRequest {
                        session_id: SESSION_1,
                        config: &cfg,
                        actor: cashier,
                        at_ms: utc_ms(2024, 2, 29, 14, 0, 0),
                        local_day: "2024-02-29",
                        opening_float_minor: Some(20_000),
                        request_key: "pos-sess-1-open",
                    },
                )
                .await
                .map_err(text)?;
                Ok::<_, TxErr>(s1.id() == SESSION_1)
            })
            .await
            .map_err(|e| format!("replay/open_session_1: {e}"))?;
            Ok(json!(session_replayed))
        })
        .await?
    {
        checks.push(("pos/replay/open_session_1".to_owned(), val));
    }

    if let Some(val) = recorder
        .run(db, "pos/shift_1_start", async |db| {
            transaction(db, async |tx| {
                record_shift_start(
                    tx,
                    SHIFT_1,
                    &OperatorShift {
                        store,
                        register_id: cfg.register_id,
                        session_id: SESSION_1,
                        operator_person: cashier,
                        started_at_ms: utc_ms(2024, 2, 29, 14, 0, 0),
                        ended_at_ms: None,
                    },
                    "pos-shift-1-start",
                )
                .await
                .map_err(text)?;
                Ok::<_, TxErr>(())
            })
            .await
            .map_err(|e| format!("replay/shift_1_start: {e}"))?;
            Ok(json!(true))
        })
        .await?
    {
        checks.push(("pos/replay/shift_1_start".to_owned(), val));
    }

    if let Some(val) = recorder
        .run(db, "pos/cash_movement_1", async |db| {
            transaction(db, async |tx| {
                record_cash_movement(
                    tx,
                    &CashMovementRequest {
                        store,
                        session_id: SESSION_1,
                        expected_revision: 0,
                        movement: CashMovement {
                            id: MOVEMENT_SHIFT1_CASH_IN,
                            kind: CashMovementKind::CashIn,
                            amount_minor: 5_000,
                            reason: "Extra coin rolls for leap-day counter".to_owned(),
                            actor: cashier,
                            at_ms: utc_ms(2024, 2, 29, 14, 5, 0),
                        },
                        request_key: "pos-move-1-cash-in",
                    },
                )
                .await
                .map_err(text)?;
                Ok::<_, TxErr>(())
            })
            .await
            .map_err(|e| format!("replay/cash_movement_1: {e}"))?;
            Ok(json!(true))
        })
        .await?
    {
        checks.push(("pos/replay/cash_movement_1".to_owned(), val));
    }

    // 2. Replay Shift 1 main split-tender sale with Pick-N bundle, coupon, and multi-card GCs.
    if let Some(val) = recorder
        .run(db, "pos/shift1_main_sale", async |db| {
            let mut basket =
                CounterBasket::new(BASKET_1_PARKED, store, cfg.register_id).map_err(text)?;
            basket
                .add_line(lookup_basket_line(&barcodes, store, BARCODE_TRUFFLE, 1, 1)?)
                .map_err(text)?;
            basket.set_coupon(POS_COUPON_ID).map_err(text)?;
            finish_shift1_main_basket(&mut basket)?;
            let stored = transaction(db, async |tx| {
                load_rule_by_id(tx, store, POS_COUPON_ID)
                    .await
                    .map_err(|e| TxErr(text(e)))?
                    .ok_or_else(|| TxErr("POS10 missing on replay".to_owned()))
            })
            .await
            .map_err(|e| format!("replay/shift1_main_sale load_rule: {e}"))?;
            let rule = to_cad_rule(&stored.rule);
            let sale_at = utc_ms(2024, 2, 29, 14, 15, 0);
            let ctx = CouponContext {
                now: sale_at / 1_000,
                roles: Some(&[]),
                recipient_matches: None,
                first_order: None,
                spend: ExactAmount::from(cad(PRICE_TRUFFLE + PRICE_BUNDLE)),
                used: Some(0),
                used_by_customer: None,
                applied: &[],
            };
            let q = quote_basket::<Cad, i64>(
                &basket,
                Cad,
                RoundAt::Line,
                |tc| treatment_for(tc, &rates),
                Some((&rule, &ctx)),
            )
            .map_err(text)?;
            let stamp = Stamp {
                actor: cashier,
                at_ms: sale_at,
            };
            let order = Order::new(q.cart_quote, stamp).map_err(text)?;
            let meta = metadata_from_quote(&q.line_metadata);
            let entries = shift1_main_entries(&cards);
            let stock_lines = [StockLine {
                line_id: 1,
                stock: Quantity::from_thousandths(units(1), stock_key(loc, POS_VAR_TRUFFLE)),
            }];
            let bundle_lines = [BundleStockLine {
                line_id: 3,
                selection: shift1_bundle_selection(),
            }];
            let ok = transaction(db, async |tx| {
                let committed = load_basket(tx, store, BASKET_1_PARKED)
                    .await
                    .map_err(text)?;
                let expected_rev = committed
                    .revision()
                    .checked_sub(1)
                    .ok_or_else(|| TxErr("basket revision underflow".to_owned()))?;
                let receipt = commit_sale(
                    tx,
                    &CommitSaleRequest {
                        store,
                        register_id: cfg.register_id,
                        session_id: SESSION_1,
                        basket_id: Some(BASKET_1_PARKED),
                        expected_basket_revision: Some(expected_rev),
                        order_id: ORDER_1_MAIN,
                        order_number: None,
                        order: &order,
                        line_metadata: &meta,
                        channel: POS_CHANNEL,
                        stock_lines: &stock_lines,
                        bundle_lines: &bundle_lines,
                        stock_expires_ms: expiry_ms,
                        shortfall_overrides: &[],
                        coupon: Some(CouponCommitSpec {
                            coupon_id: POS_COUPON_ID,
                            customer_id: None,
                            expected_rule_revision: Some(stored.revision),
                        }),
                        coupon_rule: Some((&rule, &ctx)),
                        tier_purchase: None,
                        entries: &entries,
                        catalog: &catalog,
                        rounding: CashRoundingPolicy::NearestIncrement { increment_minor: 5 },
                        base_command_id: 1,
                        stamp,
                        request_key: "pos-sale-3040001",
                    },
                    &PgCouponUsageStore,
                    &PgGiftCardAllocator,
                    &PgBundleCatalog,
                    None::<Authorized<PosCommand>>,
                )
                .await
                .map_err(text)?;
                if !(receipt.replayed && receipt.state == SaleState::Completed) {
                    return Err(TxErr(format!(
                        "expected replayed Completed sale receipt, got replayed={} state={:?}",
                        receipt.replayed, receipt.state
                    )));
                }
                Ok::<_, TxErr>(true)
            })
            .await
            .map_err(|e| format!("replay/shift1_main_sale: {e}"))?;
            Ok(json!(ok))
        })
        .await?
    {
        checks.push(("pos/replay/shift1_main_sale".to_owned(), val));
    }

    // 3. Replay Shift 2 shortfall commit.
    if let Some(val) = recorder
        .run(db, "pos/shift2_shortfall_sale", async |db| {
            let mut basket =
                CounterBasket::new(BASKET_2_SHORTFALL, store, cfg.register_id).map_err(text)?;
            basket
                .add_line(lookup_basket_line(&barcodes, store, BARCODE_HONEY, 1, 1)?)
                .map_err(text)?;
            let q = quote_basket::<Cad, i64>(
                &basket,
                Cad,
                RoundAt::Line,
                |tc| treatment_for(tc, &rates),
                None,
            )
            .map_err(text)?;
            let stamp = Stamp {
                actor: cashier,
                at_ms: utc_ms(2024, 3, 10, 8, 10, 0),
            };
            let order = Order::new(q.cart_quote, stamp).map_err(text)?;
            let meta = metadata_from_quote(&q.line_metadata);
            let stock_lines = [StockLine {
                line_id: 1,
                stock: Quantity::from_thousandths(units(1), stock_key(loc, POS_VAR_HONEY)),
            }];
            let overrides = [ShortfallOverride {
                line_id: 1,
                reason: "Unrecorded shelf unit sold at counter while web hold protected".to_owned(),
            }];
            let entries = [TenderSplitEntry {
                tender_code: "cash".to_owned(),
                amount_minor: PRICE_HONEY,
                external_ref: None,
                gift_card_digest: None,
                payment_id: PAY_2_SHORTFALL_CASH,
            }];
            let ok = transaction(db, async |tx| {
                let committed = load_basket(tx, store, BASKET_2_SHORTFALL)
                    .await
                    .map_err(text)?;
                let expected_rev = committed
                    .revision()
                    .checked_sub(1)
                    .ok_or_else(|| TxErr("shortfall basket revision underflow".to_owned()))?;
                let receipt = commit_sale(
                    tx,
                    &CommitSaleRequest {
                        store,
                        register_id: cfg.register_id,
                        session_id: SESSION_2,
                        basket_id: Some(BASKET_2_SHORTFALL),
                        expected_basket_revision: Some(expected_rev),
                        order_id: ORDER_2_SHORTFALL,
                        order_number: None,
                        order: &order,
                        line_metadata: &meta,
                        channel: POS_CHANNEL,
                        stock_lines: &stock_lines,
                        bundle_lines: &[],
                        stock_expires_ms: expiry_ms,
                        shortfall_overrides: &overrides,
                        coupon: None,
                        coupon_rule: None,
                        tier_purchase: None,
                        entries: &entries,
                        catalog: &catalog,
                        rounding: CashRoundingPolicy::Exact,
                        base_command_id: 1,
                        stamp,
                        request_key: "pos-sale-3040005",
                    },
                    &PgCouponUsageStore,
                    &PgGiftCardAllocator,
                    &PgBundleCatalog,
                    None::<Authorized<PosCommand>>,
                )
                .await
                .map_err(text)?;
                if !(receipt.replayed && receipt.state == SaleState::Completed) {
                    return Err(TxErr(format!(
                        "expected replayed Completed sale receipt, got replayed={} state={:?}",
                        receipt.replayed, receipt.state
                    )));
                }
                Ok::<_, TxErr>(true)
            })
            .await
            .map_err(|e| format!("replay/shift2_shortfall_sale: {e}"))?;
            Ok(json!(ok))
        })
        .await?
    {
        checks.push(("pos/replay/shift2_shortfall_sale".to_owned(), val));
    }

    // 4. Replay BOTH legs of Shift 2 partial split-tender completion.
    if let Some(val) = recorder
        .run(db, "pos/shift2_partial_leg1", async |db| {
            let at_ms = utc_ms(2024, 3, 10, 7, 40, 0);
            let mut basket =
                CounterBasket::new(BASKET_2_PARTIAL_OK, store, cfg.register_id).map_err(text)?;
            basket
                .add_line(simple_catalog_line(
                    1,
                    POS_VAR_COFFEE,
                    "BP-POS-COFFEE-340",
                    "Northern Roast Coffee 340 g",
                    PRICE_COFFEE,
                    "zero_rated",
                    1,
                ))
                .map_err(text)?;
            let quoted = quote_basket::<Cad, i64>(
                &basket,
                Cad,
                RoundAt::Line,
                |tc| treatment_for(tc, &rates),
                None,
            )
            .map_err(text)?;
            let stamp = Stamp {
                actor: cashier,
                at_ms,
            };
            let order = Order::new(quoted.cart_quote, stamp).map_err(text)?;
            let meta = metadata_from_quote(&quoted.line_metadata);
            let stock_lines = [StockLine {
                line_id: 1,
                stock: Quantity::from_thousandths(units(1), stock_key(loc, POS_VAR_COFFEE)),
            }];
            let leg1 = [TenderSplitEntry {
                tender_code: "gift_card".to_owned(),
                amount_minor: 650,
                external_ref: None,
                gift_card_digest: Some(cards.a.digest),
                payment_id: PAY_2_OK_GC_A,
            }];
            let ok = transaction(db, async |tx| {
                let committed = load_basket(tx, store, BASKET_2_PARTIAL_OK)
                    .await
                    .map_err(text)?;
                let expected_rev = committed
                    .revision()
                    .checked_sub(1)
                    .ok_or_else(|| TxErr("partial basket revision underflow".to_owned()))?;
                let receipt = commit_sale(
                    tx,
                    &CommitSaleRequest {
                        store,
                        register_id: cfg.register_id,
                        session_id: SESSION_2,
                        basket_id: Some(BASKET_2_PARTIAL_OK),
                        expected_basket_revision: Some(expected_rev),
                        order_id: ORDER_2_PARTIAL_OK,
                        order_number: None,
                        order: &order,
                        line_metadata: &meta,
                        channel: POS_CHANNEL,
                        stock_lines: &stock_lines,
                        bundle_lines: &[],
                        stock_expires_ms: expiry_ms,
                        shortfall_overrides: &[],
                        coupon: None,
                        coupon_rule: None,
                        tier_purchase: None,
                        entries: &leg1,
                        catalog: &catalog,
                        rounding: CashRoundingPolicy::Exact,
                        base_command_id: 1,
                        stamp,
                        request_key: "pos-sale-3040003-leg1",
                    },
                    &PgCouponUsageStore,
                    &PgGiftCardAllocator,
                    &PgBundleCatalog,
                    None::<Authorized<PosCommand>>,
                )
                .await
                .map_err(text)?;
                // Leg 2 already completed the sale, so replaying leg 1 must return
                // replayed=true with the current terminal Completed state.
                if !(receipt.replayed && receipt.state == SaleState::Completed) {
                    return Err(TxErr(format!(
                        "expected replayed Completed sale receipt, got replayed={} state={:?}",
                        receipt.replayed, receipt.state
                    )));
                }
                Ok::<_, TxErr>(true)
            })
            .await
            .map_err(|e| format!("replay/shift2_partial_leg1: {e}"))?;
            Ok(json!(ok))
        })
        .await?
    {
        checks.push(("pos/replay/shift2_partial_leg1".to_owned(), val));
    }

    if let Some(val) = recorder
        .run(db, "pos/shift2_partial_leg2", async |db| {
            let leg2 = [TenderSplitEntry {
                tender_code: "card".to_owned(),
                amount_minor: 1_000,
                external_ref: Some("TERM-BP-3040003".to_owned()),
                gift_card_digest: None,
                payment_id: PAY_2_OK_CARD,
            }];
            let ok = transaction(db, async |tx| {
                let receipt = complete_partial_sale::<Cad, i64, _, _>(
                    tx,
                    &CompletePartialRequest {
                        store,
                        session_id: SESSION_2,
                        order_id: ORDER_2_PARTIAL_OK,
                        currency: Cad,
                        expected_order_revision: 0,
                        remaining_entries: &leg2,
                        catalog: &catalog,
                        rounding: CashRoundingPolicy::Exact,
                        base_command_id: 10,
                        stamp: Stamp {
                            actor: cashier,
                            at_ms: utc_ms(2024, 3, 10, 7, 40, 0) + 30_000,
                        },
                        request_key: "pos-sale-3040003-leg2",
                        unit: PhantomData,
                    },
                    &PgCouponUsageStore,
                    &PgGiftCardAllocator,
                )
                .await
                .map_err(|e| TxErr(text(e)))?;
                if !(receipt.replayed && receipt.state == SaleState::Completed) {
                    return Err(TxErr(format!(
                        "expected replayed Completed sale receipt, got replayed={} state={:?}",
                        receipt.replayed, receipt.state
                    )));
                }
                Ok::<_, TxErr>(true)
            })
            .await
            .map_err(|e| format!("replay/shift2_partial_leg2: {e}"))?;
            Ok(json!(ok))
        })
        .await?
    {
        checks.push(("pos/replay/shift2_partial_leg2".to_owned(), val));
    }

    // 5. Replay protected POS operations through the persisted `baskrel_access_postgres`
    //    authority using independently resolved identities (NEVER reading `baskrel_access.receipts`),
    //    reconstructing business commands under the application lock, and validating exact
    //    audit actor/operation/target/challenge/outcome, exact clock progression, and attempts.
    for (step, cmd_id) in [
        ("pos/auth_replay_abort_2", CMD_ACCESS_ABORT_2),
        ("pos/auth_replay_reclass_2", CMD_ACCESS_RECLASS_2),
        ("pos/auth_replay_variance_2", CMD_ACCESS_VARIANCE_2),
        (
            "pos/auth_replay_return_single_3",
            CMD_ACCESS_RETURN_SINGLE_3,
        ),
        (
            "pos/auth_replay_return_bundle_3",
            CMD_ACCESS_RETURN_BUNDLE_3,
        ),
    ] {
        let binding = load_durable_receipt_binding(db, scenario, cmd_id).await?;
        let expected_ms = binding.last_ms.max(replay_now_ms) + 1;
        let expected_audit =
            expected_audit_for(scenario, cmd_id, &binding, "allowed", expected_ms)?;
        if let Some(val) = recorder
            .run_allowing_access_audit(db, step, &expected_audit, async |db| {
                let res =
                    replay_durable_pos_command(db, scenario, cmd_id, &binding, expected_ms).await;
                match res {
                    Ok(Delivery::Replay) => Ok(json!({ "replayed": true })),
                    Ok(Delivery::Committed) => Err(format!(
                        "{step}: durable command {cmd_id} re-committed instead of returning Delivery::Replay"
                    )),
                    Err(err) => Err(format!("{step}: durable replay denied: {err:?}")),
                }
            })
            .await?
        {
            checks.push((step.to_owned(), val));
        }
    }

    // 6. Verify revoked/reassigned operator (POS_PROFILE_TEMP_MANAGER stripped of
    //    ManualDiscountOverride) receives the EXACT typed Denied::Permission while
    //    its staff session remains live in `baskrel_access.sessions`.
    let override_binding =
        load_durable_receipt_binding(db, scenario, CMD_ACCESS_OVERRIDE_4).await?;
    let override_expected_ms = override_binding.last_ms.max(replay_now_ms) + 1;
    let override_audit = expected_audit_for(
        scenario,
        CMD_ACCESS_OVERRIDE_4,
        &override_binding,
        "denied:Permission",
        override_expected_ms,
    )?;
    if let Some(val) = recorder
        .run_allowing_access_audit(
            db,
            "pos/auth_revoked_operator_denied",
            &override_audit,
            async |db| {
                if override_binding.session_expires_ms <= override_expected_ms {
                    return Err(format!(
                        "revoked operator session unexpectedly expired ({} <= {override_expected_ms})",
                        override_binding.session_expires_ms
                    ));
                }
                let res = replay_durable_pos_command(
                    db,
                    scenario,
                    CMD_ACCESS_OVERRIDE_4,
                    &override_binding,
                    override_expected_ms,
                )
                .await;
                match res {
                    Err(baskrel_access_postgres::Error::Denied(Denied::Permission)) => {
                        Ok(json!({ "expected_rejection": "denied:Permission" }))
                    }
                    Err(err) => Err(format!(
                        "expected exact Denied::Permission for live revoked operator session, got {err:?}"
                    )),
                    Ok(delivery) => Err(format!(
                        "revoked operator unexpectedly received {delivery:?} on previously authorized receipt"
                    )),
                }
            },
        )
        .await?
    {
        checks.push(("pos/auth_revoked_operator_denied".to_owned(), val));
    }

    // 6b. Restore direct adapter idempotency replay checks for `abort_partial_sale()` and
    //     `reclassify_tender()` separately from durable `execute()` receipt replay.
    if let Some(val) = recorder
        .run(db, "pos/direct_replay_abort_2", async |db| {
            let abort_cmd = reconstruct_durable_pos_command(scenario, CMD_ACCESS_ABORT_2)?;
            let permit = scoped_adapter_permit(scenario, manager, abort_cmd, replay_now_ms)?;
            let refund_ids = [CapturedRefundId {
                capture_payment_id: PAY_2_ABORT_CASH,
                refund_payment_id: PAY_2_ABORT_REFUND,
            }];
            let abort_stamp = Stamp {
                actor: manager,
                at_ms: utc_ms(2024, 3, 10, 7, 50, 0) + 30_000,
            };
            let receipt = pg_transaction(db, async |tx| {
                abort_partial_sale::<Cad, i64, _, _, _>(
                    tx,
                    &AbortPartialRequest {
                        store,
                        session_id: SESSION_2,
                        order_id: ORDER_2_PARTIAL_ABORT,
                        currency: Cad,
                        expected_order_revision: 1,
                        expected_stock_revision: 0,
                        reason: Reason::CustomerRequest,
                        refund_ids: &refund_ids,
                        variance_ids: &[],
                        variance_reason: None,
                        base_command_id: 20,
                        stamp: abort_stamp,
                        request_key: "pos-sale-3040004-abort",
                        unit: PhantomData,
                    },
                    &PgCouponUsageStore,
                    &PgGiftCardAllocator,
                    Some(permit),
                )
                .await
            })
            .await
            .map_err(|e| format!("direct replay abort_partial_sale: {e:?}"))?;
            if !receipt.replayed || receipt.state != SaleState::Aborted {
                return Err(format!(
                    "expected direct abort_partial_sale replay Aborted, got {receipt:?}"
                ));
            }
            Ok(json!({ "replayed": receipt.replayed }))
        })
        .await?
    {
        checks.push(("pos/direct_replay_abort_2".to_owned(), val));
    }

    if let Some(val) = recorder
        .run(db, "pos/direct_replay_reclass_2", async |db| {
            let reclass_cmd = reconstruct_durable_pos_command(scenario, CMD_ACCESS_RECLASS_2)?;
            let permit = scoped_adapter_permit(scenario, manager, reclass_cmd, replay_now_ms)?;
            let applied = pg_transaction(db, async |tx| {
                reclassify_tender(
                    tx,
                    &ReclassifyRequest {
                        store,
                        order_id: ORDER_2_SHORTFALL,
                        reclassification: &TenderReclassification {
                            id: RECLASS_2_ID,
                            payment_id: PAY_2_SHORTFALL_CASH,
                            from_tender_code: "cash".to_owned(),
                            to_tender_code: "card".to_owned(),
                            amount_minor: PRICE_HONEY,
                            reason: "Operator selected wrong tender key at counter".to_owned(),
                            actor: manager,
                            at_ms: utc_ms(2024, 3, 10, 8, 10, 0) + 10_000,
                        },
                        catalog: &catalog,
                        request_key: "pos-reclass-3060001",
                    },
                    permit,
                )
                .await
            })
            .await
            .map_err(|e| format!("direct replay reclassify_tender: {e:?}"))?;
            if applied {
                return Err("direct replay reclassify_tender unexpectedly inserted row".to_owned());
            }
            Ok(json!({ "applied": applied }))
        })
        .await?
    {
        checks.push(("pos/direct_replay_reclass_2".to_owned(), val));
    }

    // 7. Reject duplicate evidence insert and duplicate archive_z_close in separate tx steps.
    let s2_bounds = local_day_bounds_toronto(2024, 3, 10);
    let s2_doc = z_close_doc(SESSION_2, "2024-03-10");
    let mut archive_fp_unchanged = [0u8; 32];
    if let Some(val) = recorder
        .run(db, "pos/evidence_immutability", async |db| {
            let (dup_close_rejected, dup_var_rejected, fp) = transaction(db, async |tx| {
                let close_rec = evidence::load(
                    tx,
                    evidence::Key::RegisterClose {
                        store,
                        register: state.register_id,
                        report: &state.z_close_report,
                        session: SESSION_2,
                    },
                )
                .await
                .map_err(text)?
                .ok_or_else(|| "missing shift 2 z-close on replay".to_owned())?;
                let before_fp = baskrel_reports::close::Review::evidence_fingerprint(
                    &close_rec.facts,
                    &close_rec.document,
                );
                let close_dup = evidence::insert(
                    tx,
                    evidence::Key::RegisterClose {
                        store,
                        register: state.register_id,
                        report: &state.z_close_report,
                        session: SESSION_2,
                    },
                    &close_rec,
                )
                .await;
                let var_rec = evidence::load(
                    tx,
                    evidence::Key::RegisterVariance {
                        store,
                        register: state.register_id,
                        session: SESSION_2,
                        variance: VARIANCE_2_ID,
                    },
                )
                .await
                .map_err(text)?
                .ok_or_else(|| "missing shift 2 variance on replay".to_owned())?;
                let var_dup = evidence::insert(
                    tx,
                    evidence::Key::RegisterVariance {
                        store,
                        register: state.register_id,
                        session: SESSION_2,
                        variance: VARIANCE_2_ID,
                    },
                    &var_rec,
                )
                .await;
                Ok::<_, TxErr>((
                    matches!(close_dup, Err(evidence::Error::Conflict)),
                    matches!(var_dup, Err(evidence::Error::Conflict)),
                    before_fp,
                ))
            })
            .await
            .map_err(text)?;
            archive_fp_unchanged = fp;
            Ok(json!(dup_close_rejected && dup_var_rejected))
        })
        .await?
    {
        checks.push(("pos/replay/evidence_immutability".to_owned(), val));
    }

    if let Some(val) = recorder
        .run(db, "pos/archive_z_close_conflict", async |db| {
            let archive_dup_rejected = matches!(
                pg_transaction(db, async |tx| {
                    archive_z_close(
                        tx,
                        &ArchiveZCloseRequest {
                            store,
                            register_id: state.register_id,
                            session_id: SESSION_2,
                            report: &state.z_close_report,
                            zone: TORONTO_ZONE,
                            period_start_ms: Some(s2_bounds.0),
                            period_end_ms: Some(s2_bounds.1),
                            actor: manager,
                            now_ms: utc_ms(2024, 3, 11, 4, 0, 0),
                            document: s2_doc,
                            expected_fingerprint: archive_fp_unchanged,
                        },
                    )
                    .await
                })
                .await,
                Err(baskrel_pos_postgres::Error::Conflict)
            );
            Ok(json!(archive_dup_rejected))
        })
        .await?
    {
        checks.push(("pos/replay/archive_z_close_conflict".to_owned(), val));
    }

    Ok(checks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::{Cluster, migrate_all};
    use std::path::Path;

    fn load_scenario() -> Scenario {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios/boreal-pantry-2024.json");
        Scenario::load(&path).unwrap()
    }

    #[test]
    fn state_for_is_deterministic_and_stays_in_pos_id_range() {
        let scenario = load_scenario();
        let a = state_for(&scenario);
        let b = state_for(&scenario);
        assert_eq!(a, b);
        assert_eq!(a.location_id, scenario.location_id);
        let range = POS_ID_BASE..(POS_ID_BASE + 1_000_000);
        assert!(range.contains(&(a.register_id as i64)));
        assert!(a.session_ids.iter().all(|&id| range.contains(&(id as i64))));
        assert!(a.shift_ids.iter().all(|&id| range.contains(&(id as i64))));
        assert!(a.order_ids.iter().all(|&id| range.contains(&id)));
        assert!(range.contains(&(a.parked_basket_id as i64)));
        assert!(range.contains(&a.shortfall_variant_id));
        assert!(
            a.variance_keys
                .iter()
                .all(|&(s, v)| range.contains(&(s as i64)) && range.contains(&(v as i64)))
        );
    }

    #[tokio::test]
    #[ignore = "needs PostgreSQL server tools; run through scripts/check-postgres.sh"]
    async fn pos_multi_shift_dst_split_tenders_and_z_close_reconcile_and_replay_cleanly() {
        let scenario = load_scenario();
        let effects = Effects::new(scenario.milestones.jan_open);
        let cluster = Cluster::start().await.unwrap();
        let mut db = cluster
            .database("CREATE DATABASE pos_replay", "pos_replay")
            .await
            .unwrap();
        let pool = cluster.pool("pos_replay").await.unwrap();
        migrate_all(&mut db, &pool).await.unwrap();

        let state = run(&mut db, &pool, &scenario, &effects).await.unwrap();
        let expected = state_for(&scenario);
        assert_eq!(state.register_id, expected.register_id);
        assert_eq!(state.location_id, scenario.location_id);
        assert_eq!(state.session_ids, expected.session_ids);
        assert_eq!(state.order_ids, expected.order_ids);
        assert_eq!(state.variance_keys, expected.variance_keys);
        assert!(state.gift_receipt_sha256.is_some());

        let mut seen_before = Seen::new();
        observe(&mut db, &scenario, &state, &mut seen_before)
            .await
            .unwrap();

        let mut replay_seen = Seen::new();
        let mut recorder = StepRecorder::new(&effects, &[], &mut replay_seen);
        let replay_checks = replay(&mut db, &scenario, &state, &effects, &mut recorder)
            .await
            .unwrap();
        assert!(!replay_checks.is_empty());
        let replay_map: BTreeMap<_, _> = replay_checks.into_iter().collect();
        assert_eq!(replay_map["pos/replay/register_device"], json!(true));
        assert_eq!(replay_map["pos/replay/open_session_1"], json!(true));
        assert_eq!(replay_map["pos/replay/shift_1_start"], json!(true));
        assert_eq!(replay_map["pos/replay/cash_movement_1"], json!(true));
        assert_eq!(replay_map["pos/replay/shift1_main_sale"], json!(true));
        assert_eq!(replay_map["pos/replay/shift2_shortfall_sale"], json!(true));
        assert_eq!(replay_map["pos/replay/shift2_partial_leg1"], json!(true));
        assert_eq!(replay_map["pos/replay/shift2_partial_leg2"], json!(true));
        assert_eq!(replay_map["pos/auth_replay_abort_2"]["replayed"], true);
        assert_eq!(replay_map["pos/auth_replay_reclass_2"]["replayed"], true);
        assert_eq!(replay_map["pos/auth_replay_variance_2"]["replayed"], true);
        assert_eq!(
            replay_map["pos/auth_replay_return_single_3"]["replayed"],
            true
        );
        assert_eq!(
            replay_map["pos/auth_replay_return_bundle_3"]["replayed"],
            true
        );
        assert_eq!(
            replay_map["pos/auth_revoked_operator_denied"]["expected_rejection"],
            "denied:Permission"
        );
        assert_eq!(replay_map["pos/direct_replay_abort_2"]["replayed"], true);
        assert_eq!(replay_map["pos/direct_replay_reclass_2"]["applied"], false);
        assert_eq!(replay_map["pos/replay/evidence_immutability"], json!(true));
        assert_eq!(
            replay_map["pos/replay/archive_z_close_conflict"],
            json!(true)
        );
        let state_entries: Vec<_> = replay_seen
            .iter()
            .filter(|(k, _)| k.ends_with("_state"))
            .collect();
        assert!(
            state_entries.is_empty(),
            "POS replay mutated non-audit tables or effects: {state_entries:?}"
        );

        let mut seen_after = Seen::new();
        observe(&mut db, &scenario, &state, &mut seen_after)
            .await
            .unwrap();
        assert_eq!(seen_before, seen_after);

        // Multi-shift / DST / leap-day / year-end sessions and overdue checks.
        assert_eq!(state.session_ids.len(), 4);
        assert_eq!(
            state.z_close_days,
            vec!["2024-02-29", "2024-03-10", "2024-11-03", "2025-01-01"]
        );
        assert_eq!(seen_before["pos/shift2/overdue_detected"], true);
        assert_eq!(seen_before["pos/shift3/overdue_detected"], true);
        assert_eq!(seen_before["pos/shift4/overdue_detected"], true);
        assert_eq!(seen_before["pos/dst/spring_day_hours"], 23);
        assert_eq!(seen_before["pos/dst/fall_day_hours"], 25);

        // Parked basket leaves zero inventory reservation and only ORDER_1_MAIN consumes POS10.
        assert_eq!(seen_before["pos/shift1/parked_basket_still_parked"], false);
        assert_eq!(seen_before["pos/shift1/parked_inventory_holds"], 0);
        assert_eq!(seen_before["pos/shift1/active_coupon_used"], 1);

        // Split tender + 5¢ cash rounding leaves exact gross pennies; rounding hits cash only.
        assert_eq!(seen_before["pos/shift1/cash_rounding_delta_minor"], -1);
        assert_eq!(
            seen_before["pos/shift1/cash_tender_rounding_delta_minor"],
            -1
        );
        assert_eq!(seen_before["pos/shift1/non_cash_rounding_zero"], true);
        assert_eq!(seen_before["pos/shift1/tenders_exact_verified"], true);
        let shift1_exact = seen_before["pos/shift1/tenders_exact"].as_array().unwrap();
        assert_eq!(shift1_exact.len(), 4);
        assert_eq!(
            shift1_exact
                .iter()
                .filter(|t| t["tender_code"] == "gift_card")
                .count(),
            2
        );
        assert_eq!(
            shift1_exact
                .iter()
                .filter(|t| t["tender_code"] == "card")
                .count(),
            1
        );
        assert_eq!(
            shift1_exact
                .iter()
                .filter(|t| t["tender_code"] == "cash")
                .count(),
            1
        );
        assert_eq!(seen_before["pos/shift2/partial_sale_legs"], 2);
        assert_eq!(seen_before["pos/shift1/sale_gross_minor"], 4666);
        assert_eq!(seen_before["pos/shift1/tier_sale_written"], true);

        // Partial split failure completion and abort paths.
        assert_eq!(
            seen_before["pos/shift2/partial_completed_state"],
            "completed"
        );
        assert_eq!(seen_before["pos/shift2/partial_aborted_state"], "aborted");

        // Audited counter shortfall protects active web hold.
        assert_eq!(seen_before["pos/shift2/shortfall_web_on_hand"], 1000);
        assert_eq!(seen_before["pos/shift2/shortfall_web_reserved"], 1000);
        assert_eq!(seen_before["pos/shift2/shortfall_web_available"], 0);

        // Append-only reclassification preserves original capture identity and refund capacity.
        assert_eq!(seen_before["pos/shift2/reclass_original_tender"], "cash");
        assert_eq!(
            seen_before["pos/shift2/reclass_original_applied_minor"],
            PRICE_HONEY
        );
        assert_eq!(
            seen_before["pos/shift2/reclass_original_direction"],
            "capture"
        );
        assert_eq!(
            seen_before["pos/shift2/reclass_original_status"],
            "captured"
        );
        assert_eq!(seen_before["pos/shift2/reclass_audit_count"], 1);
        assert_eq!(seen_before["pos/shift2/reclass_audit_verified"], true);
        assert_eq!(
            seen_before["pos/shift2/reclass_refundable_capacity_minor"],
            PRICE_HONEY
        );
        assert_eq!(
            seen_before["pos/shift2/reclass_payment_capture_intact"],
            true
        );
        assert_eq!(seen_before["pos/shift2/reclass_gift_card_rejected"], true);
        assert_eq!(seen_before["pos/shift2/cashier_reclass_denied"], true);

        // Price-free gift receipt omits prices and totals.
        assert_eq!(seen_before["pos/shift2/gift_receipt_hides_prices"], true);

        // Immutable Z-close archival rejects duplicates; post-close variance archived separately.
        assert_eq!(seen_before["pos/shift2/z_close_duplicate_rejected"], true);
        assert_eq!(seen_before["pos/shift2/variance_evidence_verified"], true);
        assert_eq!(
            seen_before["pos/shift2/z_close_unchanged_after_variance"],
            true
        );
        assert_eq!(
            seen_before["pos/shift2/reconcile_before_variance"],
            "balanced"
        );
        assert_eq!(
            seen_before["pos/shift2/reconcile_after_variance"],
            "discrepancy"
        );
        assert_eq!(
            seen_before["pos/shift2/reconcile_non_variance_balanced"],
            true
        );
        assert_eq!(seen_before["pos/non_variance_all_days_balanced"], true);
        assert_eq!(seen_before["pos/shift2/post_close_variance_minor"], -50);

        // Balanced reconciliation on leap day, fall-back DST (with returns), and year-end.
        assert_eq!(seen_before["pos/shift1/reconcile_status"], "balanced");
        assert_eq!(seen_before["pos/shift3/reconcile_status"], "balanced");
        assert_eq!(seen_before["pos/shift4/reconcile_status"], "balanced");

        // Zero duplicates across replay.
        let sale_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM baskrel_pos.sales WHERE store_id = $1")
                .bind(scenario.store_id as i64)
                .fetch_one(&mut db)
                .await
                .unwrap();
        assert_eq!(sale_count, state.order_ids.len() as i64);

        let reclass_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_pos.tender_reclassifications WHERE store_id = $1",
        )
        .bind(scenario.store_id as i64)
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(reclass_count, 1);

        let z_close_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_evidence.records
             WHERE store_id = $1 AND kind = 'register_close'",
        )
        .bind(scenario.store_id as i64)
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(z_close_count, 4);

        let variance_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_evidence.records
             WHERE store_id = $1 AND kind = 'register_variance'",
        )
        .bind(scenario.store_id as i64)
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(variance_count, 1);

        let capture_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_pos.sale_tenders
             WHERE store_id = $1 AND direction = 'capture'",
        )
        .bind(scenario.store_id as i64)
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(capture_count, 11);
        assert_eq!(seen_before["pos/total_capture_rows"], 11);

        // Negative PG checks for verify_locked_pos_terms() material fields (rolled back).
        let ret_binding =
            load_durable_receipt_binding(&mut db, &scenario, CMD_ACCESS_RETURN_SINGLE_3)
                .await
                .unwrap();
        let ret_cmd = reconstruct_durable_pos_command(&scenario, CMD_ACCESS_RETURN_SINGLE_3)
            .unwrap()
            .command;
        let var_binding = load_durable_receipt_binding(&mut db, &scenario, CMD_ACCESS_VARIANCE_2)
            .await
            .unwrap();
        let var_cmd = reconstruct_durable_pos_command(&scenario, CMD_ACCESS_VARIANCE_2)
            .unwrap()
            .command;

        let mut tx = db.begin().await.unwrap();
        verify_locked_pos_terms(
            &mut tx,
            &scenario,
            &ret_binding,
            CMD_ACCESS_RETURN_SINGLE_3,
            &ret_cmd,
        )
        .await
        .expect("baseline return verification must pass");
        verify_locked_pos_terms(
            &mut tx,
            &scenario,
            &var_binding,
            CMD_ACCESS_VARIANCE_2,
            &var_cmd,
        )
        .await
        .expect("baseline variance verification must pass");
        tx.rollback().await.unwrap();

        // 1. Swap ExternalTerminal -> Cash while keeping tendered_minor > 0 and rounding_delta_minor == 0.
        let mut tx = db.begin().await.unwrap();
        let raw_allocs: String = sqlx::query_scalar(
            "SELECT refund_allocations_json::text FROM baskrel_pos.return_receipts
             WHERE store_id = $1 AND request_key = 'pos-sale-3040006-ret-single'",
        )
        .bind(scenario.store_id as i64)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let mut allocs: Vec<Value> = serde_json::from_str(&raw_allocs).unwrap();
        assert_eq!(
            allocs[0]["tender_kind"],
            serde_json::to_value(TenderKind::ExternalTerminal).unwrap()
        );
        assert!(allocs[0]["tendered_minor"].as_i64().unwrap() > 0);
        assert_eq!(allocs[0]["rounding_delta_minor"].as_i64(), Some(0));
        allocs[0]["tender_kind"] = serde_json::to_value(TenderKind::Cash).unwrap();
        sqlx::query(
            "UPDATE baskrel_pos.return_receipts
             SET refund_allocations_json = $2::text::jsonb
             WHERE store_id = $1 AND request_key = 'pos-sale-3040006-ret-single'",
        )
        .bind(scenario.store_id as i64)
        .bind(serde_json::to_string(&allocs).unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
        assert!(
            verify_locked_pos_terms(
                &mut tx,
                &scenario,
                &ret_binding,
                CMD_ACCESS_RETURN_SINGLE_3,
                &ret_cmd,
            )
            .await
            .is_err(),
            "swapping ExternalTerminal -> Cash must fail verify_locked_pos_terms"
        );
        tx.rollback().await.unwrap();

        // 2. Change persisted refund_payment_id.
        let mut tx = db.begin().await.unwrap();
        let mut allocs: Vec<Value> = serde_json::from_str(&raw_allocs).unwrap();
        allocs[0]["refund_payment_id"] = json!(PAY_3_REFUND_SINGLE + 999);
        sqlx::query(
            "UPDATE baskrel_pos.return_receipts
             SET refund_allocations_json = $2::text::jsonb
             WHERE store_id = $1 AND request_key = 'pos-sale-3040006-ret-single'",
        )
        .bind(scenario.store_id as i64)
        .bind(serde_json::to_string(&allocs).unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
        assert!(
            verify_locked_pos_terms(
                &mut tx,
                &scenario,
                &ret_binding,
                CMD_ACCESS_RETURN_SINGLE_3,
                &ret_cmd,
            )
            .await
            .is_err(),
            "changing refund_payment_id must fail verify_locked_pos_terms"
        );
        tx.rollback().await.unwrap();

        // 3. Change persisted post_close_variances.recorded_by.
        let mut tx = db.begin().await.unwrap();
        sqlx::query(
            "UPDATE baskrel_pos.post_close_variances
             SET recorded_by = $3
             WHERE store_id = $1 AND variance_id = $2",
        )
        .bind(scenario.store_id as i64)
        .bind(VARIANCE_2_ID as i64)
        .bind(var_binding.actor.person as i64 + 1)
        .execute(&mut *tx)
        .await
        .unwrap();
        assert!(
            verify_locked_pos_terms(
                &mut tx,
                &scenario,
                &var_binding,
                CMD_ACCESS_VARIANCE_2,
                &var_cmd,
            )
            .await
            .is_err(),
            "changing variance recorded_by must fail verify_locked_pos_terms"
        );
        tx.rollback().await.unwrap();

        // 4. Swap ExternalTerminal -> GiftCard while keeping tendered_minor > 0 and rounding_delta_minor == 0.
        let mut tx = db.begin().await.unwrap();
        let mut allocs: Vec<Value> = serde_json::from_str(&raw_allocs).unwrap();
        allocs[0]["tender_kind"] = serde_json::to_value(TenderKind::GiftCard).unwrap();
        sqlx::query(
            "UPDATE baskrel_pos.return_receipts
             SET refund_allocations_json = $2::text::jsonb
             WHERE store_id = $1 AND request_key = 'pos-sale-3040006-ret-single'",
        )
        .bind(scenario.store_id as i64)
        .bind(serde_json::to_string(&allocs).unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
        assert!(
            verify_locked_pos_terms(
                &mut tx,
                &scenario,
                &ret_binding,
                CMD_ACCESS_RETURN_SINGLE_3,
                &ret_cmd,
            )
            .await
            .is_err(),
            "swapping ExternalTerminal -> GiftCard must fail verify_locked_pos_terms"
        );
        tx.rollback().await.unwrap();

        // 5. Nonzero rounding_delta_minor on card return allocation.
        let mut tx = db.begin().await.unwrap();
        let mut allocs: Vec<Value> = serde_json::from_str(&raw_allocs).unwrap();
        allocs[0]["rounding_delta_minor"] = json!(1);
        sqlx::query(
            "UPDATE baskrel_pos.return_receipts
             SET refund_allocations_json = $2::text::jsonb
             WHERE store_id = $1 AND request_key = 'pos-sale-3040006-ret-single'",
        )
        .bind(scenario.store_id as i64)
        .bind(serde_json::to_string(&allocs).unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
        assert!(
            verify_locked_pos_terms(
                &mut tx,
                &scenario,
                &ret_binding,
                CMD_ACCESS_RETURN_SINGLE_3,
                &ret_cmd,
            )
            .await
            .is_err(),
            "nonzero rounding_delta_minor must fail verify_locked_pos_terms"
        );
        tx.rollback().await.unwrap();

        // 6. Wrong order_command_id on return_receipts.
        let mut tx = db.begin().await.unwrap();
        sqlx::query(
            "UPDATE baskrel_pos.return_receipts
             SET order_command_id = order_command_id + 1
             WHERE store_id = $1 AND request_key = 'pos-sale-3040006-ret-single'",
        )
        .bind(scenario.store_id as i64)
        .execute(&mut *tx)
        .await
        .unwrap();
        assert!(
            verify_locked_pos_terms(
                &mut tx,
                &scenario,
                &ret_binding,
                CMD_ACCESS_RETURN_SINGLE_3,
                &ret_cmd,
            )
            .await
            .is_err(),
            "wrong order_command_id must fail verify_locked_pos_terms"
        );
        tx.rollback().await.unwrap();

        // 7. Wrong final_order_revision on return_receipts.
        let mut tx = db.begin().await.unwrap();
        sqlx::query(
            "UPDATE baskrel_pos.return_receipts
             SET final_order_revision = final_order_revision + 1
             WHERE store_id = $1 AND request_key = 'pos-sale-3040006-ret-single'",
        )
        .bind(scenario.store_id as i64)
        .execute(&mut *tx)
        .await
        .unwrap();
        assert!(
            verify_locked_pos_terms(
                &mut tx,
                &scenario,
                &ret_binding,
                CMD_ACCESS_RETURN_SINGLE_3,
                &ret_cmd,
            )
            .await
            .is_err(),
            "wrong final_order_revision must fail verify_locked_pos_terms"
        );
        tx.rollback().await.unwrap();

        // 8. Wrong refund tender actor in baskrel_pos.sale_tenders.
        let mut tx = db.begin().await.unwrap();
        sqlx::query(
            "UPDATE baskrel_pos.sale_tenders
             SET actor = $3
             WHERE store_id = $1 AND payment_id = $2::text::numeric",
        )
        .bind(scenario.store_id as i64)
        .bind(PAY_3_REFUND_SINGLE.to_string())
        .bind(ret_binding.actor.person as i64 + 1)
        .execute(&mut *tx)
        .await
        .unwrap();
        assert!(
            verify_locked_pos_terms(
                &mut tx,
                &scenario,
                &ret_binding,
                CMD_ACCESS_RETURN_SINGLE_3,
                &ret_cmd,
            )
            .await
            .is_err(),
            "wrong refund tender actor must fail verify_locked_pos_terms"
        );
        tx.rollback().await.unwrap();

        // 9. Wrong sale state (aborted with completed_session_id cleared).
        let mut tx = db.begin().await.unwrap();
        sqlx::query(
            "UPDATE baskrel_pos.sales
             SET state = 'aborted', completed_session_id = NULL
             WHERE store_id = $1 AND order_id = $2",
        )
        .bind(scenario.store_id as i64)
        .bind(ORDER_3_RETURNS)
        .execute(&mut *tx)
        .await
        .unwrap();
        assert!(
            verify_locked_pos_terms(
                &mut tx,
                &scenario,
                &ret_binding,
                CMD_ACCESS_RETURN_SINGLE_3,
                &ret_cmd,
            )
            .await
            .is_err(),
            "aborted sale state must fail verify_locked_pos_terms"
        );
        tx.rollback().await.unwrap();

        // 10. Wrong original capture amount (tendered_minor = 1, applied_minor = 1).
        let mut tx = db.begin().await.unwrap();
        sqlx::query(
            "UPDATE baskrel_pos.sale_tenders
             SET tendered_minor = 1, applied_minor = 1
             WHERE store_id = $1 AND order_id = $2 AND payment_id = $3::text::numeric",
        )
        .bind(scenario.store_id as i64)
        .bind(ORDER_3_RETURNS)
        .bind(PAY_3_CARD.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
        assert!(
            verify_locked_pos_terms(
                &mut tx,
                &scenario,
                &ret_binding,
                CMD_ACCESS_RETURN_SINGLE_3,
                &ret_cmd,
            )
            .await
            .is_err(),
            "wrong original capture amount must fail verify_locked_pos_terms"
        );
        tx.rollback().await.unwrap();

        // 11. Wrong noncash allocation tendered_minor in return_receipts.
        let mut tx = db.begin().await.unwrap();
        let mut allocs: Vec<Value> = serde_json::from_str(&raw_allocs).unwrap();
        let orig_tendered = allocs[0]["tendered_minor"].as_i64().unwrap();
        allocs[0]["tendered_minor"] = json!(orig_tendered + 1);
        sqlx::query(
            "UPDATE baskrel_pos.return_receipts
             SET refund_allocations_json = $2::text::jsonb
             WHERE store_id = $1 AND request_key = 'pos-sale-3040006-ret-single'",
        )
        .bind(scenario.store_id as i64)
        .bind(serde_json::to_string(&allocs).unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
        assert!(
            verify_locked_pos_terms(
                &mut tx,
                &scenario,
                &ret_binding,
                CMD_ACCESS_RETURN_SINGLE_3,
                &ret_cmd,
            )
            .await
            .is_err(),
            "wrong noncash allocation tendered_minor must fail verify_locked_pos_terms"
        );
        tx.rollback().await.unwrap();
    }
}
