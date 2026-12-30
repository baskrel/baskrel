use baskrel_access::{
    Access, Actor, Authorized, Challenge, Permission, Profile, Protection, Request, Verifier,
};
use baskrel_cart::{Applied, Kind as CartKind, Line as CartLine, Promotion};
use baskrel_catalog::bundle::{AllowedChild, BundleDefinition, BundlePick, BundleSelection};
use baskrel_catalog::options::{
    OptionChoice, OptionGroup, OptionScope, ProductFeeOverride, SelectionMode,
};
use baskrel_catalog_postgres::{
    AttachmentRecord, BoundOptionSelection, CATEGORY_TAXONOMY, PgBundleCatalog, ProductInput,
    ProductStatus, TaxonomyTermInput, VariantInput, VariantStatus, assign_product_term,
    expand_bundle_from_db, load_order_line_attachments, resolve_and_bind_options, upsert_bundle,
    upsert_option_group, upsert_product, upsert_product_fee_override, upsert_taxonomy_term,
    upsert_variant,
};
use baskrel_companies::{
    Agreement, Approval, Buyer, Choice as PurchaseChoice, Company, Directory, Membership, Period,
    Permission as CompanyPermission, Standing,
};
use baskrel_coupons::allocation::{
    GiftCardAllocationItem, GiftCardAllocator, GiftCardRefundItem, GiftCardRefundRequest,
};
use baskrel_coupons::tier::{TierDiscountRule, WinningDiscount, select_winning_discount};
use baskrel_coupons::usage::{CouponUsageStore, UsageError, UsageState};
use baskrel_coupons::{Benefit, Context, Line as CouponLine, Rule, State as CardState};
use baskrel_coupons_postgres::{
    PgCouponUsageStore, count_active_usage, load_rule_by_code, select_buyer_tier_discount,
    upsert_rule, upsert_tier_schedule,
};
use baskrel_evidence_postgres as evidence;
use baskrel_gift_cards_postgres::{
    Card, IssuanceItem, PgGiftCardAllocator, balance as gift_card_balance, card_metadata,
    issue_batch,
};
use baskrel_inventory::ReturnDisposition;
use baskrel_inventory_postgres::{self as stock, Key as StockKey};
use baskrel_media_store::{
    Error as MediaError, MediaStore, MediaType, MemoryMediaStore, RetrievalScope, RetrievalToken,
    SigningKey, UploadPolicy, validate_upload,
};
use baskrel_orders::{Order, Reason, Stamp};
use baskrel_orders_postgres::{self as orders, Currency, LineMetadata, StockComponent};
use baskrel_pos::authority::{PosCommand, PosCommandEffect, PosPermission, PosReturnDisposition};
use baskrel_pos::basket::{BasketLine, BasketLineKind, CounterBasket, quote_basket};
use baskrel_pos::session::RegisterConfig;
use baskrel_pos::tender::{
    CashRoundingPolicy, TenderCatalog, TenderKind, TenderSpec, TenderSplitEntry,
};
use baskrel_pos_postgres::baskets::{
    list_parked_baskets, load_basket, park_basket, resume_basket, save_basket,
};
use baskrel_pos_postgres::checkout::{
    AbortPartialRequest, BundleStockLine, CommitSaleRequest, CompletePartialRequest,
    CouponCommitSpec, PosReturnRequest, SaleState, StockLine, abort_partial_sale, commit_sale,
    complete_partial_sale, return_pos_bundle_line, return_pos_line,
};
use baskrel_pos_postgres::sessions::{OpenSessionRequest, open_session, register_device};
use baskrel_pos_postgres::{Error, migrate};
use baskrel_postgres::transaction;
use baskrel_pricing::Tier;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{ExactAmount, Money, Quantity};
use sqlx::{Connection, PgConnection};
use std::marker::PhantomData;
use std::sync::Arc;
use tokio::sync::Barrier;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cad;

impl Currency for Cad {
    fn code(self) -> &'static str {
        "CAD"
    }
}

struct TestVerifier;

impl Verifier for TestVerifier {
    type Proof = Challenge;

    fn verify(&self, challenge: Challenge, proof: &Challenge) -> bool {
        challenge == *proof
    }
}

const NO_PERMIT: Option<Authorized<PosCommand>> = None;

fn rate_std() -> [Rate; 1] {
    [Rate {
        revision_id: 201,
        code: None,
        ppm: 150_000,
        compound: false,
    }]
}

fn rate_reduced() -> [Rate; 1] {
    [Rate {
        revision_id: 202,
        code: None,
        ppm: 50_000,
        compound: false,
    }]
}

fn register_cfg(store: u64, register_id: u64, location_id: i64) -> RegisterConfig {
    RegisterConfig {
        store,
        register_id,
        location_id,
        code: format!("w4-reg-{register_id}"),
        label: format!("Wave 4 Register {register_id}"),
        currency: *b"CAD",
    }
}

fn tender_catalog_gc_first() -> TenderCatalog {
    TenderCatalog::new(vec![
        TenderSpec {
            code: "gift_card".into(),
            kind: TenderKind::GiftCard,
            label: "Gift Card".into(),
            accepts_change: false,
            cash_rounding_eligible: false,
            reclassifiable: false,
            refund_priority: 10,
            enabled: true,
        },
        TenderSpec {
            code: "card".into(),
            kind: TenderKind::ExternalTerminal,
            label: "External Card".into(),
            accepts_change: false,
            cash_rounding_eligible: false,
            reclassifiable: true,
            refund_priority: 20,
            enabled: true,
        },
        TenderSpec {
            code: "cash".into(),
            kind: TenderKind::Cash,
            label: "Cash".into(),
            accepts_change: true,
            cash_rounding_eligible: true,
            reclassifiable: true,
            refund_priority: 30,
            enabled: true,
        },
    ])
    .unwrap()
}

fn digest(tag: u8) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[0] = tag;
    out[31] = tag;
    out
}

fn minimal_png() -> Vec<u8> {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&1u32.to_be_bytes());
    bytes.extend_from_slice(&1u32.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
    bytes.extend_from_slice(&[0; 4]);
    bytes
}

async fn db_now_ms(db: &mut PgConnection) -> i64 {
    sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
        .fetch_one(db)
        .await
        .unwrap()
}

async fn connect_wave4() -> PgConnection {
    static INIT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = INIT.lock().await;
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    orders::migrate(&mut db).await.unwrap();
    stock::migrate(&mut db).await.unwrap();
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    evidence::migrate(&mut db).await.unwrap();
    baskrel_access_postgres::migrate(&mut db).await.unwrap();
    baskrel_coupons_postgres::migrate(&mut db).await.unwrap();
    baskrel_gift_cards_postgres::migrate(&mut db).await.unwrap();
    baskrel_catalog_postgres::migrate(&mut db).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn to_cad_rule(rule: &Rule<[u8; 3]>) -> Rule<Cad> {
    assert_eq!(rule.currency, *b"CAD");
    let money = |m: Money<[u8; 3]>| Money::from_minor(m.minor, Cad);
    let benefit = match rule.benefit {
        Benefit::Percent(bps) => Benefit::Percent(bps),
        Benefit::FixedCart(m) => Benefit::FixedCart(money(m)),
        Benefit::FixedProduct(m) => Benefit::FixedProduct(money(m)),
        Benefit::StoreCredit => Benefit::StoreCredit,
    };
    Rule {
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

fn catalog_line(line_id: u64, variant_id: u64, unit_price_minor: i64, qty: u32) -> BasketLine {
    BasketLine {
        line_id,
        description: format!("Synthetic item {variant_id}"),
        quantity_units: qty,
        kind: BasketLineKind::Catalog {
            product_id: variant_id,
            variant_id,
            sku: format!("SYN-{variant_id}"),
            label: format!("Item {variant_id}"),
            unit_price_minor,
            tax_class: "std".into(),
            categories: vec![10],
            on_sale: false,
            eligible: true,
            unit_id: 1,
        },
    }
}

fn metadata_from_quote(meta: &[baskrel_pos::basket::LineTextMetadata]) -> Vec<LineMetadata> {
    meta.iter()
        .map(|m| LineMetadata {
            line_id: m.line_id,
            description: m.description.clone(),
            sku: Some(m.sku.clone()),
            label: Some(m.label.clone()),
        })
        .collect()
}

fn mint_permit(store: u64, person: u64, command: PosCommand) -> Authorized<PosCommand> {
    let mut access = Access::bootstrap(
        store,
        person,
        [command.permission],
        u128::from(store) + 777,
        TestVerifier,
    );
    let actor = Actor {
        store,
        person,
        profile: Profile::Admin,
        client: 1,
    };
    let session = access.sign_in(actor, 100, 1_000_000).unwrap();
    if command.permission.protection() == Protection::Routine {
        access.authorize(session, 101, command).unwrap()
    } else {
        let ch = access
            .propose(session, 101, 10_000, Request::Perform(command.clone()))
            .unwrap();
        match access
            .confirm(session, 102, ch, &ch, Request::Perform(command))
            .unwrap()
        {
            baskrel_access::Outcome::Permit(permit) => permit,
            _ => panic!("expected authorized permit"),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn return_permit(
    store: u64,
    register_id: u64,
    session_id: u64,
    expected_revision: u64,
    order_id: u64,
    line_id: u64,
    quantity_thousandths: i64,
    disposition: ReturnDisposition,
    amount_minor: i64,
    refunds: Vec<(u64, String, i64, i64)>,
    actor: u64,
) -> Authorized<PosCommand> {
    let disp = match disposition {
        ReturnDisposition::Restock => PosReturnDisposition::Restock,
        ReturnDisposition::Discard => PosReturnDisposition::Discard,
        ReturnDisposition::Quarantine => PosReturnDisposition::Quarantine,
    };
    mint_permit(
        store,
        actor,
        PosCommand {
            permission: PosPermission::ProcessReturn,
            store,
            register_id,
            session_id,
            expected_revision,
            order_id: Some(order_id),
            amount_minor: Some(amount_minor),
            effect: Some(PosCommandEffect::Return {
                line_id,
                quantity_thousandths,
                disposition: disp,
                currency: *b"CAD",
                post_close: false,
                variance_reason: None,
                refunds,
            }),
        },
    )
}

#[allow(clippy::too_many_arguments)]
async fn setup_register_and_session(
    db: &mut PgConnection,
    store: u64,
    register_id: u64,
    location_id: i64,
    session_id: u64,
    actor: u64,
    at_ms: i64,
    request_key: &str,
) {
    let cfg = register_cfg(store, register_id, location_id);
    transaction(db, async |tx| {
        register_device(tx, &cfg).await?;
        open_session(
            tx,
            &OpenSessionRequest {
                session_id,
                config: &cfg,
                actor,
                at_ms,
                local_day: "2026-12-29",
                opening_float_minor: None,
                request_key,
            },
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[allow(clippy::too_many_arguments)]
async fn seed_catalog_item(
    db: &mut PgConnection,
    store: u64,
    product_id: i64,
    variant_id: i64,
    sku: &str,
    price_minor: i64,
    tax_class: &str,
    actor: u64,
    now_ms: i64,
) {
    transaction(db, async |tx| {
        upsert_product(
            tx,
            store,
            &ProductInput {
                product_id,
                slug: format!("prod-{product_id}"),
                title: format!("Synthetic Product {product_id}"),
                description: String::new(),
                short_description: String::new(),
                purchase_note: String::new(),
                status: ProductStatus::Published,
                tax_class: tax_class.into(),
            },
            None,
            actor,
            now_ms,
        )
        .await?;
        upsert_variant(
            tx,
            store,
            &VariantInput {
                variant_id,
                product_id,
                sku: sku.into(),
                description: String::new(),
                currency: *b"CAD",
                regular_price_minor: price_minor,
                sale_price_minor: None,
                shipping_class: "standard".into(),
                selling_unit: "each".into(),
                step_thousandths: 1_000,
                pieces_per_unit: 1_000,
                min_thousandths: 1_000,
                max_thousandths: None,
                status: VariantStatus::Active,
            },
            None,
            actor,
            now_ms,
        )
        .await?;
        Ok::<_, baskrel_catalog_postgres::Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn pos_checkout_with_persisted_coupon_and_parked_cart() {
    let mut db = connect_wave4().await;
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let store = 4101;
    let location = 41;
    let reg_a = 1;
    let reg_b = 2;
    let sess_a = 101;
    let sess_b = 102;
    let actor = 7;
    let variant = 41_001_i64;
    let race_variant_b = 41_002_i64;
    let now_ms = db_now_ms(&mut db).await;
    let now_sec = now_ms.div_euclid(1_000);
    let rates = rate_std();
    let catalog = tender_catalog_gc_first();
    let coupon_store = PgCouponUsageStore;
    let gift_cards = PgGiftCardAllocator;

    transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[
                Quantity::from_thousandths(10_000, StockKey { location, variant }),
                Quantity::from_thousandths(
                    10_000,
                    StockKey {
                        location,
                        variant: race_variant_b,
                    },
                ),
            ],
        )
        .await
        .unwrap();
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();
    setup_register_and_session(
        &mut db, store, reg_a, location, sess_a, actor, now_ms, "w4-c-sa",
    )
    .await;
    setup_register_and_session(
        &mut db, store, reg_b, location, sess_b, actor, now_ms, "w4-c-sb",
    )
    .await;

    // Persist a reusable coupon rule (limit 2) and a single-use race coupon (limit 1).
    let mut main_rule = Rule::new(410, *b"CAD", Benefit::Percent(1_000));
    main_rule.usage_limit = Some(2);
    let mut race_rule = Rule::new(
        411,
        *b"CAD",
        Benefit::FixedCart(Money::from_minor(200, *b"CAD")),
    );
    race_rule.usage_limit = Some(1);

    let (stored_main, stored_race) = transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "SAVE10", &main_rule, true, None, actor, now_ms).await?;
        upsert_rule(tx, store, "ONCE2", &race_rule, true, None, actor, now_ms).await?;
        let m = load_rule_by_code(tx, store, "save10").await?.unwrap();
        let r = load_rule_by_code(tx, store, "once2").await?.unwrap();
        Ok::<_, baskrel_coupons_postgres::Error>((m, r))
    })
    .await
    .unwrap();

    // 1. Parked cart reserves zero coupon usage slots.
    let mut parked_basket = CounterBasket::new(1, store, reg_a).unwrap();
    parked_basket
        .add_line(catalog_line(1, variant as u64, 1_000, 1))
        .unwrap();
    parked_basket.set_coupon(stored_main.rule.id).unwrap();

    let resumed = transaction(&mut db, async |tx| {
        save_basket(tx, &parked_basket, None).await?;
        park_basket(tx, store, 1).await?;
        assert_eq!(list_parked_baskets(tx, store, reg_a).await?.len(), 1);
        resume_basket(tx, store, 1).await?;
        load_basket(tx, store, 1).await
    })
    .await
    .unwrap();

    let (active_after_park, rows_after_park) = transaction(&mut db, async |tx| {
        let (used, _) = count_active_usage(tx, store, stored_main.rule.id, None)
            .await
            .unwrap();
        let rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_coupons.usage_reservations
             WHERE store = $1 AND coupon_id = $2",
        )
        .bind(store as i64)
        .bind(stored_main.rule.id as i64)
        .fetch_one(&mut **tx)
        .await
        .unwrap();
        Ok::<_, sqlx::Error>((used, rows))
    })
    .await
    .unwrap();
    assert_eq!(active_after_park, 0);
    assert_eq!(rows_after_park, 0);

    // 2. Full settlement commits usage via PgCouponUsageStore (1000 - 100 = 900 + 135 HST = 1035).
    let cad_main = to_cad_rule(&stored_main.rule);
    let ctx_main = Context {
        now: now_sec,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(1_000, Cad)),
        used: Some(0),
        used_by_customer: None,
        applied: &[],
    };
    let quoted = quote_basket::<Cad, i64>(
        &resumed,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Taxable(&rates)),
        Some((&cad_main, &ctx_main)),
    )
    .unwrap();
    assert_eq!(quoted.cart_quote.totals.gross.minor, 1_035);
    let stamp = Stamp {
        actor,
        at_ms: now_ms,
    };
    let order = Order::new(quoted.cart_quote, stamp).unwrap();
    let meta = metadata_from_quote(&quoted.line_metadata);
    let stock_lines = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, StockKey { location, variant }),
    }];
    let full_entries = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 1_035,
        external_ref: Some("TERM-W4-1".into()),
        gift_card_digest: None,
        payment_id: 410_001,
    }];
    let stock_expires_ms = now_ms + 600_000;

    let full_req = CommitSaleRequest {
        store,
        register_id: reg_a,
        session_id: sess_a,
        basket_id: Some(1),
        expected_basket_revision: Some(resumed.revision()),
        order_id: 41_101,
        order_number: None,
        order: &order,
        line_metadata: &meta,
        channel: "pos",
        stock_lines: &stock_lines,
        bundle_lines: &[],
        stock_expires_ms,
        shortfall_overrides: &[],
        coupon: Some(CouponCommitSpec {
            coupon_id: stored_main.rule.id,
            customer_id: None,
            expected_rule_revision: Some(stored_main.revision),
        }),
        coupon_rule: Some((&cad_main, &ctx_main)),
        tier_purchase: None,
        entries: &full_entries,
        catalog: &catalog,
        rounding: CashRoundingPolicy::Exact,
        base_command_id: 10,
        stamp,
        request_key: "w4-coupon-full-1",
    };

    let receipt = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &full_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(receipt.state, SaleState::Completed);
    assert_eq!(receipt.coupon_replayed, Some(false));

    let replay = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &full_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.coupon_replayed, Some(true));

    let usage_full = transaction(&mut db, async |tx| {
        let u = coupon_store
            .load_usage(tx, store, 41_101)
            .await
            .unwrap()
            .unwrap();
        let (used, _) = count_active_usage(tx, store, stored_main.rule.id, None)
            .await
            .unwrap();
        Ok::<_, sqlx::Error>((u, used))
    })
    .await
    .unwrap();
    assert_eq!(usage_full.0.state, UsageState::Committed);
    assert_eq!(usage_full.1, 1);

    // 3. Partial settlement holds coupon slot; abort_partial_sale releases it and replay stays valid.
    let mut partial_basket = CounterBasket::new(2, store, reg_a).unwrap();
    partial_basket
        .add_line(catalog_line(1, variant as u64, 1_000, 1))
        .unwrap();
    partial_basket.set_coupon(stored_main.rule.id).unwrap();
    transaction(&mut db, async |tx| {
        save_basket(tx, &partial_basket, None).await
    })
    .await
    .unwrap();

    let ctx_partial = Context {
        used: Some(1),
        ..ctx_main
    };
    let quoted_partial = quote_basket::<Cad, i64>(
        &partial_basket,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Taxable(&rates)),
        Some((&cad_main, &ctx_partial)),
    )
    .unwrap();
    let order_partial = Order::new(quoted_partial.cart_quote, stamp).unwrap();
    let meta_partial = metadata_from_quote(&quoted_partial.line_metadata);
    let partial_entries = [TenderSplitEntry {
        tender_code: "cash".into(),
        amount_minor: 500,
        external_ref: None,
        gift_card_digest: None,
        payment_id: 410_002,
    }];
    let partial_req = CommitSaleRequest {
        store,
        register_id: reg_a,
        session_id: sess_a,
        basket_id: Some(2),
        expected_basket_revision: Some(partial_basket.revision()),
        order_id: 41_102,
        order_number: None,
        order: &order_partial,
        line_metadata: &meta_partial,
        channel: "pos",
        stock_lines: &stock_lines,
        bundle_lines: &[],
        stock_expires_ms,
        shortfall_overrides: &[],
        coupon: Some(CouponCommitSpec {
            coupon_id: stored_main.rule.id,
            customer_id: None,
            expected_rule_revision: Some(stored_main.revision),
        }),
        coupon_rule: Some((&cad_main, &ctx_partial)),
        tier_purchase: None,
        entries: &partial_entries,
        catalog: &catalog,
        rounding: CashRoundingPolicy::Exact,
        base_command_id: 20,
        stamp,
        request_key: "w4-coupon-partial-2",
    };

    let held_receipt = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &partial_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(held_receipt.state, SaleState::OpenPartial);

    let (held_state, held_count) = transaction(&mut db, async |tx| {
        let u = coupon_store
            .load_usage(tx, store, 41_102)
            .await
            .unwrap()
            .unwrap();
        let (used, _) = count_active_usage(tx, store, stored_main.rule.id, None)
            .await
            .unwrap();
        Ok::<_, sqlx::Error>((u.state, used))
    })
    .await
    .unwrap();
    assert_eq!(held_state, UsageState::Reserved);
    assert_eq!(held_count, 2);

    let abort_permit = mint_permit(
        store,
        actor,
        PosCommand {
            permission: PosPermission::ProcessReturn,
            store,
            register_id: reg_a,
            session_id: sess_a,
            expected_revision: 1,
            order_id: Some(41_102),
            amount_minor: Some(500),
            effect: Some(PosCommandEffect::AbortPaid {
                order_id: 41_102,
                session_id: sess_a,
                currency: *b"CAD",
                post_close: false,
                variance_reason: None,
                refunds: vec![(410_002, "cash".into(), 500, 500)],
            }),
        },
    );
    let aborted = transaction(&mut db, async |tx| {
        abort_partial_sale::<Cad, i64, _, _, _>(
            tx,
            &AbortPartialRequest {
                store,
                session_id: sess_a,
                order_id: 41_102,
                currency: Cad,
                expected_order_revision: 1,
                expected_stock_revision: 0,
                reason: Reason::CustomerRequest,
                refund_ids: &[baskrel_pos_postgres::checkout::CapturedRefundId {
                    capture_payment_id: 410_002,
                    refund_payment_id: 410_102,
                }],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 30,
                stamp: Stamp {
                    actor,
                    at_ms: now_ms + 1_000,
                },
                request_key: "w4-coupon-abort-2",
                unit: PhantomData,
            },
            &coupon_store,
            &gift_cards,
            Some(abort_permit),
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(aborted.state, SaleState::Aborted);
    assert_eq!(aborted.coupon_replayed, Some(false));

    let (released_state, released_count) = transaction(&mut db, async |tx| {
        let u = coupon_store
            .load_usage(tx, store, 41_102)
            .await
            .unwrap()
            .unwrap();
        let (used, _) = count_active_usage(tx, store, stored_main.rule.id, None)
            .await
            .unwrap();
        Ok::<_, sqlx::Error>((u.state, used))
    })
    .await
    .unwrap();
    assert_eq!(released_state, UsageState::Released);
    assert_eq!(released_count, 1);

    let replay_aborted_commit = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &partial_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(replay_aborted_commit.state, SaleState::Aborted);
    assert!(replay_aborted_commit.replayed);
    assert_eq!(replay_aborted_commit.coupon_replayed, Some(true));

    // 4. Concurrent usage-limit=1 race across two registers on distinct variants
    //    collides directly on baskrel_coupons.rules FOR UPDATE and lets strictly 1 sale win.
    let mut b_race_a = CounterBasket::new(3, store, reg_a).unwrap();
    b_race_a
        .add_line(catalog_line(1, variant as u64, 1_000, 1))
        .unwrap();
    b_race_a.set_coupon(stored_race.rule.id).unwrap();
    let mut b_race_b = CounterBasket::new(4, store, reg_b).unwrap();
    b_race_b
        .add_line(catalog_line(1, race_variant_b as u64, 1_000, 1))
        .unwrap();
    b_race_b.set_coupon(stored_race.rule.id).unwrap();
    let stock_lines_b = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(
            1_000,
            StockKey {
                location,
                variant: race_variant_b,
            },
        ),
    }];
    transaction(&mut db, async |tx| {
        save_basket(tx, &b_race_a, None).await?;
        save_basket(tx, &b_race_b, None).await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let cad_race = to_cad_rule(&stored_race.rule);
    let ctx_race = Context {
        now: now_sec,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(1_000, Cad)),
        used: Some(0),
        used_by_customer: None,
        applied: &[],
    };
    let q_race_a = quote_basket::<Cad, i64>(
        &b_race_a,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Taxable(&rates)),
        Some((&cad_race, &ctx_race)),
    )
    .unwrap();
    let q_race_b = quote_basket::<Cad, i64>(
        &b_race_b,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Taxable(&rates)),
        Some((&cad_race, &ctx_race)),
    )
    .unwrap();
    assert_eq!(q_race_a.cart_quote.totals.gross.minor, 920);
    let ord_race_a = Order::new(q_race_a.cart_quote, stamp).unwrap();
    let ord_race_b = Order::new(q_race_b.cart_quote, stamp).unwrap();
    let meta_race_a = metadata_from_quote(&q_race_a.line_metadata);
    let meta_race_b = metadata_from_quote(&q_race_b.line_metadata);
    let pay_race_a = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 920,
        external_ref: Some("TERM-RACE-A".into()),
        gift_card_digest: None,
        payment_id: 410_201,
    }];
    let pay_race_b = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 920,
        external_ref: Some("TERM-RACE-B".into()),
        gift_card_digest: None,
        payment_id: 410_202,
    }];

    let mut c1 = PgConnection::connect(&url).await.unwrap();
    let mut c2 = PgConnection::connect(&url).await.unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let b1 = Arc::clone(&barrier);
    let b2 = Arc::clone(&barrier);
    let (res_a, res_b) = tokio::join!(
        async {
            b1.wait().await;
            transaction(&mut c1, async |tx| {
                commit_sale(
                    tx,
                    &CommitSaleRequest {
                        store,
                        register_id: reg_a,
                        session_id: sess_a,
                        basket_id: Some(3),
                        expected_basket_revision: Some(b_race_a.revision()),
                        order_id: 41_103,
                        order_number: None,
                        order: &ord_race_a,
                        line_metadata: &meta_race_a,
                        channel: "pos",
                        stock_lines: &stock_lines,
                        bundle_lines: &[],
                        stock_expires_ms,
                        shortfall_overrides: &[],
                        coupon: Some(CouponCommitSpec {
                            coupon_id: stored_race.rule.id,
                            customer_id: None,
                            expected_rule_revision: Some(stored_race.revision),
                        }),
                        coupon_rule: Some((&cad_race, &ctx_race)),
                        tier_purchase: None,
                        entries: &pay_race_a,
                        catalog: &catalog,
                        rounding: CashRoundingPolicy::Exact,
                        base_command_id: 40,
                        stamp,
                        request_key: "w4-coupon-race-a",
                    },
                    &coupon_store,
                    &gift_cards,
                    &PgBundleCatalog,
                    NO_PERMIT,
                )
                .await
            })
            .await
        },
        async {
            b2.wait().await;
            transaction(&mut c2, async |tx| {
                commit_sale(
                    tx,
                    &CommitSaleRequest {
                        store,
                        register_id: reg_b,
                        session_id: sess_b,
                        basket_id: Some(4),
                        expected_basket_revision: Some(b_race_b.revision()),
                        order_id: 41_104,
                        order_number: None,
                        order: &ord_race_b,
                        line_metadata: &meta_race_b,
                        channel: "pos",
                        stock_lines: &stock_lines_b,
                        bundle_lines: &[],
                        stock_expires_ms,
                        shortfall_overrides: &[],
                        coupon: Some(CouponCommitSpec {
                            coupon_id: stored_race.rule.id,
                            customer_id: None,
                            expected_rule_revision: Some(stored_race.revision),
                        }),
                        coupon_rule: Some((&cad_race, &ctx_race)),
                        tier_purchase: None,
                        entries: &pay_race_b,
                        catalog: &catalog,
                        rounding: CashRoundingPolicy::Exact,
                        base_command_id: 50,
                        stamp,
                        request_key: "w4-coupon-race-b",
                    },
                    &coupon_store,
                    &gift_cards,
                    &PgBundleCatalog,
                    NO_PERMIT,
                )
                .await
            })
            .await
        }
    );
    let (winners, loser_err) = match (res_a, res_b) {
        (Ok(_), Err(err)) | (Err(err), Ok(_)) => (1, err),
        other => panic!("expected strictly 1 winner in usage-limit race, got {other:?}"),
    };
    assert_eq!(winners, 1);
    assert!(matches!(
        loser_err,
        Error::CouponUsage(UsageError::UsageLimitExceeded)
    ));
    let race_used = transaction(&mut db, async |tx| {
        let (used, _) = count_active_usage(tx, store, stored_race.rule.id, None)
            .await
            .unwrap();
        Ok::<_, sqlx::Error>(used)
    })
    .await
    .unwrap();
    assert_eq!(race_used, 1);

    // 5. Tier-vs-manual precedence with baskrel-coupons-postgres picks best single discount and tie-breaks to manual.
    let company_id = 701;
    let validity = Period {
        from_ms: now_ms - 60_000,
        until_ms: Some(now_ms + 3_600_000),
    };
    let companies = [Company {
        store,
        id: company_id,
        revision: 1,
        standing: Standing::Active,
        terms: Some(Agreement {
            id: 901,
            revision: 1,
            validity,
        }),
    }];
    let buyer = Buyer { store, person: 88 };
    let approver = Buyer { store, person: 1 };
    let buy_perms = [CompanyPermission::Buy];
    let memberships = [Membership {
        approval: Approval {
            actor: approver,
            manager: 1,
            evidence: 501,
            at_ms: now_ms - 1_000,
        },
        id: 301,
        revision: 1,
        buyer,
        company: company_id,
        validity,
        revoked_at_ms: None,
        permissions: &buy_perms,
    }];
    let dir = Directory::new(&companies, &memberships, now_ms);
    let company_purchase = dir
        .purchase(buyer, PurchaseChoice::Company(company_id))
        .unwrap();
    let personal_purchase = dir.purchase(buyer, PurchaseChoice::Personal).unwrap();

    let schedule = TierDiscountRule {
        id: 801,
        revision: 1,
        company_id,
        currency: *b"CAD",
        priority: 10,
        tiers: vec![Tier::new(0, 1_000), Tier::new(5_000, 1_500)],
        exclude_sale_items: false,
    };
    transaction(&mut db, async |tx| {
        upsert_tier_schedule(tx, store, &schedule, true, None, actor, now_ms).await
    })
    .await
    .unwrap();

    #[allow(clippy::too_many_arguments)]
    async fn eval_precedence(
        db: &mut PgConnection,
        store: u64,
        variant: u64,
        now_sec: i64,
        personal_purchase: &baskrel_companies::Purchase,
        company_purchase: &baskrel_companies::Purchase,
        spend_minor: i64,
        manual_minor: i64,
    ) -> Option<WinningDiscount<[u8; 3]>> {
        let spend = ExactAmount::from(Money::from_minor(spend_minor, *b"CAD"));
        let line = [CouponLine {
            id: 1,
            product: 1,
            variant,
            categories: Some(&[10]),
            on_sale: Some(false),
            quantity_thousandths: 1_000,
            amount: spend,
        }];
        let manual_rule = Rule::new(
            412,
            *b"CAD",
            Benefit::FixedCart(Money::from_minor(manual_minor, *b"CAD")),
        );
        let manual_ctx = Context {
            now: now_sec,
            roles: Some(&[]),
            recipient_matches: None,
            first_order: None,
            spend,
            used: Some(0),
            used_by_customer: None,
            applied: &[],
        };
        let manual_quote = manual_rule.quote(&manual_ctx, &line).unwrap();
        let tier_quote = transaction(db, async |tx| {
            assert!(
                select_buyer_tier_discount(tx, store, personal_purchase, spend, &line)
                    .await?
                    .is_none()
            );
            select_buyer_tier_discount(tx, store, company_purchase, spend, &line).await
        })
        .await
        .unwrap();
        select_winning_discount(tier_quote, Some(manual_quote)).unwrap()
    }

    // Tier wins (15% of 10_000 = 1_500 > manual 1_000).
    let tier_win = eval_precedence(
        &mut db,
        store,
        variant as u64,
        now_sec,
        &personal_purchase,
        &company_purchase,
        10_000,
        1_000,
    )
    .await
    .unwrap();
    assert!(matches!(
        tier_win,
        WinningDiscount::Tier(ref q) if q.total == ExactAmount::from(Money::from_minor(1_500, *b"CAD"))
    ));

    // Manual wins (manual 500 > 10% of 2_000 = 200).
    let manual_win = eval_precedence(
        &mut db,
        store,
        variant as u64,
        now_sec,
        &personal_purchase,
        &company_purchase,
        2_000,
        500,
    )
    .await
    .unwrap();
    assert!(matches!(
        manual_win,
        WinningDiscount::Manual(ref q) if q.total == ExactAmount::from(Money::from_minor(500, *b"CAD"))
    ));

    // Exact tie breaks to manual (manual 200 == 10% of 2_000 = 200).
    let tie_win = eval_precedence(
        &mut db,
        store,
        variant as u64,
        now_sec,
        &personal_purchase,
        &company_purchase,
        2_000,
        200,
    )
    .await
    .unwrap();
    assert!(matches!(
        tie_win,
        WinningDiscount::Manual(ref q) if q.total == ExactAmount::from(Money::from_minor(200, *b"CAD"))
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn pos_checkout_with_multi_card_gift_card_allocator() {
    let mut db = connect_wave4().await;
    let store = 4201;
    let location = 42;
    let reg = 1;
    let sess = 201;
    let actor = 7;
    let variant = 42_001_i64;
    let now_ms = db_now_ms(&mut db).await;
    let catalog = tender_catalog_gc_first();
    let coupon_store = PgCouponUsageStore;
    let gift_cards = PgGiftCardAllocator;

    transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[Quantity::from_thousandths(
                10_000,
                StockKey { location, variant },
            )],
        )
        .await
        .unwrap();
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();
    setup_register_and_session(
        &mut db, store, reg, location, sess, actor, now_ms, "w4-gc-s1",
    )
    .await;

    let card_a = Card {
        store: store as i64,
        currency: *b"CAD",
        digest: digest(0x10),
    };
    let card_b = Card {
        store: store as i64,
        currency: *b"CAD",
        digest: digest(0x20),
    };
    transaction(&mut db, async |tx| {
        let issued = issue_batch(
            tx,
            "paid-batch-4201",
            &[
                IssuanceItem {
                    card: card_a,
                    cents: 1_000,
                    expires_at: None,
                    recipient_claim_ref: None,
                },
                IssuanceItem {
                    card: card_b,
                    cents: 1_000,
                    expires_at: None,
                    recipient_claim_ref: None,
                },
            ],
        )
        .await
        .unwrap();
        assert_eq!(issued.len(), 2);
        let meta_a = card_metadata(tx, card_a).await.unwrap().unwrap();
        let meta_b = card_metadata(tx, card_b).await.unwrap().unwrap();
        assert!(meta_a.tax_exempt && meta_a.post_tax_tender);
        assert_eq!((meta_a.issued_count, meta_a.issuance_index), (2, 0));
        assert_eq!((meta_b.issued_count, meta_b.issuance_index), (2, 1));
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();

    // Order 1: 2 units x 1_000 (exempt) = 2_000 gross.
    let mut b1 = CounterBasket::new(10, store, reg).unwrap();
    b1.add_line(catalog_line(1, variant as u64, 1_000, 2))
        .unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &b1, None).await)
        .await
        .unwrap();
    let q1 =
        quote_basket::<Cad, i64>(&b1, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None).unwrap();
    assert_eq!(q1.cart_quote.totals.gross.minor, 2_000);
    let stamp = Stamp {
        actor,
        at_ms: now_ms,
    };
    let ord1 = Order::new(q1.cart_quote, stamp).unwrap();
    let meta1 = metadata_from_quote(&q1.line_metadata);
    let stock1 = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(2_000, StockKey { location, variant }),
    }];
    // Deliberately pass card_b (0x20) before card_a (0x10) to verify canonical digest sorting.
    let initial_gc_entries = [
        TenderSplitEntry {
            tender_code: "gift_card".into(),
            amount_minor: 700,
            external_ref: None,
            gift_card_digest: Some(card_b.digest),
            payment_id: 420_001,
        },
        TenderSplitEntry {
            tender_code: "gift_card".into(),
            amount_minor: 800,
            external_ref: None,
            gift_card_digest: Some(card_a.digest),
            payment_id: 420_002,
        },
    ];
    let stock_expires_ms = now_ms + 600_000;
    let partial_req = CommitSaleRequest {
        store,
        register_id: reg,
        session_id: sess,
        basket_id: Some(10),
        expected_basket_revision: Some(b1.revision()),
        order_id: 42_101,
        order_number: None,
        order: &ord1,
        line_metadata: &meta1,
        channel: "pos",
        stock_lines: &stock1,
        bundle_lines: &[],
        stock_expires_ms,
        shortfall_overrides: &[],
        coupon: None,
        coupon_rule: None,
        tier_purchase: None,
        entries: &initial_gc_entries,
        catalog: &catalog,
        rounding: CashRoundingPolicy::Exact,
        base_command_id: 100,
        stamp,
        request_key: "w4-gc-commit-1",
    };

    let held = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &partial_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(held.state, SaleState::OpenPartial);
    assert_eq!(held.gift_card_replayed, Some(false));

    let held_replay = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &partial_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(held_replay.replayed);
    assert_eq!(held_replay.gift_card_replayed, Some(true));

    let bal_a = gift_card_balance(&mut db, card_a).await.unwrap();
    let bal_b = gift_card_balance(&mut db, card_b).await.unwrap();
    assert_eq!((bal_a.balance, bal_a.available), (1_000, 200));
    assert_eq!((bal_b.balance, bal_b.available), (1_000, 300));

    let loaded_held = transaction(&mut db, async |tx| {
        Ok::<_, Error>(gift_cards.load_allocations(tx, store, 42_101).await?)
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(loaded_held.allocations.len(), 2);
    assert_eq!(loaded_held.allocations[0].digest, card_a.digest);
    assert_eq!(loaded_held.allocations[0].state, CardState::Held);
    assert_eq!(loaded_held.allocations[1].digest, card_b.digest);
    assert_eq!(loaded_held.allocations[1].state, CardState::Held);

    // Complete partial sale with 500 cash.
    let cash_entry = [TenderSplitEntry {
        tender_code: "cash".into(),
        amount_minor: 500,
        external_ref: None,
        gift_card_digest: None,
        payment_id: 420_003,
    }];
    let complete_req = CompletePartialRequest::<Cad, i64> {
        store,
        session_id: sess,
        order_id: 42_101,
        currency: Cad,
        expected_order_revision: 0,
        remaining_entries: &cash_entry,
        catalog: &catalog,
        rounding: CashRoundingPolicy::Exact,
        base_command_id: 110,
        stamp: Stamp {
            actor,
            at_ms: now_ms + 1_000,
        },
        request_key: "w4-gc-complete-1",
        unit: PhantomData,
    };
    let completed = transaction(&mut db, async |tx| {
        complete_partial_sale(tx, &complete_req, &coupon_store, &gift_cards).await
    })
    .await
    .unwrap();
    assert_eq!(completed.state, SaleState::Completed);
    assert_eq!(completed.gift_card_replayed, Some(false));

    let complete_replay = transaction(&mut db, async |tx| {
        complete_partial_sale(tx, &complete_req, &coupon_store, &gift_cards).await
    })
    .await
    .unwrap();
    assert!(complete_replay.replayed);
    assert_eq!(complete_replay.gift_card_replayed, Some(true));

    let bal_a = gift_card_balance(&mut db, card_a).await.unwrap();
    let bal_b = gift_card_balance(&mut db, card_b).await.unwrap();
    assert_eq!((bal_a.balance, bal_a.available), (200, 200));
    assert_eq!((bal_b.balance, bal_b.available), (300, 300));

    // Partial return 1 (1 unit = 1_000): refunds card_b 700 + card_a 300 (gift_card priority 10).
    let ret1_refunds = vec![
        (420_001, "gift_card".into(), 700, 0),
        (420_002, "gift_card".into(), 300, 0),
    ];
    let ret1_stamp = Stamp {
        actor,
        at_ms: now_ms + 2_000,
    };
    let ret1_req = PosReturnRequest {
        store,
        session_id: sess,
        order_id: 42_101,
        currency: Cad,
        line_id: 1,
        quantity: Quantity::from_thousandths(1_000, 1_i64),
        disposition: ReturnDisposition::Restock,
        expected_order_revision: completed.order_revision as usize,
        expected_stock_revision: 0,
        catalog: &catalog,
        refund_payment_ids: &[420_101, 420_102],
        variance_ids: &[],
        variance_reason: None,
        base_command_id: 120,
        stamp: ret1_stamp,
        request_key: "w4-gc-ret-1",
    };
    let ret1 = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &ret1_req,
            &gift_cards,
            return_permit(
                store,
                reg,
                sess,
                completed.order_revision as u64,
                42_101,
                1,
                1_000,
                ReturnDisposition::Restock,
                1_000,
                ret1_refunds.clone(),
                actor,
            ),
            |_, _| StockKey { location, variant },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(ret1.gift_card_replayed, Some(false));

    let ret1_replay = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &ret1_req,
            &gift_cards,
            return_permit(
                store,
                reg,
                sess,
                completed.order_revision as u64,
                42_101,
                1,
                1_000,
                ReturnDisposition::Restock,
                1_000,
                ret1_refunds,
                actor,
            ),
            |_, _| StockKey { location, variant },
        )
        .await
    })
    .await
    .unwrap();
    assert!(ret1_replay.replayed);
    assert_eq!(ret1_replay.gift_card_replayed, Some(true));

    // Partial return 2 (remaining 1 unit = 1_000): refunds card_a 500 (cumulative 800) + cash 500.
    let ret2_refunds = vec![
        (420_002, "gift_card".into(), 500, 0),
        (420_003, "cash".into(), 500, 500),
    ];
    let ret2_stamp = Stamp {
        actor,
        at_ms: now_ms + 3_000,
    };
    let ret2 = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: sess,
                order_id: 42_101,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: ret1.order_revision as usize,
                expected_stock_revision: 1,
                catalog: &catalog,
                refund_payment_ids: &[420_201, 420_202],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 130,
                stamp: ret2_stamp,
                request_key: "w4-gc-ret-2",
            },
            &gift_cards,
            return_permit(
                store,
                reg,
                sess,
                ret1.order_revision as u64,
                42_101,
                1,
                1_000,
                ReturnDisposition::Restock,
                1_000,
                ret2_refunds,
                actor,
            ),
            |_, _| StockKey { location, variant },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(ret2.gift_card_replayed, Some(false));

    // Confirm exact replay parity and cumulative refunded_minor on card_a via PgGiftCardAllocator.
    let card_a_refund_replay = transaction(&mut db, async |tx| {
        Ok::<_, Error>(
            gift_cards
                .refund_allocation(
                    tx,
                    &GiftCardRefundRequest {
                        store,
                        order_id: 42_101,
                        currency: *b"CAD",
                        request_key: "w4-gc-ret-2:gc:refund:420201".into(),
                        item: GiftCardRefundItem {
                            digest: card_a.digest,
                            refund_id: 420_201,
                            amount_minor: 500,
                        },
                        at_ms: ret2_stamp.at_ms,
                    },
                )
                .await?,
        )
    })
    .await
    .unwrap();
    assert!(card_a_refund_replay.replayed);
    assert_eq!(card_a_refund_replay.refunded_minor, 800);
    assert_eq!(card_a_refund_replay.balance_minor, 1_000);
    assert_eq!(card_a_refund_replay.available_minor, 1_000);

    let bal_a = gift_card_balance(&mut db, card_a).await.unwrap();
    let bal_b = gift_card_balance(&mut db, card_b).await.unwrap();
    assert_eq!((bal_a.balance, bal_a.available), (1_000, 1_000));
    assert_eq!((bal_b.balance, bal_b.available), (1_000, 1_000));

    // Order 2: partial 2-card hold followed by abort_partial_sale, then replay of commit_sale.
    let mut b2 = CounterBasket::new(11, store, reg).unwrap();
    b2.add_line(catalog_line(1, variant as u64, 1_000, 1))
        .unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &b2, None).await)
        .await
        .unwrap();
    let q2 =
        quote_basket::<Cad, i64>(&b2, Cad, RoundAt::Line, |_| Ok(Treatment::Exempt), None).unwrap();
    let ord2 = Order::new(q2.cart_quote, stamp).unwrap();
    let meta2 = metadata_from_quote(&q2.line_metadata);
    let stock2 = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, StockKey { location, variant }),
    }];
    let abort_gc_entries = [
        TenderSplitEntry {
            tender_code: "gift_card".into(),
            amount_minor: 300,
            external_ref: None,
            gift_card_digest: Some(card_b.digest),
            payment_id: 420_301,
        },
        TenderSplitEntry {
            tender_code: "gift_card".into(),
            amount_minor: 400,
            external_ref: None,
            gift_card_digest: Some(card_a.digest),
            payment_id: 420_302,
        },
    ];
    let abort_commit_req = CommitSaleRequest {
        store,
        register_id: reg,
        session_id: sess,
        basket_id: Some(11),
        expected_basket_revision: Some(b2.revision()),
        order_id: 42_102,
        order_number: None,
        order: &ord2,
        line_metadata: &meta2,
        channel: "pos",
        stock_lines: &stock2,
        bundle_lines: &[],
        stock_expires_ms,
        shortfall_overrides: &[],
        coupon: None,
        coupon_rule: None,
        tier_purchase: None,
        entries: &abort_gc_entries,
        catalog: &catalog,
        rounding: CashRoundingPolicy::Exact,
        base_command_id: 200,
        stamp,
        request_key: "w4-gc-abort-commit-2",
    };

    let held2 = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &abort_commit_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(held2.state, SaleState::OpenPartial);

    let bal_a = gift_card_balance(&mut db, card_a).await.unwrap();
    let bal_b = gift_card_balance(&mut db, card_b).await.unwrap();
    assert_eq!((bal_a.balance, bal_a.available), (1_000, 600));
    assert_eq!((bal_b.balance, bal_b.available), (1_000, 700));

    let abort_req = AbortPartialRequest::<Cad, i64> {
        store,
        session_id: sess,
        order_id: 42_102,
        currency: Cad,
        expected_order_revision: 0,
        expected_stock_revision: 0,
        reason: Reason::CustomerRequest,
        refund_ids: &[],
        variance_ids: &[],
        variance_reason: None,
        base_command_id: 210,
        stamp: Stamp {
            actor,
            at_ms: now_ms + 4_000,
        },
        request_key: "w4-gc-abort-2",
        unit: PhantomData,
    };
    let aborted = transaction(&mut db, async |tx| {
        abort_partial_sale(tx, &abort_req, &coupon_store, &gift_cards, NO_PERMIT).await
    })
    .await
    .unwrap();
    assert_eq!(aborted.state, SaleState::Aborted);
    assert_eq!(aborted.gift_card_replayed, Some(false));

    let abort_replay = transaction(&mut db, async |tx| {
        abort_partial_sale(tx, &abort_req, &coupon_store, &gift_cards, NO_PERMIT).await
    })
    .await
    .unwrap();
    assert!(abort_replay.replayed);
    assert_eq!(abort_replay.gift_card_replayed, Some(true));

    // Replaying commit_sale on the aborted partial sale expects State::Released + replayed: true.
    let commit_after_abort_replay = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &abort_commit_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(commit_after_abort_replay.state, SaleState::Aborted);
    assert!(commit_after_abort_replay.replayed);
    assert_eq!(commit_after_abort_replay.gift_card_replayed, Some(true));

    let loaded_released = transaction(&mut db, async |tx| {
        Ok::<_, Error>(gift_cards.load_allocations(tx, store, 42_102).await?)
    })
    .await
    .unwrap()
    .unwrap();
    assert!(
        loaded_released
            .allocations
            .iter()
            .all(|a| a.state == CardState::Released)
    );
    let bal_a = gift_card_balance(&mut db, card_a).await.unwrap();
    let bal_b = gift_card_balance(&mut db, card_b).await.unwrap();
    assert_eq!((bal_a.balance, bal_a.available), (1_000, 1_000));
    assert_eq!((bal_b.balance, bal_b.available), (1_000, 1_000));

    // Sanity check direct reserve_allocations replay on released holds with unsorted items.
    let direct_replay = transaction(&mut db, async |tx| {
        Ok::<_, Error>(
            gift_cards
                .reserve_allocations(
                    tx,
                    &baskrel_coupons::allocation::GiftCardAllocationRequest {
                        store,
                        order_id: 42_102,
                        currency: *b"CAD",
                        request_key: "w4-gc-abort-commit-2:gc:reserve".into(),
                        items: vec![
                            GiftCardAllocationItem {
                                digest: card_b.digest,
                                amount_minor: 300,
                            },
                            GiftCardAllocationItem {
                                digest: card_a.digest,
                                amount_minor: 400,
                            },
                        ],
                        at_ms: stamp.at_ms,
                    },
                )
                .await?,
        )
    })
    .await
    .unwrap();
    assert!(direct_replay.replayed);
    assert!(
        direct_replay
            .allocations
            .iter()
            .all(|a| a.state == CardState::Released && a.replayed)
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn pick_n_bundle_web_and_pos_contention_and_whole_return() {
    let mut db = connect_wave4().await;
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let store = 4301;
    let location = 43;
    let reg = 1;
    let sess = 301;
    let actor = 7;
    let now_ms = db_now_ms(&mut db).await;
    let rates_parent = rate_reduced();
    let rates_std = rate_std();
    let catalog = tender_catalog_gc_first();
    let coupon_store = PgCouponUsageStore;
    let gift_cards = PgGiftCardAllocator;

    // Seed parent bundle and 2 child SKUs for web-vs-POS race (child A scarce: 1, child B: 5).
    let parent_var = 43_000_i64;
    let child_a = 43_001_i64;
    let child_b = 43_002_i64;
    seed_catalog_item(
        &mut db, store, 43_000, parent_var, "BND-RACE", 1_800, "reduced", actor, now_ms,
    )
    .await;
    seed_catalog_item(
        &mut db, store, 43_001, child_a, "CHD-A", 1_000, "std", actor, now_ms,
    )
    .await;
    seed_catalog_item(
        &mut db, store, 43_002, child_b, "CHD-B", 1_000, "std", actor, now_ms,
    )
    .await;

    transaction(&mut db, async |tx| {
        upsert_bundle(
            tx,
            store,
            &BundleDefinition {
                parent_variant_id: parent_var,
                min_slots: 2,
                max_slots: 2,
                fixed_price: Money::from_minor(1_800, *b"CAD"),
                tax_class: "reduced".into(),
                allowed_children: vec![
                    AllowedChild {
                        variant_id: child_a,
                        location_id: location,
                        unit_quantity_thousandths: 1_000,
                        max_per_bundle: 2,
                    },
                    AllowedChild {
                        variant_id: child_b,
                        location_id: location,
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
        .await?;
        Ok::<_, baskrel_catalog_postgres::Error>(())
    })
    .await
    .unwrap();

    transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[
                Quantity::from_thousandths(
                    1_000,
                    StockKey {
                        location,
                        variant: child_a,
                    },
                ),
                Quantity::from_thousandths(
                    5_000,
                    StockKey {
                        location,
                        variant: child_b,
                    },
                ),
            ],
        )
        .await
        .unwrap();
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();
    setup_register_and_session(
        &mut db,
        store,
        reg,
        location,
        sess,
        actor,
        now_ms,
        "w4-bnd-s1",
    )
    .await;

    // Expand Pick-N bundle from DB -> 1 parent order line taxed at parent tax class ("reduced" 5%).
    let expanded = transaction(&mut db, async |tx| {
        expand_bundle_from_db(
            tx,
            store,
            parent_var,
            &BundleSelection {
                bundle_quantity_thousandths: 1_000,
                picks: vec![
                    BundlePick {
                        variant_id: child_b,
                        slots: 1,
                    },
                    BundlePick {
                        variant_id: child_a,
                        slots: 1,
                    },
                ],
            },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(expanded.tax_class, "reduced");
    assert_eq!(expanded.components.len(), 2);
    assert_eq!(expanded.components[0].variant_id, child_a);
    assert_eq!(expanded.components[1].variant_id, child_b);

    let bundle_quote = baskrel_cart::quote(
        &[CartLine {
            id: 1,
            kind: CartKind::Product {
                unit_price: Money::from_minor(expanded.fixed_price.minor, Cad).per(1_i64),
                quantity: Quantity::from_thousandths(expanded.bundle_quantity_thousandths, 1_i64),
                eligible: true,
            },
            treatment: Treatment::Taxable(&rates_parent),
        }],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(bundle_quote.lines.len(), 1);
    assert_eq!(bundle_quote.totals.tax.minor, 90);
    assert_eq!(bundle_quote.totals.gross.minor, 1_890);

    let stamp = Stamp {
        actor,
        at_ms: now_ms,
    };
    let web_order = Order::new(bundle_quote, stamp).unwrap();
    let web_components: Vec<StockComponent> = expanded
        .components
        .iter()
        .map(|c| StockComponent {
            line_id: 1,
            location_id: c.location_id,
            variant_id: c.variant_id,
            quantity_thousandths: c.quantity_thousandths,
        })
        .collect();
    let web_stock_demand: Vec<Quantity<StockKey>> = expanded
        .components
        .iter()
        .map(|c| {
            Quantity::from_thousandths(
                c.quantity_thousandths,
                StockKey {
                    location: c.location_id,
                    variant: c.variant_id,
                },
            )
        })
        .collect();

    // POS basket sells the genuine Pick-N bundle (parent_var expanded to [child_a, child_b]).
    // Parent tax class is "reduced" (5% of 1_800 = 90 => 1_890 gross).
    let mut pos_basket = CounterBasket::new(20, store, reg).unwrap();
    pos_basket
        .add_line(BasketLine {
            line_id: 1,
            description: "Pick-N Bundle".into(),
            quantity_units: 1,
            kind: BasketLineKind::Catalog {
                product_id: 43_000,
                variant_id: parent_var as u64,
                sku: "BND-RACE".into(),
                label: "Bundle Race".into(),
                unit_price_minor: expanded.fixed_price.minor,
                tax_class: expanded.tax_class.clone(),
                categories: vec![10],
                on_sale: false,
                eligible: true,
                unit_id: 1,
            },
        })
        .unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &pos_basket, None).await)
        .await
        .unwrap();
    let pos_quote = quote_basket::<Cad, i64>(
        &pos_basket,
        Cad,
        RoundAt::Line,
        |tax_class| match tax_class {
            "reduced" => Ok(Treatment::Taxable(&rates_parent)),
            _ => Ok(Treatment::Taxable(&rates_std)),
        },
        None,
    )
    .unwrap();
    assert_eq!(pos_quote.cart_quote.totals.gross.minor, 1_890);
    let pos_order = Order::new(pos_quote.cart_quote, stamp).unwrap();
    let pos_meta = metadata_from_quote(&pos_quote.line_metadata);
    let pos_selection = BundleSelection {
        bundle_quantity_thousandths: 1_000,
        picks: vec![
            BundlePick {
                variant_id: child_b,
                slots: 1,
            },
            BundlePick {
                variant_id: child_a,
                slots: 1,
            },
        ],
    };
    let pos_bundle_lines = [BundleStockLine {
        line_id: 1,
        selection: pos_selection,
    }];
    let pos_pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 1_890,
        external_ref: Some("TERM-BND-POS".into()),
        gift_card_digest: None,
        payment_id: 430_001,
    }];
    let stock_expires_ms = now_ms + 600_000;

    // Concurrent race between web bundle [child_a, child_b] and POS bundle [child_a, child_b].
    let mut c_web = PgConnection::connect(&url).await.unwrap();
    let mut c_pos = PgConnection::connect(&url).await.unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let bw = Arc::clone(&barrier);
    let bp = Arc::clone(&barrier);
    let (web_res, pos_res) = tokio::join!(
        async {
            bw.wait().await;
            transaction(&mut c_web, async |tx| {
                orders::accept(
                    tx,
                    43_101,
                    &baskrel_orders_postgres::OrderMeta::for_store(1),
                    &web_order,
                )
                .await?;
                orders::save_stock_components_classified(tx, 43_101, 0, &web_components, &[1])
                    .await?;
                stock::reserve(
                    tx,
                    "w4-web-bnd-1",
                    "web",
                    stock_expires_ms,
                    &web_stock_demand,
                )
                .await?;
                Ok::<_, Error>(())
            })
            .await
        },
        async {
            bp.wait().await;
            transaction(&mut c_pos, async |tx| {
                commit_sale(
                    tx,
                    &CommitSaleRequest {
                        store,
                        register_id: reg,
                        session_id: sess,
                        basket_id: Some(20),
                        expected_basket_revision: Some(pos_basket.revision()),
                        order_id: 43_102,
                        order_number: None,
                        order: &pos_order,
                        line_metadata: &pos_meta,
                        channel: "pos",
                        stock_lines: &[],
                        bundle_lines: &pos_bundle_lines,
                        stock_expires_ms,
                        shortfall_overrides: &[],
                        coupon: None,
                        coupon_rule: None,
                        tier_purchase: None,
                        entries: &pos_pay,
                        catalog: &catalog,
                        rounding: CashRoundingPolicy::Exact,
                        base_command_id: 300,
                        stamp,
                        request_key: "w4-pos-bnd-race",
                    },
                    &coupon_store,
                    &gift_cards,
                    &PgBundleCatalog,
                    NO_PERMIT,
                )
                .await
            })
            .await
        }
    );

    let web_won = match (&web_res, &pos_res) {
        (
            Ok(()),
            Err(Error::Stock(stock::Error::Inventory(baskrel_inventory::Error::Shortage))),
        ) => true,
        (Err(Error::Stock(stock::Error::Inventory(baskrel_inventory::Error::Shortage))), Ok(_)) => {
            false
        }
        other => panic!("expected strictly 1 stock-contention winner, got {other:?}"),
    };

    if web_won {
        let pos_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM baskrel_pos.sales WHERE store_id = $1 AND order_id = 43102)",
        )
        .bind(store as i64)
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert!(!pos_exists);
        let pos_res_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM baskrel_inventory.reservations WHERE request_key = 'w4-pos-bnd-race')",
        )
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert!(!pos_res_exists);
        let b_held_rows: i64 = sqlx::query_scalar(
            "SELECT coalesce(sum(l.remaining), 0)::bigint
             FROM baskrel_inventory.claim_lines l
             JOIN baskrel_inventory.reservations r USING (request_key)
             WHERE l.location_id = $1 AND l.variant_id = $2 AND r.state = 'held'",
        )
        .bind(location)
        .bind(child_b)
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(b_held_rows, 1_000);
    } else {
        let web_res_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM baskrel_inventory.reservations WHERE request_key = 'w4-web-bnd-1')",
        )
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert!(!web_res_exists);
        let b_held_rows: i64 = sqlx::query_scalar(
            "SELECT coalesce(sum(l.remaining), 0)::bigint
             FROM baskrel_inventory.claim_lines l
             JOIN baskrel_inventory.reservations r USING (request_key)
             WHERE l.location_id = $1 AND l.variant_id = $2 AND r.state = 'held'",
        )
        .bind(location)
        .bind(child_b)
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(b_held_rows, 0);
        let pos_bundle_row: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM baskrel_pos.sale_bundles WHERE store_id = $1 AND order_id = 43102 AND line_id = 1)",
        )
        .bind(store as i64)
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert!(pos_bundle_row);
    }

    // Whole-bundle POS sale & return lifecycle (fresh parent + children C & D).
    let parent_ret = 43_010_i64;
    let child_c = 43_011_i64;
    let child_d = 43_012_i64;
    seed_catalog_item(
        &mut db, store, 43_010, parent_ret, "BND-RET", 2_000, "reduced", actor, now_ms,
    )
    .await;
    seed_catalog_item(
        &mut db, store, 43_011, child_c, "CHD-C", 1_000, "std", actor, now_ms,
    )
    .await;
    seed_catalog_item(
        &mut db, store, 43_012, child_d, "CHD-D", 1_000, "std", actor, now_ms,
    )
    .await;

    transaction(&mut db, async |tx| {
        upsert_bundle(
            tx,
            store,
            &BundleDefinition {
                parent_variant_id: parent_ret,
                min_slots: 2,
                max_slots: 2,
                fixed_price: Money::from_minor(2_000, *b"CAD"),
                tax_class: "reduced".into(),
                allowed_children: vec![
                    AllowedChild {
                        variant_id: child_c,
                        location_id: location,
                        unit_quantity_thousandths: 1_000,
                        max_per_bundle: 2,
                    },
                    AllowedChild {
                        variant_id: child_d,
                        location_id: location,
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
        .await?;
        Ok::<_, baskrel_catalog_postgres::Error>(())
    })
    .await
    .unwrap();

    transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[
                Quantity::from_thousandths(
                    3_000,
                    StockKey {
                        location,
                        variant: child_c,
                    },
                ),
                Quantity::from_thousandths(
                    3_000,
                    StockKey {
                        location,
                        variant: child_d,
                    },
                ),
            ],
        )
        .await
        .unwrap();
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();

    let ret_selection = BundleSelection {
        bundle_quantity_thousandths: 2_000,
        picks: vec![
            BundlePick {
                variant_id: child_c,
                slots: 1,
            },
            BundlePick {
                variant_id: child_d,
                slots: 1,
            },
        ],
    };
    let expanded_ret = transaction(&mut db, async |tx| {
        expand_bundle_from_db(tx, store, parent_ret, &ret_selection).await
    })
    .await
    .unwrap();
    assert_eq!(expanded_ret.components.len(), 2);

    let mut ret_basket = CounterBasket::new(21, store, reg).unwrap();
    ret_basket
        .add_line(BasketLine {
            line_id: 1,
            description: "Pick-N Bundle Return".into(),
            quantity_units: 2,
            kind: BasketLineKind::Catalog {
                product_id: 43_010,
                variant_id: parent_ret as u64,
                sku: "BND-RET".into(),
                label: "Bundle Ret".into(),
                unit_price_minor: expanded_ret.fixed_price.minor,
                tax_class: expanded_ret.tax_class.clone(),
                categories: vec![10],
                on_sale: false,
                eligible: true,
                unit_id: 1,
            },
        })
        .unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &ret_basket, None).await)
        .await
        .unwrap();
    let ret_quote = quote_basket::<Cad, i64>(
        &ret_basket,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Taxable(&rates_parent)),
        None,
    )
    .unwrap();
    let ret_order = Order::new(ret_quote.cart_quote, stamp).unwrap();
    let ret_meta = metadata_from_quote(&ret_quote.line_metadata);
    let ret_gross = ret_order.totals().gross.minor;
    assert_eq!(ret_gross, 4_200);
    let ret_bundle_lines = [BundleStockLine {
        line_id: 1,
        selection: ret_selection,
    }];
    let ret_pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: ret_gross,
        external_ref: Some("TERM-BND-RET".into()),
        gift_card_digest: None,
        payment_id: 430_201,
    }];
    let ret_sale_req = CommitSaleRequest {
        store,
        register_id: reg,
        session_id: sess,
        basket_id: Some(21),
        expected_basket_revision: Some(ret_basket.revision()),
        order_id: 43_201,
        order_number: None,
        order: &ret_order,
        line_metadata: &ret_meta,
        channel: "pos",
        stock_lines: &[],
        bundle_lines: &ret_bundle_lines,
        stock_expires_ms,
        shortfall_overrides: &[],
        coupon: None,
        coupon_rule: None,
        tier_purchase: None,
        entries: &ret_pay,
        catalog: &catalog,
        rounding: CashRoundingPolicy::Exact,
        base_command_id: 350,
        stamp,
        request_key: "w4-pos-bnd-ret-sale",
    };
    let sold_bundle = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &ret_sale_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(sold_bundle.state, SaleState::Completed);

    let sold_bundle_replay = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &ret_sale_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(sold_bundle_replay.replayed);

    // Tampered replay picks (swapping child_d for child_a) must fail with Error::Conflict.
    let tampered_replay = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                bundle_lines: &[BundleStockLine {
                    line_id: 1,
                    selection: BundleSelection {
                        bundle_quantity_thousandths: 2_000,
                        picks: vec![
                            BundlePick {
                                variant_id: child_c,
                                slots: 1,
                            },
                            BundlePick {
                                variant_id: child_a,
                                slots: 1,
                            },
                        ],
                    },
                }],
                ..ret_sale_req
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(tampered_replay, Error::Conflict));

    // Confirm atomic line_bundle_declarations row was written (N6 + C1).
    let (marked, pos_bundle_exists, decl_exists) = transaction(&mut db, async |tx| {
        let m = orders::is_bundle_line(tx, 43_201, 0, 1).await.unwrap();
        let e: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM baskrel_pos.sale_bundles WHERE store_id = $1 AND order_id = 43201 AND line_id = 1)",
        )
        .bind(store as i64)
        .fetch_one(&mut **tx)
        .await
        .unwrap();
        let d: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM baskrel_orders.line_bundle_declarations WHERE order_id = 43201 AND revision = 0)",
        )
        .fetch_one(&mut **tx)
        .await
        .unwrap();
        Ok::<_, sqlx::Error>((m, e, d))
    })
    .await
    .unwrap();
    assert!(marked && pos_bundle_exists && decl_exists);

    let key_c = StockKey {
        location,
        variant: child_c,
    };
    let key_d = StockKey {
        location,
        variant: child_d,
    };

    // Single-line return_pos_line must reject the POS-sold bundle line with Error::Invalid.
    let single_err = transaction(&mut db, async |tx| {
        return_pos_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: sess,
                order_id: 43_201,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(2_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: sold_bundle.order_revision as usize,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[430_301],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 360,
                stamp: Stamp {
                    actor,
                    at_ms: now_ms + 1_000,
                },
                request_key: "w4-pos-bnd-single-reject",
            },
            &gift_cards,
            return_permit(
                store,
                reg,
                sess,
                sold_bundle.order_revision as u64,
                43_201,
                1,
                2_000,
                ReturnDisposition::Restock,
                4_200,
                vec![(430_201, "card".into(), 4_200, 0)],
                actor,
            ),
            |_, _| key_c,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(single_err, Error::Invalid));

    // Partial return through return_pos_bundle_line must reject with Error::Invalid.
    let partial_err = transaction(&mut db, async |tx| {
        return_pos_bundle_line(
            tx,
            &PosReturnRequest {
                store,
                session_id: sess,
                order_id: 43_201,
                currency: Cad,
                line_id: 1,
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                disposition: ReturnDisposition::Restock,
                expected_order_revision: sold_bundle.order_revision as usize,
                expected_stock_revision: 0,
                catalog: &catalog,
                refund_payment_ids: &[430_301],
                variance_ids: &[],
                variance_reason: None,
                base_command_id: 360,
                stamp: Stamp {
                    actor,
                    at_ms: now_ms + 1_000,
                },
                request_key: "w4-pos-bnd-partial-reject",
            },
            &[(key_c, 361), (key_d, 362)],
            &gift_cards,
            return_permit(
                store,
                reg,
                sess,
                sold_bundle.order_revision as u64,
                43_201,
                1,
                1_000,
                ReturnDisposition::Restock,
                2_100,
                vec![(430_201, "card".into(), 2_100, 0)],
                actor,
            ),
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(partial_err, Error::Invalid));

    // Whole-bundle return through return_pos_bundle_line restocks all children, refunds tender, and replays idempotently.
    let whole_req = PosReturnRequest {
        store,
        session_id: sess,
        order_id: 43_201,
        currency: Cad,
        line_id: 1,
        quantity: Quantity::from_thousandths(2_000, 1_i64),
        disposition: ReturnDisposition::Restock,
        expected_order_revision: sold_bundle.order_revision as usize,
        expected_stock_revision: 0,
        catalog: &catalog,
        refund_payment_ids: &[430_301],
        variance_ids: &[],
        variance_reason: None,
        base_command_id: 370,
        stamp: Stamp {
            actor,
            at_ms: now_ms + 2_000,
        },
        request_key: "w4-pos-bnd-whole-ret",
    };
    let whole_receipt = transaction(&mut db, async |tx| {
        return_pos_bundle_line(
            tx,
            &whole_req,
            &[(key_c, 371), (key_d, 372)],
            &gift_cards,
            return_permit(
                store,
                reg,
                sess,
                sold_bundle.order_revision as u64,
                43_201,
                1,
                2_000,
                ReturnDisposition::Restock,
                4_200,
                vec![(430_201, "card".into(), 4_200, 0)],
                actor,
            ),
        )
        .await
    })
    .await
    .unwrap();
    assert!(!whole_receipt.replayed);

    let replay_receipt = transaction(&mut db, async |tx| {
        return_pos_bundle_line(
            tx,
            &whole_req,
            &[(key_c, 371), (key_d, 372)],
            &gift_cards,
            return_permit(
                store,
                reg,
                sess,
                sold_bundle.order_revision as u64,
                43_201,
                1,
                2_000,
                ReturnDisposition::Restock,
                4_200,
                vec![(430_201, "card".into(), 4_200, 0)],
                actor,
            ),
        )
        .await
    })
    .await
    .unwrap();
    assert!(replay_receipt.replayed);
    assert_eq!(replay_receipt.order_revision, whole_receipt.order_revision);

    let (on_hand_c, on_hand_d, refund_applied): (i64, i64, i64) = (
        sqlx::query_scalar(
            "SELECT on_hand FROM baskrel_inventory.balances WHERE location_id = $1 AND variant_id = $2",
        )
        .bind(location)
        .bind(child_c)
        .fetch_one(&mut db)
        .await
        .unwrap(),
        sqlx::query_scalar(
            "SELECT on_hand FROM baskrel_inventory.balances WHERE location_id = $1 AND variant_id = $2",
        )
        .bind(location)
        .bind(child_d)
        .fetch_one(&mut db)
        .await
        .unwrap(),
        sqlx::query_scalar(
            "SELECT applied_minor FROM baskrel_pos.sale_tenders
             WHERE store_id = $1 AND order_id = 43201 AND direction = 'refund' AND payment_id = 430301",
        )
        .bind(store as i64)
        .fetch_one(&mut db)
        .await
        .unwrap(),
    );
    assert_eq!(
        (on_hand_c, on_hand_d, refund_applied),
        (3_000, 3_000, 4_200)
    );

    // Duplicate line_id across stock_lines and bundle_lines, and empty picks, are rejected.
    let dup_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                order_id: 43_299,
                order_number: None,
                stock_lines: &[StockLine {
                    line_id: 1,
                    stock: Quantity::from_thousandths(2_000, key_c),
                }],
                bundle_lines: &ret_bundle_lines,
                tier_purchase: None,
                request_key: "w4-pos-bnd-dup",
                ..ret_sale_req
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(dup_err, Error::Invalid));

    let empty_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                order_id: 43_298,
                order_number: None,
                stock_lines: &[],
                bundle_lines: &[BundleStockLine {
                    line_id: 1,
                    selection: BundleSelection {
                        bundle_quantity_thousandths: 2_000,
                        picks: vec![],
                    },
                }],
                tier_purchase: None,
                request_key: "w4-pos-bnd-empty",
                ..ret_sale_req
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(empty_err, Error::Invalid));

    // I1: Standalone catalog line disguised as a bundle line is rejected (no bundle definition).
    let mut standalone_basket = CounterBasket::new(22, store, reg).unwrap();
    standalone_basket
        .add_line(BasketLine {
            line_id: 1,
            description: "Standalone Child C".into(),
            quantity_units: 1,
            kind: BasketLineKind::Catalog {
                product_id: 43_011,
                variant_id: child_c as u64,
                sku: "CHD-C".into(),
                label: "Child C".into(),
                unit_price_minor: 1_000,
                tax_class: "std".into(),
                categories: vec![10],
                on_sale: false,
                eligible: true,
                unit_id: 1,
            },
        })
        .unwrap();
    transaction(&mut db, async |tx| {
        save_basket(tx, &standalone_basket, None).await
    })
    .await
    .unwrap();
    let standalone_q = quote_basket::<Cad, i64>(
        &standalone_basket,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Taxable(&rates_std)),
        None,
    )
    .unwrap();
    let standalone_ord = Order::new(standalone_q.cart_quote, stamp).unwrap();
    let standalone_meta = metadata_from_quote(&standalone_q.line_metadata);
    let standalone_pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: standalone_ord.totals().gross.minor,
        external_ref: Some("TERM-STANDALONE-BND".into()),
        gift_card_digest: None,
        payment_id: 430_399,
    }];
    let disguised_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(22),
                expected_basket_revision: Some(standalone_basket.revision()),
                order_id: 43_297,
                order_number: None,
                order: &standalone_ord,
                line_metadata: &standalone_meta,
                channel: "pos",
                stock_lines: &[],
                bundle_lines: &[BundleStockLine {
                    line_id: 1,
                    selection: BundleSelection {
                        bundle_quantity_thousandths: 1_000,
                        picks: vec![BundlePick {
                            variant_id: child_d,
                            slots: 2,
                        }],
                    },
                }],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &standalone_pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 380,
                stamp,
                request_key: "w4-pos-bnd-disguised",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(disguised_err, Error::Invalid));

    // I1: Tampered bundle price (1_500 instead of DB fixed_price 2_000) is rejected with Conflict.
    let mut bad_price_basket = CounterBasket::new(23, store, reg).unwrap();
    bad_price_basket
        .add_line(BasketLine {
            line_id: 1,
            description: "Underpriced Bundle".into(),
            quantity_units: 2,
            kind: BasketLineKind::Catalog {
                product_id: 43_010,
                variant_id: parent_ret as u64,
                sku: "BND-RET".into(),
                label: "Bundle Ret".into(),
                unit_price_minor: 1_500,
                tax_class: "reduced".into(),
                categories: vec![10],
                on_sale: false,
                eligible: true,
                unit_id: 1,
            },
        })
        .unwrap();
    transaction(&mut db, async |tx| {
        save_basket(tx, &bad_price_basket, None).await
    })
    .await
    .unwrap();
    let bad_price_q = quote_basket::<Cad, i64>(
        &bad_price_basket,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Taxable(&rates_parent)),
        None,
    )
    .unwrap();
    let bad_price_ord = Order::new(bad_price_q.cart_quote, stamp).unwrap();
    let bad_price_meta = metadata_from_quote(&bad_price_q.line_metadata);
    let bad_price_pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: bad_price_ord.totals().gross.minor,
        external_ref: Some("TERM-BADPRICE".into()),
        gift_card_digest: None,
        payment_id: 430_398,
    }];
    let bad_price_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(23),
                expected_basket_revision: Some(bad_price_basket.revision()),
                order_id: 43_296,
                order_number: None,
                order: &bad_price_ord,
                line_metadata: &bad_price_meta,
                channel: "pos",
                stock_lines: &[],
                bundle_lines: &ret_bundle_lines,
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: None,
                entries: &bad_price_pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 390,
                stamp,
                request_key: "w4-pos-bnd-badprice",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(bad_price_err, Error::Conflict));

    // N2: Bundle line IDs [2, 10] sort and replay numerically (never lexically as [10, 2]),
    // and replay remains safe even after the bundle definition is deactivated.
    let mut num_basket = CounterBasket::new(24, store, reg).unwrap();
    for line_id in [10_u64, 2_u64] {
        num_basket
            .add_line(BasketLine {
                line_id,
                description: format!("Bundle Line {line_id}"),
                quantity_units: 1,
                kind: BasketLineKind::Catalog {
                    product_id: 43_010,
                    variant_id: parent_ret as u64,
                    sku: "BND-RET".into(),
                    label: "Bundle Ret".into(),
                    unit_price_minor: expanded_ret.fixed_price.minor,
                    tax_class: expanded_ret.tax_class.clone(),
                    categories: vec![10],
                    on_sale: false,
                    eligible: true,
                    unit_id: 1,
                },
            })
            .unwrap();
    }
    transaction(&mut db, async |tx| save_basket(tx, &num_basket, None).await)
        .await
        .unwrap();
    let num_q = quote_basket::<Cad, i64>(
        &num_basket,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Taxable(&rates_parent)),
        None,
    )
    .unwrap();
    let num_ord = Order::new(num_q.cart_quote, stamp).unwrap();
    let num_meta = metadata_from_quote(&num_q.line_metadata);
    let num_bundles = [
        BundleStockLine {
            line_id: 10,
            selection: BundleSelection {
                bundle_quantity_thousandths: 1_000,
                picks: vec![BundlePick {
                    variant_id: child_c,
                    slots: 2,
                }],
            },
        },
        BundleStockLine {
            line_id: 2,
            selection: BundleSelection {
                bundle_quantity_thousandths: 1_000,
                picks: vec![BundlePick {
                    variant_id: child_d,
                    slots: 2,
                }],
            },
        },
    ];
    let num_pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: num_ord.totals().gross.minor,
        external_ref: Some("TERM-NUM-ORDER".into()),
        gift_card_digest: None,
        payment_id: 430_401,
    }];
    let num_req = CommitSaleRequest {
        store,
        register_id: reg,
        session_id: sess,
        basket_id: Some(24),
        expected_basket_revision: Some(num_basket.revision()),
        order_id: 43_295,
        order_number: None,
        order: &num_ord,
        line_metadata: &num_meta,
        channel: "pos",
        stock_lines: &[],
        bundle_lines: &num_bundles,
        stock_expires_ms,
        shortfall_overrides: &[],
        coupon: None,
        coupon_rule: None,
        tier_purchase: None,
        entries: &num_pay,
        catalog: &catalog,
        rounding: CashRoundingPolicy::Exact,
        base_command_id: 400,
        stamp,
        request_key: "w4-pos-bnd-numeric-2-10",
    };
    let num_sold = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &num_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(num_sold.state, SaleState::Completed);

    // Deactivate the bundle definition; replay of [2, 10] must still succeed cleanly.
    transaction(&mut db, async |tx| {
        upsert_bundle(
            tx,
            store,
            &BundleDefinition {
                parent_variant_id: parent_ret,
                min_slots: 2,
                max_slots: 2,
                fixed_price: Money::from_minor(2_000, *b"CAD"),
                tax_class: "reduced".into(),
                allowed_children: vec![
                    AllowedChild {
                        variant_id: child_c,
                        location_id: location,
                        unit_quantity_thousandths: 1_000,
                        max_per_bundle: 2,
                    },
                    AllowedChild {
                        variant_id: child_d,
                        location_id: location,
                        unit_quantity_thousandths: 1_000,
                        max_per_bundle: 2,
                    },
                ],
            },
            false,
            Some(1),
            actor,
            now_ms + 5_000,
        )
        .await?;
        Ok::<_, baskrel_catalog_postgres::Error>(())
    })
    .await
    .unwrap();

    let num_replay = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &num_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(num_replay.replayed);

    // P1: Retry commit_sale on [2, 10] with child C slots changed 2 -> 1 must fail with Error::Conflict.
    let altered_slots_bundles = [
        BundleStockLine {
            line_id: 10,
            selection: BundleSelection {
                bundle_quantity_thousandths: 1_000,
                picks: vec![BundlePick {
                    variant_id: child_c,
                    slots: 1,
                }],
            },
        },
        num_bundles[1].clone(),
    ];
    let altered_slots_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                bundle_lines: &altered_slots_bundles,
                ..num_req
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(altered_slots_err, Error::Conflict));

    // Also reject altered line_id or changed bundle_quantity on replay.
    let swapped_pick_bundles = [
        num_bundles[0].clone(),
        BundleStockLine {
            line_id: 2,
            selection: BundleSelection {
                bundle_quantity_thousandths: 1_000,
                picks: vec![BundlePick {
                    variant_id: child_c,
                    slots: 2,
                }],
            },
        },
    ];
    let swapped_pick_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                bundle_lines: &swapped_pick_bundles,
                ..num_req
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(swapped_pick_err, Error::Conflict));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn option_fee_addon_and_conditional_attachment_flow() {
    let mut db = connect_wave4().await;
    let store = 4401;
    let actor = 7;
    let cat_id = 440_i64;
    let product_id = 44_001_i64;
    let variant_id = 44_101_i64;
    let order_id = 44_201_i64;
    let line_id = 1_u64;
    let now_ms = db_now_ms(&mut db).await;
    let now_sec = now_ms.div_euclid(1_000);
    let rates = rate_std();

    // Seed category, product, variant, category option group, and product fee override (500 -> 750).
    seed_catalog_item(
        &mut db,
        store,
        product_id,
        variant_id,
        "OPT-ITEM-1",
        2_000,
        "std",
        actor,
        now_ms,
    )
    .await;
    transaction(&mut db, async |tx| {
        upsert_taxonomy_term(
            tx,
            store,
            &TaxonomyTermInput {
                term_id: cat_id,
                taxonomy: CATEGORY_TAXONOMY.into(),
                slug: "custom-items".into(),
                label: "Custom Items".into(),
            },
            None,
            actor,
            now_ms,
        )
        .await?;
        assign_product_term(tx, store, product_id, cat_id).await?;
        upsert_option_group(
            tx,
            store,
            &OptionGroup {
                id: 5001,
                scope: OptionScope::Category(cat_id),
                name: "Imprint Finish".into(),
                required: true,
                mode: SelectionMode::Single,
                choices: vec![
                    OptionChoice {
                        id: 1,
                        label: "Standard Print".into(),
                        default_fee_minor: 0,
                        requires_attachment: false,
                        allowed_media_types: vec![],
                    },
                    OptionChoice {
                        id: 2,
                        label: "Custom Graphic".into(),
                        default_fee_minor: 500,
                        requires_attachment: true,
                        allowed_media_types: vec!["image/png".into()],
                    },
                ],
            },
            true,
            None,
            actor,
            now_ms,
        )
        .await?;
        upsert_product_fee_override(
            tx,
            store,
            ProductFeeOverride {
                product_id,
                group_id: 5001,
                choice_id: 2,
                fee_minor: 750,
            },
            None,
            actor,
            now_ms,
        )
        .await?;
        Ok::<_, baskrel_catalog_postgres::Error>(())
    })
    .await
    .unwrap();

    // Validate upload through MemoryMediaStore + RetrievalToken.
    let media_store = MemoryMediaStore::new();
    let policy = UploadPolicy {
        max_bytes: 4_096,
        allowed_types: vec![MediaType::Png],
    };
    let png_bytes = minimal_png();
    let validated =
        validate_upload(&policy, "artwork.png", Some("image/png"), png_bytes.clone()).unwrap();
    let stored = media_store.put(&validated).unwrap();
    assert!(!stored.deduplicated);

    let signing_key = SigningKey::new([0x5Au8; 32]).unwrap();
    let scope = RetrievalScope::OrderAttachment {
        order_id: order_id as u64,
    };
    let token = RetrievalToken::issue(&signing_key, store, stored.digest, scope, now_sec + 300);

    let fetched = media_store
        .get(&signing_key, store, &token, &scope, now_sec)
        .unwrap()
        .unwrap();
    assert_eq!(fetched.bytes(), png_bytes.as_slice());
    assert_eq!(
        media_store
            .get(
                &signing_key,
                store,
                &token,
                &RetrievalScope::CatalogPublic,
                now_sec
            )
            .unwrap_err(),
        MediaError::ScopeMismatch
    );
    assert_eq!(
        media_store
            .get(&signing_key, store, &token, &scope, now_sec + 301)
            .unwrap_err(),
        MediaError::ExpiredToken
    );

    // Resolve options and bind digest in baskrel-catalog-postgres.
    let selections = [BoundOptionSelection {
        group_id: 5001,
        choice_ids: vec![2],
        attachment: Some(AttachmentRecord {
            digest: stored.digest,
            media_type: stored.media_type.mime_str().into(),
            byte_len: stored.byte_len,
        }),
    }];
    let resolved = transaction(&mut db, async |tx| {
        let r = resolve_and_bind_options(
            tx,
            store,
            order_id,
            line_id,
            product_id,
            *b"CAD",
            &selections,
            now_ms,
        )
        .await?;
        let replay = resolve_and_bind_options(
            tx,
            store,
            order_id,
            line_id,
            product_id,
            *b"CAD",
            &selections,
            now_ms,
        )
        .await?;
        assert_eq!(r, replay);
        let atts = load_order_line_attachments(tx, store, order_id, line_id).await?;
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0].digest, stored.digest);
        assert_eq!(atts[0].media_type, "image/png");
        assert_eq!(atts[0].byte_len, stored.byte_len);
        Ok::<_, baskrel_catalog_postgres::Error>(r)
    })
    .await
    .unwrap();

    assert_eq!(resolved.fee_addons.len(), 1);
    assert_eq!(resolved.fee_addons[0].fee.minor, 750);

    // Emit Kind::Fee taxed under parent product treatment, persist in baskrel-orders-postgres, and round-trip.
    let parent_treatment = Treatment::Taxable(&rates);
    let addon = &resolved.fee_addons[0];
    let cart_quote = baskrel_cart::quote(
        &[
            CartLine {
                id: line_id,
                kind: CartKind::Product {
                    unit_price: Money::from_minor(2_000, Cad).per(1_i64),
                    quantity: Quantity::from_thousandths(1_000, 1_i64),
                    eligible: true,
                },
                treatment: parent_treatment,
            },
            CartLine {
                id: 2,
                kind: CartKind::Fee(Money::from_minor(addon.fee.minor, Cad)),
                treatment: parent_treatment,
            },
        ],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(cart_quote.totals.merchandise.minor, 2_000);
    assert_eq!(cart_quote.totals.fees.minor, 750);
    assert_eq!(cart_quote.totals.tax.minor, 300 + 113);
    assert_eq!(cart_quote.totals.gross.minor, 3_163);
    assert_eq!(cart_quote.lines[1].assessment.tax.minor, 113);
    assert_eq!(cart_quote.promotion, Applied::None);

    let stamp = Stamp {
        actor,
        at_ms: now_ms,
    };
    let order = Order::new(cart_quote.clone(), stamp).unwrap();
    let loaded = transaction(&mut db, async |tx| {
        assert!(
            orders::accept(
                tx,
                order_id,
                &baskrel_orders_postgres::OrderMeta::for_store(1),
                &order
            )
            .await
            .unwrap()
        );
        orders::save_line_metadata(
            tx,
            order_id,
            0,
            &[
                LineMetadata {
                    line_id: 1,
                    description: "Synthetic item".into(),
                    sku: Some("OPT-ITEM-1".into()),
                    label: Some("Custom Item".into()),
                },
                LineMetadata {
                    line_id: 2,
                    description: addon.label.clone(),
                    sku: None,
                    label: Some(addon.label.clone()),
                },
            ],
        )
        .await
        .unwrap();
        let reloaded = orders::load::<Cad, i64>(tx, order_id, Cad).await.unwrap();
        let atts = load_order_line_attachments(tx, store, order_id, line_id)
            .await
            .unwrap();
        let token_for_loaded =
            RetrievalToken::issue(&signing_key, store, atts[0].digest, scope, now_sec + 300);
        let bytes = media_store
            .get(&signing_key, store, &token_for_loaded, &scope, now_sec)
            .unwrap()
            .unwrap();
        assert_eq!(bytes.bytes(), png_bytes.as_slice());
        Ok::<_, sqlx::Error>(reloaded)
    })
    .await
    .unwrap();
    assert_eq!(loaded.original(), &cart_quote);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn coupon_rule_verification_rejects_unpinned_stale_and_forged_rules() {
    let mut db = connect_wave4().await;
    let store = 4501;
    let location = 45;
    let reg = 1;
    let sess = 501;
    let actor = 7;
    let variant = 45_001_i64;
    let now_ms = db_now_ms(&mut db).await;
    let now_sec = now_ms.div_euclid(1_000);
    let catalog = tender_catalog_gc_first();
    let coupon_store = PgCouponUsageStore;
    let gift_cards = PgGiftCardAllocator;

    transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[Quantity::from_thousandths(
                10_000,
                StockKey { location, variant },
            )],
        )
        .await
        .unwrap();
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();
    setup_register_and_session(
        &mut db, store, reg, location, sess, actor, now_ms, "w4-i4-s1",
    )
    .await;

    let real_rule = Rule::new(450, *b"CAD", Benefit::Percent(500));
    let stored = transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "SAVE5", &real_rule, true, None, actor, now_ms).await
    })
    .await
    .unwrap();
    assert_eq!(stored.revision, 1);

    let mut basket = CounterBasket::new(50, store, reg).unwrap();
    basket
        .add_line(catalog_line(1, variant as u64, 1_000, 1))
        .unwrap();
    basket.set_coupon(450).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &basket, None).await)
        .await
        .unwrap();

    let forged_50 = Rule::new(450, Cad, Benefit::Percent(5_000));
    let real_cad = to_cad_rule(&stored.rule);
    let ctx = Context {
        now: now_sec,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(1_000, Cad)),
        used: Some(0),
        used_by_customer: None,
        applied: &[],
    };
    let stamp = Stamp {
        actor,
        at_ms: now_ms,
    };
    let stock_lines = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, StockKey { location, variant }),
    }];
    let stock_expires_ms = now_ms + 600_000;

    let forged_q = quote_basket::<Cad, i64>(
        &basket,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&forged_50, &ctx)),
    )
    .unwrap();
    let forged_order = Order::new(forged_q.cart_quote, stamp).unwrap();
    let forged_meta = metadata_from_quote(&forged_q.line_metadata);
    let forged_pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 500,
        external_ref: Some("TERM-I4-F".into()),
        gift_card_digest: None,
        payment_id: 450_001,
    }];

    // (a) Stale 50% rule with expected_rule_revision: None -> RuleChanged and full rollback.
    let stale_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(50),
                expected_basket_revision: Some(basket.revision()),
                order_id: 45_101,
                order_number: None,
                order: &forged_order,
                line_metadata: &forged_meta,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 450,
                    customer_id: None,
                    expected_rule_revision: None,
                }),
                coupon_rule: Some((&forged_50, &ctx)),
                tier_purchase: None,
                entries: &forged_pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp,
                request_key: "w4-i4-stale-unpinned",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(
        stale_err,
        Error::CouponUsage(UsageError::RuleChanged)
    ));

    // (b) Forged 50% rule with matching expected_rule_revision: Some(1) -> RuleChanged and full rollback.
    let forged_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(50),
                expected_basket_revision: Some(basket.revision()),
                order_id: 45_102,
                order_number: None,
                order: &forged_order,
                line_metadata: &forged_meta,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 450,
                    customer_id: None,
                    expected_rule_revision: Some(stored.revision),
                }),
                coupon_rule: Some((&forged_50, &ctx)),
                tier_purchase: None,
                entries: &forged_pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 10,
                stamp,
                request_key: "w4-i4-forged-pinned",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(
        forged_err,
        Error::CouponUsage(UsageError::RuleChanged)
    ));

    // Verify full rollback of usage reservations, sales, and inventory holds.
    let (usage_rows, sales_rows, res_rows): (i64, i64, i64) = (
        sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_coupons.usage_reservations WHERE store = $1",
        )
        .bind(store as i64)
        .fetch_one(&mut db)
        .await
        .unwrap(),
        sqlx::query_scalar("SELECT count(*) FROM baskrel_pos.sales WHERE store_id = $1")
            .bind(store as i64)
            .fetch_one(&mut db)
            .await
            .unwrap(),
        sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_inventory.reservations WHERE request_key LIKE 'w4-i4-%'",
        )
        .fetch_one(&mut db)
        .await
        .unwrap(),
    );
    assert_eq!((usage_rows, sales_rows, res_rows), (0, 0, 0));

    // Valid 5% rule with pinned revision succeeds, and replay remains idempotent after rule mutation & deactivation.
    let real_q = quote_basket::<Cad, i64>(
        &basket,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&real_cad, &ctx)),
    )
    .unwrap();
    let real_order = Order::new(real_q.cart_quote, stamp).unwrap();
    let real_meta = metadata_from_quote(&real_q.line_metadata);
    let real_pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 950,
        external_ref: Some("TERM-I4-OK".into()),
        gift_card_digest: None,
        payment_id: 450_002,
    }];
    let ok_req = CommitSaleRequest {
        store,
        register_id: reg,
        session_id: sess,
        basket_id: Some(50),
        expected_basket_revision: Some(basket.revision()),
        order_id: 45_103,
        order_number: None,
        order: &real_order,
        line_metadata: &real_meta,
        channel: "pos",
        stock_lines: &stock_lines,
        bundle_lines: &[],
        stock_expires_ms,
        shortfall_overrides: &[],
        coupon: Some(CouponCommitSpec {
            coupon_id: 450,
            customer_id: None,
            expected_rule_revision: Some(stored.revision),
        }),
        coupon_rule: Some((&real_cad, &ctx)),
        tier_purchase: None,
        entries: &real_pay,
        catalog: &catalog,
        rounding: CashRoundingPolicy::Exact,
        base_command_id: 20,
        stamp,
        request_key: "w4-i4-ok-pinned",
    };
    let committed = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &ok_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(committed.state, SaleState::Completed);

    let edited = Rule::new(450, *b"CAD", Benefit::Percent(1_500));
    transaction(&mut db, async |tx| {
        upsert_rule(
            tx,
            store,
            "SAVE5",
            &edited,
            false,
            Some(stored.revision),
            actor,
            now_ms + 1_000,
        )
        .await
    })
    .await
    .unwrap();

    let replayed = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &ok_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(replayed.replayed);
    assert_eq!(replayed.coupon_replayed, Some(true));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn pos_checkout_winning_tier_discounts_and_manual_tie_break() {
    let mut db = connect_wave4().await;
    let store = 4601;
    let location = 46;
    let reg = 1;
    let sess = 601;
    let actor = 7;
    let company_id = 711_u64;
    let other_company_id = 712_u64;
    let variant = 46_001_i64;
    let now_ms = db_now_ms(&mut db).await;
    let now_sec = now_ms.div_euclid(1_000);
    let catalog = tender_catalog_gc_first();
    let coupon_store = PgCouponUsageStore;
    let gift_cards = PgGiftCardAllocator;

    transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[Quantity::from_thousandths(
                10_000,
                StockKey { location, variant },
            )],
        )
        .await
        .unwrap();
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();
    setup_register_and_session(
        &mut db, store, reg, location, sess, actor, now_ms, "w4-i5-s1",
    )
    .await;

    let validity = Period {
        from_ms: now_ms - 60_000,
        until_ms: Some(now_ms + 3_600_000),
    };
    let companies = [
        Company {
            store,
            id: company_id,
            revision: 1,
            standing: Standing::Active,
            terms: Some(Agreement {
                id: 911,
                revision: 1,
                validity,
            }),
        },
        Company {
            store,
            id: other_company_id,
            revision: 1,
            standing: Standing::Active,
            terms: Some(Agreement {
                id: 912,
                revision: 1,
                validity,
            }),
        },
    ];
    let other_store_companies = [Company {
        store: store + 1,
        id: company_id,
        revision: 1,
        standing: Standing::Active,
        terms: Some(Agreement {
            id: 913,
            revision: 1,
            validity,
        }),
    }];
    let buyer = Buyer { store, person: 88 };
    let other_store_buyer = Buyer {
        store: store + 1,
        person: 88,
    };
    let approver = Buyer { store, person: 1 };
    let other_approver = Buyer {
        store: store + 1,
        person: 1,
    };
    let buy_perms = [CompanyPermission::Buy];
    let memberships = [
        Membership {
            approval: Approval {
                actor: approver,
                manager: 1,
                evidence: 511,
                at_ms: now_ms - 1_000,
            },
            id: 311,
            revision: 1,
            buyer,
            company: company_id,
            validity,
            revoked_at_ms: None,
            permissions: &buy_perms,
        },
        Membership {
            approval: Approval {
                actor: approver,
                manager: 1,
                evidence: 512,
                at_ms: now_ms - 1_000,
            },
            id: 312,
            revision: 1,
            buyer,
            company: other_company_id,
            validity,
            revoked_at_ms: None,
            permissions: &buy_perms,
        },
    ];
    let other_memberships = [Membership {
        approval: Approval {
            actor: other_approver,
            manager: 1,
            evidence: 513,
            at_ms: now_ms - 1_000,
        },
        id: 313,
        revision: 1,
        buyer: other_store_buyer,
        company: company_id,
        validity,
        revoked_at_ms: None,
        permissions: &buy_perms,
    }];
    let dir = Directory::new(&companies, &memberships, now_ms);
    let company_purchase = dir
        .purchase(buyer, PurchaseChoice::Company(company_id))
        .unwrap();
    let other_company_purchase = dir
        .purchase(buyer, PurchaseChoice::Company(other_company_id))
        .unwrap();
    let personal_purchase = dir.purchase(buyer, PurchaseChoice::Personal).unwrap();
    let other_store_purchase = Directory::new(&other_store_companies, &other_memberships, now_ms)
        .purchase(other_store_buyer, PurchaseChoice::Company(company_id))
        .unwrap();

    // Seed three schedules: lower-priority active (5 -> 30%), winning active (10 -> 10%/15%),
    // and higher-priority INACTIVE (20 -> 50%). Only schedule 811 may win via TierScheduleStore.
    let low_priority_schedule = TierDiscountRule {
        id: 810,
        revision: 1,
        company_id,
        currency: *b"CAD",
        priority: 5,
        tiers: vec![Tier::new(0, 3_000)],
        exclude_sale_items: false,
    };
    let schedule_bytes = TierDiscountRule {
        id: 811,
        revision: 1,
        company_id,
        currency: *b"CAD",
        priority: 10,
        tiers: vec![Tier::new(0, 1_000), Tier::new(5_000, 1_500)],
        exclude_sale_items: false,
    };
    let inactive_high_priority_schedule = TierDiscountRule {
        id: 812,
        revision: 1,
        company_id,
        currency: *b"CAD",
        priority: 20,
        tiers: vec![Tier::new(0, 5_000)],
        exclude_sale_items: false,
    };
    let man10_bytes = Rule::new(461, *b"CAD", Benefit::Percent(1_000));
    let man20_bytes = Rule::new(462, *b"CAD", Benefit::Percent(2_000));
    let (stored_10, stored_20) = transaction(&mut db, async |tx| {
        upsert_tier_schedule(tx, store, &low_priority_schedule, true, None, actor, now_ms).await?;
        upsert_tier_schedule(tx, store, &schedule_bytes, true, None, actor, now_ms).await?;
        upsert_tier_schedule(
            tx,
            store,
            &inactive_high_priority_schedule,
            false,
            None,
            actor,
            now_ms,
        )
        .await?;
        let s10 = upsert_rule(tx, store, "MAN10", &man10_bytes, true, None, actor, now_ms).await?;
        let s20 = upsert_rule(tx, store, "MAN20", &man20_bytes, true, None, actor, now_ms).await?;
        Ok::<_, baskrel_coupons_postgres::Error>((s10, s20))
    })
    .await
    .unwrap();
    let man10_cad = to_cad_rule(&stored_10.rule);
    let man20_cad = to_cad_rule(&stored_20.rule);
    let stamp = Stamp {
        actor,
        at_ms: now_ms,
    };
    let stock_expires_ms = now_ms + 600_000;
    let stock_lines = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, StockKey { location, variant }),
    }];

    // (a) Tier wins (15% of 10_000 = 1_500 > manual 10% = 1_000): NO override permit, 0 coupon usage, sale_tiers written.
    let mut b_tier = CounterBasket::new(60, store, reg).unwrap();
    b_tier
        .add_line(catalog_line(1, variant as u64, 10_000, 1))
        .unwrap();
    b_tier
        .set_customer(Some(buyer.person), Some(vec![]))
        .unwrap();
    b_tier.set_coupon(stored_10.rule.id).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &b_tier, None).await)
        .await
        .unwrap();
    let spend_10k = ExactAmount::from(Money::from_minor(10_000, Cad));
    let tier_red_1500 = ExactAmount::from(Money::from_minor(1_500, Cad));
    let tier_cart_q = baskrel_cart::quote(
        &[CartLine {
            id: 1,
            kind: CartKind::Product {
                unit_price: Money::from_minor(10_000, Cad).per(1_i64),
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                eligible: true,
            },
            treatment: Treatment::Exempt,
        }],
        Promotion::PerLine {
            reductions: &[(1, tier_red_1500)],
            settled: Some(Money::from_minor(1_500, Cad)),
        },
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(tier_cart_q.totals.gross.minor, 8_500);
    let ord_tier = Order::new(tier_cart_q, stamp).unwrap();
    let meta_tier = [LineMetadata {
        line_id: 1,
        description: "Synthetic item".into(),
        sku: Some("SYN-46001".into()),
        label: Some("Item 46001".into()),
    }];
    let ctx_10k = Context {
        now: now_sec,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: spend_10k,
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let tier_pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 8_500,
        external_ref: Some("TERM-I5-TIER".into()),
        gift_card_digest: None,
        payment_id: 460_001,
    }];

    // N1: Guest basket, wrong customer_id, Choice::Personal, mismatched store, and basket-less sale are all rejected.
    let mut b_guest = CounterBasket::new(64, store, reg).unwrap();
    b_guest
        .add_line(catalog_line(1, variant as u64, 10_000, 1))
        .unwrap();
    let mut b_wrong_cust = CounterBasket::new(65, store, reg).unwrap();
    b_wrong_cust
        .add_line(catalog_line(1, variant as u64, 10_000, 1))
        .unwrap();
    b_wrong_cust.set_customer(Some(999), Some(vec![])).unwrap();
    transaction(&mut db, async |tx| {
        save_basket(tx, &b_guest, None).await?;
        save_basket(tx, &b_wrong_cust, None).await
    })
    .await
    .unwrap();
    for (oid, req_key, bid, brev, purchase) in [
        (
            46_191_i64,
            "w4-n1-guest",
            Some(64_u64),
            Some(b_guest.revision()),
            &company_purchase,
        ),
        (
            46_192_i64,
            "w4-n1-wrong-cust",
            Some(65_u64),
            Some(b_wrong_cust.revision()),
            &company_purchase,
        ),
        (
            46_193_i64,
            "w4-n1-personal",
            Some(60_u64),
            Some(b_tier.revision()),
            &personal_purchase,
        ),
        (
            46_194_i64,
            "w4-n1-other-store",
            Some(60_u64),
            Some(b_tier.revision()),
            &other_store_purchase,
        ),
        (46_195_i64, "w4-n1-no-basket", None, None, &company_purchase),
    ] {
        let err = transaction(&mut db, async |tx| {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id: reg,
                    session_id: sess,
                    basket_id: bid,
                    expected_basket_revision: brev,
                    order_id: oid,
                    order_number: None,
                    order: &ord_tier,
                    line_metadata: &meta_tier,
                    channel: "pos",
                    stock_lines: &stock_lines,
                    bundle_lines: &[],
                    stock_expires_ms,
                    shortfall_overrides: &[],
                    coupon: None,
                    coupon_rule: None,
                    tier_purchase: Some(purchase),
                    entries: &tier_pay,
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 90,
                    stamp,
                    request_key: req_key,
                },
                &coupon_store,
                &gift_cards,
                &PgBundleCatalog,
                NO_PERMIT,
            )
            .await
        })
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Conflict), "{req_key}: {err:?}");
    }

    // N4: Stale losing manual coupon (10% claimed while DB holds 20% rev 2, competing against 15% tier)
    // is rejected with RuleChanged and rolled back instead of silently letting the 15% tier win.
    let man10_v2 = Rule::new(461, *b"CAD", Benefit::Percent(2_000));
    transaction(&mut db, async |tx| {
        upsert_rule(
            tx,
            store,
            "MAN10",
            &man10_v2,
            true,
            Some(stored_10.revision),
            actor,
            now_ms + 500,
        )
        .await
    })
    .await
    .unwrap();
    let n4_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(60),
                expected_basket_revision: Some(b_tier.revision()),
                order_id: 46_196,
                order_number: None,
                order: &ord_tier,
                line_metadata: &meta_tier,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: stored_10.rule.id,
                    customer_id: Some(buyer.person),
                    expected_rule_revision: Some(stored_10.revision),
                }),
                coupon_rule: Some((&man10_cad, &ctx_10k)),
                tier_purchase: Some(&company_purchase),
                entries: &tier_pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 95,
                stamp,
                request_key: "w4-n4-stale-losing-manual",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(
        n4_err,
        Error::CouponUsage(UsageError::RuleChanged)
    ));
    let n4_rolled_back: (i64, i64, i64) = (
        sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_pos.sales WHERE store_id = $1 AND order_id = 46196",
        )
        .bind(store as i64)
        .fetch_one(&mut db)
        .await
        .unwrap(),
        sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_pos.sale_tiers WHERE store_id = $1 AND order_id = 46196",
        )
        .bind(store as i64)
        .fetch_one(&mut db)
        .await
        .unwrap(),
        sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_inventory.reservations WHERE request_key = 'w4-n4-stale-losing-manual'",
        )
        .fetch_one(&mut db)
        .await
        .unwrap(),
    );
    assert_eq!(n4_rolled_back, (0, 0, 0));

    // Restore MAN10 to 10% (rev 3) for the tier-wins and exact-tie checks below.
    let stored_10 = transaction(&mut db, async |tx| {
        upsert_rule(
            tx,
            store,
            "MAN10",
            &man10_bytes,
            true,
            Some(stored_10.revision + 1),
            actor,
            now_ms + 600,
        )
        .await
    })
    .await
    .unwrap();
    let man10_cad = to_cad_rule(&stored_10.rule);

    let tier_req = CommitSaleRequest {
        store,
        register_id: reg,
        session_id: sess,
        basket_id: Some(60),
        expected_basket_revision: Some(b_tier.revision()),
        order_id: 46_101,
        order_number: None,
        order: &ord_tier,
        line_metadata: &meta_tier,
        channel: "pos",
        stock_lines: &stock_lines,
        bundle_lines: &[],
        stock_expires_ms,
        shortfall_overrides: &[],
        coupon: Some(CouponCommitSpec {
            coupon_id: stored_10.rule.id,
            customer_id: Some(buyer.person),
            expected_rule_revision: Some(stored_10.revision),
        }),
        coupon_rule: Some((&man10_cad, &ctx_10k)),
        tier_purchase: Some(&company_purchase),
        entries: &tier_pay,
        catalog: &catalog,
        rounding: CashRoundingPolicy::Exact,
        base_command_id: 1,
        stamp,
        request_key: "w4-i5-tier-wins",
    };
    let tier_receipt = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &tier_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(tier_receipt.state, SaleState::Completed);
    assert_eq!(tier_receipt.coupon_replayed, None);

    let tier_replay = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &tier_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(tier_replay.replayed);

    // Omitting tier_purchase or passing a different company on replay must fail with Error::Conflict.
    for bad_tier in [None, Some(&other_company_purchase)] {
        let mismatch_replay = transaction(&mut db, async |tx| {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    tier_purchase: bad_tier,
                    ..tier_req
                },
                &coupon_store,
                &gift_cards,
                &PgBundleCatalog,
                NO_PERMIT,
            )
            .await
        })
        .await
        .unwrap_err();
        assert!(matches!(mismatch_replay, Error::Conflict));
    }

    // P6: Replay replacing the losing 10% rule with a 20% rule, changing revision,
    // or omitting the losing coupon must fail with Error::Conflict.
    let mut man10_as_20 = man10_cad.clone();
    man10_as_20.benefit = Benefit::Percent(2_000);
    let altered_rule_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                coupon_rule: Some((&man10_as_20, &ctx_10k)),
                ..tier_req
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(altered_rule_err, Error::Conflict));

    let altered_rev_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                coupon: Some(CouponCommitSpec {
                    coupon_id: stored_10.rule.id,
                    customer_id: Some(buyer.person),
                    expected_rule_revision: Some(stored_10.revision + 1),
                }),
                ..tier_req
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(altered_rev_err, Error::Conflict));

    let omitted_coupon_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                coupon: None,
                coupon_rule: None,
                ..tier_req
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(omitted_coupon_err, Error::Conflict));

    // Standalone tier-only basket (no manual coupon, no override permit) also settles cleanly.
    let mut b_tier_only = CounterBasket::new(63, store, reg).unwrap();
    b_tier_only
        .add_line(catalog_line(1, variant as u64, 10_000, 1))
        .unwrap();
    b_tier_only
        .set_customer(Some(buyer.person), Some(vec![]))
        .unwrap();
    transaction(&mut db, async |tx| {
        save_basket(tx, &b_tier_only, None).await
    })
    .await
    .unwrap();
    let tier_only_pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 8_500,
        external_ref: Some("TERM-I5-ONLY".into()),
        gift_card_digest: None,
        payment_id: 460_004,
    }];
    let tier_only_receipt = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(63),
                expected_basket_revision: Some(b_tier_only.revision()),
                order_id: 46_104,
                order_number: None,
                order: &ord_tier,
                line_metadata: &meta_tier,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: Some(&company_purchase),
                entries: &tier_only_pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 60,
                stamp,
                request_key: "w4-i5-tier-only",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(tier_only_receipt.state, SaleState::Completed);
    assert_eq!(tier_only_receipt.coupon_replayed, None);

    type TierRow = (
        i64,
        i64,
        String,
        i32,
        String,
        Option<i64>,
        Option<i64>,
        Option<Vec<u8>>,
    );
    type LosingCols = (Option<i64>, Option<i64>, Option<Vec<u8>>);
    let (sale_coupon_id, usage_count, tier_row, tier_only_losing): (
        Option<i64>,
        i64,
        TierRow,
        LosingCols,
    ) = (
        sqlx::query_scalar(
            "SELECT coupon_id FROM baskrel_pos.sales WHERE store_id = $1 AND order_id = 46101",
        )
        .bind(store as i64)
        .fetch_one(&mut db)
        .await
        .unwrap(),
        sqlx::query_scalar(
            "SELECT count(*) FROM baskrel_coupons.usage_reservations WHERE store = $1 AND order_id = 46101",
        )
        .bind(store as i64)
        .fetch_one(&mut db)
        .await
        .unwrap(),
        sqlx::query_as(
            "SELECT schedule_id, schedule_revision, company_id::text, priority, total_scaled::text,
                    losing_coupon_id, losing_coupon_revision, losing_coupon_fingerprint
             FROM baskrel_pos.sale_tiers WHERE store_id = $1 AND order_id = 46101",
        )
        .bind(store as i64)
        .fetch_one(&mut db)
        .await
        .unwrap(),
        sqlx::query_as(
            "SELECT losing_coupon_id, losing_coupon_revision, losing_coupon_fingerprint
             FROM baskrel_pos.sale_tiers WHERE store_id = $1 AND order_id = 46104",
        )
        .bind(store as i64)
        .fetch_one(&mut db)
        .await
        .unwrap(),
    );
    assert_eq!(sale_coupon_id, None);
    assert_eq!(usage_count, 0);
    assert_eq!(
        (
            tier_row.0,
            tier_row.1,
            tier_row.2,
            tier_row.3,
            tier_row.4,
            tier_row.5,
            tier_row.6,
            tier_row.7.as_ref().map(Vec::len),
        ),
        (
            811,
            1,
            company_id.to_string(),
            10,
            tier_red_1500.scaled().to_string(),
            Some(stored_10.rule.id as i64),
            Some(stored_10.revision as i64),
            Some(32),
        )
    );
    assert_eq!(tier_only_losing, (None, None, None));

    // (b) Manual wins (20% of 10_000 = 2_000 > tier 15% = 1_500): manual coupon reserved, no sale_tiers row.
    let mut b_man = CounterBasket::new(61, store, reg).unwrap();
    b_man
        .add_line(catalog_line(1, variant as u64, 10_000, 1))
        .unwrap();
    b_man
        .set_customer(Some(buyer.person), Some(vec![]))
        .unwrap();
    b_man.set_coupon(stored_20.rule.id).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &b_man, None).await)
        .await
        .unwrap();
    let q_man = quote_basket::<Cad, i64>(
        &b_man,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&man20_cad, &ctx_10k)),
    )
    .unwrap();
    assert_eq!(q_man.cart_quote.totals.gross.minor, 8_000);
    let ord_man = Order::new(q_man.cart_quote, stamp).unwrap();
    let meta_man = metadata_from_quote(&q_man.line_metadata);
    let man_pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 8_000,
        external_ref: Some("TERM-I5-MAN".into()),
        gift_card_digest: None,
        payment_id: 460_002,
    }];
    let man_req = CommitSaleRequest {
        store,
        register_id: reg,
        session_id: sess,
        basket_id: Some(61),
        expected_basket_revision: Some(b_man.revision()),
        order_id: 46_102,
        order_number: None,
        order: &ord_man,
        line_metadata: &meta_man,
        channel: "pos",
        stock_lines: &stock_lines,
        bundle_lines: &[],
        stock_expires_ms,
        shortfall_overrides: &[],
        coupon: Some(CouponCommitSpec {
            coupon_id: stored_20.rule.id,
            customer_id: Some(buyer.person),
            expected_rule_revision: Some(stored_20.revision),
        }),
        coupon_rule: Some((&man20_cad, &ctx_10k)),
        tier_purchase: Some(&company_purchase),
        entries: &man_pay,
        catalog: &catalog,
        rounding: CashRoundingPolicy::Exact,
        base_command_id: 20,
        stamp,
        request_key: "w4-i5-manual-wins",
    };
    let man_receipt = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &man_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(man_receipt.coupon_replayed, Some(false));
    let (man_coupon_id, man_tier_exists): (Option<i64>, bool) = (
        sqlx::query_scalar(
            "SELECT coupon_id FROM baskrel_pos.sales WHERE store_id = $1 AND order_id = 46102",
        )
        .bind(store as i64)
        .fetch_one(&mut db)
        .await
        .unwrap(),
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM baskrel_pos.sale_tiers WHERE store_id = $1 AND order_id = 46102)",
        )
        .bind(store as i64)
        .fetch_one(&mut db)
        .await
        .unwrap(),
    );
    assert_eq!(man_coupon_id, Some(stored_20.rule.id as i64));
    assert!(!man_tier_exists);

    // (c) Exact tie (10% of 2_000 = 200 == manual 10% = 200): manual wins and is reserved.
    let mut b_tie = CounterBasket::new(62, store, reg).unwrap();
    b_tie
        .add_line(catalog_line(1, variant as u64, 2_000, 1))
        .unwrap();
    b_tie
        .set_customer(Some(buyer.person), Some(vec![]))
        .unwrap();
    b_tie.set_coupon(stored_10.rule.id).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &b_tie, None).await)
        .await
        .unwrap();
    let spend_2k = ExactAmount::from(Money::from_minor(2_000, Cad));
    let ctx_2k = Context {
        spend: spend_2k,
        ..ctx_10k
    };
    let q_tie = quote_basket::<Cad, i64>(
        &b_tie,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&man10_cad, &ctx_2k)),
    )
    .unwrap();
    assert_eq!(q_tie.cart_quote.totals.gross.minor, 1_800);
    let ord_tie = Order::new(q_tie.cart_quote, stamp).unwrap();
    let meta_tie = metadata_from_quote(&q_tie.line_metadata);
    let tie_pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 1_800,
        external_ref: Some("TERM-I5-TIE".into()),
        gift_card_digest: None,
        payment_id: 460_003,
    }];
    let tie_receipt = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(62),
                expected_basket_revision: Some(b_tie.revision()),
                order_id: 46_103,
                order_number: None,
                order: &ord_tie,
                line_metadata: &meta_tie,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: stored_10.rule.id,
                    customer_id: Some(buyer.person),
                    expected_rule_revision: Some(stored_10.revision),
                }),
                coupon_rule: Some((&man10_cad, &ctx_2k)),
                tier_purchase: Some(&company_purchase),
                entries: &tie_pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 40,
                stamp,
                request_key: "w4-i5-tie-manual",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(tie_receipt.coupon_replayed, Some(false));
    let (tie_coupon_id, tie_tier_exists): (Option<i64>, bool) = (
        sqlx::query_scalar(
            "SELECT coupon_id FROM baskrel_pos.sales WHERE store_id = $1 AND order_id = 46103",
        )
        .bind(store as i64)
        .fetch_one(&mut db)
        .await
        .unwrap(),
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM baskrel_pos.sale_tiers WHERE store_id = $1 AND order_id = 46103)",
        )
        .bind(store as i64)
        .fetch_one(&mut db)
        .await
        .unwrap(),
    );
    assert_eq!(tie_coupon_id, Some(stored_10.rule.id as i64));
    assert!(!tie_tier_exists);

    // Replay of both tier-won (46101) and manual-won (46102) stays valid after admin deactivates
    // both the tier schedule and the manual coupon rules.
    transaction(&mut db, async |tx| {
        upsert_tier_schedule(
            tx,
            store,
            &schedule_bytes,
            false,
            Some(1),
            actor,
            now_ms + 2_000,
        )
        .await?;
        upsert_rule(
            tx,
            store,
            "MAN10",
            &man10_bytes,
            false,
            Some(stored_10.revision),
            actor,
            now_ms + 2_000,
        )
        .await?;
        upsert_rule(
            tx,
            store,
            "MAN20",
            &man20_bytes,
            false,
            Some(stored_20.revision),
            actor,
            now_ms + 2_000,
        )
        .await?;
        Ok::<_, baskrel_coupons_postgres::Error>(())
    })
    .await
    .unwrap();

    let tier_replay_after_edit = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &tier_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(tier_replay_after_edit.replayed);

    let man_replay_after_edit = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &man_req,
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(man_replay_after_edit.replayed);
    assert_eq!(man_replay_after_edit.coupon_replayed, Some(true));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn load_discount_candidates_and_bundle_definitions_single_shot_and_mvcc_consistent() {
    use baskrel_catalog::CatalogError;
    use baskrel_catalog::bundle::BundleCatalog;
    use baskrel_coupons::usage::{
        CouponUsageReceipt, CouponUsageRequest, CouponUsageTransition, DiscountCandidateSnapshot,
        RuleSnapshot, TierScheduleStore,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingCoupons {
        load_rule_calls: AtomicUsize,
        load_tiers_calls: AtomicUsize,
        load_candidates_calls: AtomicUsize,
    }
    impl<'t> CouponUsageStore<sqlx::Transaction<'t, sqlx::Postgres>> for CountingCoupons {
        async fn reserve_usage(
            &self,
            tx: &mut sqlx::Transaction<'t, sqlx::Postgres>,
            request: &CouponUsageRequest,
        ) -> Result<CouponUsageReceipt, UsageError> {
            PgCouponUsageStore.reserve_usage(tx, request).await
        }
        async fn commit_usage(
            &self,
            tx: &mut sqlx::Transaction<'t, sqlx::Postgres>,
            transition: &CouponUsageTransition,
        ) -> Result<CouponUsageReceipt, UsageError> {
            PgCouponUsageStore.commit_usage(tx, transition).await
        }
        async fn release_usage(
            &self,
            tx: &mut sqlx::Transaction<'t, sqlx::Postgres>,
            transition: &CouponUsageTransition,
        ) -> Result<CouponUsageReceipt, UsageError> {
            PgCouponUsageStore.release_usage(tx, transition).await
        }
        async fn load_usage(
            &self,
            tx: &mut sqlx::Transaction<'t, sqlx::Postgres>,
            store: u64,
            order_id: u64,
        ) -> Result<Option<CouponUsageReceipt>, UsageError> {
            PgCouponUsageStore.load_usage(tx, store, order_id).await
        }
        async fn load_rule(
            &self,
            tx: &mut sqlx::Transaction<'t, sqlx::Postgres>,
            store: u64,
            coupon_id: u64,
            currency: [u8; 3],
        ) -> Result<Option<RuleSnapshot<[u8; 3]>>, UsageError> {
            self.load_rule_calls.fetch_add(1, Ordering::SeqCst);
            PgCouponUsageStore
                .load_rule(tx, store, coupon_id, currency)
                .await
        }
        async fn load_discount_candidates(
            &self,
            tx: &mut sqlx::Transaction<'t, sqlx::Postgres>,
            store: u64,
            manual_coupon_id: Option<u64>,
            company_id: Option<u64>,
            currency: [u8; 3],
        ) -> Result<DiscountCandidateSnapshot, UsageError> {
            self.load_candidates_calls.fetch_add(1, Ordering::SeqCst);
            PgCouponUsageStore
                .load_discount_candidates(tx, store, manual_coupon_id, company_id, currency)
                .await
        }
    }
    impl<'t> TierScheduleStore<sqlx::Transaction<'t, sqlx::Postgres>> for CountingCoupons {
        async fn load_active_tier_schedules(
            &self,
            tx: &mut sqlx::Transaction<'t, sqlx::Postgres>,
            store: u64,
            company_id: u64,
            currency: [u8; 3],
        ) -> Result<Vec<TierDiscountRule<[u8; 3]>>, UsageError> {
            self.load_tiers_calls.fetch_add(1, Ordering::SeqCst);
            PgCouponUsageStore
                .load_active_tier_schedules(tx, store, company_id, currency)
                .await
        }
    }

    struct CountingBundles {
        single_calls: AtomicUsize,
        batch_calls: AtomicUsize,
    }
    impl<'t> BundleCatalog<sqlx::Transaction<'t, sqlx::Postgres>> for CountingBundles {
        async fn load_bundle_definition(
            &self,
            tx: &mut sqlx::Transaction<'t, sqlx::Postgres>,
            store: u64,
            parent_variant_id: u64,
            currency: [u8; 3],
        ) -> Result<Option<BundleDefinition<[u8; 3]>>, CatalogError> {
            self.single_calls.fetch_add(1, Ordering::SeqCst);
            PgBundleCatalog
                .load_bundle_definition(tx, store, parent_variant_id, currency)
                .await
        }
        async fn load_bundle_definitions(
            &self,
            tx: &mut sqlx::Transaction<'t, sqlx::Postgres>,
            store: u64,
            parent_variant_ids: &[u64],
            currency: [u8; 3],
        ) -> Result<Vec<BundleDefinition<[u8; 3]>>, CatalogError> {
            self.batch_calls.fetch_add(1, Ordering::SeqCst);
            PgBundleCatalog
                .load_bundle_definitions(tx, store, parent_variant_ids, currency)
                .await
        }
    }

    let mut db = connect_wave4().await;
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let store = 4701;
    let location = 47;
    let reg = 1;
    let sess = 701;
    let actor = 7;
    let company_id = 771_u64;
    let parent_a = 47_010_i64;
    let parent_b = 47_020_i64;
    let child_a = 47_011_i64;
    let child_b = 47_021_i64;
    let now_ms = db_now_ms(&mut db).await;
    let now_sec = now_ms.div_euclid(1_000);
    let catalog = tender_catalog_gc_first();
    let gift_cards = PgGiftCardAllocator;

    seed_catalog_item(
        &mut db, store, 47_100, parent_a, "BND-P3-A", 2_000, "std", actor, now_ms,
    )
    .await;
    seed_catalog_item(
        &mut db, store, 47_101, parent_b, "BND-P3-B", 3_000, "std", actor, now_ms,
    )
    .await;
    seed_catalog_item(
        &mut db, store, 47_102, child_a, "CHD-P3-A", 1_000, "std", actor, now_ms,
    )
    .await;
    seed_catalog_item(
        &mut db, store, 47_103, child_b, "CHD-P3-B", 1_500, "std", actor, now_ms,
    )
    .await;

    transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[
                Quantity::from_thousandths(
                    10_000,
                    StockKey {
                        location,
                        variant: child_a,
                    },
                ),
                Quantity::from_thousandths(
                    10_000,
                    StockKey {
                        location,
                        variant: child_b,
                    },
                ),
            ],
        )
        .await
        .unwrap();
        upsert_bundle(
            tx,
            store,
            &BundleDefinition {
                parent_variant_id: parent_a,
                min_slots: 1,
                max_slots: 1,
                fixed_price: Money::from_minor(2_000, *b"CAD"),
                tax_class: "std".into(),
                allowed_children: vec![AllowedChild {
                    variant_id: child_a,
                    location_id: location,
                    unit_quantity_thousandths: 1_000,
                    max_per_bundle: 1,
                }],
            },
            true,
            None,
            actor,
            now_ms,
        )
        .await
        .unwrap();
        upsert_bundle(
            tx,
            store,
            &BundleDefinition {
                parent_variant_id: parent_b,
                min_slots: 1,
                max_slots: 1,
                fixed_price: Money::from_minor(3_000, *b"CAD"),
                tax_class: "std".into(),
                allowed_children: vec![AllowedChild {
                    variant_id: child_b,
                    location_id: location,
                    unit_quantity_thousandths: 1_000,
                    max_per_bundle: 1,
                }],
            },
            true,
            None,
            actor,
            now_ms,
        )
        .await
        .unwrap();
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();
    setup_register_and_session(
        &mut db, store, reg, location, sess, actor, now_ms, "w4-p3-s1",
    )
    .await;

    let sched_v1 = TierDiscountRule {
        id: 871,
        revision: 1,
        company_id,
        currency: *b"CAD",
        priority: 10,
        tiers: vec![Tier::new(0, 1_500)],
        exclude_sale_items: false,
    };
    let rule_v1 = Rule::new(471, *b"CAD", Benefit::Percent(1_000));
    let (stored_sched, stored_rule) = transaction(&mut db, async |tx| {
        let s = upsert_tier_schedule(tx, store, &sched_v1, true, None, actor, now_ms).await?;
        let r = upsert_rule(tx, store, "P3MAN10", &rule_v1, true, None, actor, now_ms).await?;
        Ok::<_, baskrel_coupons_postgres::Error>((s, r))
    })
    .await
    .unwrap();

    // P3 MVCC consistency: uncommitted admin transaction updates BOTH tier and manual coupon;
    // load_discount_candidates sees consistent pre-commit snapshot for both, and after commit sees both v2.
    let mut admin_conn = PgConnection::connect(&url).await.unwrap();
    let mut admin_tx = admin_conn.begin().await.unwrap();
    let sched_v2 = TierDiscountRule {
        tiers: vec![Tier::new(0, 2_500)],
        ..sched_v1.clone()
    };
    let rule_v2 = Rule::new(471, *b"CAD", Benefit::Percent(3_000));
    upsert_tier_schedule(
        &mut admin_tx,
        store,
        &sched_v2,
        true,
        Some(stored_sched.revision),
        actor,
        now_ms + 100,
    )
    .await
    .unwrap();
    upsert_rule(
        &mut admin_tx,
        store,
        "P3MAN10",
        &rule_v2,
        true,
        Some(stored_rule.revision),
        actor,
        now_ms + 100,
    )
    .await
    .unwrap();

    let pre_commit = transaction(&mut db, async |tx| {
        PgCouponUsageStore
            .load_discount_candidates(tx, store, Some(471), Some(company_id), *b"CAD")
            .await
            .map_err(Error::CouponUsage)
    })
    .await
    .unwrap();
    assert_eq!(pre_commit.manual_rule.as_ref().unwrap().revision, 1);
    assert_eq!(
        pre_commit.manual_rule.as_ref().unwrap().rule.benefit,
        Benefit::Percent(1_000)
    );
    assert_eq!(pre_commit.tier_schedules.len(), 1);
    assert_eq!(pre_commit.tier_schedules[0].tiers[0].basis_points, 1_500);

    // P2 + P3 single-shot calls during commit_sale while admin_tx remains uncommitted.
    let validity = Period {
        from_ms: now_ms - 60_000,
        until_ms: Some(now_ms + 3_600_000),
    };
    let companies = [Company {
        store,
        id: company_id,
        revision: 1,
        standing: Standing::Active,
        terms: Some(Agreement {
            id: 971,
            revision: 1,
            validity,
        }),
    }];
    let buyer = Buyer { store, person: 91 };
    let approver = Buyer { store, person: 1 };
    let buy_perms = [CompanyPermission::Buy];
    let memberships = [Membership {
        approval: Approval {
            actor: approver,
            manager: 1,
            evidence: 571,
            at_ms: now_ms - 1_000,
        },
        id: 371,
        revision: 1,
        buyer,
        company: company_id,
        validity,
        revoked_at_ms: None,
        permissions: &buy_perms,
    }];
    let dir = Directory::new(&companies, &memberships, now_ms);
    let purchase = dir
        .purchase(buyer, PurchaseChoice::Company(company_id))
        .unwrap();

    let mut basket = CounterBasket::new(71, store, reg).unwrap();
    basket
        .add_line(catalog_line(1, parent_a as u64, 2_000, 1))
        .unwrap();
    basket
        .add_line(catalog_line(2, parent_b as u64, 3_000, 1))
        .unwrap();
    basket
        .set_customer(Some(buyer.person), Some(vec![]))
        .unwrap();
    basket.set_coupon(471).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &basket, None).await)
        .await
        .unwrap();

    let rule_v1_cad = to_cad_rule(&stored_rule.rule);
    let ctx = Context {
        now: now_sec,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(5_000, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let cart_q = baskrel_cart::quote(
        &[
            CartLine {
                id: 1,
                kind: CartKind::Product {
                    unit_price: Money::from_minor(2_000, Cad).per(1_i64),
                    quantity: Quantity::from_thousandths(1_000, 1_i64),
                    eligible: true,
                },
                treatment: Treatment::Exempt,
            },
            CartLine {
                id: 2,
                kind: CartKind::Product {
                    unit_price: Money::from_minor(3_000, Cad).per(1_i64),
                    quantity: Quantity::from_thousandths(1_000, 1_i64),
                    eligible: true,
                },
                treatment: Treatment::Exempt,
            },
        ],
        Promotion::PerLine {
            reductions: &[
                (1, ExactAmount::from(Money::from_minor(300, Cad))),
                (2, ExactAmount::from(Money::from_minor(450, Cad))),
            ],
            settled: Some(Money::from_minor(750, Cad)),
        },
        RoundAt::Line,
    )
    .unwrap();
    let stamp = Stamp {
        actor,
        at_ms: now_ms,
    };
    let ord = Order::new(cart_q, stamp).unwrap();
    let meta = [
        LineMetadata {
            line_id: 1,
            description: "Bundle A".into(),
            sku: Some("BND-P3-A".into()),
            label: Some("Bundle A".into()),
        },
        LineMetadata {
            line_id: 2,
            description: "Bundle B".into(),
            sku: Some("BND-P3-B".into()),
            label: Some("Bundle B".into()),
        },
    ];
    let pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 4_250,
        external_ref: Some("TERM-P2P3".into()),
        gift_card_digest: None,
        payment_id: 470_001,
    }];
    let bundles = [
        BundleStockLine {
            line_id: 1,
            selection: BundleSelection {
                bundle_quantity_thousandths: 1_000,
                picks: vec![BundlePick {
                    variant_id: child_a,
                    slots: 1,
                }],
            },
        },
        BundleStockLine {
            line_id: 2,
            selection: BundleSelection {
                bundle_quantity_thousandths: 1_000,
                picks: vec![BundlePick {
                    variant_id: child_b,
                    slots: 1,
                }],
            },
        },
    ];
    let counting_coupons = CountingCoupons {
        load_rule_calls: AtomicUsize::new(0),
        load_tiers_calls: AtomicUsize::new(0),
        load_candidates_calls: AtomicUsize::new(0),
    };
    let counting_bundles = CountingBundles {
        single_calls: AtomicUsize::new(0),
        batch_calls: AtomicUsize::new(0),
    };
    let receipt = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(71),
                expected_basket_revision: Some(basket.revision()),
                order_id: 47_201,
                order_number: None,
                order: &ord,
                line_metadata: &meta,
                channel: "pos",
                stock_lines: &[],
                bundle_lines: &bundles,
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 471,
                    customer_id: Some(buyer.person),
                    expected_rule_revision: Some(stored_rule.revision),
                }),
                coupon_rule: Some((&rule_v1_cad, &ctx)),
                tier_purchase: Some(&purchase),
                entries: &pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp,
                request_key: "w4-p2-p3-single-shot",
            },
            &counting_coupons,
            &gift_cards,
            &counting_bundles,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(receipt.state, SaleState::Completed);
    assert_eq!(counting_bundles.batch_calls.load(Ordering::SeqCst), 1);
    assert_eq!(counting_bundles.single_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        counting_coupons
            .load_candidates_calls
            .load(Ordering::SeqCst),
        1
    );
    assert_eq!(counting_coupons.load_tiers_calls.load(Ordering::SeqCst), 0);
    assert_eq!(counting_coupons.load_rule_calls.load(Ordering::SeqCst), 0);

    // Commit admin_tx and confirm both v2 values become visible together in one snapshot.
    admin_tx.commit().await.unwrap();
    let post_commit = transaction(&mut db, async |tx| {
        PgCouponUsageStore
            .load_discount_candidates(tx, store, Some(471), Some(company_id), *b"CAD")
            .await
            .map_err(Error::CouponUsage)
    })
    .await
    .unwrap();
    assert_eq!(post_commit.manual_rule.as_ref().unwrap().revision, 2);
    assert_eq!(
        post_commit.manual_rule.as_ref().unwrap().rule.benefit,
        Benefit::Percent(3_000)
    );
    assert_eq!(post_commit.tier_schedules[0].revision, 2);
    assert_eq!(post_commit.tier_schedules[0].tiers[0].basis_points, 2_500);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn deny_all_coupon_usage_fails_closed_for_coupon_and_tier_in_commit_sale() {
    use baskrel_coupons::usage::DenyAllCouponUsage;

    let mut db = connect_wave4().await;
    let store = 4801;
    let location = 48;
    let reg = 1;
    let sess = 801;
    let actor = 7;
    let variant = 48_001_i64;
    let company_id = 781_u64;
    let now_ms = db_now_ms(&mut db).await;
    let now_sec = now_ms.div_euclid(1_000);
    let catalog = tender_catalog_gc_first();
    let gift_cards = PgGiftCardAllocator;

    transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[Quantity::from_thousandths(
                5_000,
                StockKey { location, variant },
            )],
        )
        .await
        .unwrap();
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();
    setup_register_and_session(
        &mut db, store, reg, location, sess, actor, now_ms, "w4-m4-s1",
    )
    .await;

    let validity = Period {
        from_ms: now_ms - 60_000,
        until_ms: Some(now_ms + 3_600_000),
    };
    let companies = [Company {
        store,
        id: company_id,
        revision: 1,
        standing: Standing::Active,
        terms: Some(Agreement {
            id: 981,
            revision: 1,
            validity,
        }),
    }];
    let buyer = Buyer { store, person: 92 };
    let approver = Buyer { store, person: 1 };
    let buy_perms = [CompanyPermission::Buy];
    let memberships = [Membership {
        approval: Approval {
            actor: approver,
            manager: 1,
            evidence: 581,
            at_ms: now_ms - 1_000,
        },
        id: 381,
        revision: 1,
        buyer,
        company: company_id,
        validity,
        revoked_at_ms: None,
        permissions: &buy_perms,
    }];
    let purchase = Directory::new(&companies, &memberships, now_ms)
        .purchase(buyer, PurchaseChoice::Company(company_id))
        .unwrap();

    let mut b_coupon = CounterBasket::new(81, store, reg).unwrap();
    b_coupon
        .add_line(catalog_line(1, variant as u64, 1_000, 1))
        .unwrap();
    b_coupon.set_coupon(481).unwrap();
    let mut b_tier = CounterBasket::new(82, store, reg).unwrap();
    b_tier
        .add_line(catalog_line(1, variant as u64, 1_000, 1))
        .unwrap();
    b_tier
        .set_customer(Some(buyer.person), Some(vec![]))
        .unwrap();
    transaction(&mut db, async |tx| {
        save_basket(tx, &b_coupon, None).await?;
        save_basket(tx, &b_tier, None).await
    })
    .await
    .unwrap();

    let rule = Rule::new(481, Cad, Benefit::Percent(1_000));
    let ctx = Context {
        now: now_sec,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(1_000, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let q = quote_basket::<Cad, i64>(
        &b_coupon,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&rule, &ctx)),
    )
    .unwrap();
    let stamp = Stamp {
        actor,
        at_ms: now_ms,
    };
    let ord = Order::new(q.cart_quote, stamp).unwrap();
    let meta = metadata_from_quote(&q.line_metadata);
    let stock_lines = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, StockKey { location, variant }),
    }];
    let pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 900,
        external_ref: Some("TERM-M4".into()),
        gift_card_digest: None,
        payment_id: 480_001,
    }];

    let coupon_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(81),
                expected_basket_revision: Some(b_coupon.revision()),
                order_id: 48_101,
                order_number: None,
                order: &ord,
                line_metadata: &meta,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 481,
                    customer_id: None,
                    expected_rule_revision: Some(1),
                }),
                coupon_rule: Some((&rule, &ctx)),
                tier_purchase: None,
                entries: &pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp,
                request_key: "w4-m4-deny-coupon",
            },
            &DenyAllCouponUsage,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(
        coupon_err,
        Error::CouponUsage(UsageError::Unavailable)
    ));

    let tier_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(82),
                expected_basket_revision: Some(b_tier.revision()),
                order_id: 48_102,
                order_number: None,
                order: &ord,
                line_metadata: &meta,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: Some(&purchase),
                entries: &pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 10,
                stamp,
                request_key: "w4-m4-deny-tier",
            },
            &DenyAllCouponUsage,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(
        tier_err,
        Error::CouponUsage(UsageError::Unavailable)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn pos_checkout_preserves_capped_whole_minor_coupon_settlement() {
    let mut db = connect_wave4().await;
    let store = 4901;
    let location = 49;
    let reg = 1;
    let sess = 901;
    let actor = 7;
    let now_ms = db_now_ms(&mut db).await;
    let now_sec = now_ms.div_euclid(1_000);
    let catalog = tender_catalog_gc_first();
    let coupon_store = PgCouponUsageStore;
    let gift_cards = PgGiftCardAllocator;

    let variants = [49_001_i64, 49_002, 49_003, 49_004];
    transaction(&mut db, async |tx| {
        let loads: Vec<_> = variants
            .iter()
            .map(|&variant| Quantity::from_thousandths(5_000, StockKey { location, variant }))
            .collect();
        stock::load_opening(tx, &loads).await.unwrap();
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();
    setup_register_and_session(
        &mut db, store, reg, location, sess, actor, now_ms, "w4-c2-s1",
    )
    .await;

    let mut rule_bytes = Rule::new(
        491,
        *b"CAD",
        Benefit::FixedProduct(Money::from_minor(200, *b"CAD")),
    );
    rule_bytes.minimum = Some(Money::from_minor(500, *b"CAD"));
    rule_bytes.cap = Some(Money::from_minor(499, *b"CAD"));
    let stored = transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "CAP499", &rule_bytes, true, None, actor, now_ms).await
    })
    .await
    .unwrap();
    let rule_cad = to_cad_rule(&stored.rule);

    let mut basket = CounterBasket::new(91, store, reg).unwrap();
    for (idx, &variant) in variants.iter().enumerate() {
        basket
            .add_line(catalog_line(idx as u64 + 1, variant as u64, 125, 1))
            .unwrap();
    }
    basket.set_coupon(491).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &basket, None).await)
        .await
        .unwrap();

    let ctx = Context {
        now: now_sec,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(500, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let quoted = quote_basket::<Cad, i64>(
        &basket,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&rule_cad, &ctx)),
    )
    .unwrap();
    assert_eq!(quoted.cart_quote.totals.discount.minor, 499);
    assert_eq!(quoted.cart_quote.totals.gross.minor, 1);

    let stamp = Stamp {
        actor,
        at_ms: now_ms,
    };
    let ord = Order::new(quoted.cart_quote, stamp).unwrap();
    let meta = metadata_from_quote(&quoted.line_metadata);
    let stock_lines: Vec<_> = variants
        .iter()
        .enumerate()
        .map(|(idx, &variant)| StockLine {
            line_id: idx as u64 + 1,
            stock: Quantity::from_thousandths(1_000, StockKey { location, variant }),
        })
        .collect();
    let pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 1,
        external_ref: Some("TERM-C2-CAP499".into()),
        gift_card_digest: None,
        payment_id: 490_001,
    }];
    let receipt = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(91),
                expected_basket_revision: Some(basket.revision()),
                order_id: 49_101,
                order_number: None,
                order: &ord,
                line_metadata: &meta,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 491,
                    customer_id: None,
                    expected_rule_revision: Some(stored.revision),
                }),
                coupon_rule: Some((&rule_cad, &ctx)),
                tier_purchase: None,
                entries: &pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp,
                request_key: "w4-c2-cap499",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(receipt.state, SaleState::Completed);

    let mut basket_bypass = CounterBasket::new(92, store, reg).unwrap();
    for (idx, &variant) in variants.iter().enumerate() {
        basket_bypass
            .add_line(catalog_line(idx as u64 + 1, variant as u64, 125, 1))
            .unwrap();
    }
    basket_bypass.set_coupon(491).unwrap();
    transaction(&mut db, async |tx| {
        save_basket(tx, &basket_bypass, None).await
    })
    .await
    .unwrap();

    // Bypassing settled: Some(499) with settled: None must fail with Error::Conflict.
    let q_unsettled = baskrel_cart::quote(
        &variants
            .iter()
            .enumerate()
            .map(|(idx, _)| CartLine {
                id: idx as u64 + 1,
                kind: CartKind::Product {
                    unit_price: Money::from_minor(125, Cad).per(1_i64),
                    quantity: Quantity::from_thousandths(1_000, 1_i64),
                    eligible: true,
                },
                treatment: Treatment::Exempt,
            })
            .collect::<Vec<_>>(),
        Promotion::PerLine {
            reductions: &[
                (1, ExactAmount::from_scaled(1_247_500_000_000, Cad).unwrap()),
                (2, ExactAmount::from_scaled(1_247_500_000_000, Cad).unwrap()),
                (3, ExactAmount::from_scaled(1_247_500_000_000, Cad).unwrap()),
                (4, ExactAmount::from_scaled(1_247_500_000_000, Cad).unwrap()),
            ],
            settled: None,
        },
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(q_unsettled.totals.discount.minor, 500);
    assert_eq!(q_unsettled.totals.gross.minor, 0);
    let ord_unsettled = Order::new(q_unsettled, stamp).unwrap();
    let bypass_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(92),
                expected_basket_revision: Some(basket_bypass.revision()),
                order_id: 49_102,
                order_number: None,
                order: &ord_unsettled,
                line_metadata: &meta,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 491,
                    customer_id: None,
                    expected_rule_revision: Some(stored.revision),
                }),
                coupon_rule: Some((&rule_cad, &ctx)),
                tier_purchase: None,
                entries: &[],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 20,
                stamp,
                request_key: "w4-c2-cap499-bypass",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(bypass_err, Error::Conflict));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn c2_settlement_guards_reject_cap_overflow_and_sub_100_free_baskets() {
    let mut db = connect_wave4().await;
    let store = 4911;
    let location = 491;
    let reg = 1;
    let sess = 911;
    let actor = 7;
    let company_id = 791_u64;
    let now_ms = db_now_ms(&mut db).await;
    let now_sec = now_ms.div_euclid(1_000);
    let catalog = tender_catalog_gc_first();
    let coupon_store = PgCouponUsageStore;
    let gift_cards = PgGiftCardAllocator;

    let variants = [491_001_i64, 491_002, 491_003, 491_004, 491_005];
    transaction(&mut db, async |tx| {
        let loads: Vec<_> = variants
            .iter()
            .map(|&variant| Quantity::from_thousandths(10_000, StockKey { location, variant }))
            .collect();
        stock::load_opening(tx, &loads).await.unwrap();
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();
    setup_register_and_session(
        &mut db,
        store,
        reg,
        location,
        sess,
        actor,
        now_ms,
        "w4-c2-guard-s1",
    )
    .await;

    // Case (a): 3 x 1 @ Percent(6_000), cap = 2 (exact total 1.8 < cap 2, rounds to 3 > cap 2).
    let mut cap_rule_bytes = Rule::new(4911, *b"CAD", Benefit::Percent(6_000));
    cap_rule_bytes.cap = Some(Money::from_minor(2, *b"CAD"));
    let stored_cap_rule = transaction(&mut db, async |tx| {
        upsert_rule(
            tx,
            store,
            "PCT60CAP2",
            &cap_rule_bytes,
            true,
            None,
            actor,
            now_ms,
        )
        .await
    })
    .await
    .unwrap();
    let cap_rule_cad = to_cad_rule(&stored_cap_rule.rule);
    let stamp = Stamp {
        actor,
        at_ms: now_ms,
    };

    let mut basket_a = CounterBasket::new(191, store, reg).unwrap();
    for (i, &variant) in variants.iter().enumerate().take(3) {
        basket_a
            .add_line(catalog_line(i as u64 + 1, variant as u64, 1, 1))
            .unwrap();
    }
    basket_a.set_coupon(4911).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &basket_a, None).await)
        .await
        .unwrap();
    let ctx_a = Context {
        now: now_sec,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(3, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let q_a = quote_basket::<Cad, i64>(
        &basket_a,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&cap_rule_cad, &ctx_a)),
    )
    .unwrap();
    assert_eq!(q_a.cart_quote.totals.discount.minor, 3);
    assert_eq!(q_a.cart_quote.totals.gross.minor, 0);
    let ord_a = Order::new(q_a.cart_quote, stamp).unwrap();
    let meta_a = metadata_from_quote(&q_a.line_metadata);
    let stock_a: Vec<_> = (0..3)
        .map(|i| StockLine {
            line_id: i as u64 + 1,
            stock: Quantity::from_thousandths(
                1_000,
                StockKey {
                    location,
                    variant: variants[i],
                },
            ),
        })
        .collect();
    let err_a = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(191),
                expected_basket_revision: Some(basket_a.revision()),
                order_id: 491_101,
                order_number: None,
                order: &ord_a,
                line_metadata: &meta_a,
                channel: "pos",
                stock_lines: &stock_a,
                bundle_lines: &[],
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 4911,
                    customer_id: None,
                    expected_rule_revision: Some(stored_cap_rule.revision),
                }),
                coupon_rule: Some((&cap_rule_cad, &ctx_a)),
                tier_purchase: None,
                entries: &[],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp,
                request_key: "w4-c2-cap-overflow-zero",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(err_a, Error::Invalid));

    // Case (a2): Isolate cap guard with gross > 0 (3 x 1 eligible + 1 x 10 ineligible @ Percent(6_000), cap = 2).
    let mut basket_a2 = CounterBasket::new(192, store, reg).unwrap();
    for (i, &variant) in variants.iter().enumerate().take(3) {
        basket_a2
            .add_line(catalog_line(i as u64 + 1, variant as u64, 1, 1))
            .unwrap();
    }
    let mut inelig = catalog_line(4, variants[3] as u64, 10, 1);
    if let BasketLineKind::Catalog { eligible, .. } = &mut inelig.kind {
        *eligible = false;
    }
    basket_a2.add_line(inelig).unwrap();
    basket_a2.set_coupon(4911).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &basket_a2, None).await)
        .await
        .unwrap();
    let q_a2 = quote_basket::<Cad, i64>(
        &basket_a2,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&cap_rule_cad, &ctx_a)),
    )
    .unwrap();
    assert_eq!(q_a2.cart_quote.totals.discount.minor, 3);
    assert_eq!(q_a2.cart_quote.totals.gross.minor, 10);
    let ord_a2 = Order::new(q_a2.cart_quote, stamp).unwrap();
    let meta_a2 = metadata_from_quote(&q_a2.line_metadata);
    let stock_a2: Vec<_> = (0..4)
        .map(|i| StockLine {
            line_id: i as u64 + 1,
            stock: Quantity::from_thousandths(
                1_000,
                StockKey {
                    location,
                    variant: variants[i],
                },
            ),
        })
        .collect();
    let pay_a2 = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 10,
        external_ref: Some("TERM-C2-A2".into()),
        gift_card_digest: None,
        payment_id: 491_201,
    }];
    let err_a2 = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(192),
                expected_basket_revision: Some(basket_a2.revision()),
                order_id: 491_102,
                order_number: None,
                order: &ord_a2,
                line_metadata: &meta_a2,
                channel: "pos",
                stock_lines: &stock_a2,
                bundle_lines: &[],
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 4911,
                    customer_id: None,
                    expected_rule_revision: Some(stored_cap_rule.revision),
                }),
                coupon_rule: Some((&cap_rule_cad, &ctx_a)),
                tier_purchase: None,
                entries: &pay_a2,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 10,
                stamp,
                request_key: "w4-c2-cap-overflow-nonzero",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(err_a2, Error::Invalid));

    // Shared company buyer for tier cases (b) and (c).
    let validity = Period {
        from_ms: now_ms - 60_000,
        until_ms: Some(now_ms + 3_600_000),
    };
    let companies = [Company {
        store,
        id: company_id,
        revision: 1,
        standing: Standing::Active,
        terms: Some(Agreement {
            id: 991,
            revision: 1,
            validity,
        }),
    }];
    let buyer = Buyer { store, person: 93 };
    let approver = Buyer { store, person: 1 };
    let buy_perms = [CompanyPermission::Buy];
    let memberships = [Membership {
        approval: Approval {
            actor: approver,
            manager: 1,
            evidence: 591,
            at_ms: now_ms - 1_000,
        },
        id: 391,
        revision: 1,
        buyer,
        company: company_id,
        validity,
        revoked_at_ms: None,
        permissions: &buy_perms,
    }];
    let purchase = Directory::new(&companies, &memberships, now_ms)
        .purchase(buyer, PurchaseChoice::Company(company_id))
        .unwrap();

    // Case (b): 3 x 1 @ 60% tier -> gross = 0 rejected.
    let sched_60 = TierDiscountRule {
        id: 891,
        revision: 1,
        company_id,
        currency: *b"CAD",
        priority: 10,
        tiers: vec![Tier::new(0, 6_000)],
        exclude_sale_items: false,
    };
    transaction(&mut db, async |tx| {
        upsert_tier_schedule(tx, store, &sched_60, true, None, actor, now_ms).await
    })
    .await
    .unwrap();
    let mut basket_b = CounterBasket::new(193, store, reg).unwrap();
    for (i, &variant) in variants.iter().enumerate().take(3) {
        basket_b
            .add_line(catalog_line(i as u64 + 1, variant as u64, 1, 1))
            .unwrap();
    }
    basket_b
        .set_customer(Some(buyer.person), Some(vec![]))
        .unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &basket_b, None).await)
        .await
        .unwrap();
    let tq_b = sched_60
        .quote(
            ExactAmount::from(Money::from_minor(3, *b"CAD")),
            &(0..3)
                .map(|i| CouponLine {
                    id: i as u64 + 1,
                    product: variants[i] as u64,
                    variant: variants[i] as u64,
                    categories: Some(&[]),
                    on_sale: Some(false),
                    quantity_thousandths: 1_000,
                    amount: ExactAmount::from(Money::from_minor(1, *b"CAD")),
                })
                .collect::<Vec<_>>(),
        )
        .unwrap()
        .unwrap();
    let reds_b: Vec<_> = tq_b
        .reductions
        .iter()
        .enumerate()
        .map(|(i, r)| {
            (
                i as u64 + 1,
                ExactAmount::from_scaled(r.scaled(), Cad).unwrap(),
            )
        })
        .collect();
    let q_b = baskrel_cart::quote(
        &(0..3)
            .map(|i| CartLine {
                id: i as u64 + 1,
                kind: CartKind::Product {
                    unit_price: Money::from_minor(1, Cad).per(1_i64),
                    quantity: Quantity::from_thousandths(1_000, 1_i64),
                    eligible: true,
                },
                treatment: Treatment::Exempt,
            })
            .collect::<Vec<_>>(),
        Promotion::PerLine {
            reductions: &reds_b,
            settled: None,
        },
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(q_b.totals.gross.minor, 0);
    let ord_b = Order::new(q_b, stamp).unwrap();
    let err_b = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(193),
                expected_basket_revision: Some(basket_b.revision()),
                order_id: 491_103,
                order_number: None,
                order: &ord_b,
                line_metadata: &meta_a,
                channel: "pos",
                stock_lines: &stock_a,
                bundle_lines: &[],
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: Some(&purchase),
                entries: &[],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 20,
                stamp,
                request_key: "w4-c2-tier-60pct-zero",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(err_b, Error::Invalid));

    // Case (c): 4_999 @ 9_999 bps tier -> gross = 0 rejected.
    let sched_9999 = TierDiscountRule {
        id: 891,
        revision: 2,
        company_id,
        currency: *b"CAD",
        priority: 10,
        tiers: vec![Tier::new(0, 9_999)],
        exclude_sale_items: false,
    };
    transaction(&mut db, async |tx| {
        upsert_tier_schedule(tx, store, &sched_9999, true, Some(1), actor, now_ms + 1).await
    })
    .await
    .unwrap();
    let mut basket_c = CounterBasket::new(194, store, reg).unwrap();
    basket_c
        .add_line(catalog_line(1, variants[4] as u64, 4_999, 1))
        .unwrap();
    basket_c
        .set_customer(Some(buyer.person), Some(vec![]))
        .unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &basket_c, None).await)
        .await
        .unwrap();
    let tq_c = sched_9999
        .quote(
            ExactAmount::from(Money::from_minor(4_999, *b"CAD")),
            &[CouponLine {
                id: 1,
                product: variants[4] as u64,
                variant: variants[4] as u64,
                categories: Some(&[]),
                on_sale: Some(false),
                quantity_thousandths: 1_000,
                amount: ExactAmount::from(Money::from_minor(4_999, *b"CAD")),
            }],
        )
        .unwrap()
        .unwrap();
    let red_c = [(
        1,
        ExactAmount::from_scaled(tq_c.reductions[0].scaled(), Cad).unwrap(),
    )];
    let q_c = baskrel_cart::quote(
        &[CartLine {
            id: 1,
            kind: CartKind::Product {
                unit_price: Money::from_minor(4_999, Cad).per(1_i64),
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                eligible: true,
            },
            treatment: Treatment::Exempt,
        }],
        Promotion::PerLine {
            reductions: &red_c,
            settled: None,
        },
        RoundAt::Line,
    )
    .unwrap();
    assert_eq!(q_c.totals.gross.minor, 0);
    let ord_c = Order::new(q_c, stamp).unwrap();
    let meta_c = [LineMetadata {
        line_id: 1,
        description: "Item 4999".into(),
        sku: Some("SYN-4999".into()),
        label: Some("Item 4999".into()),
    }];
    let stock_c = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(
            1_000,
            StockKey {
                location,
                variant: variants[4],
            },
        ),
    }];
    let err_c = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(194),
                expected_basket_revision: Some(basket_c.revision()),
                order_id: 491_104,
                order_number: None,
                order: &ord_c,
                line_metadata: &meta_c,
                channel: "pos",
                stock_lines: &stock_c,
                bundle_lines: &[],
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: Some(&purchase),
                entries: &[],
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 30,
                stamp,
                request_key: "w4-c2-tier-9999bps-zero",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(err_c, Error::Invalid));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn c2_settlement_guards_reject_sub_100_free_merchandise_with_ineligible_or_tax() {
    let mut db = connect_wave4().await;
    let store = 4914;
    let location = 494;
    let reg = 1;
    let sess = 914;
    let actor = 7;
    let company_id = 795_u64;
    let now_ms = db_now_ms(&mut db).await;
    let now_sec = now_ms.div_euclid(1_000);
    let catalog = tender_catalog_gc_first();
    let coupon_store = PgCouponUsageStore;
    let gift_cards = PgGiftCardAllocator;
    let stamp = Stamp {
        actor,
        at_ms: now_ms,
    };

    let variants: Vec<i64> = (494_001..=494_012).collect();
    transaction(&mut db, async |tx| {
        let loads: Vec<_> = variants
            .iter()
            .map(|&variant| Quantity::from_thousandths(10_000, StockKey { location, variant }))
            .collect();
        stock::load_opening(tx, &loads).await.unwrap();
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();
    setup_register_and_session(
        &mut db,
        store,
        reg,
        location,
        sess,
        actor,
        now_ms,
        "w4-c2-merch-s1",
    )
    .await;

    let pct60_bytes = Rule::new(4914, *b"CAD", Benefit::Percent(6_000));
    let stored_rule = transaction(&mut db, async |tx| {
        upsert_rule(
            tx,
            store,
            "PCT60NOCAP",
            &pct60_bytes,
            true,
            None,
            actor,
            now_ms,
        )
        .await
    })
    .await
    .unwrap();
    let pct60_cad = to_cad_rule(&stored_rule.rule);

    let sched_60 = TierDiscountRule {
        id: 894,
        revision: 1,
        company_id,
        currency: *b"CAD",
        priority: 10,
        tiers: vec![Tier::new(0, 6_000)],
        exclude_sale_items: false,
    };
    transaction(&mut db, async |tx| {
        upsert_tier_schedule(tx, store, &sched_60, true, None, actor, now_ms).await
    })
    .await
    .unwrap();

    let validity = Period {
        from_ms: now_ms - 60_000,
        until_ms: Some(now_ms + 3_600_000),
    };
    let companies = [Company {
        store,
        id: company_id,
        revision: 1,
        standing: Standing::Active,
        terms: Some(Agreement {
            id: 995,
            revision: 1,
            validity,
        }),
    }];
    let buyer = Buyer { store, person: 95 };
    let approver = Buyer { store, person: 1 };
    let buy_perms = [CompanyPermission::Buy];
    let memberships = [Membership {
        approval: Approval {
            actor: approver,
            manager: 1,
            evidence: 595,
            at_ms: now_ms - 1_000,
        },
        id: 395,
        revision: 1,
        buyer,
        company: company_id,
        validity,
        revoked_at_ms: None,
        permissions: &buy_perms,
    }];
    let purchase = Directory::new(&companies, &memberships, now_ms)
        .purchase(buyer, PurchaseChoice::Company(company_id))
        .unwrap();

    let rates = rate_std();
    let stock_for = |count: usize| -> Vec<StockLine> {
        (0..count)
            .map(|i| StockLine {
                line_id: i as u64 + 1,
                stock: Quantity::from_thousandths(
                    1_000,
                    StockKey {
                        location,
                        variant: variants[i],
                    },
                ),
            })
            .collect()
    };

    // (1) 3 x 1 eligible + 1 x 1 ineligible: manual Percent(6_000) and 60% tier -> Err(Invalid).
    for (label, basket_id, order_id, payment_id, base_cmd, req_key, is_tier) in [
        (
            "inelig-manual",
            401_u64,
            494_101_i64,
            494_201_u64,
            1_i64,
            "w4-c2-inelig-manual",
            false,
        ),
        (
            "inelig-tier",
            402_u64,
            494_102_i64,
            494_202_u64,
            10_i64,
            "w4-c2-inelig-tier",
            true,
        ),
    ] {
        let mut basket = CounterBasket::new(basket_id, store, reg).unwrap();
        for (i, &variant) in variants.iter().enumerate().take(3) {
            basket
                .add_line(catalog_line(i as u64 + 1, variant as u64, 1, 1))
                .unwrap();
        }
        let mut inelig = catalog_line(4, variants[3] as u64, 1, 1);
        if let BasketLineKind::Catalog { eligible, .. } = &mut inelig.kind {
            *eligible = false;
        }
        basket.add_line(inelig).unwrap();
        if is_tier {
            basket
                .set_customer(Some(buyer.person), Some(vec![]))
                .unwrap();
        } else {
            basket.set_coupon(4914).unwrap();
        }
        transaction(&mut db, async |tx| save_basket(tx, &basket, None).await)
            .await
            .unwrap();
        let ctx = Context {
            now: now_sec,
            roles: Some(&[]),
            recipient_matches: None,
            first_order: None,
            spend: ExactAmount::from(Money::from_minor(3, Cad)),
            used: Some(0),
            used_by_customer: Some(0),
            applied: &[],
        };
        let (ord, meta) = if is_tier {
            let tq = sched_60
                .quote(
                    ExactAmount::from(Money::from_minor(3, *b"CAD")),
                    &(0..3)
                        .map(|i| CouponLine {
                            id: i as u64 + 1,
                            product: variants[i] as u64,
                            variant: variants[i] as u64,
                            categories: Some(&[]),
                            on_sale: Some(false),
                            quantity_thousandths: 1_000,
                            amount: ExactAmount::from(Money::from_minor(1, *b"CAD")),
                        })
                        .collect::<Vec<_>>(),
                )
                .unwrap()
                .unwrap();
            let reds: Vec<_> = tq
                .reductions
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    (
                        i as u64 + 1,
                        ExactAmount::from_scaled(r.scaled(), Cad).unwrap(),
                    )
                })
                .collect();
            let cart_lines: Vec<_> = (0..4)
                .map(|i| CartLine {
                    id: i as u64 + 1,
                    kind: CartKind::Product {
                        unit_price: Money::from_minor(1, Cad).per(1_i64),
                        quantity: Quantity::from_thousandths(1_000, 1_i64),
                        eligible: i < 3,
                    },
                    treatment: Treatment::Exempt,
                })
                .collect();
            let q = baskrel_cart::quote(
                &cart_lines,
                Promotion::PerLine {
                    reductions: &reds,
                    settled: None,
                },
                RoundAt::Line,
            )
            .unwrap();
            assert_eq!(q.totals.discount.minor, 3, "{label}");
            assert_eq!(q.totals.gross.minor, 1, "{label}");
            let meta: Vec<_> = (0..4)
                .map(|i| LineMetadata {
                    line_id: i as u64 + 1,
                    description: format!("Item {}", i + 1),
                    sku: Some(format!("SYN-C2-{}", i + 1)),
                    label: Some(format!("Item {}", i + 1)),
                })
                .collect();
            (Order::new(q, stamp).unwrap(), meta)
        } else {
            let q = quote_basket::<Cad, i64>(
                &basket,
                Cad,
                RoundAt::Line,
                |_| Ok(Treatment::Exempt),
                Some((&pct60_cad, &ctx)),
            )
            .unwrap();
            assert_eq!(q.cart_quote.totals.discount.minor, 3, "{label}");
            assert_eq!(q.cart_quote.totals.gross.minor, 1, "{label}");
            (
                Order::new(q.cart_quote, stamp).unwrap(),
                metadata_from_quote(&q.line_metadata),
            )
        };
        let pay = [TenderSplitEntry {
            tender_code: "card".into(),
            amount_minor: 1,
            external_ref: Some(format!("TERM-{label}")),
            gift_card_digest: None,
            payment_id,
        }];
        let err = transaction(&mut db, async |tx| {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id: reg,
                    session_id: sess,
                    basket_id: Some(basket_id),
                    expected_basket_revision: Some(basket.revision()),
                    order_id,
                    order_number: None,
                    order: &ord,
                    line_metadata: &meta,
                    channel: "pos",
                    stock_lines: &stock_for(4),
                    bundle_lines: &[],
                    stock_expires_ms: now_ms + 600_000,
                    shortfall_overrides: &[],
                    coupon: (!is_tier).then_some(CouponCommitSpec {
                        coupon_id: 4914,
                        customer_id: None,
                        expected_rule_revision: Some(stored_rule.revision),
                    }),
                    coupon_rule: (!is_tier).then_some((&pct60_cad, &ctx)),
                    tier_purchase: is_tier.then_some(&purchase),
                    entries: &pay,
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: base_cmd,
                    stamp,
                    request_key: req_key,
                },
                &coupon_store,
                &gift_cards,
                &PgBundleCatalog,
                NO_PERMIT,
            )
            .await
        })
        .await
        .unwrap_err();
        assert!(
            matches!(err, Error::Invalid),
            "expected Invalid for {label}, got {err:?}"
        );
    }

    // (2) 9 x 1 eligible + 15% exclusive tax with RoundAt::Subtotal -> gross = 1, still rejected.
    for (label, basket_id, order_id, payment_id, base_cmd, req_key, is_tier) in [
        (
            "tax-manual",
            403_u64,
            494_103_i64,
            494_203_u64,
            20_i64,
            "w4-c2-tax-manual",
            false,
        ),
        (
            "tax-tier",
            404_u64,
            494_104_i64,
            494_204_u64,
            30_i64,
            "w4-c2-tax-tier",
            true,
        ),
    ] {
        let mut basket = CounterBasket::new(basket_id, store, reg).unwrap();
        for (i, &variant) in variants.iter().enumerate().take(9) {
            basket
                .add_line(catalog_line(i as u64 + 1, variant as u64, 1, 1))
                .unwrap();
        }
        if is_tier {
            basket
                .set_customer(Some(buyer.person), Some(vec![]))
                .unwrap();
        } else {
            basket.set_coupon(4914).unwrap();
        }
        transaction(&mut db, async |tx| save_basket(tx, &basket, None).await)
            .await
            .unwrap();
        let ctx = Context {
            now: now_sec,
            roles: Some(&[]),
            recipient_matches: None,
            first_order: None,
            spend: ExactAmount::from(Money::from_minor(9, Cad)),
            used: Some(0),
            used_by_customer: Some(0),
            applied: &[],
        };
        let (ord, meta) = if is_tier {
            let tq = sched_60
                .quote(
                    ExactAmount::from(Money::from_minor(9, *b"CAD")),
                    &(0..9)
                        .map(|i| CouponLine {
                            id: i as u64 + 1,
                            product: variants[i] as u64,
                            variant: variants[i] as u64,
                            categories: Some(&[]),
                            on_sale: Some(false),
                            quantity_thousandths: 1_000,
                            amount: ExactAmount::from(Money::from_minor(1, *b"CAD")),
                        })
                        .collect::<Vec<_>>(),
                )
                .unwrap()
                .unwrap();
            let reds: Vec<_> = tq
                .reductions
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    (
                        i as u64 + 1,
                        ExactAmount::from_scaled(r.scaled(), Cad).unwrap(),
                    )
                })
                .collect();
            let cart_lines: Vec<_> = (0..9)
                .map(|i| CartLine {
                    id: i as u64 + 1,
                    kind: CartKind::Product {
                        unit_price: Money::from_minor(1, Cad).per(1_i64),
                        quantity: Quantity::from_thousandths(1_000, 1_i64),
                        eligible: true,
                    },
                    treatment: Treatment::Taxable(&rates),
                })
                .collect();
            let q = baskrel_cart::quote(
                &cart_lines,
                Promotion::PerLine {
                    reductions: &reds,
                    settled: None,
                },
                RoundAt::Subtotal,
            )
            .unwrap();
            assert_eq!(q.totals.discount.minor, 9, "{label}");
            assert_eq!(q.totals.tax.minor, 1, "{label}");
            assert_eq!(q.totals.gross.minor, 1, "{label}");
            let meta: Vec<_> = (0..9)
                .map(|i| LineMetadata {
                    line_id: i as u64 + 1,
                    description: format!("Tax Item {}", i + 1),
                    sku: Some(format!("SYN-TAX-{}", i + 1)),
                    label: Some(format!("Tax Item {}", i + 1)),
                })
                .collect();
            (Order::new(q, stamp).unwrap(), meta)
        } else {
            let q = quote_basket::<Cad, i64>(
                &basket,
                Cad,
                RoundAt::Subtotal,
                |_| Ok(Treatment::Taxable(&rates)),
                Some((&pct60_cad, &ctx)),
            )
            .unwrap();
            assert_eq!(q.cart_quote.totals.discount.minor, 9, "{label}");
            assert_eq!(q.cart_quote.totals.tax.minor, 1, "{label}");
            assert_eq!(q.cart_quote.totals.gross.minor, 1, "{label}");
            (
                Order::new(q.cart_quote, stamp).unwrap(),
                metadata_from_quote(&q.line_metadata),
            )
        };
        let pay = [TenderSplitEntry {
            tender_code: "card".into(),
            amount_minor: 1,
            external_ref: Some(format!("TERM-{label}")),
            gift_card_digest: None,
            payment_id,
        }];
        let err = transaction(&mut db, async |tx| {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id: reg,
                    session_id: sess,
                    basket_id: Some(basket_id),
                    expected_basket_revision: Some(basket.revision()),
                    order_id,
                    order_number: None,
                    order: &ord,
                    line_metadata: &meta,
                    channel: "pos",
                    stock_lines: &stock_for(9),
                    bundle_lines: &[],
                    stock_expires_ms: now_ms + 600_000,
                    shortfall_overrides: &[],
                    coupon: (!is_tier).then_some(CouponCommitSpec {
                        coupon_id: 4914,
                        customer_id: None,
                        expected_rule_revision: Some(stored_rule.revision),
                    }),
                    coupon_rule: (!is_tier).then_some((&pct60_cad, &ctx)),
                    tier_purchase: is_tier.then_some(&purchase),
                    entries: &pay,
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: base_cmd,
                    stamp,
                    request_key: req_key,
                },
                &coupon_store,
                &gift_cards,
                &PgBundleCatalog,
                NO_PERMIT,
            )
            .await
        })
        .await
        .unwrap_err();
        assert!(
            matches!(err, Error::Invalid),
            "expected Invalid for {label}, got {err:?}"
        );
    }

    // (3) Sanity: 1 x 1 eligible + 1 x 100 eligible under Percent(6_000) still succeeds.
    let mut basket_ok = CounterBasket::new(405, store, reg).unwrap();
    basket_ok
        .add_line(catalog_line(1, variants[0] as u64, 1, 1))
        .unwrap();
    basket_ok
        .add_line(catalog_line(2, variants[1] as u64, 100, 1))
        .unwrap();
    basket_ok.set_coupon(4914).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &basket_ok, None).await)
        .await
        .unwrap();
    let ctx_ok = Context {
        now: now_sec,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(101, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let q_ok = quote_basket::<Cad, i64>(
        &basket_ok,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&pct60_cad, &ctx_ok)),
    )
    .unwrap();
    assert_eq!(q_ok.cart_quote.totals.merchandise.minor, 101);
    assert_eq!(q_ok.cart_quote.totals.discount.minor, 61);
    assert_eq!(q_ok.cart_quote.totals.gross.minor, 40);
    let ord_ok = Order::new(q_ok.cart_quote, stamp).unwrap();
    let meta_ok = metadata_from_quote(&q_ok.line_metadata);
    let pay_ok = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 40,
        external_ref: Some("TERM-c2-ok".into()),
        gift_card_digest: None,
        payment_id: 494_205,
    }];
    let receipt = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(405),
                expected_basket_revision: Some(basket_ok.revision()),
                order_id: 494_105,
                order_number: None,
                order: &ord_ok,
                line_metadata: &meta_ok,
                channel: "pos",
                stock_lines: &stock_for(2),
                bundle_lines: &[],
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 4914,
                    customer_id: None,
                    expected_rule_revision: Some(stored_rule.revision),
                }),
                coupon_rule: Some((&pct60_cad, &ctx_ok)),
                tier_purchase: None,
                entries: &pay_ok,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 40,
                stamp,
                request_key: "w4-c2-partial-ok",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(receipt.state, SaleState::Completed);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn l1_replay_accepts_historical_unsettled_whole_minor_coupon_order() {
    let mut db = connect_wave4().await;
    let store = 4912;
    let location = 492;
    let reg = 1;
    let sess = 912;
    let actor = 7;
    let variant = 492_001_i64;
    let now_ms = db_now_ms(&mut db).await;
    let now_sec = now_ms.div_euclid(1_000);
    let catalog = tender_catalog_gc_first();
    let coupon_store = PgCouponUsageStore;
    let gift_cards = PgGiftCardAllocator;

    transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[Quantity::from_thousandths(
                5_000,
                StockKey { location, variant },
            )],
        )
        .await
        .unwrap();
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();
    setup_register_and_session(
        &mut db, store, reg, location, sess, actor, now_ms, "w4-l1-s1",
    )
    .await;

    let rule_bytes = Rule::new(4912, *b"CAD", Benefit::Percent(1_000));
    let stored = transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "L1PCT10", &rule_bytes, true, None, actor, now_ms).await
    })
    .await
    .unwrap();
    let rule_cad = to_cad_rule(&stored.rule);

    let mut basket = CounterBasket::new(291, store, reg).unwrap();
    basket
        .add_line(catalog_line(1, variant as u64, 1_000, 1))
        .unwrap();
    basket.set_coupon(4912).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &basket, None).await)
        .await
        .unwrap();

    let ctx = Context {
        now: now_sec,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(1_000, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let stamp = Stamp {
        actor,
        at_ms: now_ms,
    };
    let meta = [LineMetadata {
        line_id: 1,
        description: "Item L1".into(),
        sku: Some("SYN-L1".into()),
        label: Some("Item L1".into()),
    }];
    let stock_lines = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, StockKey { location, variant }),
    }];
    let pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 900,
        external_ref: Some("TERM-L1".into()),
        gift_card_digest: None,
        payment_id: 492_001,
    }];

    // Fresh checkout with settled: None on whole-minor coupon must still be rejected.
    let q_unsettled = baskrel_cart::quote(
        &[CartLine {
            id: 1,
            kind: CartKind::Product {
                unit_price: Money::from_minor(1_000, Cad).per(1_i64),
                quantity: Quantity::from_thousandths(1_000, 1_i64),
                eligible: true,
            },
            treatment: Treatment::Exempt,
        }],
        Promotion::PerLine {
            reductions: &[(1, ExactAmount::from(Money::from_minor(100, Cad)))],
            settled: None,
        },
        RoundAt::Line,
    )
    .unwrap();
    let ord_unsettled = Order::new(q_unsettled, stamp).unwrap();
    let fresh_err = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(291),
                expected_basket_revision: Some(basket.revision()),
                order_id: 492_101,
                order_number: None,
                order: &ord_unsettled,
                line_metadata: &meta,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 4912,
                    customer_id: None,
                    expected_rule_revision: Some(stored.revision),
                }),
                coupon_rule: Some((&rule_cad, &ctx)),
                tier_purchase: None,
                entries: &pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp,
                request_key: "w4-l1-fresh-reject",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap_err();
    assert!(matches!(fresh_err, Error::Conflict));

    // Commit valid settled sale, then simulate pre-Lock-In persisted settled: None quote.
    let q_settled = quote_basket::<Cad, i64>(
        &basket,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&rule_cad, &ctx)),
    )
    .unwrap();
    let ord_settled = Order::new(q_settled.cart_quote, stamp).unwrap();
    let committed = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(291),
                expected_basket_revision: Some(basket.revision()),
                order_id: 492_101,
                order_number: None,
                order: &ord_settled,
                line_metadata: &meta,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 4912,
                    customer_id: None,
                    expected_rule_revision: Some(stored.revision),
                }),
                coupon_rule: Some((&rule_cad, &ctx)),
                tier_purchase: None,
                entries: &pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp,
                request_key: "w4-l1-replay-ok",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(!committed.replayed);

    sqlx::query("UPDATE baskrel_orders.quotes SET per_line_settled = NULL WHERE order_id = $1")
        .bind(492_101_i64)
        .execute(&mut db)
        .await
        .unwrap();

    let replayed = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(291),
                expected_basket_revision: Some(basket.revision()),
                order_id: 492_101,
                order_number: None,
                order: &ord_unsettled,
                line_metadata: &meta,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: Some(CouponCommitSpec {
                    coupon_id: 4912,
                    customer_id: None,
                    expected_rule_revision: Some(stored.revision),
                }),
                coupon_rule: Some((&rule_cad, &ctx)),
                tier_purchase: None,
                entries: &pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp,
                request_key: "w4-l1-replay-ok",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(replayed.replayed);
    assert_eq!(replayed.state, SaleState::Completed);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn l5_replay_verifies_sale_discount_evidence_for_manual_winning_and_no_discount() {
    let mut db = connect_wave4().await;
    let store = 4913;
    let location = 493;
    let reg = 1;
    let sess = 913;
    let actor = 7;
    let variant = 493_001_i64;
    let company_a = 793_u64;
    let company_b = 794_u64;
    let now_ms = db_now_ms(&mut db).await;
    let now_sec = now_ms.div_euclid(1_000);
    let catalog = tender_catalog_gc_first();
    let coupon_store = PgCouponUsageStore;
    let gift_cards = PgGiftCardAllocator;

    transaction(&mut db, async |tx| {
        stock::load_opening(
            tx,
            &[Quantity::from_thousandths(
                10_000,
                StockKey { location, variant },
            )],
        )
        .await
        .unwrap();
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();
    setup_register_and_session(
        &mut db, store, reg, location, sess, actor, now_ms, "w4-l5-s1",
    )
    .await;

    let validity = Period {
        from_ms: now_ms - 60_000,
        until_ms: Some(now_ms + 3_600_000),
    };
    let companies = [
        Company {
            store,
            id: company_a,
            revision: 1,
            standing: Standing::Active,
            terms: Some(Agreement {
                id: 993,
                revision: 1,
                validity,
            }),
        },
        Company {
            store,
            id: company_b,
            revision: 1,
            standing: Standing::Active,
            terms: Some(Agreement {
                id: 994,
                revision: 1,
                validity,
            }),
        },
    ];
    let buyer = Buyer { store, person: 94 };
    let approver = Buyer { store, person: 1 };
    let buy_perms = [CompanyPermission::Buy];
    let memberships = [
        Membership {
            approval: Approval {
                actor: approver,
                manager: 1,
                evidence: 593,
                at_ms: now_ms - 1_000,
            },
            id: 393,
            revision: 1,
            buyer,
            company: company_a,
            validity,
            revoked_at_ms: None,
            permissions: &buy_perms,
        },
        Membership {
            approval: Approval {
                actor: approver,
                manager: 1,
                evidence: 594,
                at_ms: now_ms - 1_000,
            },
            id: 394,
            revision: 1,
            buyer,
            company: company_b,
            validity,
            revoked_at_ms: None,
            permissions: &buy_perms,
        },
    ];
    let dir = Directory::new(&companies, &memberships, now_ms);
    let purchase_a = dir
        .purchase(buyer, PurchaseChoice::Company(company_a))
        .unwrap();
    let purchase_b = dir
        .purchase(buyer, PurchaseChoice::Company(company_b))
        .unwrap();

    // Company A has 10% tier; manual coupon has Percent(2_000) so manual wins ($20 off $100).
    let sched_a = TierDiscountRule {
        id: 893,
        revision: 1,
        company_id: company_a,
        currency: *b"CAD",
        priority: 10,
        tiers: vec![Tier::new(0, 1_000)],
        exclude_sale_items: false,
    };
    let manual_pct_bytes = Rule::new(4913, *b"CAD", Benefit::Percent(2_000));
    let stored_manual = transaction(&mut db, async |tx| {
        upsert_tier_schedule(tx, store, &sched_a, true, None, actor, now_ms).await?;
        upsert_rule(
            tx,
            store,
            "L5PCT20",
            &manual_pct_bytes,
            true,
            None,
            actor,
            now_ms,
        )
        .await
    })
    .await
    .unwrap();
    let manual_pct = to_cad_rule(&stored_manual.rule);
    let manual_fixed_sub = Rule::new(4913, Cad, Benefit::FixedCart(Money::from_minor(2_000, Cad)));

    let mut basket = CounterBasket::new(391, store, reg).unwrap();
    basket
        .add_line(catalog_line(1, variant as u64, 10_000, 1))
        .unwrap();
    basket
        .set_customer(Some(buyer.person), Some(vec![]))
        .unwrap();
    basket.set_coupon(4913).unwrap();
    transaction(&mut db, async |tx| save_basket(tx, &basket, None).await)
        .await
        .unwrap();

    let ctx = Context {
        now: now_sec,
        roles: Some(&[]),
        recipient_matches: None,
        first_order: None,
        spend: ExactAmount::from(Money::from_minor(10_000, Cad)),
        used: Some(0),
        used_by_customer: Some(0),
        applied: &[],
    };
    let q = quote_basket::<Cad, i64>(
        &basket,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        Some((&manual_pct, &ctx)),
    )
    .unwrap();
    assert_eq!(q.cart_quote.totals.discount.minor, 2_000);
    let stamp = Stamp {
        actor,
        at_ms: now_ms,
    };
    let ord = Order::new(q.cart_quote, stamp).unwrap();
    let meta = metadata_from_quote(&q.line_metadata);
    let stock_lines = [StockLine {
        line_id: 1,
        stock: Quantity::from_thousandths(1_000, StockKey { location, variant }),
    }];
    let pay = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 8_000,
        external_ref: Some("TERM-L5".into()),
        gift_card_digest: None,
        payment_id: 493_001,
    }];
    let spec = CouponCommitSpec {
        coupon_id: 4913,
        customer_id: Some(buyer.person),
        expected_rule_revision: Some(stored_manual.revision),
    };

    let committed = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(391),
                expected_basket_revision: Some(basket.revision()),
                order_id: 493_101,
                order_number: None,
                order: &ord,
                line_metadata: &meta,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: Some(spec),
                coupon_rule: Some((&manual_pct, &ctx)),
                tier_purchase: Some(&purchase_a),
                entries: &pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp,
                request_key: "w4-l5-manual-win",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(!committed.replayed);

    // Exact replay succeeds.
    let replayed = transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(391),
                expected_basket_revision: Some(basket.revision()),
                order_id: 493_101,
                order_number: None,
                order: &ord,
                line_metadata: &meta,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: Some(spec),
                coupon_rule: Some((&manual_pct, &ctx)),
                tier_purchase: Some(&purchase_a),
                entries: &pay,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 1,
                stamp,
                request_key: "w4-l5-manual-win",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();
    assert!(replayed.replayed);

    // Omitting company, swapping company, or substituting FixedCart(2_000) for Percent(2_000) all fail Conflict.
    for (label, rule_ref, tier_ref) in [
        ("omit-company", &manual_pct, None),
        ("swap-company", &manual_pct, Some(&purchase_b)),
        ("swap-rule", &manual_fixed_sub, Some(&purchase_a)),
    ] {
        let err = transaction(&mut db, async |tx| {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id: reg,
                    session_id: sess,
                    basket_id: Some(391),
                    expected_basket_revision: Some(basket.revision()),
                    order_id: 493_101,
                    order_number: None,
                    order: &ord,
                    line_metadata: &meta,
                    channel: "pos",
                    stock_lines: &stock_lines,
                    bundle_lines: &[],
                    stock_expires_ms: now_ms + 600_000,
                    shortfall_overrides: &[],
                    coupon: Some(spec),
                    coupon_rule: Some((rule_ref, &ctx)),
                    tier_purchase: tier_ref,
                    entries: &pay,
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 1,
                    stamp,
                    request_key: "w4-l5-manual-win",
                },
                &coupon_store,
                &gift_cards,
                &PgBundleCatalog,
                NO_PERMIT,
            )
            .await
        })
        .await
        .unwrap_err();
        assert!(
            matches!(err, Error::Conflict),
            "expected Conflict for {label}, got {err:?}"
        );
    }

    // No-discount company-purchase sale also persists and enforces company_id on replay.
    let mut basket_nodisc = CounterBasket::new(392, store, reg).unwrap();
    basket_nodisc
        .add_line(catalog_line(1, variant as u64, 5_000, 1))
        .unwrap();
    basket_nodisc
        .set_customer(Some(buyer.person), Some(vec![]))
        .unwrap();
    transaction(&mut db, async |tx| {
        save_basket(tx, &basket_nodisc, None).await
    })
    .await
    .unwrap();
    let q_nodisc = quote_basket::<Cad, i64>(
        &basket_nodisc,
        Cad,
        RoundAt::Line,
        |_| Ok(Treatment::Exempt),
        None,
    )
    .unwrap();
    let ord_nodisc = Order::new(q_nodisc.cart_quote, stamp).unwrap();
    let meta_nodisc = metadata_from_quote(&q_nodisc.line_metadata);
    let pay_nodisc = [TenderSplitEntry {
        tender_code: "card".into(),
        amount_minor: 5_000,
        external_ref: Some("TERM-L5-ND".into()),
        gift_card_digest: None,
        payment_id: 493_002,
    }];
    transaction(&mut db, async |tx| {
        commit_sale(
            tx,
            &CommitSaleRequest {
                store,
                register_id: reg,
                session_id: sess,
                basket_id: Some(392),
                expected_basket_revision: Some(basket_nodisc.revision()),
                order_id: 493_102,
                order_number: None,
                order: &ord_nodisc,
                line_metadata: &meta_nodisc,
                channel: "pos",
                stock_lines: &stock_lines,
                bundle_lines: &[],
                stock_expires_ms: now_ms + 600_000,
                shortfall_overrides: &[],
                coupon: None,
                coupon_rule: None,
                tier_purchase: Some(&purchase_b),
                entries: &pay_nodisc,
                catalog: &catalog,
                rounding: CashRoundingPolicy::Exact,
                base_command_id: 20,
                stamp,
                request_key: "w4-l5-no-discount",
            },
            &coupon_store,
            &gift_cards,
            &PgBundleCatalog,
            NO_PERMIT,
        )
        .await
    })
    .await
    .unwrap();

    for (label, tier_ref) in [("nodisc-omit", None), ("nodisc-swap", Some(&purchase_a))] {
        let err = transaction(&mut db, async |tx| {
            commit_sale(
                tx,
                &CommitSaleRequest {
                    store,
                    register_id: reg,
                    session_id: sess,
                    basket_id: Some(392),
                    expected_basket_revision: Some(basket_nodisc.revision()),
                    order_id: 493_102,
                    order_number: None,
                    order: &ord_nodisc,
                    line_metadata: &meta_nodisc,
                    channel: "pos",
                    stock_lines: &stock_lines,
                    bundle_lines: &[],
                    stock_expires_ms: now_ms + 600_000,
                    shortfall_overrides: &[],
                    coupon: None,
                    coupon_rule: None,
                    tier_purchase: tier_ref,
                    entries: &pay_nodisc,
                    catalog: &catalog,
                    rounding: CashRoundingPolicy::Exact,
                    base_command_id: 20,
                    stamp,
                    request_key: "w4-l5-no-discount",
                },
                &coupon_store,
                &gift_cards,
                &PgBundleCatalog,
                NO_PERMIT,
            )
            .await
        })
        .await
        .unwrap_err();
        assert!(
            matches!(err, Error::Conflict),
            "expected Conflict for {label}, got {err:?}"
        );
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn c2_item_limit_qualifying_basis_guards_reject_grouped_and_split_lines() {
    let mut db = connect_wave4().await;
    let store = 4915;
    let location = 495;
    let reg = 1;
    let sess = 915;
    let actor = 7;
    let now_ms = db_now_ms(&mut db).await;
    let now_sec = now_ms.div_euclid(1_000);
    let catalog = tender_catalog_gc_first();
    let coupon_store = PgCouponUsageStore;
    let gift_cards = PgGiftCardAllocator;
    let stamp = Stamp {
        actor,
        at_ms: now_ms,
    };

    let variants: Vec<i64> = (495_001..=495_008).collect();
    transaction(&mut db, async |tx| {
        let loads: Vec<_> = variants
            .iter()
            .map(|&variant| Quantity::from_thousandths(20_000, StockKey { location, variant }))
            .collect();
        stock::load_opening(tx, &loads).await.unwrap();
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();
    setup_register_and_session(
        &mut db,
        store,
        reg,
        location,
        sess,
        actor,
        now_ms,
        "w4-c2-il-s1",
    )
    .await;

    let mut pct60_lim3 = Rule::new(491_501, *b"CAD", Benefit::Percent(6_000));
    pct60_lim3.item_limit = Some(3);
    let mut fp_lim1 = Rule::new(
        491_502,
        *b"CAD",
        Benefit::FixedProduct(Money::from_minor(100, *b"CAD")),
    );
    fp_lim1.minimum = Some(Money::from_minor(200, *b"CAD"));
    fp_lim1.cap = Some(Money::from_minor(100, *b"CAD"));
    fp_lim1.item_limit = Some(1);
    let mut fc_lim1 = Rule::new(
        491_503,
        *b"CAD",
        Benefit::FixedCart(Money::from_minor(100, *b"CAD")),
    );
    fc_lim1.minimum = Some(Money::from_minor(200, *b"CAD"));
    fc_lim1.item_limit = Some(1);
    let mut pct60_lim2 = Rule::new(491_504, *b"CAD", Benefit::Percent(6_000));
    pct60_lim2.item_limit = Some(2);

    let rules = transaction(&mut db, async |tx| {
        let r1 = upsert_rule(tx, store, "ILPCT3", &pct60_lim3, true, None, actor, now_ms).await?;
        let r2 = upsert_rule(tx, store, "ILFP1", &fp_lim1, true, None, actor, now_ms).await?;
        let r3 = upsert_rule(tx, store, "ILFC1", &fc_lim1, true, None, actor, now_ms).await?;
        let r4 = upsert_rule(tx, store, "ILPCT2", &pct60_lim2, true, None, actor, now_ms).await?;
        Ok::<_, baskrel_coupons_postgres::Error>([r1, r2, r3, r4])
    })
    .await
    .unwrap();

    // (label, rule_idx, items: (unit_price_minor, qty), expect_ok)
    type ItemLimitCase<'a> = (&'a str, usize, &'a [(i64, u32)], bool);
    let cases: &[ItemLimitCase<'_>] = &[
        ("pct60-lim3-grouped", 0, &[(1, 1), (1, 1), (1, 2)], false),
        (
            "pct60-lim3-split",
            0,
            &[(1, 1), (1, 1), (1, 1), (1, 1)],
            false,
        ),
        ("fp100-lim1-grouped", 1, &[(100, 2)], false),
        ("fp100-lim1-split", 1, &[(100, 1), (100, 1)], false),
        ("fc100-lim1-grouped", 2, &[(100, 2)], false),
        ("fc100-lim1-split", 2, &[(100, 1), (100, 1)], false),
        ("pct60-lim2-sanity", 3, &[(1, 1), (100, 1)], true),
    ];

    for (idx, (label, rule_idx, items, expect_ok)) in cases.iter().enumerate() {
        let basket_id = 500 + idx as u64;
        let order_id = 495_100 + idx as i64;
        let payment_id = 495_200 + idx as u64;
        let base_command_id = 1 + (idx as i64) * 10;
        let req_key = format!("w4-c2-il-{label}");
        let stored = &rules[*rule_idx];
        let cad_rule = to_cad_rule(&stored.rule);

        let mut basket = CounterBasket::new(basket_id, store, reg).unwrap();
        let mut spend_minor = 0_i64;
        let mut stock_lines = Vec::with_capacity(items.len());
        for (li, &(unit_price, qty)) in items.iter().enumerate() {
            let line_id = li as u64 + 1;
            let variant = variants[li];
            basket
                .add_line(catalog_line(line_id, variant as u64, unit_price, qty))
                .unwrap();
            spend_minor += unit_price * i64::from(qty);
            stock_lines.push(StockLine {
                line_id,
                stock: Quantity::from_thousandths(
                    i64::from(qty) * 1_000,
                    StockKey { location, variant },
                ),
            });
        }
        basket.set_coupon(stored.rule.id).unwrap();
        transaction(&mut db, async |tx| save_basket(tx, &basket, None).await)
            .await
            .unwrap();

        let ctx = Context {
            now: now_sec,
            roles: Some(&[]),
            recipient_matches: None,
            first_order: None,
            spend: ExactAmount::from(Money::from_minor(spend_minor, Cad)),
            used: Some(0),
            used_by_customer: None,
            applied: &[],
        };
        let quoted = quote_basket::<Cad, i64>(
            &basket,
            Cad,
            RoundAt::Line,
            |_| Ok(Treatment::Exempt),
            Some((&cad_rule, &ctx)),
        )
        .unwrap();
        let gross = quoted.cart_quote.totals.gross.minor;
        let order = Order::new(quoted.cart_quote, stamp).unwrap();
        let meta = metadata_from_quote(&quoted.line_metadata);
        let entries = [TenderSplitEntry {
            tender_code: "card".into(),
            amount_minor: gross,
            external_ref: Some(format!("TERM-IL-{idx}")),
            gift_card_digest: None,
            payment_id,
        }];
        let req = CommitSaleRequest {
            store,
            register_id: reg,
            session_id: sess,
            basket_id: Some(basket_id),
            expected_basket_revision: Some(basket.revision()),
            order_id,
            order_number: None,
            order: &order,
            line_metadata: &meta,
            channel: "pos",
            stock_lines: &stock_lines,
            bundle_lines: &[],
            stock_expires_ms: now_ms + 600_000,
            shortfall_overrides: &[],
            coupon: Some(CouponCommitSpec {
                coupon_id: stored.rule.id,
                customer_id: None,
                expected_rule_revision: Some(stored.revision),
            }),
            coupon_rule: Some((&cad_rule, &ctx)),
            tier_purchase: None,
            entries: &entries,
            catalog: &catalog,
            rounding: CashRoundingPolicy::Exact,
            base_command_id,
            stamp,
            request_key: &req_key,
        };
        let res = transaction(&mut db, async |tx| {
            commit_sale(
                tx,
                &req,
                &coupon_store,
                &gift_cards,
                &PgBundleCatalog,
                NO_PERMIT,
            )
            .await
        })
        .await;
        if *expect_ok {
            let receipt = res.unwrap_or_else(|e| panic!("expected Ok for {label}, got {e:?}"));
            assert_eq!(receipt.state, SaleState::Completed, "{label}");
        } else {
            let err = res.expect_err(&format!("expected Err(Invalid) for {label}"));
            assert!(
                matches!(err, Error::Invalid),
                "expected Err(Invalid) for {label}, got {err:?}"
            );
        }
    }
}
